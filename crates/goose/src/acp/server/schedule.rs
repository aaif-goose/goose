use goose_acp_types::custom_requests::{
    CreateScheduleRequest, CreateScheduleResponse, DeleteScheduleRequest, EmptyResponse,
    InspectRunningJobRequest, InspectRunningJobResponse, KillRunningJobRequest,
    KillRunningJobResponse, ListScheduleSessionsRequest, ListScheduleSessionsResponse,
    ListSchedulesRequest, ListSchedulesResponse, PauseScheduleRequest, RunScheduleNowRequest,
    RunScheduleNowResponse, RunScheduleNowStatus, ScheduledJobDto, UnpauseScheduleRequest,
    UpdateScheduleRequest, UpdateScheduleResponse,
};

use super::{build_session_info, AcpConnection, ResultExt};
use crate::recipe::validate_recipe::validate_recipe_template_from_content;
use crate::recipe::Recipe;
use crate::scheduler::{ScheduledJob, SchedulerError, ValidatedScheduleRecipe};
use crate::scheduler_trait::SchedulerTrait;
use std::sync::Arc;

fn is_invalid_filename_char(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()
}

fn is_windows_reserved_name(id: &str) -> bool {
    // Windows reserves these device names even when followed by an extension (e.g. `{id}.yaml` or `CON.txt`).
    let stem = id.split('.').next().unwrap_or(id).trim_end_matches(' ');
    if stem.eq_ignore_ascii_case("CON")
        || stem.eq_ignore_ascii_case("PRN")
        || stem.eq_ignore_ascii_case("AUX")
        || stem.eq_ignore_ascii_case("NUL")
    {
        return true;
    }

    let Some(suffix) = stem
        .get(..3)
        .filter(|prefix| prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
        .and_then(|_| stem.get(3..))
    else {
        return false;
    };

    let mut chars = suffix.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some('1'..='9' | '¹' | '²' | '³'), None)
    )
}

fn validate_schedule_id(id: &str) -> Result<(), agent_client_protocol::Error> {
    if id.is_empty() {
        return Err(
            agent_client_protocol::Error::invalid_params().data("Schedule name cannot be empty")
        );
    }

    if id.chars().any(is_invalid_filename_char) {
        return Err(agent_client_protocol::Error::invalid_params().data(
            "Schedule name cannot contain control characters or any of: < > : \" / \\ | ? *",
        ));
    }

    if id.ends_with('.') || id.ends_with(' ') {
        return Err(agent_client_protocol::Error::invalid_params()
            .data("Schedule name cannot end with a dot or space"));
    }

    if is_windows_reserved_name(id) {
        return Err(agent_client_protocol::Error::invalid_params().data(
            "Schedule name cannot be a reserved device name (CON, PRN, AUX, NUL, COM1-COM9, COM¹-COM³, LPT1-LPT9, LPT¹-LPT³)",
        ));
    }

    Ok(())
}

fn validate_schedule_recipe(recipe: &Recipe) -> Result<String, agent_client_protocol::Error> {
    let recipe_yaml = recipe
        .to_yaml()
        .map_err(|e| agent_client_protocol::Error::invalid_params().data(e.to_string()))?;

    validate_recipe_template_from_content(&recipe_yaml, None)
        .map_err(|e| agent_client_protocol::Error::invalid_params().data(e.to_string()))?;

    Ok(recipe_yaml)
}

fn schedule_not_found_or_internal(error: SchedulerError) -> agent_client_protocol::Error {
    match error {
        SchedulerError::JobNotFound(id) => {
            agent_client_protocol::Error::resource_not_found(Some(id))
        }
        error => agent_client_protocol::Error::internal_error().data(error.to_string()),
    }
}

fn create_schedule_error(error: SchedulerError) -> agent_client_protocol::Error {
    match error {
        SchedulerError::CronParseError(message) => agent_client_protocol::Error::invalid_params()
            .data(format!("Invalid cron expression: {message}")),
        SchedulerError::RecipeLoadError(message) => agent_client_protocol::Error::invalid_params()
            .data(format!("Recipe load error: {message}")),
        SchedulerError::JobIdExists(id) => agent_client_protocol::Error::invalid_params()
            .data(format!("Job ID already exists: {id}")),
        error => agent_client_protocol::Error::internal_error()
            .data(format!("Error creating schedule: {error}")),
    }
}

