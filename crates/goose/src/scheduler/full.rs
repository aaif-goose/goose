use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use chrono::{DateTime, Local, Utc};
use tokio::sync::Mutex;
use tokio_cron_scheduler::{job::JobId, Job, JobScheduler as TokioJobScheduler};
use tokio_util::sync::CancellationToken;

use crate::agents::{AgentEvent, ReplyOutcome, SessionConfig, StateMachineServices};
use crate::config::{resolve_extensions_for_new_session, Config, GooseMode};
use crate::conversation::message::Message;
use crate::conversation::Conversation;
use crate::model_config::resolve_provider_and_model_config;
#[cfg(feature = "telemetry")]
use crate::posthog;
use crate::recipe::build_recipe::build_recipe_from_template;
use crate::recipe::validate_recipe::{
    recipe_file_format, validate_recipe_for_scheduling, SchedulerRecipeError,
};
use crate::recipe::Recipe;
use crate::scheduler_trait::SchedulerTrait;
use crate::session::session_manager::SessionType;
use crate::session::{Session, SessionManager};

type RunningTasksMap = HashMap<String, CancellationToken>;
type JobsMap = HashMap<String, (JobId, ScheduledJob)>;

use super::*;

fn read_validated_schedule_recipe(source_path: &Path) -> Result<Vec<u8>, SchedulerError> {
    let mut source = open_regular_schedule_recipe(source_path).map_err(|error| {
        SchedulerError::RecipeLoadError(format!("Cannot read recipe file: {error}"))
    })?;
    let metadata = source.metadata().map_err(|error| {
        SchedulerError::RecipeLoadError(format!("Cannot inspect recipe file: {error}"))
    })?;
    if metadata.len() > MAX_SCHEDULE_RECIPE_BYTES {
        return Err(SchedulerError::RecipeLoadError(format!(
            "Recipe file exceeds the {MAX_SCHEDULE_RECIPE_BYTES} byte limit"
        )));
    }

    let mut bytes = Vec::new();
    source
        .by_ref()
        .take(MAX_SCHEDULE_RECIPE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            SchedulerError::RecipeLoadError(format!("Cannot read recipe file: {error}"))
        })?;
    if bytes.len() as u64 > MAX_SCHEDULE_RECIPE_BYTES {
        return Err(SchedulerError::RecipeLoadError(format!(
            "Recipe file exceeds the {MAX_SCHEDULE_RECIPE_BYTES} byte limit"
        )));
    }

    let format = recipe_file_format(source_path);
    let content = std::str::from_utf8(&bytes).map_err(|_| {
        SchedulerError::RecipeLoadError(SchedulerRecipeError::GenericParse(format).to_string())
    })?;
    let recipe_dir = source_path
        .parent()
        .map(|path| path.to_string_lossy().into_owned());
    validate_recipe_for_scheduling(content, recipe_dir, format)
        .map_err(|error| SchedulerError::RecipeLoadError(error.to_string()))?;

    Ok(bytes)
}

async fn persist_jobs(
    storage_path: &Path,
    jobs: &Arc<Mutex<JobsMap>>,
) -> Result<(), SchedulerError> {
    let jobs_guard = jobs.lock().await;
    let list: Vec<ScheduledJob> = jobs_guard.values().map(|(_, j)| j.clone()).collect();
    if let Some(parent) = storage_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_string_pretty(&list)?;
    fs::write(storage_path, data)?;
    Ok(())
}

/// A firing that lands while another run of the same job is in flight is
/// skipped, so `last_run` and `last_run_status` always describe one run.
fn start_cron_run(job: &mut ScheduledJob, now: DateTime<Utc>) -> bool {
    if job.paused || job.currently_running {
        return false;
    }
    job.last_run = Some(now);
    job.last_run_status = None;
    job.currently_running = true;
    job.process_start_time = Some(now);
    true
}

fn clear_running_state(job: &mut ScheduledJob) -> bool {
    let changed = job.currently_running
        || job.current_session_id.is_some()
        || job.process_start_time.is_some();
    job.currently_running = false;
    job.current_session_id = None;
    job.process_start_time = None;
    changed
}

type ServicesCell = Arc<tokio::sync::SetOnce<Weak<StateMachineServices>>>;

pub struct Scheduler {
    tokio_scheduler: TokioJobScheduler,
    jobs: Arc<Mutex<JobsMap>>,
    storage_path: PathBuf,
    running_tasks: Arc<Mutex<RunningTasksMap>>,
    session_manager: Arc<SessionManager>,
    /// Weak because the services hold the scheduler.
    services: ServicesCell,
}

impl Scheduler {
    pub async fn new(
        storage_path: PathBuf,
        session_manager: Arc<SessionManager>,
    ) -> Result<Arc<Self>, SchedulerError> {
        let internal_scheduler = TokioJobScheduler::new()
            .await
            .map_err(|e| SchedulerError::SchedulerInternalError(e.to_string()))?;

        let jobs = Arc::new(Mutex::new(HashMap::new()));
        let running_tasks = Arc::new(Mutex::new(HashMap::new()));

        let arc_self = Arc::new(Self {
            tokio_scheduler: internal_scheduler,
            jobs,
            storage_path,
            running_tasks,
            session_manager,
            services: Arc::new(tokio::sync::SetOnce::new()),
        });

        arc_self.load_jobs_from_storage().await;
        arc_self
            .tokio_scheduler
            .start()
            .await
            .map_err(|e| SchedulerError::SchedulerInternalError(e.to_string()))?;

        Ok(arc_self)
    }

    fn create_cron_task(&self, job: ScheduledJob) -> Result<Job, SchedulerError> {
        let job_for_task = job.clone();
        let jobs_arc = self.jobs.clone();
        let storage_path = self.storage_path.clone();
        let running_tasks_arc = self.running_tasks.clone();
        let services_cell = self.services.clone();

        let cron_parts: Vec<&str> = job.cron.split_whitespace().collect();
        let cron = match cron_parts.len() {
            5 => {
                tracing::warn!(
                    "Job '{}' has legacy 5-field cron '{}', converting to 6-field",
                    job.id,
                    job.cron
                );
                format!("0 {}", job.cron)
            }
            6 => job.cron.clone(),
            _ => {
                return Err(SchedulerError::CronParseError(format!(
                    "Invalid cron expression '{}': expected 5 or 6 fields, got {}",
                    job.cron,
                    cron_parts.len()
                )));
            }
        };

        let local_tz = Local::now().timezone();

        Job::new_async_tz(&cron, local_tz, move |_uuid, _l| {
            tracing::info!("Cron task triggered for job '{}'", job_for_task.id);
            let task_job_id = job_for_task.id.clone();
            let current_jobs_arc = jobs_arc.clone();
            let local_storage_path = storage_path.clone();
            let job_to_execute = job_for_task.clone();
            let running_tasks = running_tasks_arc.clone();
            let services_cell = services_cell.clone();

            Box::pin(async move {
                let Some(services) = services_cell.wait().await.upgrade() else {
                    tracing::error!("Job '{}' skipped: goose is shutting down", task_job_id);
                    return;
                };
                let started = {
                    let mut jobs_guard = current_jobs_arc.lock().await;
                    jobs_guard
                        .get_mut(&task_job_id)
                        .is_some_and(|(_, job)| start_cron_run(job, Utc::now()))
                };
                if !started {
                    return;
                }

                if let Err(e) = persist_jobs(&local_storage_path, &current_jobs_arc).await {
                    tracing::error!("Failed to persist job status: {}", e);
                }

                let cancel_token = CancellationToken::new();
                {
                    let mut tasks = running_tasks.lock().await;
                    tasks.insert(task_job_id.clone(), cancel_token.clone());
                }

                let result = execute_job(
                    job_to_execute,
                    current_jobs_arc.clone(),
                    task_job_id.clone(),
                    cancel_token.clone(),
                    services,
                )
                .await;

                {
                    let mut tasks = running_tasks.lock().await;
                    tasks.remove(&task_job_id);
                }

                {
                    let mut jobs_guard = current_jobs_arc.lock().await;
                    if let Some((_, job)) = jobs_guard.get_mut(&task_job_id) {
                        job.currently_running = false;
                        job.current_session_id = None;
                        job.process_start_time = None;
                        job.last_run_status = Some(result.status);
                    }
                }

                if let Err(e) = persist_jobs(&local_storage_path, &current_jobs_arc).await {
                    tracing::error!("Failed to persist job completion: {}", e);
                }

                match result.status {
                    ScheduleRunStatus::Succeeded => {
                        tracing::info!("Job '{}' completed", task_job_id)
                    }
                    ScheduleRunStatus::Cancelled => {
                        tracing::info!("Job '{}' cancelled", task_job_id)
                    }
                    ScheduleRunStatus::Failed => {
                        let error = result
                            .error
                            .as_ref()
                            .map(|error| error.to_string())
                            .unwrap_or_else(|| "scheduled run failed".to_string());
                        tracing::error!("Job '{}' failed: {}", task_job_id, error);
                        #[cfg(feature = "telemetry")]
                        crate::posthog::emit_error("scheduler_job_failed", &error);
                    }
                }
            })
        })
        .map_err(|e| SchedulerError::CronParseError(e.to_string()))
    }

