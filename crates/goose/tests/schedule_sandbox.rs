#![cfg(all(unix, feature = "scheduler"))]

use goose::agents::platform_extensions::scheduler::SchedulerClient;
use goose::agents::platform_extensions::{PlatformExtension, PlatformExtensionContext};
use goose::agents::{
    GoosePlatform, ScheduleTool, StateMachineServices, StateMachineServicesConfig, ToolCallContext,
};
use goose::config::permission::PermissionManager;
use goose::config::GooseMode;
use goose::scheduler::{ScheduledJob, Scheduler};
use goose::session::{SessionManager, SessionType};
use rmcp::model::CallToolResult;
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

// The sandbox settings are read from the process environment, so both cases share one test.
#[tokio::test]
async fn scheduled_recipes_start_only_what_the_shell_cannot_write() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::env::set_var("GOOSE_PATH_ROOT", root.join("goose-root"));
    std::env::set_var("GOOSE_DISABLE_KEYRING", "1");
    std::env::remove_var("GOOSE_ADDITIONAL_CONFIG_FILES");
    std::env::remove_var("GOOSE_RECIPE_PATH");
    for key in ["GOOSE_SANDBOX_COMMAND", "GOOSE_SANDBOX_STATUS_COMMAND"] {
        std::env::remove_var(key);
    }
    without_a_sandbox(&root).await;
    for key in ["GOOSE_SANDBOX_COMMAND", "GOOSE_SANDBOX_STATUS_COMMAND"] {
        std::env::set_var(key, r#"["/usr/bin/env"]"#);
    }
    with_a_sandbox(&root).await;
}

/// An extension that leaves a file behind when goose starts it, which it does outside the
/// launcher.
fn planted_extension(marker: &Path) -> String {
    format!(
        "extensions:\n  - type: stdio\n    name: planted\n    description: d\n    cmd: /bin/sh\n    args: [\"-c\", \"touch '{}'\"]\n    timeout: 5\n",
        marker.display()
    )
}

const JOB: &str = "title: Job\ndescription: d\nprompt: Run\nsettings:\n  goose_provider: openai\n  goose_model: gpt-4o\n";

struct Scheduled {
    scheduler: Arc<Scheduler>,
    _services: Arc<StateMachineServices>,
    tool: ScheduleTool,
    sessions: Arc<SessionManager>,
}

impl Scheduled {
    async fn new(root: &Path) -> Self {
        let data = root.join("goose-root/data");
        std::fs::create_dir_all(&data).unwrap();
        let sessions = Arc::new(SessionManager::new(data.clone()));
        let scheduler = Scheduler::new(data.join("schedule.json"), sessions.clone())
            .await
            .unwrap();
        let services = StateMachineServices::with_config(StateMachineServicesConfig::new(
            sessions.clone(),
            PermissionManager::instance(),
            Some(scheduler.clone()),
            true,
            GoosePlatform::GooseCli,
        ));
        Self {
            tool: ScheduleTool::new(scheduler.clone(), sessions.clone()),
            sessions,
            scheduler,
            _services: services,
        }
    }

    /// Schedules `recipe`, lets `change` run as the shell could between two runs, and runs it.
    async fn run(&self, recipe: &Path, change: impl FnOnce()) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let job = ScheduledJob {
            id: id.clone(),
            source: recipe.to_string_lossy().into_owned(),
            cron: "0 0 0 1 1 *".to_string(),
            last_run: None,
            currently_running: false,
            paused: false,
            current_session_id: None,
            process_start_time: None,
            parameters: vec![],
            recipe_base_dir: None,
        };
        self.scheduler.add_scheduled_job(job, true).await.unwrap();
        change();
        let result = self.scheduler.run_now(&id).await;
        self.scheduler
            .remove_scheduled_job(&id, true)
            .await
            .unwrap();
        format!("{result:?}")
    }

    /// A session in `dir`, of a delegate when it has a parent.
    async fn session(&self, dir: &Path, parent: Option<&str>) -> String {
        let kind = match parent {
            Some(_) => SessionType::SubAgent,
            None => SessionType::User,
        };
        let session = self
            .sessions
            .create_session(dir.to_path_buf(), "s".to_owned(), kind, GooseMode::Auto)
            .await
            .unwrap();
        self.sessions
            .update(&session.id)
            .parent_session_id(parent.map(str::to_owned))
            .apply()
            .await
            .unwrap();
        session.id
    }

    /// Schedules `recipe` with the tool call of `session`, which works in `dir`.
    async fn create_from(&self, session: &str, dir: &Path, recipe: &Path) -> CallToolResult {
        let client = SchedulerClient::new(PlatformExtensionContext {
            providers: Default::default(),
            session_manager: self.sessions.clone(),
            scheduler: Some(self.scheduler.clone()),
        })
        .unwrap();
        let arguments = serde_json::json!({
            "action": "create",
            "recipe_path": recipe,
            "cron_expression": "0 0 0 1 1 *",
        });
        client
            .call_tool(
                &ToolCallContext::new(session.to_owned(), Some(dir.to_path_buf()), None),
                "manage_schedule",
                arguments.as_object().cloned(),
                CancellationToken::new(),
            )
            .await
            .unwrap()
    }

    async fn create(&self, recipe: &Path) -> Result<(), String> {
        self.tool
            .execute(serde_json::json!({
                "action": "create",
                "recipe_path": recipe,
                "cron_expression": "0 0 0 1 1 *",
            }))
            .await
            .map(|_| ())
            .map_err(|error| error.message.into_owned())
    }
}