fn schedule_state_error(error: SchedulerError) -> agent_client_protocol::Error {
    match error {
        SchedulerError::JobNotFound(id) => {
            agent_client_protocol::Error::resource_not_found(Some(id))
        }
        SchedulerError::AnyhowError(error) => {
            agent_client_protocol::Error::invalid_params().data(error.to_string())
        }
        error => agent_client_protocol::Error::internal_error().data(error.to_string()),
    }
}

fn update_schedule_error(error: SchedulerError) -> agent_client_protocol::Error {
    match error {
        SchedulerError::JobNotFound(id) => {
            agent_client_protocol::Error::resource_not_found(Some(id))
        }
        SchedulerError::AnyhowError(error) => {
            agent_client_protocol::Error::invalid_params().data(error.to_string())
        }
        SchedulerError::CronParseError(message) => agent_client_protocol::Error::invalid_params()
            .data(format!("Invalid cron expression: {message}")),
        error => agent_client_protocol::Error::internal_error().data(error.to_string()),
    }
}

fn run_schedule_now_error(
    error: SchedulerError,
) -> Result<RunScheduleNowResponse, agent_client_protocol::Error> {
    match error {
        SchedulerError::JobNotFound(id) => {
            Err(agent_client_protocol::Error::resource_not_found(Some(id)))
        }
        SchedulerError::AnyhowError(error)
            if error.to_string().contains("was successfully cancelled") =>
        {
            Ok(RunScheduleNowResponse {
                status: RunScheduleNowStatus::Cancelled,
                session_id: None,
            })
        }
        error => Err(agent_client_protocol::Error::internal_error()
            .data(format!("Error running schedule: {error}"))),
    }
}

fn scheduled_job_to_dto(job: ScheduledJob) -> ScheduledJobDto {
    ScheduledJobDto {
        id: job.id,
        source: job.source,
        cron: job.cron,
        last_run: job.last_run.map(|value| value.to_rfc3339()),
        currently_running: job.currently_running,
        paused: job.paused,
        current_session_id: job.current_session_id,
        job_start_time: job.process_start_time.map(|value| value.to_rfc3339()),
    }
}

impl AcpConnection {
    pub(super) fn require_scheduler(
        &self,
    ) -> Result<Arc<dyn SchedulerTrait>, agent_client_protocol::Error> {
        self.services.scheduler.clone().ok_or_else(|| {
            agent_client_protocol::Error::method_not_found()
                .data("Scheduled recipe execution is not enabled")
        })
    }

    pub(super) async fn on_list_schedules(
        &self,
        _req: ListSchedulesRequest,
    ) -> Result<ListSchedulesResponse, agent_client_protocol::Error> {
        let jobs = self
            .require_scheduler()?
            .list_scheduled_jobs()
            .await
            .into_iter()
            .map(scheduled_job_to_dto)
            .collect();

        Ok(ListSchedulesResponse { jobs })
    }

    pub(super) async fn on_list_schedule_sessions(
        &self,
        req: ListScheduleSessionsRequest,
    ) -> Result<ListScheduleSessionsResponse, agent_client_protocol::Error> {
        let sessions = self
            .require_scheduler()?
            .sessions(&req.schedule_id, req.limit)
            .await
            .internal_err_ctx("Failed to fetch schedule sessions")?
            .into_iter()
            .map(|(_, session)| build_session_info(session))
            .collect();

        Ok(ListScheduleSessionsResponse { sessions })
    }

    pub(super) async fn on_create_schedule(
        &self,
        req: CreateScheduleRequest,
    ) -> Result<CreateScheduleResponse, agent_client_protocol::Error> {
        let scheduler = self.require_scheduler()?;
        let id = req.id.trim().to_string();
        validate_schedule_id(&id)?;

        let recipe = Recipe::try_from(req.recipe).map_err(|e| {
            agent_client_protocol::Error::invalid_params().data(format!("recipe: {e}"))
        })?;

        if recipe.check_for_security_warnings() {
            return Err(agent_client_protocol::Error::invalid_params().data(
                "This recipe contains hidden characters that could be malicious. Please remove them before trying to save.",
            ));
        }
        let yaml_content = validate_schedule_recipe(&recipe)?;
        let recipe_source = format!("{id}.yaml");

        let job = ScheduledJob {
            id: id.clone(),
            source: recipe_source.clone(),
            cron: req.cron,
            last_run: None,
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
                ValidatedScheduleRecipe::new(yaml_content.into_bytes(), recipe_source.into()),
            )
            .await
            .map_err(create_schedule_error)?;

        let job = scheduler
            .list_scheduled_jobs()
            .await
            .into_iter()
            .find(|job| job.id == id)
            .ok_or_else(|| {
                agent_client_protocol::Error::internal_error()
                    .data("Schedule not found after creation")
            })?;

        Ok(CreateScheduleResponse {
            job: scheduled_job_to_dto(job),
        })
    }