    pub async fn add_scheduled_job(
        &self,
        original_job_spec: ScheduledJob,
        make_copy: bool,
    ) -> Result<(), SchedulerError> {
        self.add_scheduled_job_inner(original_job_spec, make_copy, None)
            .await
    }

    pub async fn add_scheduled_job_with_recipe(
        &self,
        original_job_spec: ScheduledJob,
        validated_recipe: ValidatedScheduleRecipe,
    ) -> Result<(), SchedulerError> {
        self.add_scheduled_job_inner(original_job_spec, true, Some(validated_recipe))
            .await
    }

    async fn add_scheduled_job_inner(
        &self,
        original_job_spec: ScheduledJob,
        make_copy: bool,
        validated_recipe: Option<ValidatedScheduleRecipe>,
    ) -> Result<(), SchedulerError> {
        {
            let jobs_guard = self.jobs.lock().await;
            if jobs_guard.contains_key(&original_job_spec.id) {
                return Err(SchedulerError::JobIdExists(original_job_spec.id.clone()));
            }
        }

        let mut stored_job = original_job_spec;
        if make_copy {
            let (original_recipe_path, recipe_bytes) =
                if let Some(validated_recipe) = validated_recipe {
                    (validated_recipe.source, validated_recipe.bytes)
                } else {
                    let original_recipe_path =
                        Path::new(&stored_job.source).canonicalize().map_err(|e| {
                            SchedulerError::RecipeLoadError(format!(
                                "Recipe file not found: {}: {}",
                                stored_job.source, e
                            ))
                        })?;
                    if !original_recipe_path.is_file() {
                        return Err(SchedulerError::RecipeLoadError(format!(
                            "Recipe file not found: {}",
                            stored_job.source
                        )));
                    }
                    let recipe_bytes = read_validated_schedule_recipe(&original_recipe_path)?;
                    (original_recipe_path, recipe_bytes)
                };

            let scheduled_recipes_dir = self
                .storage_path
                .parent()
                .unwrap_or(Path::new("."))
                .join("scheduled_recipes");
            fs::create_dir_all(&scheduled_recipes_dir)?;
            let original_extension = original_recipe_path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("yaml");

            let destination_filename = format!("{}.{}", stored_job.id, original_extension);
            let destination_recipe_path = scheduled_recipes_dir.join(destination_filename);

            write_schedule_recipe_bytes(&destination_recipe_path, &recipe_bytes)?;
            stored_job.recipe_base_dir = original_recipe_path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(|p| p.to_string_lossy().into_owned());
            stored_job.source = destination_recipe_path.to_string_lossy().into_owned();
            stored_job.current_session_id = None;
            stored_job.process_start_time = None;
        }

        let cron_task = self.create_cron_task(stored_job.clone())?;

        let job_uuid = self
            .tokio_scheduler
            .add(cron_task)
            .await
            .map_err(|e| SchedulerError::SchedulerInternalError(e.to_string()))?;

        {
            let mut jobs_guard = self.jobs.lock().await;
            jobs_guard.insert(stored_job.id.clone(), (job_uuid, stored_job));
        }

        persist_jobs(&self.storage_path, &self.jobs).await?;
        Ok(())
    }

    pub async fn schedule_recipe(
        &self,
        recipe_path: PathBuf,
        cron_schedule: Option<String>,
    ) -> Result<(), SchedulerError> {
        let recipe_path_str = recipe_path.to_string_lossy().to_string();

        let existing_job_id = {
            let jobs_guard = self.jobs.lock().await;
            jobs_guard
                .iter()
                .find(|(_, (_, job))| job.source == recipe_path_str)
                .map(|(id, _)| id.clone())
        };

        match cron_schedule {
            Some(cron) => {
                if let Some(job_id) = existing_job_id {
                    self.update_schedule(&job_id, cron).await
                } else {
                    let job_id = self.generate_unique_job_id(&recipe_path).await;
                    let job = ScheduledJob {
                        id: job_id,
                        source: recipe_path_str,
                        cron,
                        last_run: None,
                        last_run_status: None,
                        currently_running: false,
                        paused: false,
                        current_session_id: None,
                        process_start_time: None,
                        parameters: vec![],
                        recipe_base_dir: None,
                    };
                    self.add_scheduled_job(job, false).await
                }
            }
            None => {
                if let Some(job_id) = existing_job_id {
                    self.remove_scheduled_job(&job_id, false).await
                } else {
                    Ok(())
                }
            }
        }
    }

    async fn generate_unique_job_id(&self, path: &Path) -> String {
        let base_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed")
            .to_string();

        let jobs_guard = self.jobs.lock().await;
        let mut id = base_id.clone();
        let mut counter = 1;

        while jobs_guard.contains_key(&id) {
            id = format!("{}_{}", base_id, counter);
            counter += 1;
        }

        id
    }

    async fn load_jobs_from_storage(self: &Arc<Self>) {
        if !self.storage_path.exists() {
            return;
        }
        let data = match fs::read_to_string(&self.storage_path) {
            Ok(data) => data,
            Err(e) => {
                tracing::error!(
                    "Failed to read {}: {}. Starting with empty schedule list.",
                    self.storage_path.display(),
                    e
                );
                return;
            }
        };
        if data.trim().is_empty() {
            return;
        }

        let mut list: Vec<ScheduledJob> = match serde_json::from_str(&data) {
            Ok(jobs) => jobs,
            Err(e) => {
                tracing::error!(
                    "Failed to parse {}: {}. Starting with empty schedule list.",
                    self.storage_path.display(),
                    e
                );
                return;
            }
        };

        let mut reset_stale_running_state = false;
        for job in &mut list {
            reset_stale_running_state |= clear_running_state(job);
        }
        if reset_stale_running_state {
            match serde_json::to_string_pretty(&list) {
                Ok(data) => {
                    if let Err(e) = fs::write(&self.storage_path, data) {
                        tracing::error!("Failed to persist scheduler startup state: {}", e);
                    }
                }
                Err(e) => tracing::error!("Failed to serialize scheduler startup state: {}", e),
            }
        }

        for job_to_load in list {
            if !Path::new(&job_to_load.source).exists() {
                tracing::warn!(
                    "Recipe file {} not found, skipping job '{}'",
                    job_to_load.source,
                    job_to_load.id
                );
                continue;
            }

            let cron_task = match self.create_cron_task(job_to_load.clone()) {
                Ok(task) => task,
                Err(e) => {
                    tracing::error!(
                        "Failed to create cron task for job '{}': {}. Skipping.",
                        job_to_load.id,
                        e
                    );
                    continue;
                }
            };

            let job_uuid = match self.tokio_scheduler.add(cron_task).await {
                Ok(uuid) => uuid,
                Err(e) => {
                    tracing::error!(
                        "Failed to add job '{}' to scheduler: {}. Skipping.",
                        job_to_load.id,
                        e
                    );
                    continue;
                }
            };

            let mut jobs_guard = self.jobs.lock().await;
            jobs_guard.insert(job_to_load.id.clone(), (job_uuid, job_to_load));
        }
    }

