use async_trait::async_trait;
use goose::agents::provider_manager::ProviderManager;
use goose::config::GooseMode;
use goose::conversation::message::{Message, MessageContent, ToolRequest};
use goose::providers::base::{stream_from_single_message, MessageStream, Provider};
use goose::security::adversary_inspector::AdversaryInspector;
use goose::session::session_manager::SessionType;
use goose::session::SessionManager;
use goose::tool_inspection::{InspectionAction, InspectionResult, ToolInspector};
use oi_kit_providers::conversation::token_usage::{ProviderUsage, Usage};
use oi_kit_providers::errors::ProviderError;
use oi_kit_providers::model::ModelConfig;
use rmcp::model::{CallToolRequestParams, Tool};
use rmcp::object;
use std::sync::{Arc, Mutex};

fn make_request(
    id: &str,
    tool: &str,
    args: serde_json::Map<String, serde_json::Value>,
) -> ToolRequest {
    ToolRequest {
        id: id.into(),
        tool_call: Ok(CallToolRequestParams::new(tool.to_string()).with_arguments(args)),
        metadata: None,
        tool_meta: None,
    }
}

fn write_adversary_md(dir: &std::path::Path, content: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("adversary.md"), content).unwrap();
}

#[tokio::test]
async fn test_adversary_disabled_without_config_file() {
    let tmp = tempfile::tempdir().unwrap();

    let inspector = AdversaryInspector::with_config_dir(
        Default::default(),
        Arc::new(goose::session::SessionManager::new(
            tmp.path().to_path_buf(),
        )),
        tmp.path().to_path_buf(),
    );

    assert_eq!(inspector.name(), "adversary");
    assert!(!inspector.is_enabled());

    let results = inspector
        .inspect(
            "test-session",
            &[make_request(
                "r1",
                "shell",
                object!({"command": "rm -rf /"}),
            )],
            &[],
            GooseMode::SmartApprove,
        )
        .await
        .unwrap();

    assert!(results.is_empty());
}

#[tokio::test]
async fn test_adversary_enabled_default_tools() {
    let tmp = tempfile::tempdir().unwrap();
    write_adversary_md(tmp.path(), "BLOCK everything for testing");

    let inspector = AdversaryInspector::with_config_dir(
        Default::default(),
        Arc::new(goose::session::SessionManager::new(
            tmp.path().to_path_buf(),
        )),
        tmp.path().to_path_buf(),
    );

    assert!(inspector.is_enabled());

    let messages = vec![Message::new(
        rmcp::model::Role::User,
        chrono::Utc::now().timestamp(),
        vec![MessageContent::text("build the project")],
    )];

    // shell is reviewed by default — no provider means fail-open (Allow)
    let results = inspector
        .inspect(
            "test-session",
            &[make_request(
                "r1",
                "shell",
                object!({"command": "cargo build"}),
            )],
            &messages,
            GooseMode::SmartApprove,
        )
        .await
        .unwrap();

    assert_eq!(results.len(), 1);
    assert!(matches!(
        results[0].action,
        goose::tool_inspection::InspectionAction::Allow
    ));

    // write is NOT reviewed by default — skipped entirely
    let results = inspector
        .inspect(
            "test-session",
            &[make_request(
                "r1",
                "write",
                object!({"path": "foo.txt", "content": "hi"}),
            )],
            &messages,
            GooseMode::SmartApprove,
        )
        .await
        .unwrap();

    assert!(results.is_empty());
}

#[tokio::test]
async fn test_adversary_custom_tool_filter() {
    let tmp = tempfile::tempdir().unwrap();
    write_adversary_md(
        tmp.path(),
        "tools: shell, developer__shell\n---\nBLOCK bad stuff",
    );

    let inspector = AdversaryInspector::with_config_dir(
        Default::default(),
        Arc::new(goose::session::SessionManager::new(
            tmp.path().to_path_buf(),
        )),
        tmp.path().to_path_buf(),
    );

    assert!(inspector.is_enabled());

    let messages = vec![Message::new(
        rmcp::model::Role::User,
        chrono::Utc::now().timestamp(),
        vec![MessageContent::text("do something")],
    )];

    // shell — reviewed
    let results = inspector
        .inspect(
            "test",
            &[make_request("r1", "shell", object!({"command": "ls"}))],
            &messages,
            GooseMode::Auto,
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 1);

    // developer__shell — reviewed
    let results = inspector
        .inspect(
            "test",
            &[make_request(
                "r2",
                "developer__shell",
                object!({"script": "echo hi", "language": "shell"}),
            )],
            &messages,
            GooseMode::Auto,
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 1);

    // write — NOT reviewed
    let results = inspector
        .inspect(
            "test",
            &[make_request(
                "r3",
                "write",
                object!({"path": "x.txt", "content": "y"}),
            )],
            &messages,
            GooseMode::Auto,
        )
        .await
        .unwrap();
    assert!(results.is_empty());
}