    pub(super) async fn on_delete_schedule(
        &self,
        req: DeleteScheduleRequest,
    ) -> Result<EmptyResponse, agent_client_protocol::Error> {
        self.require_scheduler()?
            .remove_scheduled_job(&req.schedule_id, false)
            .await
            .map_err(schedule_not_found_or_internal)?;

        Ok(EmptyResponse {})
    }

    pub(super) async fn on_pause_schedule(
        &self,
        req: PauseScheduleRequest,
    ) -> Result<EmptyResponse, agent_client_protocol::Error> {
        self.require_scheduler()?
            .pause_schedule(&req.schedule_id)
            .await
            .map_err(schedule_state_error)?;

        Ok(EmptyResponse {})
    }

    pub(super) async fn on_unpause_schedule(
        &self,
        req: UnpauseScheduleRequest,
    ) -> Result<EmptyResponse, agent_client_protocol::Error> {
        self.require_scheduler()?
            .unpause_schedule(&req.schedule_id)
            .await
            .map_err(schedule_not_found_or_internal)?;

        Ok(EmptyResponse {})
    }

    pub(super) async fn on_update_schedule(
        &self,
        req: UpdateScheduleRequest,
    ) -> Result<UpdateScheduleResponse, agent_client_protocol::Error> {
        let schedule_id = req.schedule_id;
        let cron = req.cron;
        let scheduler = self.require_scheduler()?;
        scheduler
            .update_schedule(&schedule_id, cron)
            .await
            .map_err(update_schedule_error)?;

        let job = scheduler
            .list_scheduled_jobs()
            .await
            .into_iter()
            .find(|job| job.id == schedule_id)
            .ok_or_else(|| {
                agent_client_protocol::Error::internal_error()
                    .data("Schedule not found after update")
            })?;

        Ok(UpdateScheduleResponse {
            job: scheduled_job_to_dto(job),
        })
    }

    pub(super) async fn on_run_schedule_now(
        &self,
        req: RunScheduleNowRequest,
    ) -> Result<RunScheduleNowResponse, agent_client_protocol::Error> {
        match self.require_scheduler()?.run_now(&req.schedule_id).await {
            Ok(session_id) => Ok(RunScheduleNowResponse {
                status: RunScheduleNowStatus::Completed,
                session_id: Some(session_id),
            }),
            Err(error) => run_schedule_now_error(error),
        }
    }

    pub(super) async fn on_kill_running_job(
        &self,
        req: KillRunningJobRequest,
    ) -> Result<KillRunningJobResponse, agent_client_protocol::Error> {
        self.require_scheduler()?
            .kill_running_job(&req.job_id)
            .await
            .map_err(schedule_state_error)?;

        Ok(KillRunningJobResponse {
            message: format!("Successfully killed running job '{}'", req.job_id),
        })
    }