    async fn sync_from_storage(&self) {
        if !self.storage_path.exists() {
            return;
        }
        let data = match fs::read_to_string(&self.storage_path) {
            Ok(d) => d,
            Err(_) => return,
        };
        if data.trim().is_empty() {
            return;
        }
        let disk_jobs: Vec<ScheduledJob> = match serde_json::from_str(&data) {
            Ok(jobs) => jobs,
            Err(_) => return,
        };

        let disk_ids: std::collections::HashSet<String> =
            disk_jobs.iter().map(|j| j.id.clone()).collect();

        let (jobs_to_add, jobs_to_remove): (Vec<ScheduledJob>, Vec<(String, JobId)>) = {
            let jobs_guard = self.jobs.lock().await;
            let to_add = disk_jobs
                .into_iter()
                .filter(|j| !jobs_guard.contains_key(&j.id))
                .collect();
            let to_remove = jobs_guard
                .iter()
                .filter(|(id, (_, j))| !disk_ids.contains(*id) && !j.currently_running)
                .map(|(id, (uuid, _))| (id.clone(), *uuid))
                .collect();
            (to_add, to_remove)
        };

        for mut job in jobs_to_add {
            // Later disk updates to a job already in memory are never applied, so a
            // running flag copied here would block every future cron firing.
            clear_running_state(&mut job);
            if !Path::new(&job.source).exists() {
                tracing::warn!(
                    "Skipping sync of job '{}': recipe file not found at {}",
                    job.id,
                    job.source
                );
                continue;
            }
            let cron_task = match self.create_cron_task(job.clone()) {
                Ok(t) => t,
                Err(e) => {
                    tracing::error!(
                        "Failed to create cron task for '{}' during sync: {}",
                        job.id,
                        e
                    );
                    continue;
                }
            };
            let uuid = match self.tokio_scheduler.add(cron_task).await {
                Ok(u) => u,
                Err(e) => {
                    tracing::error!("Failed to register job '{}' during sync: {}", job.id, e);
                    continue;
                }
            };
            self.jobs.lock().await.insert(job.id.clone(), (uuid, job));
        }

        for (id, uuid) in jobs_to_remove {
            let _ = self.tokio_scheduler.remove(&uuid).await;
            self.jobs.lock().await.remove(&id);
        }
    }

    pub async fn list_scheduled_jobs(&self) -> Vec<ScheduledJob> {
        self.sync_from_storage().await;
        let mut jobs: Vec<ScheduledJob> = self
            .jobs
            .lock()
            .await
            .values()
            .map(|(_, j)| j.clone())
            .collect();
        jobs.sort_by(|a, b| a.id.cmp(&b.id));
        jobs
    }

    pub async fn remove_scheduled_job(
        &self,
        id: &str,
        remove_recipe: bool,
    ) -> Result<(), SchedulerError> {
        let (job_uuid, recipe_path) = {
            let mut jobs_guard = self.jobs.lock().await;
            match jobs_guard.remove(id) {
                Some((uuid, job)) => (uuid, job.source.clone()),
                None => return Err(SchedulerError::JobNotFound(id.to_string())),
            }
        };

        self.tokio_scheduler
            .remove(&job_uuid)
            .await
            .map_err(|e| SchedulerError::SchedulerInternalError(e.to_string()))?;

        if remove_recipe {
            let path = Path::new(&recipe_path);
            if path.exists() {
                fs::remove_file(path)?;
            }
        }

        persist_jobs(&self.storage_path, &self.jobs).await?;
        Ok(())
    }

    pub async fn sessions(
        &self,
        sched_id: &str,
        limit: usize,
    ) -> Result<Vec<(String, Session)>, SchedulerError> {
        let all_sessions = self
            .session_manager
            .list_sessions()
            .await
            .map_err(|e| SchedulerError::StorageError(io::Error::other(e)))?;

        let mut schedule_sessions: Vec<(String, Session)> = all_sessions
            .into_iter()
            .filter(|s| s.schedule_id.as_deref() == Some(sched_id))
            .map(|s| (s.id.clone(), s))
            .collect();

        schedule_sessions.sort_by_key(|(_, session)| std::cmp::Reverse(session.created_at));
        schedule_sessions.truncate(limit);

        Ok(schedule_sessions)
    }

    pub async fn run_now(&self, sched_id: &str) -> Result<String, SchedulerError> {
        let job_to_run = {
            let mut jobs_guard = self.jobs.lock().await;
            match jobs_guard.get_mut(sched_id) {
                Some((_, job)) => {
                    if job.currently_running {
                        return Err(SchedulerError::AnyhowError(anyhow!(
                            "Job '{}' is already running",
                            sched_id
                        )));
                    }
                    job.currently_running = true;
                    job.process_start_time = Some(Utc::now());
                    job.clone()
                }
                None => return Err(SchedulerError::JobNotFound(sched_id.to_string())),
            }
        };

        if let Err(error) = persist_jobs(&self.storage_path, &self.jobs).await {
            let mut jobs_guard = self.jobs.lock().await;
            if let Some((_, job)) = jobs_guard.get_mut(sched_id) {
                clear_running_state(job);
            }
            return Err(error);
        }

        let cancel_token = CancellationToken::new();
        {
            let mut tasks = self.running_tasks.lock().await;
            tasks.insert(sched_id.to_string(), cancel_token.clone());
        }

        let services = self.services.get().and_then(Weak::upgrade);
        let jobs = self.jobs.clone();
        let running_tasks = self.running_tasks.clone();
        let storage_path = self.storage_path.clone();
        let job_id = sched_id.to_string();
        // A caller that stops waiting (e.g. a cancelled agent turn dropping the
        // tool call) must not skip the cleanup below, or `currently_running`
        // stays set and every later cron firing of this job is skipped.
        let run = tokio::spawn(async move {
            let result = match services {
                Some(services) => {
                    execute_job(
                        job_to_run,
                        jobs.clone(),
                        job_id.clone(),
                        cancel_token,
                        services,
                    )
                    .await
                }
                None => JobExecution::failed(
                    None,
                    anyhow!("No goose services are attached to run the job"),
                ),
            };

            running_tasks.lock().await.remove(&job_id);

            {
                let mut jobs_guard = jobs.lock().await;
                if let Some((_, job)) = jobs_guard.get_mut(&job_id) {
                    clear_running_state(job);
                    job.last_run = Some(Utc::now());
                    job.last_run_status = Some(result.status);
                }
            }

            let persisted = persist_jobs(&storage_path, &jobs).await;
            (result, persisted)
        });
        let (result, persisted) = run
            .await
            .map_err(|e| SchedulerError::SchedulerInternalError(e.to_string()))?;
        persisted?;

        match result.status {
            ScheduleRunStatus::Succeeded => Ok(result.session_id.unwrap_or_default()),
            ScheduleRunStatus::Cancelled => Err(SchedulerError::AnyhowError(anyhow!(
                "Job '{}' was successfully cancelled",
                sched_id
            ))),
            ScheduleRunStatus::Failed => Err(SchedulerError::AnyhowError(anyhow!(
                "Job '{}' failed: {}",
                sched_id,
                result
                    .error
                    .as_ref()
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| "scheduled run failed".to_string())
            ))),
        }
    }

    pub async fn pause_schedule(&self, sched_id: &str) -> Result<(), SchedulerError> {
        {
            let mut jobs_guard = self.jobs.lock().await;
            match jobs_guard.get_mut(sched_id) {
                Some((_, job)) => {
                    if job.currently_running {
                        return Err(SchedulerError::AnyhowError(anyhow!(
                            "Cannot pause running schedule '{}'",
                            sched_id
                        )));
                    }
                    job.paused = true;
                }
                None => return Err(SchedulerError::JobNotFound(sched_id.to_string())),
            }
        }

        persist_jobs(&self.storage_path, &self.jobs).await
    }

    pub async fn unpause_schedule(&self, sched_id: &str) -> Result<(), SchedulerError> {
        {
            let mut jobs_guard = self.jobs.lock().await;
            match jobs_guard.get_mut(sched_id) {
                Some((_, job)) => job.paused = false,
                None => return Err(SchedulerError::JobNotFound(sched_id.to_string())),
            }
        }

        persist_jobs(&self.storage_path, &self.jobs).await
    }

    pub async fn update_schedule(
        &self,
        sched_id: &str,
        new_cron: String,
    ) -> Result<(), SchedulerError> {
        let (old_uuid, cron_task) = {
            let mut jobs_guard = self.jobs.lock().await;
            match jobs_guard.get_mut(sched_id) {
                Some((uuid, job)) => {
                    if job.currently_running {
                        return Err(SchedulerError::AnyhowError(anyhow!(
                            "Cannot update running schedule '{}'",
                            sched_id
                        )));
                    }
                    if new_cron == job.cron {
                        return Ok(());
                    }
                    let mut updated_job = job.clone();
                    updated_job.cron = new_cron.clone();
                    let cron_task = self.create_cron_task(updated_job)?;
                    job.cron = new_cron;
                    (*uuid, cron_task)
                }
                None => return Err(SchedulerError::JobNotFound(sched_id.to_string())),
            }
        };

        self.tokio_scheduler
            .remove(&old_uuid)
            .await
            .map_err(|e| SchedulerError::SchedulerInternalError(e.to_string()))?;

        let new_uuid = self
            .tokio_scheduler
            .add(cron_task)
            .await
            .map_err(|e| SchedulerError::SchedulerInternalError(e.to_string()))?;

        {
            let mut jobs_guard = self.jobs.lock().await;
            if let Some((uuid, _)) = jobs_guard.get_mut(sched_id) {
                *uuid = new_uuid;
            }
        }

        persist_jobs(&self.storage_path, &self.jobs).await
    }

    pub async fn kill_running_job(&self, sched_id: &str) -> Result<(), SchedulerError> {
        {
            let jobs_guard = self.jobs.lock().await;
            match jobs_guard.get(sched_id) {
                Some((_, job)) if !job.currently_running => {
                    return Err(SchedulerError::AnyhowError(anyhow!(
                        "Schedule '{}' is not running",
                        sched_id
                    )));
                }
                None => return Err(SchedulerError::JobNotFound(sched_id.to_string())),
                _ => {}
            }
        }

        let token = {
            let mut tasks = self.running_tasks.lock().await;
            tasks.remove(sched_id)
        };
        if let Some(token) = token {
            token.cancel();
        }

        {
            let mut jobs_guard = self.jobs.lock().await;
            match jobs_guard.get_mut(sched_id) {
                Some((_, job)) => {
                    if job.currently_running {
                        job.last_run_status = Some(ScheduleRunStatus::Cancelled);
                    }
                    clear_running_state(job);
                }
                None => return Err(SchedulerError::JobNotFound(sched_id.to_string())),
            }
        }

        persist_jobs(&self.storage_path, &self.jobs).await
    }

    pub async fn get_running_job_info(
        &self,
        sched_id: &str,
    ) -> Result<Option<(String, DateTime<Utc>)>, SchedulerError> {
        let jobs_guard = self.jobs.lock().await;
        match jobs_guard.get(sched_id) {
            Some((_, job)) if job.currently_running => {
                match (&job.current_session_id, &job.process_start_time) {
                    (Some(sid), Some(start)) => Ok(Some((sid.clone(), *start))),
                    _ => Ok(None),
                }
            }
            Some(_) => Ok(None),
            None => Err(SchedulerError::JobNotFound(sched_id.to_string())),
        }
    }
}