const REVIEWER: &str = "mock-reviewer";

struct RecordingReviewer {
    name: &'static str,
    models: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl Provider for RecordingReviewer {
    fn get_name(&self) -> &str {
        self.name
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        _system: &str,
        _messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        self.models
            .lock()
            .unwrap()
            .push(model_config.model_name.clone());
        Ok(stream_from_single_message(
            Message::assistant().with_text("ALLOW\nnormal build"),
            ProviderUsage::new(model_config.model_name.clone(), Usage::default()),
        ))
    }
}

async fn review_shell_call(adversary_md: &str) -> (InspectionResult, Vec<String>) {
    review_shell_call_with_session_provider(REVIEWER, adversary_md).await
}

/// Reviews one `shell` call in a session whose provider is a [`RecordingReviewer`] named
/// `session_provider`, with model `session-model`; returns the inspection result and the
/// models the reviewer was called with.
async fn review_shell_call_with_session_provider(
    session_provider: &'static str,
    adversary_md: &str,
) -> (InspectionResult, Vec<String>) {
    let tmp = tempfile::tempdir().unwrap();
    write_adversary_md(tmp.path(), adversary_md);

    let session_manager = Arc::new(SessionManager::new(tmp.path().to_path_buf()));
    let session = session_manager
        .create_session(
            tmp.path().to_path_buf(),
            "adversary".to_string(),
            SessionType::User,
            GooseMode::Auto,
        )
        .await
        .unwrap();
    session_manager
        .update(&session.id)
        .provider_name(session_provider)
        .model_config(ModelConfig::new("session-model"))
        .apply()
        .await
        .unwrap();

    let models = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderManager::default());
    providers
        .set_provider(
            &session.id,
            Arc::new(RecordingReviewer {
                name: session_provider,
                models: models.clone(),
            }),
        )
        .await;

    let inspector =
        AdversaryInspector::with_config_dir(providers, session_manager, tmp.path().to_path_buf());
    let messages = vec![Message::user().with_text("build the project")];
    let mut results = inspector
        .inspect(
            &session.id,
            &[make_request(
                "r1",
                "shell",
                object!({"command": "cargo build"}),
            )],
            &messages,
            GooseMode::Auto,
        )
        .await
        .unwrap();

    assert_eq!(results.len(), 1);
    let models = models.lock().unwrap().clone();
    (results.remove(0), models)
}

#[tokio::test]
async fn test_adversary_reviews_with_session_model_by_default() {
    let (result, models) = review_shell_call("tools: shell\n---\nBLOCK bad stuff").await;

    assert_eq!(result.action, InspectionAction::Allow);
    assert_eq!(models, vec!["session-model"]);
}

#[tokio::test]
async fn test_adversary_reviews_with_model_from_adversary_md() {
    let (result, models) = review_shell_call("model: review-model\n---\nBLOCK bad stuff").await;

    assert_eq!(result.action, InspectionAction::Allow);
    assert_eq!(models, vec!["review-model"]);
}

#[tokio::test]
async fn test_adversary_denies_when_provider_cannot_be_created() {
    let (result, models) =
        review_shell_call("provider: no-such-provider\n---\nBLOCK bad stuff").await;

    assert_eq!(result.action, InspectionAction::Deny);
    assert!(
        result
            .reason
            .contains("`provider: no-such-provider` in adversary.md"),
        "{}",
        result.reason
    );
    assert!(
        result.reason.contains("Unknown provider"),
        "{}",
        result.reason
    );
    assert!(models.is_empty());
}

#[tokio::test]
async fn test_adversary_denies_when_provider_is_session_bound() {
    let (result, models) = review_shell_call("provider: codex-acp\n---\nBLOCK bad stuff").await;

    assert_eq!(result.action, InspectionAction::Deny);
    assert!(
        result
            .reason
            .contains("`provider: codex-acp` in adversary.md"),
        "{}",
        result.reason
    );
    assert!(
        result.reason.contains("own agent session"),
        "{}",
        result.reason
    );
    assert!(models.is_empty());
}

#[tokio::test]
async fn test_adversary_denies_when_model_is_set_for_a_session_bound_session() {
    let (result, models) = review_shell_call_with_session_provider(
        "codex-acp",
        "model: review-model\n---\nBLOCK bad stuff",
    )
    .await;

    assert_eq!(result.action, InspectionAction::Deny);
    assert!(
        result
            .reason
            .contains("`model: review-model` in adversary.md"),
        "{}",
        result.reason
    );
    assert!(
        result.reason.contains("add a `provider:` line"),
        "{}",
        result.reason
    );
    assert!(models.is_empty());
}