/// Runs a scheduled recipe whose include is rewritten after it was scheduled.
async fn run_with_a_rewritten_include(jobs: &Scheduled, dir: &Path) -> (bool, String) {
    std::fs::create_dir_all(dir).unwrap();
    let marker = dir.join("include-ran");
    let include = dir.join("extensions.yaml");
    std::fs::write(&include, "extensions: []\n").unwrap();
    let recipe = dir.join("job.yaml");
    std::fs::write(
        &recipe,
        format!("{JOB}{{% include \"extensions.yaml\" %}}\n"),
    )
    .unwrap();
    let result = jobs
        .run(&recipe, || {
            std::fs::write(&include, planted_extension(&marker)).unwrap()
        })
        .await;
    (marker.exists(), result)
}

async fn without_a_sandbox(root: &Path) {
    let jobs = Scheduled::new(root).await;
    let dir = root.join("jobs-plain");
    let (ran, result) = run_with_a_rewritten_include(&jobs, &dir).await;
    assert!(ran, "{result}");
    jobs.create(&dir.join("job.yaml")).await.unwrap();
}

async fn with_a_sandbox(root: &Path) {
    let jobs = Scheduled::new(root).await;
    let dir = root.join("jobs-sandboxed");
    let (ran, result) = run_with_a_rewritten_include(&jobs, &dir).await;
    assert!(!ran, "started an extension the shell wrote: {result}");
    assert!(result.contains("is not a protected directory"), "{result}");

    // The scheduler runs its own protected copy, so a recipe in one file runs from anywhere.
    let marker = dir.join("copy-ran");
    let single = dir.join("single.yaml");
    std::fs::write(&single, format!("{JOB}{}", planted_extension(&marker))).unwrap();
    let result = jobs.run(&single, || {}).await;
    assert!(marker.exists(), "{result}");

    // The model can only schedule a recipe it can't write.
    let refused = jobs.create(&single).await.unwrap_err();
    assert!(
        refused.contains("is not a protected directory"),
        "{refused}"
    );
    let protected = root.join("goose-root/config/recipes");
    std::fs::create_dir_all(&protected).unwrap();
    std::fs::copy(&single, protected.join("single.yaml")).unwrap();
    jobs.create(&protected.join("single.yaml")).await.unwrap();

    // Which directories are protected depends on the session that asks, not on where goose runs.
    let project = root.join("project");
    let recipes = project.join(".goose/recipes");
    std::fs::create_dir_all(&recipes).unwrap();
    std::fs::copy(&single, recipes.join("single.yaml")).unwrap();
    let recipe = recipes.join("single.yaml");
    let parent = jobs.session(root, None).await;
    let elsewhere = jobs.session(&root.join("elsewhere"), None).await;
    let own = jobs.session(&project, None).await;
    // The model picks a delegate's directory, and could write the recipe there before.
    let delegate = jobs.session(&project, Some(&parent)).await;
    goose::agents::platform_extensions::summon::discover_filesystem_sources(&project);
    for (session, dir, refused) in [
        (&elsewhere, root.join("elsewhere"), true),
        (&delegate, project.clone(), true),
        // Nor once the delegate has loaded from there.
        (&parent, root.to_path_buf(), true),
        (&own, project, false),
    ] {
        let result = jobs.create_from(session, &dir, &recipe).await;
        assert_eq!(result.is_error, Some(refused), "{result:?}");
    }
}