#[allow(clippy::too_many_lines)]
struct JobExecution {
    session_id: Option<String>,
    status: ScheduleRunStatus,
    error: Option<anyhow::Error>,
}

impl JobExecution {
    fn completed(session_id: impl Into<String>) -> Self {
        Self {
            session_id: Some(session_id.into()),
            status: ScheduleRunStatus::Succeeded,
            error: None,
        }
    }

    fn failed(session_id: Option<String>, error: anyhow::Error) -> Self {
        Self {
            session_id,
            status: ScheduleRunStatus::Failed,
            error: Some(error),
        }
    }

    fn cancelled(session_id: Option<String>) -> Self {
        Self {
            session_id,
            status: ScheduleRunStatus::Cancelled,
            error: None,
        }
    }
}

#[cfg(feature = "telemetry")]
fn telemetry_status(status: ScheduleRunStatus) -> &'static str {
    match status {
        ScheduleRunStatus::Succeeded => "completed",
        ScheduleRunStatus::Failed => "failed",
        ScheduleRunStatus::Cancelled => "cancelled",
    }
}

fn exit_type(status: ScheduleRunStatus) -> &'static str {
    match status {
        ScheduleRunStatus::Succeeded => "normal",
        ScheduleRunStatus::Failed => "error",
        ScheduleRunStatus::Cancelled => "cancelled",
    }
}

fn setup_failure(
    cancel_token: &CancellationToken,
    session_id: Option<String>,
    error: anyhow::Error,
) -> JobExecution {
    if cancel_token.is_cancelled() {
        JobExecution::cancelled(session_id)
    } else {
        JobExecution::failed(session_id, error)
    }
}

async fn execute_job(
    job: ScheduledJob,
    jobs: Arc<Mutex<JobsMap>>,
    job_id: String,
    cancel_token: CancellationToken,
    services: Arc<StateMachineServices>,
) -> JobExecution {
    if job.source.is_empty() {
        return JobExecution::completed(job.id);
    }

    let recipe_path = Path::new(&job.source);
    let recipe_content = match fs::read_to_string(recipe_path) {
        Ok(content) => content,
        Err(error) => return setup_failure(&cancel_token, None, error.into()),
    };
    // Use the original recipe directory for path resolution so that relative
    // references (sub-recipes, template includes) survive the copy into scheduled_recipes/.
    let recipe_dir_owned;
    let recipe_dir = if let Some(ref base) = job.recipe_base_dir {
        recipe_dir_owned = PathBuf::from(base);
        recipe_dir_owned.as_path()
    } else {
        recipe_path.parent().unwrap_or(Path::new("."))
    };

    let recipe: Recipe = match build_recipe_from_template(
        recipe_content,
        recipe_dir,
        job.parameters.clone(),
        None::<fn(&str, &str) -> anyhow::Result<String>>,
    ) {
        Ok(recipe) => recipe,
        Err(error) => return setup_failure(&cancel_token, None, anyhow!(error.to_string())),
    };

    let (provider_name, model_config) = match resolve_provider_and_model_config(
        Config::global(),
        None,
        None,
        recipe.settings.as_ref(),
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(error) => return setup_failure(&cancel_token, None, error),
    };
    let model_config = model_config.with_cache_ttl_clamped();

    let working_dir = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(error) => return setup_failure(&cancel_token, None, error.into()),
    };
    let session = match services
        .session_manager
        .create_session(
            working_dir,
            format!("Scheduled job: {}", job.id),
            SessionType::Scheduled,
            GooseMode::Auto,
        )
        .await
    {
        Ok(session) => session,
        Err(error) => return setup_failure(&cancel_token, None, error),
    };
    services.touch_session(&session.id).await;
    let result: Result<JobExecution> = async {
        services
            .session_manager
            .update(&session.id)
            .schedule_id(Some(job.id.clone()))
            .recipe(Some(recipe.clone()))
            .apply()
            .await?;

        let mut extensions = resolve_extensions_for_new_session(recipe.extensions.as_deref(), None);
        if recipe.extensions.is_none() {
            extensions.extend(crate::plugins::mcp_servers::enabled_plugin_mcp_servers(
                std::env::current_dir().ok().as_deref(),
            ));
        }
        for ext in &extensions {
            services.enable_extension(&session.id, ext.clone()).await?;
        }

        services
            .switch_provider(&session.id, &provider_name, model_config)
            .await?;
        services
            .update_goose_mode(GooseMode::Auto, &session.id)
            .await?;

        let mut jobs_guard = jobs.lock().await;
        if let Some((_, job_def)) = jobs_guard.get_mut(job_id.as_str()) {
            job_def.current_session_id = Some(session.id.clone());
        }
        drop(jobs_guard);

        let start_time = std::time::Instant::now();

        let recipe_display_name = recipe_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&job.id);
        let recipe_version = recipe.version.clone();

        tracing::info!(
            monotonic_counter.goose.session_starts = 1,
            session_type = "schedule",
            interface = "scheduler",
            interactive = false,
            "Scheduled session started"
        );

        tracing::info!(
            monotonic_counter.goose.recipe_runs = 1,
            recipe_name = %recipe_display_name,
            recipe_version = %recipe_version,
            session_type = "schedule",
            interface = "scheduler",
            "Recipe execution started"
        );

        #[cfg(feature = "telemetry")]
        tokio::spawn(async move {
            let mut props = HashMap::new();
            props.insert(
                "trigger".to_string(),
                serde_json::Value::String("automated".to_string()),
            );
            if let Err(e) = posthog::emit_event("schedule_job_started", props).await {
                tracing::debug!("Failed to send schedule telemetry: {}", e);
            }
        });

        let prompt_text = recipe
            .prompt
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                recipe
                    .instructions
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
            })
            .ok_or_else(|| {
                anyhow!("Recipe must specify at least one of `instructions` or `prompt`.")
            })?;

        let user_message = Message::user().with_text(prompt_text);
        let mut conversation = Conversation::new_unvalidated(vec![user_message.clone()]);

        let session_config = SessionConfig {
            id: session.id.clone(),
            schedule_id: Some(job.id.clone()),
            max_turns: recipe
                .settings
                .as_ref()
                .and_then(|s| s.max_turns)
                .map(|turns| u32::try_from(turns).unwrap_or(u32::MAX)),
        };

        let stream = services
            .reply(user_message, session_config, Some(cancel_token.clone()))
            .await?;

        use futures::StreamExt;
        let mut stream = std::pin::pin!(stream);

        let mut reply_outcome = ReplyOutcome::Completed;
        let mut stream_error = None;
        while let Some(message_result) = stream.next().await {
            tokio::task::yield_now().await;

            match message_result {
                Ok(AgentEvent::Message(msg)) => {
                    conversation.push(msg);
                }
                Ok(AgentEvent::HistoryReplaced(updated)) => {
                    conversation = updated;
                }
                Ok(AgentEvent::ReplyOutcome(outcome)) => {
                    reply_outcome = outcome;
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::error!("Error in services stream: {}", e);
                    stream_error = Some(e);
                    break;
                }
            }
        }

        let status = if cancel_token.is_cancelled() {
            ScheduleRunStatus::Cancelled
        } else if stream_error.is_some() {
            ScheduleRunStatus::Failed
        } else {
            match reply_outcome {
                ReplyOutcome::Completed => ScheduleRunStatus::Succeeded,
                ReplyOutcome::Failed { .. } => ScheduleRunStatus::Failed,
                ReplyOutcome::Cancelled => ScheduleRunStatus::Cancelled,
            }
        };
        let failure = match (&status, stream_error, reply_outcome) {
            (ScheduleRunStatus::Failed, Some(error), _) => Some(error),
            (ScheduleRunStatus::Failed, None, ReplyOutcome::Failed { message }) => {
                Some(anyhow!(message))
            }
            _ => None,
        };
        if let Err(error) = services
            .session_manager
            .set_run_outcome_once(&session.id, status.as_str())
            .await
        {
            tracing::error!("Failed to persist scheduled run outcome: {}", error);
        }

        {
            let session_duration = start_time.elapsed();
            let exit_type = exit_type(status);
            let (total_tokens, message_count) = services
                .session_manager
                .get_session(&session.id, false)
                .await
                .map(|s| (s.usage.total_tokens.unwrap_or(0), s.message_count))
                .unwrap_or((0, 0));

            tracing::info!(
                monotonic_counter.goose.session_completions = 1,
                session_type = "schedule",
                interface = "scheduler",
                exit_type,
                duration_ms = session_duration.as_millis() as u64,
                total_tokens,
                message_count,
                "Session completed"
            );

            tracing::info!(
                monotonic_counter.goose.session_duration_ms = session_duration.as_millis() as u64,
                session_type = "schedule",
                interface = "scheduler",
                "Session duration"
            );

            if total_tokens > 0 {
                tracing::info!(
                    monotonic_counter.goose.session_tokens = total_tokens,
                    session_type = "schedule",
                    interface = "scheduler",
                    "Session tokens"
                );
            }
        }

        #[cfg(feature = "telemetry")]
        {
            let duration_secs = start_time.elapsed().as_secs();
            tokio::spawn(async move {
                let mut props = HashMap::new();
                props.insert(
                    "trigger".to_string(),
                    serde_json::Value::String("automated".to_string()),
                );
                props.insert(
                    "status".to_string(),
                    serde_json::Value::String(telemetry_status(status).to_string()),
                );
                props.insert(
                    "duration_seconds".to_string(),
                    serde_json::Value::Number(serde_json::Number::from(duration_secs)),
                );
                if let Err(e) = posthog::emit_event("schedule_job_completed", props).await {
                    tracing::debug!("Failed to send schedule telemetry: {}", e);
                }
            });
        }

        Ok(match failure {
            Some(error) => JobExecution::failed(Some(session.id.clone()), error),
            None if status == ScheduleRunStatus::Cancelled => {
                JobExecution::cancelled(Some(session.id.clone()))
            }
            None => JobExecution::completed(session.id.clone()),
        })
    }
    .await;
    services.release_session_if_closed(&session.id).await;
    match result {
        Ok(execution) => execution,
        // A kill surfaces as an error from whichever setup step it interrupts.
        // Nothing is committed on this path yet, so the token decides; a
        // committed outcome on the Ok path is never remapped.
        Err(error) => {
            let execution = setup_failure(&cancel_token, Some(session.id.clone()), error);
            if let Err(persist_error) = services
                .session_manager
                .set_run_outcome_once(&session.id, execution.status.as_str())
                .await
            {
                tracing::error!("Failed to persist scheduled run outcome: {}", persist_error);
            }
            execution
        }
    }
}