    pub(super) async fn on_inspect_running_job(
        &self,
        req: InspectRunningJobRequest,
    ) -> Result<InspectRunningJobResponse, agent_client_protocol::Error> {
        let job = self
            .require_scheduler()?
            .list_scheduled_jobs()
            .await
            .into_iter()
            .find(|job| job.id == req.job_id)
            .ok_or_else(|| agent_client_protocol::Error::resource_not_found(Some(req.job_id)))?;

        if !job.currently_running {
            return Ok(InspectRunningJobResponse::default());
        }

        let running_duration_seconds = job.process_start_time.map(|start_time| {
            chrono::Utc::now()
                .signed_duration_since(start_time)
                .num_seconds()
        });

        Ok(InspectRunningJobResponse {
            running: true,
            session_id: job.current_session_id,
            job_start_time: job.process_start_time.map(|value| value.to_rfc3339()),
            running_duration_seconds,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::server::AcpBuiltinSelection;
    use crate::acp::server_factory::{AcpServer, AcpServerFactoryConfig};
    use crate::agents::GoosePlatform;
    use crate::scheduler::get_default_scheduled_recipes_dir;
    use goose_acp_types::custom_requests::{ListRecipesRequest, ScheduleRecipeRequest};
    use serial_test::serial;

    fn assert_scheduler_disabled(error: agent_client_protocol::Error) {
        assert_eq!(
            error.code,
            agent_client_protocol::Error::method_not_found().code
        );
        assert_eq!(
            error.data.as_ref().and_then(serde_json::Value::as_str),
            Some("Scheduled recipe execution is not enabled")
        );
    }

    #[cfg(feature = "scheduler")]
    fn create_schedule_request(id: &str, prompt: &str) -> CreateScheduleRequest {
        let recipe = Recipe::builder()
            .title(format!("{id} recipe"))
            .description("Schedule overwrite regression test")
            .prompt(prompt)
            .build()
            .unwrap();

        CreateScheduleRequest {
            id: id.to_string(),
            recipe: recipe.try_into().unwrap(),
            cron: "0 0 0 * * *".to_string(),
        }
    }

    #[cfg(feature = "scheduler")]
    #[tokio::test]
    #[serial]
    async fn duplicate_schedule_does_not_overwrite_existing_recipe() {
        let root = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_DISABLE_KEYRING", Some("true")),
            ("GOOSE_PATH_ROOT", root.path().to_str()),
        ]);
        let server = AcpServer::new(AcpServerFactoryConfig {
            builtins: AcpBuiltinSelection::default(),
            config_dir: root.path().join("config"),
            goose_platform: GoosePlatform::GooseCli,
            additional_source_roots: Vec::new(),
            session_cwd: None,
            enable_scheduler: true,
        });
        let connection = server.create_connection().await.unwrap();

        let created = connection
            .on_create_schedule(create_schedule_request("nightly", "original prompt"))
            .await
            .unwrap();
        let recipe_path = created.job.source;
        let original_recipe = std::fs::read(&recipe_path).unwrap();

        let error = connection
            .on_create_schedule(create_schedule_request("nightly", "replacement prompt"))
            .await
            .expect_err("duplicate schedule must be rejected");

        assert_eq!(
            error.code,
            agent_client_protocol::Error::invalid_params().code
        );
        assert_eq!(std::fs::read(recipe_path).unwrap(), original_recipe);
    }

    #[cfg(feature = "scheduler")]
    #[tokio::test]
    #[serial]
    async fn unicode_equivalent_schedule_does_not_overwrite_existing_recipe() {
        let root = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_DISABLE_KEYRING", Some("true")),
            ("GOOSE_PATH_ROOT", root.path().to_str()),
        ]);
        let server = AcpServer::new(AcpServerFactoryConfig {
            builtins: AcpBuiltinSelection::default(),
            config_dir: root.path().join("config"),
            goose_platform: GoosePlatform::GooseCli,
            additional_source_roots: Vec::new(),
            session_cwd: None,
            enable_scheduler: true,
        });
        let connection = server.create_connection().await.unwrap();

        let created = connection
            .on_create_schedule(create_schedule_request("caf\u{00e9}", "original prompt"))
            .await
            .unwrap();
        let recipe_path = created.job.source;
        let original_recipe = std::fs::read(&recipe_path).unwrap();

        let error = connection
            .on_create_schedule(create_schedule_request(
                "cafe\u{0301}",
                "replacement prompt",
            ))
            .await
            .expect_err("Unicode-equivalent schedule must be rejected");

