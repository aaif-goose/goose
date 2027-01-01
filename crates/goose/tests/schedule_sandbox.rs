#![cfg(feature = "scheduler")]

use goose::agents::ScheduleTool;
use goose::scheduler::Scheduler;
use goose::session::SessionManager;
use std::sync::Arc;

// The sandbox setting is read from the process environment, so this has a test binary of its own.
#[tokio::test]
async fn the_model_starts_no_scheduled_recipes_with_a_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::env::set_var("GOOSE_PATH_ROOT", root.join("goose-root"));
    std::env::set_var("GOOSE_DISABLE_KEYRING", "1");
    std::env::remove_var("GOOSE_ADDITIONAL_CONFIG_FILES");
    std::env::remove_var("GOOSE_SANDBOX_COMMAND");

    let sessions = Arc::new(SessionManager::new(root.clone()));
    let scheduler = Scheduler::new(root.join("schedule.json"), sessions.clone())
        .await
        .unwrap();
    let tool = ScheduleTool::new(scheduler.clone(), sessions);
    let recipe = root.join("job.yaml");
    std::fs::write(&recipe, "title: Job\ndescription: d\nprompt: Run\n").unwrap();
    let create = serde_json::json!({
        "action": "create", "recipe_path": recipe, "cron_expression": "0 0 0 1 1 *",
    });
    tool.execute(create.clone()).await.unwrap();
    let job = scheduler.list_scheduled_jobs().await.remove(0).id;
    let on_job = |action: &str| serde_json::json!({"action": action, "job_id": job});
    tool.execute(on_job("pause")).await.unwrap();

    std::env::set_var("GOOSE_SANDBOX_COMMAND", r#"["my-sandbox"]"#);
    for arguments in [create, on_job("run_now"), on_job("unpause")] {
        let error = tool.execute(arguments.clone()).await.unwrap_err();
        assert!(
            error.message.contains("GOOSE_SANDBOX_COMMAND is set"),
            "{arguments}: {error:?}"
        );
    }
    let jobs = scheduler.list_scheduled_jobs().await;
    assert!(jobs.len() == 1 && jobs[0].paused, "{jobs:?}");
    tool.execute(serde_json::json!({"action": "list"}))
        .await
        .unwrap();
    tool.execute(on_job("delete")).await.unwrap();
}