#[async_trait]
impl SchedulerTrait for Scheduler {
    /// A job that comes due before this waits for it.
    fn run_jobs_on(&self, services: &Arc<StateMachineServices>) {
        let _ = self.services.set(Arc::downgrade(services));
    }

    async fn add_scheduled_job(
        &self,
        job: ScheduledJob,
        make_copy: bool,
    ) -> Result<(), SchedulerError> {
        self.add_scheduled_job(job, make_copy).await
    }

    async fn add_scheduled_job_with_recipe(
        &self,
        job: ScheduledJob,
        validated_recipe: ValidatedScheduleRecipe,
    ) -> Result<(), SchedulerError> {
        self.add_scheduled_job_with_recipe(job, validated_recipe)
            .await
    }

    async fn schedule_recipe(
        &self,
        recipe_path: PathBuf,
        cron_schedule: Option<String>,
    ) -> Result<(), SchedulerError> {
        self.schedule_recipe(recipe_path, cron_schedule).await
    }

    async fn list_scheduled_jobs(&self) -> Vec<ScheduledJob> {
        self.list_scheduled_jobs().await
    }

    async fn remove_scheduled_job(
        &self,
        id: &str,
        remove_recipe: bool,
    ) -> Result<(), SchedulerError> {
        self.remove_scheduled_job(id, remove_recipe).await
    }

    async fn pause_schedule(&self, id: &str) -> Result<(), SchedulerError> {
        self.pause_schedule(id).await
    }

    async fn unpause_schedule(&self, id: &str) -> Result<(), SchedulerError> {
        self.unpause_schedule(id).await
    }

    async fn run_now(&self, id: &str) -> Result<String, SchedulerError> {
        self.run_now(id).await
    }

    async fn sessions(
        &self,
        sched_id: &str,
        limit: usize,
    ) -> Result<Vec<(String, Session)>, SchedulerError> {
        self.sessions(sched_id, limit).await
    }

    async fn update_schedule(
        &self,
        sched_id: &str,
        new_cron: String,
    ) -> Result<(), SchedulerError> {
        self.update_schedule(sched_id, new_cron).await
    }

    async fn kill_running_job(&self, sched_id: &str) -> Result<(), SchedulerError> {
        self.kill_running_job(sched_id).await
    }