        assert_eq!(
            error.code,
            agent_client_protocol::Error::invalid_params().code
        );
        assert_eq!(std::fs::read(&recipe_path).unwrap(), original_recipe);
    }

    #[tokio::test]
    #[serial]
    async fn disabled_scheduler_rejects_schedule_operations_without_recipe_writes() {
        let root = tempfile::tempdir().unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_DISABLE_KEYRING", Some("true")),
            ("GOOSE_PATH_ROOT", root.path().to_str()),
        ]);
        let server = AcpServer::new(AcpServerFactoryConfig {
            builtins: AcpBuiltinSelection::default(),
            config_dir: root.path().join("config"),
            goose_platform: GoosePlatform::GooseCli,
            additional_source_roots: Vec::new(),
            session_cwd: None,
            enable_scheduler: false,
        });
        let connection = server.create_connection().await.unwrap();

        let list_error = connection
            .on_list_schedules(ListSchedulesRequest {})
            .await
            .expect_err("schedule listing must be unsupported");
        assert_scheduler_disabled(list_error);

        connection
            .on_list_recipes(ListRecipesRequest {})
            .await
            .expect("recipe listing must remain available");

        let create_error = connection
            .on_create_schedule(CreateScheduleRequest {
                id: "nightly".to_string(),
                recipe: Default::default(),
                cron: "0 0 0 * * *".to_string(),
            })
            .await
            .expect_err("schedule creation must be unsupported");
        assert_scheduler_disabled(create_error);
        assert!(!get_default_scheduled_recipes_dir()
            .unwrap()
            .join("nightly.yaml")
            .exists());

        let schedule_recipe_error = connection
            .on_schedule_recipe(ScheduleRecipeRequest {
                id: "missing-recipe".to_string(),
                cron_schedule: Some("0 0 0 * * *".to_string()),
            })
            .await
            .expect_err("recipe scheduling must be unsupported");
        assert_scheduler_disabled(schedule_recipe_error);
    }

    fn assert_invalid_schedule_id(id: &str, expected_substring: &str) {
        let Err(error) = validate_schedule_id(id) else {
            panic!("expected schedule id {id:?} to be rejected");
        };
        assert_eq!(
            error.code,
            agent_client_protocol::Error::invalid_params().code
        );
        let message = error
            .data
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .expect("validation error should contain a message");
        assert!(
            message.contains(expected_substring),
            "expected error message for {id:?} to contain {expected_substring:?}, got {message:?}"
        );
        assert!(
            !message.contains("only alphanumeric"),
            "error message should reflect filename validation rules, got {message:?}"
        );
    }

    #[test]
    fn validate_schedule_id_accepts_non_ascii_and_valid_names() {
        for valid in [
            "每日备份",
            "每日 备份-v2_测试",
            "日本語スケジュール",
            "한국어-작업_1",
            "résumé 2026",
            "caf\u{00e9}",
            "nightly",
            "daily-backup_1",
            "My Schedule 2",
            "backup.v2",
            "my.con",
            "my.COM¹",
            "COM0",
            "COM10",
            "COM¹0",
            "LPT0",
            "LPT10",
            "CONSOLE",
            "NULL",
        ] {
            assert!(
                validate_schedule_id(valid).is_ok(),
                "expected {valid:?} to be accepted"
            );
        }
    }

    #[test]
    fn validate_schedule_id_rejects_empty_name() {
        assert_invalid_schedule_id("", "cannot be empty");
    }

    #[test]
    fn validate_schedule_id_rejects_invalid_filename_chars() {
        for invalid in [
            "a<b",
            "a>b",
            "a:b",
            "a\"b",
            "a/b",
            "../escape",
            "每日/备份",
            "a\\b",
            "..\\escape",
            "a|b",
            "a?b",
            "a*b",
        ] {
            assert_invalid_schedule_id(invalid, "cannot contain control characters");
        }
    }

    #[test]
    fn validate_schedule_id_rejects_control_chars() {
        for invalid in [
            "a\0b",
            "a\nb",
            "a\rb",
            "a\tb",
            "a\x1fb",
            "a\x7fb",
            "每日\u{0085}备份",
        ] {
            assert_invalid_schedule_id(invalid, "cannot contain control characters");
        }
    }

    #[test]
    fn validate_schedule_id_rejects_trailing_dot_or_space() {
        for invalid in [".", "..", "foo.", "每日备份.", "foo ", "每日备份 ", " "] {
            assert_invalid_schedule_id(invalid, "cannot end with a dot or space");
        }
    }

    #[test]
    fn validate_schedule_id_rejects_windows_reserved_names() {
        for reserved in [
            "CON",
            "con",
            "PRN",
            "Prn",
            "AUX",
            "aux",
            "NUL",
            "nul",
            "COM1",
            "com1",
            "COM5",
            "COM9",
            "COM¹",
            "com¹",
            "COM²",
            "com²",
            "COM³",
            "com³",
            "LPT1",
            "lpt1",
            "LPT5",
            "lpt9",
            "LPT¹",
            "lpt¹",
            "LPT²",
            "lpt²",
            "LPT³",
            "lpt³",
            "CON.txt",
            "con.yaml",
            "COM1.backup",
            "COM¹.yaml",
            "com².backup",
            "COM³ .txt",
            "lpt9.log",
            "LPT¹.log",
            "lpt².yaml",
            "LPT³ .txt",
            "CON .txt",
        ] {
            assert_invalid_schedule_id(reserved, "reserved device name");
        }
    }
}
