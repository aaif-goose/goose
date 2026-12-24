use async_trait::async_trait;
use futures::StreamExt;
use goose::agents::{
    AgentEvent, GoosePlatform, SessionConfig, StateMachineServices, StateMachineServicesConfig,
};
use goose::config::paths::Paths;
use goose::config::{ExtensionConfig, GooseMode, PermissionManager};
use goose::conversation::message::{Message, MessageContent, ToolRequest};
use goose::providers::base::{
    stream_from_single_message, MessageStream, Provider, ProviderUsage, Usage,
};
use goose::security::adversary_inspector::AdversaryInspector;
use goose::session::{SessionManager, SessionType};
use goose::tool_inspection::ToolInspector;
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

const REVIEWER_REASON: &str = "Creating files is not part of the task.";

struct BlockingReviewProvider {
    command: String,
    agent_requests: Mutex<Vec<Vec<Message>>>,
}

#[async_trait]
impl Provider for BlockingReviewProvider {
    async fn stream(
        &self,
        _model_config: &ModelConfig,
        system_prompt: &str,
        messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let message = if system_prompt.contains("adversarial security reviewer") {
            Message::assistant().with_text(format!("BLOCK\n{REVIEWER_REASON}"))
        } else {
            let mut agent_requests = self.agent_requests.lock().unwrap();
            agent_requests.push(messages.to_vec());
            if agent_requests.len() == 1 {
                Message::assistant().with_tool_request(
                    "call-1",
                    Ok(CallToolRequestParams::new("shell")
                        .with_arguments(object!({ "command": self.command.clone() }))),
                )
            } else {
                Message::assistant().with_text("The command was blocked.")
            }
        };
        Ok(stream_from_single_message(
            message,
            ProviderUsage::new("mock-model".to_string(), Usage::default()),
        ))
    }

    fn get_name(&self) -> &str {
        "blocking-review-mock"
    }
}

fn tool_error_text(messages: &[Message], id: &str) -> Option<String> {
    messages
        .iter()
        .flat_map(|message| &message.content)
        .find_map(|content| match content {
            MessageContent::ToolResponse(response) if response.id == id => {
                let result = response.tool_result.as_ref().ok()?;
                assert_eq!(result.is_error, Some(true), "{result:?}");
                Some(
                    result
                        .content
                        .iter()
                        .filter_map(|content| content.as_text().map(|text| text.text.clone()))
                        .collect(),
                )
            }
            _ => None,
        })
}

#[tokio::test]
async fn test_adversary_block_explains_itself_without_running_or_asking() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let _env = env_lock::lock_env([("GOOSE_PATH_ROOT", Some(root.path().to_str().unwrap()))]);
    write_adversary_md(&Paths::config_dir(), "BLOCK every command");
    let marker = root.path().join("ran");

    let session_manager = Arc::new(SessionManager::new(root.path().to_path_buf()));
    let services = StateMachineServices::with_config(StateMachineServicesConfig::new(
        session_manager.clone(),
        Arc::new(PermissionManager::new(root.path().to_path_buf())),
        None,
        true,
        GoosePlatform::GooseCli,
    ));
    // Approve mode would ask before any shell call, so a missing prompt shows the block won.
    let session = session_manager
        .create_session(
            root.path().to_path_buf(),
            "adversary-block".to_string(),
            SessionType::Hidden,
            GooseMode::Approve,
        )
        .await?;
    let provider = Arc::new(BlockingReviewProvider {
        command: format!("touch '{}'", marker.display()),
        agent_requests: Mutex::new(Vec::new()),
    });
    services
        .update_provider(
            provider.clone(),
            ModelConfig::new("mock-model"),
            &session.id,
        )
        .await?;
    services
        .enable_extension(
            &session.id,
            ExtensionConfig::Platform {
                name: "developer".to_string(),
                description: "developer".to_string(),
                display_name: None,
                bundled: None,
                available_tools: vec![],
            },
        )
        .await?;

    let stream = services
        .reply(
            Message::user().with_text("list the files"),
            SessionConfig {
                id: session.id.clone(),
                schedule_id: None,
                max_turns: Some(3),
            },
            None,
        )
        .await?;
    tokio::pin!(stream);
    let mut live_messages = Vec::new();
    while let Some(event) = stream.next().await {
        if let AgentEvent::Message(message) = event? {
            assert!(
                !message
                    .content
                    .iter()
                    .any(|content| matches!(content, MessageContent::ActionRequired(_))),
                "a blocked call must not ask for approval"
            );
            live_messages.push(message);
        }
    }

    let agent_requests = provider.agent_requests.lock().unwrap();
    assert_eq!(agent_requests.len(), 2);
    let shown_to_user = tool_error_text(&live_messages, "call-1").unwrap();
    let sent_to_agent = tool_error_text(&agent_requests[1], "call-1").unwrap();
    for text in [&shown_to_user, &sent_to_agent] {
        assert!(text.contains("Adversary Mode"), "{text}");
        assert!(text.contains(REVIEWER_REASON), "{text}");
    }
    assert!(!marker.exists());
    Ok(())
}