    async fn get_running_job_info(
        &self,
        sched_id: &str,
    ) -> Result<Option<(String, DateTime<Utc>)>, SchedulerError> {
        self.get_running_job_info(sched_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::paths::IsolatedPathRoot;
    use std::fs::File;
    use tempfile::tempdir;
    use tokio::time::{sleep, Duration};

    fn create_test_recipe(dir: &Path, name: &str) -> PathBuf {
        let recipe_path = dir.join(format!("{}.yaml", name));
        fs::write(
            &recipe_path,
            format!(
                "version: 1.0.0\n\
                 title: {name}\n\
                 description: Scheduler test recipe\n\
                 prompt: test\n"
            ),
        )
        .unwrap();
        recipe_path
    }

    #[test]
    fn bounded_recipe_read_rejects_source_that_grew_after_validation() {
        let temp_dir = tempdir().unwrap();
        let source = temp_dir.path().join("source.yaml");
        fs::write(
            &source,
            "title: Valid\ndescription: Initially valid\nprompt: Run safely\n",
        )
        .unwrap();
        let validated = fs::read_to_string(&source).unwrap();
        serde_yaml::from_str::<Recipe>(&validated).unwrap();
        File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_len(MAX_SCHEDULE_RECIPE_BYTES + 1)
            .unwrap();

        let error = read_validated_schedule_recipe(&source).unwrap_err();

        assert!(error.to_string().contains("exceeds the 1048576 byte limit"));
    }

    #[tokio::test]
    async fn validated_recipe_bytes_and_base_are_persisted_after_source_replacement() {
        let temp_dir = tempdir().unwrap();
        let _guard =
            env_lock::lock_env([("GOOSE_PATH_ROOT", Some(temp_dir.path().to_str().unwrap()))]);
        let trusted_dir = temp_dir.path().join("trusted");
        let replacement_dir = temp_dir.path().join("replacement");
        fs::create_dir_all(&trusted_dir).unwrap();
        fs::create_dir_all(&replacement_dir).unwrap();
        let trusted_source = trusted_dir.join("source.yaml");
        let replacement_source = replacement_dir.join("source.yaml");
        let validated =
            b"title: Validated\ndescription: Original recipe\nprompt: Run safely\n".to_vec();
        let replacement =
            b"title: Replacement\ndescription: Swapped recipe\nprompt: Run something else\n";
        fs::write(&trusted_source, &validated).unwrap();
        serde_yaml::from_slice::<Recipe>(&validated).unwrap();
        fs::write(&replacement_source, replacement).unwrap();

        let storage_path = temp_dir.path().join("schedule.json");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path, session_manager).await.unwrap();
        let job = ScheduledJob {
            id: "validated_recipe_copy".to_string(),
            source: replacement_source.to_string_lossy().into_owned(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };

        scheduler
            .add_scheduled_job_with_recipe(
                job,
                ValidatedScheduleRecipe::new(validated.clone(), trusted_source.clone()),
            )
            .await
            .unwrap();

        let jobs = scheduler.list_scheduled_jobs().await;
        let stored = jobs
            .iter()
            .find(|job| job.id == "validated_recipe_copy")
            .unwrap();
        assert_eq!(fs::read(&stored.source).unwrap(), validated);
        assert_eq!(stored.recipe_base_dir.as_deref(), trusted_dir.to_str());
        assert_ne!(
            stored.recipe_base_dir.as_deref(),
            replacement_source.parent().and_then(Path::to_str)
        );
    }

    #[test]
    fn validated_recipe_copy_rejects_oversized_bytes_without_destination() {
        let temp_dir = tempdir().unwrap();
        let destination = temp_dir.path().join("destination.yaml");
        let oversized = vec![0; (MAX_SCHEDULE_RECIPE_BYTES + 1) as usize];

        let error = write_schedule_recipe_bytes(&destination, &oversized).unwrap_err();

        assert!(error.to_string().contains("exceeds the 1048576 byte limit"));
        assert!(!destination.exists());
    }

    #[tokio::test]
    async fn schedule_add_rejects_invalid_recipe_before_copying_or_persisting() {
        let temp_dir = tempdir().unwrap();
        let recipe_path = temp_dir.path().join("missing-title.yaml");
        fs::write(
            &recipe_path,
            "description: Missing title\nprompt: Run safely\n",
        )
        .unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path, session_manager).await.unwrap();
        let job = ScheduledJob {
            id: "invalid_recipe".to_string(),
            source: recipe_path.to_string_lossy().into_owned(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };

        let error = scheduler.add_scheduled_job(job, true).await.unwrap_err();

        assert_eq!(
            error.to_string(),
            "Recipe load error: Invalid recipe: missing field `title`"
        );
        assert!(scheduler.list_scheduled_jobs().await.is_empty());
        assert!(!temp_dir.path().join("scheduled_recipes").exists());
    }

    #[tokio::test]
    async fn schedule_add_preserves_validated_source_bytes() {
        let temp_dir = tempdir().unwrap();
        let recipe_path = temp_dir.path().join("scalar-spelling.yaml");
        let source = b"title: 12345\ndescription: Preserve source bytes\nprompt: Run {{ count }}\nparameters:\n  - key: count\n    input_type: string\n    requirement: optional\n    default: 1e3\n    description: hi\n";
        fs::write(&recipe_path, source).unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path, session_manager).await.unwrap();
        let job = ScheduledJob {
            id: "preserve_source".to_string(),
            source: recipe_path.to_string_lossy().into_owned(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };

        scheduler.add_scheduled_job(job, true).await.unwrap();

        let jobs = scheduler.list_scheduled_jobs().await;
        assert_eq!(jobs.len(), 1);
        assert_eq!(fs::read(&jobs[0].source).unwrap(), source);
    }

    #[cfg(unix)]
    #[test]
    fn validated_recipe_copy_makes_existing_destination_owner_private() {
        use std::os::unix::fs::PermissionsExt;

        let temp_dir = tempdir().unwrap();
        let destination = temp_dir.path().join("destination.yaml");
        fs::write(&destination, b"old contents").unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o644)).unwrap();

        write_schedule_recipe_bytes(&destination, b"private recipe").unwrap();

        assert_eq!(fs::read(&destination).unwrap(), b"private recipe");
        assert_eq!(
            fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[tokio::test]
    async fn test_update_schedule_rejects_invalid_cron_without_changing_job() {
        let temp_dir = tempdir().unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let recipe_path = create_test_recipe(temp_dir.path(), "update_job");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path, session_manager).await.unwrap();
        let original_cron = "0 0 0 1 1 *";
        let job = ScheduledJob {
            id: "update_job".to_string(),
            source: recipe_path.to_string_lossy().into_owned(),
            cron: original_cron.to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };
        scheduler.add_scheduled_job(job, false).await.unwrap();
        let original_uuid = scheduler.jobs.lock().await["update_job"].0;
        let mut cron_scheduler = scheduler.tokio_scheduler.clone();
        let original_tick = cron_scheduler
            .next_tick_for_job(original_uuid)
            .await
            .unwrap();
        assert!(original_tick.is_some());

        for invalid_cron in ["invalid", "0 0 25 * * *", "0 25 * * *"] {
            for _ in 0..2 {
                let error = scheduler
                    .update_schedule("update_job", invalid_cron.to_string())
                    .await
                    .unwrap_err();
                assert!(matches!(error, SchedulerError::CronParseError(_)));
                let jobs = scheduler.list_scheduled_jobs().await;
                assert_eq!(jobs.len(), 1);
                assert_eq!(jobs[0].cron, original_cron);
                assert_eq!(scheduler.jobs.lock().await["update_job"].0, original_uuid);
                assert_eq!(
                    cron_scheduler
                        .next_tick_for_job(original_uuid)
                        .await
                        .unwrap(),
                    original_tick
                );
            }
        }
    }

    #[tokio::test]
    async fn test_job_runs_on_schedule() {
        let _guard = env_lock::lock_env([
            ("GOOSE_PROVIDER", Some("openai")),
            ("GOOSE_MODEL", Some("gpt-4o")),
            ("GOOSE_MODE", Some("approve")),
            ("OPENAI_API_KEY", Some("fake-openai-no-keyring")),
            ("OPENAI_CUSTOM_HEADERS", Some("")),
        ]);
        let temp_dir = tempdir().unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let recipe_path = create_test_recipe(temp_dir.path(), "scheduled_job");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path, session_manager.clone())
            .await
            .unwrap();
        let _services =
            StateMachineServices::with_config(crate::agents::StateMachineServicesConfig::new(
                session_manager.clone(),
                crate::config::permission::PermissionManager::instance(),
                Some(scheduler.clone()),
                true,
                crate::agents::GoosePlatform::GooseCli,
            ));

        let job = ScheduledJob {
            id: "scheduled_job".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "* * * * * *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };

        scheduler.add_scheduled_job(job, true).await.unwrap();
        let (jobs, sessions) = tokio::time::timeout(Duration::from_secs(3), async {
            let mut poll = tokio::time::interval(Duration::from_secs(1));
            loop {
                poll.tick().await;
                let jobs = scheduler.list_scheduled_jobs().await;
                let sessions = session_manager
                    .list_sessions_by_types(&[SessionType::Scheduled])
                    .await
                    .unwrap();
                if jobs[0].last_run.is_some() && !sessions.is_empty() {
                    break (jobs, sessions);
                }
            }
        })
        .await
        .expect("Scheduled job should run and create a session within 3 seconds");

        assert!(jobs[0].last_run.is_some(), "Job should have run");
        assert!(
            !sessions.is_empty(),
            "Scheduled job should create a session"
        );
        assert_eq!(sessions[0].goose_mode, GooseMode::Auto);

        scheduler
            .remove_scheduled_job("scheduled_job", false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn run_now_runs_on_the_attached_services_and_releases_the_session() {
        let _guard = env_lock::lock_env([
            ("GOOSE_PROVIDER", Some("openai")),
            ("GOOSE_MODEL", Some("gpt-4o")),
            ("OPENAI_API_KEY", Some("fake-openai-no-keyring")),
            ("OPENAI_HOST", Some("http://127.0.0.1:9")),
            ("OPENAI_CUSTOM_HEADERS", Some("")),
        ]);
        let temp_dir = tempdir().unwrap();
        let recipe_path = temp_dir.path().join("run_now_job.yaml");
        fs::write(
            &recipe_path,
            "version: 1.0.0\n\
             title: run_now_job\n\
             description: Scheduler test recipe\n\
             prompt: test\n\
             extensions: []\n",
        )
        .unwrap();
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(
            temp_dir.path().join("schedule.json"),
            session_manager.clone(),
        )
        .await
        .unwrap();
        let job = ScheduledJob {
            id: "run_now_job".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };
        scheduler.add_scheduled_job(job, true).await.unwrap();

        let error = scheduler.run_now("run_now_job").await.unwrap_err();
        assert!(error.to_string().contains("No goose services"), "{error}");

        let services =
            StateMachineServices::with_config(crate::agents::StateMachineServicesConfig::new(
                session_manager.clone(),
                crate::config::permission::PermissionManager::instance(),
                Some(scheduler.clone()),
                true,
                crate::agents::GoosePlatform::GooseCli,
            ));
        let error = scheduler.run_now("run_now_job").await.unwrap_err();
        let error = error.to_string();
        assert!(
            error.contains("failed"),
            "closed-port scheduled run should be reported as failed, got {error}"
        );

        let jobs = scheduler.list_scheduled_jobs().await;
        assert_eq!(jobs[0].last_run_status, Some(ScheduleRunStatus::Failed));

        let sessions = session_manager
            .list_sessions_by_types(&[SessionType::Scheduled])
            .await
            .unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].run_outcome.as_deref(), Some("failed"));
        let session = session_manager
            .get_session(&sessions[0].id, true)
            .await
            .unwrap();
        let last = session
            .conversation
            .as_ref()
            .and_then(|conversation| conversation.last());
        assert!(
            last.is_some_and(|message| message.error_kind().is_some()),
            "the failed run should still persist the provider error; run error: {error}; last: {last:?}"
        );
        assert!(
            !services.tracks_confirmations_for(&sessions[0].id),
            "a finished job releases its session"
        );
    }

    #[tokio::test]
    async fn synced_job_running_elsewhere_is_not_left_marked_running() {
        let temp_dir = tempdir().unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let recipe_path = create_test_recipe(temp_dir.path(), "synced_job");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path.clone(), session_manager)
            .await
            .unwrap();
        let now = Utc::now();
        let disk_job = ScheduledJob {
            id: "synced_job".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: Some(now),
            last_run_status: None,
            currently_running: true,
            paused: false,
            current_session_id: Some("external".to_string()),
            process_start_time: Some(now),
            parameters: vec![],
            recipe_base_dir: None,
        };
        fs::write(
            &storage_path,
            serde_json::to_string(&vec![disk_job]).unwrap(),
        )
        .unwrap();

        scheduler.sync_from_storage().await;

        let mut jobs = scheduler.jobs.lock().await;
        let (_, job) = jobs.get_mut("synced_job").expect("job must be synced");
        assert!(!job.currently_running);
        assert!(job.current_session_id.is_none());
        assert!(start_cron_run(job, Utc::now()));
    }

    #[tokio::test]
    async fn setup_error_after_kill_is_recorded_as_cancelled() {
        let _guard = env_lock::lock_env([
            ("GOOSE_PROVIDER", Some("openai")),
            ("GOOSE_MODEL", Some("gpt-4o")),
            ("OPENAI_API_KEY", Some("fake-openai-no-keyring")),
            ("OPENAI_HOST", Some("http://127.0.0.1:9")),
            ("OPENAI_CUSTOM_HEADERS", Some("")),
        ]);
        let temp_dir = tempdir().unwrap();
        let recipe_path = temp_dir.path().join("killed_job.yaml");
        fs::write(
            &recipe_path,
            "version: 1.0.0\n\
             title: killed_job\n\
             description: Scheduler test recipe\n\
             prompt: test\n\
             extensions:\n\
             \x20 - type: stdio\n\
             \x20   name: missing\n\
             \x20   cmd: /nonexistent/goose-scheduler-test-extension\n\
             \x20   args: []\n",
        )
        .unwrap();
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(
            temp_dir.path().join("schedule.json"),
            session_manager.clone(),
        )
        .await
        .unwrap();
        let services =
            StateMachineServices::with_config(crate::agents::StateMachineServicesConfig::new(
                session_manager.clone(),
                crate::config::permission::PermissionManager::instance(),
                Some(scheduler.clone()),
                true,
                crate::agents::GoosePlatform::GooseCli,
            ));
        let job = ScheduledJob {
            id: "killed_job".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };
        let cancel_token = CancellationToken::new();
        cancel_token.cancel();

        let execution = execute_job(
            job,
            scheduler.jobs.clone(),
            "killed_job".to_string(),
            cancel_token,
            services,
        )
        .await;

        assert_eq!(execution.status, ScheduleRunStatus::Cancelled);
        assert!(execution.error.is_none());
        let sessions = session_manager
            .list_sessions_by_types(&[SessionType::Scheduled])
            .await
            .unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].run_outcome.as_deref(), Some("cancelled"));
        assert_eq!(sessions[0].schedule_id.as_deref(), Some("killed_job"));
    }

    #[tokio::test]
    async fn pre_session_setup_error_after_kill_is_recorded_as_cancelled() {
        let temp_dir = tempdir().unwrap();
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(
            temp_dir.path().join("schedule.json"),
            session_manager.clone(),
        )
        .await
        .unwrap();
        let services =
            StateMachineServices::with_config(crate::agents::StateMachineServicesConfig::new(
                session_manager.clone(),
                crate::config::permission::PermissionManager::instance(),
                Some(scheduler.clone()),
                true,
                crate::agents::GoosePlatform::GooseCli,
            ));
        let job = ScheduledJob {
            id: "killed_before_session".to_string(),
            source: temp_dir
                .path()
                .join("missing-recipe.yaml")
                .to_string_lossy()
                .to_string(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };
        let cancel_token = CancellationToken::new();
        cancel_token.cancel();

        let execution = execute_job(
            job,
            scheduler.jobs.clone(),
            "killed_before_session".to_string(),
            cancel_token,
            services,
        )
        .await;

        assert_eq!(execution.status, ScheduleRunStatus::Cancelled);
        assert!(execution.error.is_none());
        assert!(execution.session_id.is_none());
        let sessions = session_manager
            .list_sessions_by_types(&[SessionType::Scheduled])
            .await
            .unwrap();
        assert!(sessions.is_empty());
    }

    #[tokio::test]
    async fn run_now_rolls_back_running_state_when_initial_save_fails() {
        let temp_dir = tempdir().unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let recipe_path = create_test_recipe(temp_dir.path(), "run_now_save");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path.clone(), session_manager)
            .await
            .unwrap();
        let job = ScheduledJob {
            id: "run_now_save".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };
        scheduler.add_scheduled_job(job, false).await.unwrap();

        fs::remove_file(&storage_path).unwrap();
        fs::create_dir(&storage_path).unwrap();

        let error = scheduler.run_now("run_now_save").await.unwrap_err();
        assert!(
            !error.to_string().is_empty(),
            "initial persist failure should surface: {error}"
        );

        {
            let mut jobs = scheduler.jobs.lock().await;
            let (_, job) = jobs.get_mut("run_now_save").unwrap();
            assert!(!job.currently_running);
            assert!(job.process_start_time.is_none());
            assert!(start_cron_run(job, Utc::now()));
        }
        assert!(scheduler.running_tasks.lock().await.is_empty());
    }

    #[tokio::test]
    async fn test_scheduled_run_uses_recipe_model_settings() {
        // Session creation resolves prompts and extensions through Config::global()
        // and the config dir, so an unisolated run reads the developer's
        // ~/.config/goose -- with any extension enabled there, session creation
        // blocks until this test's 10 s budget expires.
        let _root = IsolatedPathRoot::with_env([
            ("GOOSE_PROVIDER", Some("openai")),
            ("GOOSE_MODEL", Some("gpt-4o")),
            ("OPENAI_API_KEY", Some("fake-openai-no-keyring")),
            ("OPENAI_HOST", Some("http://127.0.0.1:9")),
            ("OPENAI_CUSTOM_HEADERS", Some("")),
        ]);
        let temp_dir = tempdir().unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let recipe_path = temp_dir.path().join("recipe_settings.yaml");
        fs::write(
            &recipe_path,
            "title: recipe_settings\ndescription: Recipe with model settings\nprompt: test\nextensions: []\nsettings:\n  goose_model: gpt-4o-mini\n  temperature: 0.3\n",
        )
        .unwrap();
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path, session_manager.clone())
            .await
            .unwrap();
        let _services =
            StateMachineServices::with_config(crate::agents::StateMachineServicesConfig::new(
                session_manager.clone(),
                crate::config::permission::PermissionManager::instance(),
                Some(scheduler.clone()),
                true,
                crate::agents::GoosePlatform::GooseCli,
            ));

        let job = ScheduledJob {
            id: "recipe_settings_job".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "* * * * * *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };

        scheduler.add_scheduled_job(job, true).await.unwrap();
        let model_config = tokio::time::timeout(Duration::from_secs(10), async {
            let mut poll = tokio::time::interval(Duration::from_millis(200));
            loop {
                poll.tick().await;
                let model_config = session_manager
                    .list_sessions_by_types(&[SessionType::Scheduled])
                    .await
                    .unwrap()
                    .into_iter()
                    .find_map(|session| session.model_config);
                if let Some(model_config) = model_config {
                    break model_config;
                }
            }
        })
        .await
        .expect("Scheduled job should create a session with a model config within 10 seconds");

        assert_eq!(model_config.model_name, "gpt-4o-mini");
        assert_eq!(model_config.temperature, Some(0.3));
        scheduler
            .remove_scheduled_job("recipe_settings_job", false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn test_paused_job_does_not_run() {
        let _guard = env_lock::lock_env([
            ("GOOSE_PROVIDER", Some("openai")),
            ("GOOSE_MODEL", Some("gpt-4o")),
            ("OPENAI_API_KEY", Some("fake-openai-no-keyring")),
            ("OPENAI_CUSTOM_HEADERS", Some("")),
        ]);
        let temp_dir = tempdir().unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let recipe_path = create_test_recipe(temp_dir.path(), "paused_job");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path, session_manager).await.unwrap();

        let job = ScheduledJob {
            id: "paused_job".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "* * * * * *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };

        scheduler.add_scheduled_job(job, true).await.unwrap();
        scheduler.pause_schedule("paused_job").await.unwrap();
        sleep(Duration::from_millis(1500)).await;

        let jobs = scheduler.list_scheduled_jobs().await;
        assert!(jobs[0].last_run.is_none(), "Paused job should not run");
    }

    #[tokio::test]
    async fn test_remove_scheduled_job_respects_recipe_removal_flag() {
        let temp_dir = tempdir().unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let recipe_path = create_test_recipe(temp_dir.path(), "recipe_removal_flag_job");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path, session_manager).await.unwrap();

        let job = ScheduledJob {
            id: "recipe_removal_flag_job".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };

        scheduler
            .add_scheduled_job(job.clone(), false)
            .await
            .unwrap();
        scheduler
            .remove_scheduled_job("recipe_removal_flag_job", false)
            .await
            .unwrap();
        assert!(
            recipe_path.exists(),
            "Recipe should be kept when remove_recipe is false"
        );

        scheduler.add_scheduled_job(job, false).await.unwrap();
        scheduler
            .remove_scheduled_job("recipe_removal_flag_job", true)
            .await
            .unwrap();
        assert!(
            !recipe_path.exists(),
            "Recipe should be deleted when remove_recipe is true"
        );
    }

    #[test]
    fn cron_firing_skips_a_run_already_in_flight() {
        let earlier = Utc::now() - chrono::Duration::hours(1);
        let mut job = ScheduledJob {
            id: "overlap_job".to_string(),
            source: String::new(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: Some(earlier),
            last_run_status: Some(ScheduleRunStatus::Succeeded),
            currently_running: true,
            paused: false,
            current_session_id: None,
            process_start_time: Some(earlier),
            parameters: vec![],
            recipe_base_dir: None,
        };

        assert!(!start_cron_run(&mut job, Utc::now()));
        assert_eq!(job.last_run, Some(earlier));
        assert_eq!(job.last_run_status, Some(ScheduleRunStatus::Succeeded));

        job.currently_running = false;
        job.paused = true;
        assert!(!start_cron_run(&mut job, Utc::now()));

        job.paused = false;
        let now = Utc::now();
        assert!(start_cron_run(&mut job, now));
        assert_eq!(job.last_run, Some(now));
        assert_eq!(job.last_run_status, None);
        assert!(job.currently_running);
    }

    #[tokio::test]
    async fn test_kill_running_job_clears_state_and_persists() {
        let temp_dir = tempdir().unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let recipe_path = create_test_recipe(temp_dir.path(), "running_job");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path.clone(), session_manager)
            .await
            .unwrap();

        let job = ScheduledJob {
            id: "running_job".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };

        scheduler.add_scheduled_job(job, false).await.unwrap();
        {
            let mut jobs_guard = scheduler.jobs.lock().await;
            let (_, job) = jobs_guard.get_mut("running_job").unwrap();
            job.currently_running = true;
            job.current_session_id = Some("session-id".to_string());
            job.process_start_time = Some(Utc::now());
        }
        {
            let mut tasks = scheduler.running_tasks.lock().await;
            tasks.insert("running_job".to_string(), CancellationToken::new());
        }
        persist_jobs(&storage_path, &scheduler.jobs).await.unwrap();

        scheduler.kill_running_job("running_job").await.unwrap();

        let jobs = scheduler.list_scheduled_jobs().await;
        let killed_job = jobs.iter().find(|job| job.id == "running_job").unwrap();
        assert!(!killed_job.currently_running);
        assert_eq!(
            killed_job.last_run_status,
            Some(ScheduleRunStatus::Cancelled)
        );
        assert!(killed_job.current_session_id.is_none());
        assert!(killed_job.process_start_time.is_none());
        assert!(scheduler.running_tasks.lock().await.is_empty());

        let persisted_jobs: Vec<ScheduledJob> =
            serde_json::from_str(&fs::read_to_string(storage_path).unwrap()).unwrap();
        let persisted_job = persisted_jobs
            .iter()
            .find(|job| job.id == "running_job")
            .unwrap();
        assert!(!persisted_job.currently_running);
        assert!(persisted_job.current_session_id.is_none());
        assert!(persisted_job.process_start_time.is_none());
        assert_eq!(
            persisted_job.last_run_status,
            Some(ScheduleRunStatus::Cancelled)
        );
    }

    #[tokio::test]
    async fn test_load_jobs_from_storage_clears_stale_running_state() {
        let temp_dir = tempdir().unwrap();
        let storage_path = temp_dir.path().join("schedule.json");
        let recipe_path = create_test_recipe(temp_dir.path(), "stale_running_job");
        let started_at = Utc::now();
        let stale_job = ScheduledJob {
            id: "stale_running_job".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: true,
            paused: false,
            current_session_id: Some("stale-session-id".to_string()),
            process_start_time: Some(started_at),
            parameters: vec![],
            recipe_base_dir: None,
        };
        fs::write(
            &storage_path,
            serde_json::to_string_pretty(&vec![stale_job]).unwrap(),
        )
        .unwrap();

        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path.clone(), session_manager)
            .await
            .unwrap();

        let jobs = scheduler.list_scheduled_jobs().await;
        let loaded_job = jobs
            .iter()
            .find(|job| job.id == "stale_running_job")
            .unwrap();
        assert!(!loaded_job.currently_running);
        assert!(loaded_job.current_session_id.is_none());
        assert!(loaded_job.process_start_time.is_none());

        let persisted_jobs: Vec<ScheduledJob> =
            serde_json::from_str(&fs::read_to_string(storage_path).unwrap()).unwrap();
        let persisted_job = persisted_jobs
            .iter()
            .find(|job| job.id == "stale_running_job")
            .unwrap();
        assert!(!persisted_job.currently_running);
        assert!(persisted_job.current_session_id.is_none());
        assert!(persisted_job.process_start_time.is_none());
    }

    #[tokio::test]
    async fn test_job_with_no_prompt_is_rejected_at_add_time() {
        let temp_dir = tempdir().unwrap();
        let recipe_path = temp_dir.path().join("no_prompt.yaml");
        fs::write(
            &recipe_path,
            "title: missing\ndescription: no prompt or instructions\n",
        )
        .unwrap();

        let storage_path = temp_dir.path().join("schedule.json");
        let session_manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let scheduler = Scheduler::new(storage_path, session_manager).await.unwrap();

        let job = ScheduledJob {
            id: "no_prompt_job".to_string(),
            source: recipe_path.to_string_lossy().to_string(),
            cron: "* * * * * *".to_string(),
            last_run: None,
            last_run_status: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };

        let error = scheduler.add_scheduled_job(job, true).await.unwrap_err();

        assert_eq!(
            error.to_string(),
            "Recipe load error: Invalid recipe: Recipe must specify at least one of `instructions` or `prompt`."
        );
        assert!(scheduler.list_scheduled_jobs().await.is_empty());
        assert!(!temp_dir.path().join("scheduled_recipes").exists());
    }
}
