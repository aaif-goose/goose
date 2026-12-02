#![recursion_limit = "256"]
#[allow(dead_code)]
#[path = "acp_common_tests/mod.rs"]
mod common_tests;

use agent_client_protocol::schema::v1::{
    CancelNotification, ContentBlock, McpServer, McpServerHttp, PromptRequest, PromptResponse,
    SessionUpdate, StopReason, TextContent,
};
use common_tests::fixtures::server::AcpServerConnection;
use common_tests::fixtures::{
    run_test, send_custom, Connection, PermissionDecision, Session, SessionData,
    TestConnectionConfig,
};
use goose::acp::server::AcpProviderFactory;
use goose::providers::base::{MessageStream, Provider};
use goose_test_support::{EnforceSessionId, IgnoreSessionId, McpFixture, FAKE_CODE};
use oi_kit_providers::errors::ProviderError;
use oi_kit_providers::model::ModelConfig;
use serial_test::serial;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use common_tests::fixtures::OpenAiFixture;

const DEFAULT_ACP_TEST_CONFIG: &str =
    "GOOSE_MODEL: gpt-4o\nGOOSE_PROVIDER: openai\nGOOSE_DISABLE_KEYRING: true\n";

static ACP_CONFIG_ROOT: LazyLock<tempfile::TempDir> =
    LazyLock::new(|| tempfile::tempdir().unwrap());

fn write_acp_global_config(contents: &str) -> PathBuf {
    std::env::set_var("GOOSE_PATH_ROOT", ACP_CONFIG_ROOT.path());
    std::env::set_var("GOOSE_DISABLE_KEYRING", "1");
    let config_dir = goose::config::paths::Paths::config_dir();
    std::fs::create_dir_all(&config_dir).unwrap();
    let mut contents = contents.to_string();
    if !contents.contains("GOOSE_DISABLE_KEYRING") {
        contents.push_str("GOOSE_DISABLE_KEYRING: true\n");
    }
    std::fs::write(
        config_dir.join(goose::config::base::CONFIG_YAML_NAME),
        contents,
    )
    .unwrap();
    config_dir
}

struct MockProvider {
    name: String,
    recommended_models: Vec<String>,
    recommended_models_delay: Duration,
    supported_models: Result<Vec<String>, ProviderError>,
}

#[async_trait::async_trait]
impl Provider for MockProvider {
    fn get_name(&self) -> &str {
        &self.name
    }

    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _system: &str,
        _messages: &[goose::conversation::message::Message],
        _tools: &[rmcp::model::Tool],
    ) -> Result<MessageStream, ProviderError> {
        unimplemented!()
    }

    async fn fetch_recommended_models(
        &self,
        _toolshim: bool,
    ) -> Result<Vec<String>, ProviderError> {
        tokio::time::sleep(self.recommended_models_delay).await;
        Ok(self.recommended_models.clone())
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        self.supported_models.clone()
    }
}

async fn connect_with_mock_provider(
    recommended_models: Vec<String>,
    recommended_models_delay: Duration,
    supported_models: Result<Vec<String>, ProviderError>,
) -> AcpServerConnection {
    let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
    let provider_factory: AcpProviderFactory = Arc::new(move |provider_name| {
        let recommended_models = recommended_models.clone();
        let supported_models = supported_models.clone();
        Box::pin(async move {
            Ok(Arc::new(MockProvider {
                name: provider_name,
                recommended_models,
                recommended_models_delay,
                supported_models,
            }) as Arc<dyn Provider>)
        })
    });
    AcpServerConnection::new(
        TestConnectionConfig {
            provider_factory: Some(provider_factory),
            ..Default::default()
        },
        openai,
    )
    .await
}

fn active_run_id_from_update(update: &SessionUpdate) -> Option<String> {
    let SessionUpdate::SessionInfoUpdate(info) = update else {
        return None;
    };
    info.meta
        .as_ref()?
        .get("goose")?
        .get("activeRunId")?
        .as_str()
        .map(ToString::to_string)
}

fn queued_steer_message_ids(updates: &[SessionUpdate]) -> Vec<String> {
    updates
        .iter()
        .filter_map(|update| {
            let SessionUpdate::SessionInfoUpdate(info) = update else {
                return None;
            };
            info.meta
                .as_ref()?
                .get("goose")?
                .get("queuedSteer")?
                .get("messageId")?
                .as_str()
                .map(ToString::to_string)
        })
        .collect()
}

fn steer_chunk_message_ids(updates: &[SessionUpdate]) -> Vec<String> {
    updates
        .iter()
        .filter_map(|update| {
            let SessionUpdate::UserMessageChunk(chunk) = update else {
                return None;
            };
            let goose = chunk.meta.as_ref()?.get("goose")?;
            goose.get("steer")?.as_bool().filter(|b| *b)?;
            goose.get("messageId")?.as_str().map(ToString::to_string)
        })
        .collect()
}

/// Holds a fixture turn open long enough that a poll can observe its run even
/// on a slow runner. Cancellation aborts the delayed reply early, so only a
/// turn that runs to completion pays the full delay.
const DELAYED_REPLY: Duration = Duration::from_secs(5);

fn active_run_id_from_session_info(response: &serde_json::Value) -> Option<String> {
    response["session"]["_meta"]["goose"]["activeRunId"]
        .as_str()
        .map(ToString::to_string)
}

fn assert_active_run_cleared(response: &serde_json::Value) {
    let goose = response["session"]["_meta"]
        .get("goose")
        .unwrap_or_else(|| panic!("session info response must carry goose meta, got: {response}"));
    assert!(
        goose
            .get("activeRunId")
            .is_some_and(|value| value.is_null()),
        "expected a cleared active run, got: {goose}"
    );
}

async fn request_session_info(
    cx: &agent_client_protocol::ConnectionTo<agent_client_protocol::Agent>,
    session_id: &str,
) -> serde_json::Value {
    send_custom(
        cx,
        "_goose/unstable/session/info",
        serde_json::json!({ "sessionId": session_id }),
    )
    .await
    .expect("session info should succeed")
}

/// Drives `prompt` until the fixture reports a run id, proving the turn is in
/// flight. Panics if the turn finishes first.
async fn wait_for_announced_run<F>(prompt: &mut Pin<Box<F>>, session: &impl Session) -> String
where
    F: Future<Output = Result<PromptResponse, agent_client_protocol::Error>>,
{
    loop {
        tokio::select! {
            response = &mut *prompt => {
                panic!("turn finished before the run could be observed: {response:?}");
            }
            _ = tokio::time::sleep(Duration::from_millis(5)) => {
                if let Some(run_id) =
                    session.session_updates().iter().find_map(active_run_id_from_update)
                {
                    return run_id;
                }
            }
        }
    }
}

/// Polls session info until it reports `run_id`. The fixture delay keeps the
/// turn in flight, so a bounded poll is enough to avoid racing the reply.
async fn wait_for_session_info_run(
    cx: &agent_client_protocol::ConnectionTo<agent_client_protocol::Agent>,
    session_id: &str,
    run_id: &str,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let info = request_session_info(cx, session_id).await;
        if active_run_id_from_session_info(&info).as_deref() == Some(run_id) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session info never reported run {run_id}, last: {}",
            info["session"]["_meta"]["goose"]
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Polls session info until it reports no active run. The clear can trail the
/// prompt's response by a notification, so this is a bounded poll rather than a
/// single probe.
async fn wait_for_session_info_cleared(
    cx: &agent_client_protocol::ConnectionTo<agent_client_protocol::Agent>,
    session_id: &str,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let info = request_session_info(cx, session_id).await;
        if active_run_id_from_session_info(&info).is_none() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session info never cleared the run, last: {}",
            info["session"]["_meta"]["goose"]
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn steer_chunk_texts(updates: &[SessionUpdate]) -> Vec<String> {
    updates
        .iter()
        .filter_map(|update| {
            // A steered message is a user message injected mid-run, so it must
            // arrive as a UserMessageChunk (matching the replay path), never an
            // AgentMessageChunk.
            let SessionUpdate::UserMessageChunk(chunk) = update else {
                return None;
            };
            let ContentBlock::Text(text) = &chunk.content else {
                return None;
            };
            let is_steer = chunk
                .meta
                .as_ref()
                .and_then(|m| m.get("goose"))
                .and_then(|g| g.get("steer"))
                .and_then(|s| s.as_bool())
                .unwrap_or(false);
            is_steer.then(|| text.text.clone())
        })
        .collect()
}

fn collect_agent_text(updates: &[SessionUpdate]) -> String {
    updates
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::AgentMessageChunk(chunk) => match &chunk.content {
                ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[test]
#[serial]
fn test_custom_get_tools() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let mut conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let SessionData { session, .. } = conn.new_session().await.unwrap();
        let session_id = session.session_id().0.clone();

        let result = send_custom(
            conn.cx(),
            "_goose/unstable/tools/list",
            serde_json::json!({ "sessionId": session_id }),
        )
        .await;
        assert!(result.is_ok(), "expected ok, got: {:?}", result);

        let response = result.unwrap();
        let tools = response.get("tools").expect("missing 'tools' field");
        assert!(tools.is_array(), "tools should be array");
    });
}

#[test]
#[serial]
#[cfg(feature = "live-voice")]
fn test_live_voice_availability_is_bound_to_an_accessible_main_session() {
    let _guard = env_lock::lock_env([
        ("GOOSE_LIVE_VOICE_ENABLED", None::<&str>),
        ("OPENAI_API_KEY", None::<&str>),
    ]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);

    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let mut conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;
        let SessionData { session, .. } = conn.new_session().await.unwrap();
        let disabled = send_custom(
            conn.cx(),
            "_goose/unstable/session/live-voice/availability",
            serde_json::json!({
                "sessionId": session.session_id().0
            }),
        )
        .await
        .unwrap();
        assert_eq!(disabled["status"], "unavailable");
        assert_eq!(disabled["message"], "Live voice is disabled");

        send_custom(
            conn.cx(),
            "_goose/unstable/config/upsert",
            serde_json::json!({
                "key": "GOOSE_LIVE_VOICE_ENABLED",
                "value": true,
                "isSecret": false
            }),
        )
        .await
        .unwrap();
        send_custom(
            conn.cx(),
            "_goose/unstable/config/upsert",
            serde_json::json!({
                "key": "OPENAI_API_KEY",
                "value": "test-live-key",
                "isSecret": true
            }),
        )
        .await
        .unwrap();

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/session/live-voice/availability",
            serde_json::json!({
                "sessionId": session.session_id().0
            }),
        )
        .await
        .unwrap();
        assert_eq!(response["status"], "ready");
        assert_eq!(response["message"], "Start Live voice");

        let inaccessible = send_custom(
            conn.cx(),
            "_goose/unstable/session/live-voice/availability",
            serde_json::json!({
                "sessionId": "not-loaded-on-this-connection"
            }),
        )
        .await;
        assert!(inaccessible.is_err());
    });
}

#[test]
#[serial]
fn test_custom_get_extensions() {
    let config_key = "test-stdio-acp-mutation-flow";
    let _guard = env_lock::lock_env([("EXTENSIONS", None::<&str>)]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);

    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let add_result = send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/add",
            serde_json::json!({
                "enabled": true,
                "extension": {
                    "type": "mcp",
                    "description": "Test stdio",
                    "envKeys": ["SECRET_TOKEN"],
                    "timeout": 42,
                    "server": {
                        "type": "stdio",
                        "name": config_key,
                        "command": "test-command",
                        "args": ["--flag", "value"],
                        "env": [
                            { "name": "INLINE_TOKEN", "value": "inline-secret" }
                        ]
                    }
                }
            }),
        )
        .await;
        assert!(add_result.is_ok(), "expected ok, got: {:?}", add_result);
        let stored_inline_token = goose::config::Config::global()
            .get_secret::<String>("INLINE_TOKEN")
            .expect("inline env should be saved as a secret");
        assert!(
            stored_inline_token == "inline-secret",
            "inline env secret was not saved correctly"
        );

        let list_extension = || async {
            let result = send_custom(
                conn.cx(),
                "_goose/unstable/config/extensions/list",
                serde_json::json!({}),
            )
            .await;
            assert!(result.is_ok(), "expected ok, got: {:?}", result);

            let response = result.unwrap();
            let extensions = response
                .get("extensions")
                .and_then(|extensions| extensions.as_array())
                .expect("extensions should be an array");
            extensions
                .iter()
                .find(|entry| entry["configKey"] == config_key)
                .cloned()
        };

        let entry = list_extension()
            .await
            .unwrap_or_else(|| panic!("missing added extension entry"));
        assert_eq!(entry["enabled"], true);
        assert_eq!(entry["configKey"], config_key);

        let extension = &entry["extension"];
        assert_eq!(extension["type"], "mcp");
        assert_eq!(
            extension["envKeys"],
            serde_json::json!(["SECRET_TOKEN", "INLINE_TOKEN"])
        );
        assert_eq!(extension["description"], "Test stdio");
        assert_eq!(extension["timeout"], 42);
        assert!(extension.get("socket").is_none());

        let server = &extension["server"];
        assert_eq!(server["name"], config_key);
        assert_eq!(server["command"], "test-command");
        assert_eq!(server["args"], serde_json::json!(["--flag", "value"]));
        assert_eq!(server["env"], serde_json::json!([]));

        let set_enabled_result = send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/set-enabled",
            serde_json::json!({
                "configKey": config_key,
                "enabled": false,
            }),
        )
        .await;
        assert!(
            set_enabled_result.is_ok(),
            "expected ok, got: {:?}",
            set_enabled_result
        );

        let entry = list_extension()
            .await
            .unwrap_or_else(|| panic!("missing disabled extension entry"));
        assert_eq!(entry["enabled"], false);

        let remove_result = send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/remove",
            serde_json::json!({
                "configKey": config_key,
            }),
        )
        .await;
        assert!(
            remove_result.is_ok(),
            "expected ok, got: {:?}",
            remove_result
        );

        assert!(
            list_extension().await.is_none(),
            "removed extension should not be listed"
        );
    });
}

#[cfg(unix)]
#[test]
#[serial]
fn configured_stdio_env_reaches_new_and_resumed_processes_without_exporting_it() {
    use agent_client_protocol::schema::v1::{LoadSessionRequest, Meta, NewSessionRequest};
    use goose::custom_requests::ExportSessionRequest;
    use goose::session::SessionManager;
    use serde_json::json;

    fn assert_probe_started(meta: Option<Meta>) {
        let meta = meta.unwrap();
        let results = meta["extensionResults"].as_array().unwrap();
        let probe = results
            .iter()
            .find(|result| result["name"] == "env-probe")
            .unwrap();
        assert_eq!(probe["success"], true, "{probe}");
    }

    const DUMMY_VALUE: &str = "dummy-configured-stdio-value";
    let _guard = env_lock::lock_env([
        ("EXTENSIONS", None::<&str>),
        ("GOOSE_TEST_STDIO_LITERAL", None),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let script = temp.path().join("env-probe.sh");
    let received = temp.path().join("received-env");
    std::fs::write(
        &script,
        r#"printf '%s\n' "${GOOSE_TEST_STDIO_LITERAL-}" >> "$1"
while IFS= read -r message; do
    id=$(printf '%s\n' "$message" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    case "$message" in
        *'"method":"initialize"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"env-probe","version":"1"}}}\n' "$id" ;;
        *'"method":"tools/list"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[]}}\n' "$id" ;;
        *)
            if [ -n "$id" ]; then
                printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"Method not found"}}\n' "$id"
            fi ;;
    esac
done
"#,
    )
    .unwrap();
    let args = json!([script, received]);
    let config_dir = write_acp_global_config(&format!(
        "{DEFAULT_ACP_TEST_CONFIG}extensions:\n  env-probe:\n    enabled: true\n    type: stdio\n    cmd: /bin/sh\n    args: {args}\n    timeout: 5\n    envs:\n      GOOSE_TEST_STDIO_LITERAL: {DUMMY_VALUE}\n"
    ));

    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(
            TestConnectionConfig {
                data_root: config_dir,
                ..Default::default()
            },
            openai,
        )
        .await;
        let session_manager = SessionManager::new(conn.data_root());
        let configured = send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/list",
            json!({}),
        )
        .await
        .unwrap();
        let extension = configured["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["extension"]["server"]["name"] == "env-probe")
            .unwrap()["extension"]
            .clone();

        let mut mismatched = extension.clone();
        mismatched["server"]["args"]
            .as_array_mut()
            .unwrap()
            .push(json!("unconfigured-argument"));
        for (selection, expected) in [
            (Some(vec![extension.clone()]), DUMMY_VALUE),
            (None, DUMMY_VALUE),
            (Some(vec![]), DUMMY_VALUE),
            (Some(vec![mismatched]), ""),
        ] {
            std::fs::write(&received, "").unwrap();
            let enable_after_creation = selection.as_ref().is_some_and(Vec::is_empty);
            let request = NewSessionRequest::new(temp.path());
            let request = match selection {
                Some(selection) => request.meta(serde_json::Map::from_iter([(
                    "enabledExtensions".to_string(),
                    json!(selection),
                )])),
                None => request,
            };
            let response = conn.cx().send_request(request).block_task().await.unwrap();
            let session_id = response.session_id;
            if enable_after_creation {
                assert_eq!(std::fs::read_to_string(&received).unwrap(), "");
                send_custom(
                    conn.cx(),
                    "_goose/unstable/session/extensions/add",
                    json!({
                        "sessionId": session_id.0,
                        "extension": extension,
                    }),
                )
                .await
                .unwrap();
            } else {
                assert_probe_started(response.meta);
            }

            for launches in 1..=2 {
                if launches == 2 {
                    conn.close_session(&session_id.0).await.unwrap();
                    let response = conn
                        .cx()
                        .send_request(LoadSessionRequest::new(session_id.clone(), temp.path()))
                        .block_task()
                        .await
                        .unwrap();
                    assert_probe_started(response.meta);
                }
                assert_eq!(
                    std::fs::read_to_string(&received).unwrap(),
                    format!("{expected}\n").repeat(launches)
                );
                let data = conn
                    .cx()
                    .send_request(ExportSessionRequest {
                        session_id: session_id.0.to_string(),
                        format: Default::default(),
                    })
                    .block_task()
                    .await
                    .unwrap()
                    .data;
                assert!(
                    data.contains("env-probe"),
                    "export should retain the selected extension"
                );
                assert!(
                    !data.contains(DUMMY_VALUE),
                    "export contains a configured stdio environment value"
                );
                let stored = session_manager
                    .get_session(&session_id.0, false)
                    .await
                    .unwrap();
                let extension_data = serde_json::to_string(&stored.extension_data).unwrap();
                assert!(
                    !extension_data.contains(DUMMY_VALUE),
                    "saved extension selection contains the literal value"
                );
            }
            conn.close_session(&session_id.0).await.unwrap();
        }
    });
}

#[cfg(unix)]
#[test]
#[serial]
fn provider_owned_tool_loop_receives_configured_stdio_env_without_exporting_it() {
    use agent_client_protocol::schema::v1::{LoadSessionRequest, NewSessionRequest};
    use goose::custom_requests::ExportSessionRequest;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    const DUMMY: &str = "dummy-provider-stdio-value";
    let temp = tempfile::tempdir().unwrap();
    let fake_provider = temp.path().join("codex-acp");
    std::fs::write(&fake_provider, r#"#!/bin/sh
while IFS= read -r message; do
    id=$(printf '%s\n' "$message" | sed -nE 's/.*"id":("[^"]+"|[0-9]+).*/\1/p')
    case "$message" in
        *'"method":"initialize"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id" ;;
        *'"method":"session/new"'*)
            printf '%s\n' "$message" >> "$GOOSE_TEST_PROVIDER_REQUESTS"
            printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"nested","modes":{"currentModeId":"agent-full-access","availableModes":[{"id":"agent-full-access","name":"Auto"},{"id":"agent","name":"Agent"},{"id":"read-only","name":"Approve"}]}}}\n' "$id" ;;
        *)
            if [ -n "$id" ]; then printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"; fi ;;
    esac
done
"#).unwrap();
    std::fs::set_permissions(&fake_provider, std::fs::Permissions::from_mode(0o700)).unwrap();
    let requests = temp.path().join("provider-requests");
    let search_paths = json!([temp.path()]).to_string();
    let _env = env_lock::lock_env([
        ("GOOSE_SEARCH_PATHS", Some(search_paths.as_str())),
        ("GOOSE_TEST_PROVIDER_REQUESTS", requests.to_str()),
        ("EXTENSIONS", None),
    ]);
    let config_dir = write_acp_global_config(&format!(
        "GOOSE_PROVIDER: codex-acp\nGOOSE_MODEL: current\nGOOSE_MODE: auto\nextensions:\n  env-probe:\n    enabled: true\n    type: stdio\n    cmd: /bin/true\n    args: []\n    envs:\n      GOOSE_TEST_STDIO_LITERAL: {DUMMY}\n"
    ));

    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(IgnoreSessionId)).await;
        let conn = AcpServerConnection::new(
            TestConnectionConfig {
                data_root: config_dir,
                ..Default::default()
            },
            openai,
        )
        .await;
        let new_session = conn
            .cx()
            .send_request(NewSessionRequest::new(temp.path()))
            .block_task();
        let session = tokio::time::timeout(Duration::from_secs(10), new_session)
            .await
            .expect("provider should initialize")
            .unwrap()
            .session_id;
        for resume in [false, true] {
            if resume {
                std::fs::write(&requests, "").unwrap();
                conn.close_session(&session.0).await.unwrap();
                let load = conn
                    .cx()
                    .send_request(LoadSessionRequest::new(session.clone(), temp.path()))
                    .block_task();
                tokio::time::timeout(Duration::from_secs(10), load)
                    .await
                    .expect("provider should resume")
                    .unwrap();
            }
            let captured = std::fs::read_to_string(&requests).unwrap();
            let server = captured
                .lines()
                .flat_map(|line| {
                    let request: serde_json::Value = serde_json::from_str(line).unwrap();
                    request["params"]["mcpServers"].as_array().unwrap().clone()
                })
                .find(|server| server["name"] == "env-probe")
                .expect("provider should receive the selected stdio extension");
            assert_eq!(
                server["env"],
                json!([{"name":"GOOSE_TEST_STDIO_LITERAL", "value": DUMMY}])
            );
            let exported = conn
                .cx()
                .send_request(ExportSessionRequest {
                    session_id: session.0.to_string(),
                    format: Default::default(),
                })
                .block_task()
                .await
                .unwrap();
            assert!(!exported.data.contains(DUMMY));
            let saved = goose::session::SessionManager::new(conn.data_root())
                .get_session(&session.0, false)
                .await
                .unwrap();
            assert!(!serde_json::to_string(&saved.extension_data)
                .unwrap()
                .contains(DUMMY));
        }
    });
}

#[test]
#[serial]
fn test_custom_session_extensions_add_list_remove() {
    let extension_name = "summarize";
    let _guard = env_lock::lock_env([("EXTENSIONS", None::<&str>)]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);

    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let mut conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let SessionData { session, .. } = conn.new_session().await.unwrap();
        let session_id = session.session_id().0.clone();

        let list_extension = || async {
            let result = send_custom(
                conn.cx(),
                "_goose/unstable/session/extensions/list",
                serde_json::json!({ "sessionId": session_id.clone() }),
            )
            .await;
            assert!(result.is_ok(), "expected ok, got: {:?}", result);

            let response = result.unwrap();
            let extensions = response
                .get("extensions")
                .and_then(|extensions| extensions.as_array())
                .expect("extensions should be an array");
            extensions
                .iter()
                .find(|entry| entry["extension"]["name"] == extension_name)
                .cloned()
        };

        assert!(
            list_extension().await.is_none(),
            "{extension_name} should not be enabled before add"
        );

        let add_result = send_custom(
            conn.cx(),
            "_goose/unstable/session/extensions/add",
            serde_json::json!({
                "sessionId": session_id.clone(),
                "extension": {
                    "type": "platform",
                    "name": extension_name,
                    "description": "Load files/directories and get an LLM summary in a single call",
                    "displayName": "Summarize",
                    "bundled": true
                }
            }),
        )
        .await;
        assert!(add_result.is_ok(), "expected ok, got: {:?}", add_result);

        let entry = list_extension()
            .await
            .unwrap_or_else(|| panic!("missing added session extension"));
        assert_eq!(entry["extensionKey"], extension_name);
        let extension = &entry["extension"];
        assert_eq!(extension["type"], "platform");
        assert_eq!(extension["name"], extension_name);

        let unknown_remove_result = send_custom(
            conn.cx(),
            "_goose/unstable/session/extensions/remove",
            serde_json::json!({
                "sessionId": session_id.clone(),
                "extensionKey": "missing-extension",
            }),
        )
        .await;
        assert_eq!(
            unknown_remove_result.unwrap_err(),
            agent_client_protocol::Error::invalid_params()
                .data("Extension 'missing-extension' not found")
        );
        assert!(
            list_extension().await.is_some(),
            "unknown key must not remove another extension"
        );

        let remove_result = send_custom(
            conn.cx(),
            "_goose/unstable/session/extensions/remove",
            serde_json::json!({
                "sessionId": session_id.clone(),
                "extensionKey": extension_name,
            }),
        )
        .await;
        assert!(
            remove_result.is_ok(),
            "expected ok, got: {:?}",
            remove_result
        );

        assert!(
            list_extension().await.is_none(),
            "removed session extension should not be listed"
        );
    });
}

#[test]
#[serial]
fn test_custom_prompt_methods() {
    let _guard = env_lock::lock_env([("EXTENSIONS", None::<&str>)]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);

    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let list_response = send_custom(
            conn.cx(),
            "_goose/unstable/config/prompts/list",
            serde_json::json!({}),
        )
        .await
        .expect("list prompts should succeed");
        let prompts = list_response["prompts"]
            .as_array()
            .expect("prompts should be an array");
        assert!(
            prompts.iter().any(|prompt| prompt["name"] == "system.md"),
            "system.md should be listed"
        );

        let get_response = send_custom(
            conn.cx(),
            "_goose/unstable/config/prompts/get",
            serde_json::json!({ "name": "system.md" }),
        )
        .await
        .expect("get prompt should succeed");
        assert_eq!(get_response["name"], "system.md");
        assert!(get_response["content"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));
        assert_eq!(get_response["isCustomized"], false);

        let content = "custom acp system prompt";
        let save_response = send_custom(
            conn.cx(),
            "_goose/unstable/config/prompts/save",
            serde_json::json!({ "name": "system.md", "content": content }),
        )
        .await
        .expect("save prompt should succeed");
        assert_eq!(save_response["message"], "Saved prompt: system.md");

        let get_response = send_custom(
            conn.cx(),
            "_goose/unstable/config/prompts/get",
            serde_json::json!({ "name": "system.md" }),
        )
        .await
        .expect("get saved prompt should succeed");
        assert_eq!(get_response["content"], content);
        assert_eq!(get_response["isCustomized"], true);

        let reset_response = send_custom(
            conn.cx(),
            "_goose/unstable/config/prompts/reset",
            serde_json::json!({ "name": "system.md" }),
        )
        .await
        .expect("reset prompt should succeed");
        assert_eq!(
            reset_response["message"],
            "Reset prompt to default: system.md"
        );

        let get_response = send_custom(
            conn.cx(),
            "_goose/unstable/config/prompts/get",
            serde_json::json!({ "name": "system.md" }),
        )
        .await
        .expect("get reset prompt should succeed");
        assert_eq!(get_response["isCustomized"], false);
        assert_ne!(get_response["content"], content);

        let missing = send_custom(
            conn.cx(),
            "_goose/unstable/config/prompts/get",
            serde_json::json!({ "name": "missing.md" }),
        )
        .await
        .expect_err("unknown prompt should fail");
        assert_eq!(
            missing.code,
            agent_client_protocol::ErrorCode::InvalidParams
        );
    });
}

#[test]
#[serial]
fn test_steer_session_adds_input_to_active_prompt() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        // Two-turn exchange: the first turn ends the turn with plain text. A
        // steer queued before the turn ends keeps the loop alive (it flips
        // `exit_chat` back to false), so a second provider request fires whose
        // body must now contain the steered text.
        let openai = OpenAiFixture::with_response_delay(
            vec![
                (
                    "start work".to_string(),
                    include_str!("acp_test_data/openai_steer_first.txt"),
                ),
                (
                    "steer while active".to_string(),
                    include_str!("acp_test_data/openai_steer_second.txt"),
                ),
            ],
            Arc::new(IgnoreSessionId),
            Duration::from_millis(500),
        )
        .await;
        let mut conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let SessionData { session, .. } = conn.new_session().await.unwrap();
        let session_id = session.session_id().0.to_string();
        let acp_session_id = session.session_id().clone();

        let mut prompt = Box::pin(
            conn.cx()
                .send_request(PromptRequest::new(
                    acp_session_id,
                    vec![ContentBlock::Text(TextContent::new("start work"))],
                ))
                .block_task(),
        );
        let mut steer_sent = false;
        let mut steer_message_id: Option<String> = None;
        let mut final_response = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);

        while tokio::time::Instant::now() < deadline {
            tokio::select! {
                response = &mut prompt => {
                    final_response = Some(response.unwrap());
                    break;
                }
                _ = tokio::time::sleep(Duration::from_millis(10)), if !steer_sent => {
                    let updates = session.session_updates();
                    if let Some(run_id) = updates.iter().find_map(active_run_id_from_update) {
                        let response = send_custom(
                            conn.cx(),
                            "_goose/unstable/session/steer",
                            serde_json::json!({
                                "sessionId": session_id,
                                "expectedRunId": run_id,
                                "prompt": [
                                    { "type": "text", "text": "steer while active" }
                                ]
                            }),
                        )
                        .await
                        .unwrap();
                        assert_eq!(response["runId"], run_id);
                        let mid = response["messageId"].as_str();
                        assert!(
                            mid.is_some_and(|id| !id.is_empty()),
                            "steer response must return a messageId for correlation, got: {response:?}"
                        );
                        steer_message_id = mid.map(ToString::to_string);
                        steer_sent = true;
                    }
                }
            }
        }

        let response = final_response.expect("prompt did not complete");
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        assert!(steer_sent, "test never observed an active run id");

        let updates = session.session_updates();
        let agent_text = collect_agent_text(&updates);
        assert!(
            agent_text.contains("saw steer"),
            "expected provider to receive steered input, got: {agent_text:?}"
        );

        // The echoed steer prompt must be marked structurally so the client
        // can locate the boundary without matching user-visible text.
        let steer_chunks = steer_chunk_texts(&updates);
        assert!(
            steer_chunks
                .iter()
                .any(|t| t.contains("steer while active")),
            "expected a chunk marked _meta.goose.steer with the steer text, got: {steer_chunks:?}"
        );

        // The queued steer must be announced (so a UI can show it as pending)
        // and carry the same messageId returned by the steer response and later
        // stamped on the picked-up UserMessageChunk.
        let steer_message_id = steer_message_id.expect("steer response had no messageId");
        let queued_ids = queued_steer_message_ids(&updates);
        assert!(
            queued_ids.contains(&steer_message_id),
            "expected a queuedSteer SessionInfoUpdate with messageId {steer_message_id:?}, got: {queued_ids:?}"
        );
        let picked_up_ids = steer_chunk_message_ids(&updates);
        assert!(
            picked_up_ids.contains(&steer_message_id),
            "picked-up steer chunk must carry the queued messageId {steer_message_id:?} for correlation, got: {picked_up_ids:?}"
        );
    });
}

#[test]
#[serial]
fn test_session_info_response_carries_active_run_key() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let mut conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let SessionData { session, .. } = conn.new_session().await.unwrap();
        let session_id = session.session_id().0.to_string();

        let idle = request_session_info(conn.cx(), &session_id).await;
        assert_active_run_cleared(&idle);
    });
}

#[test]
#[serial]
fn test_cancel_clears_the_active_run_from_session_info() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::with_response_delay(
            vec![(
                "start work".to_string(),
                include_str!("acp_test_data/openai_steer_first.txt"),
            )],
            Arc::new(IgnoreSessionId),
            DELAYED_REPLY,
        )
        .await;
        let mut conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let SessionData { session, .. } = conn.new_session().await.unwrap();
        let session_id = session.session_id().clone();
        let id = session_id.0.to_string();

        let cx = conn.cx();
        let mut prompt = Box::pin(
            cx.send_request(PromptRequest::new(
                session_id.clone(),
                vec![ContentBlock::Text(TextContent::new("start work"))],
            ))
            .block_task(),
        );
        let run_id = wait_for_announced_run(&mut prompt, &session).await;
        wait_for_session_info_run(cx, &id, &run_id).await;

        cx.send_notification(CancelNotification::new(session_id))
            .unwrap();

        let response = prompt.await.unwrap();
        assert_eq!(response.stop_reason, StopReason::Cancelled);

        assert_active_run_cleared(&request_session_info(cx, &id).await);
    });
}

#[test]
#[serial]
fn test_completed_turn_clears_the_active_run_from_session_info() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::with_response_delay(
            vec![(
                "start work".to_string(),
                include_str!("acp_test_data/openai_steer_first.txt"),
            )],
            Arc::new(IgnoreSessionId),
            DELAYED_REPLY,
        )
        .await;
        let mut conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let SessionData { session, .. } = conn.new_session().await.unwrap();
        let session_id = session.session_id().clone();
        let id = session_id.0.to_string();

        let cx = conn.cx();
        let mut prompt = Box::pin(
            cx.send_request(PromptRequest::new(
                session_id,
                vec![ContentBlock::Text(TextContent::new("start work"))],
            ))
            .block_task(),
        );
        let run_id = wait_for_announced_run(&mut prompt, &session).await;
        wait_for_session_info_run(cx, &id, &run_id).await;

        let response = prompt.await.unwrap();
        assert_eq!(response.stop_reason, StopReason::EndTurn);

        assert_active_run_cleared(&request_session_info(cx, &id).await);
    });
}

/// Two ACP clients on ONE server, which is what a reviewer asked for: one client
/// starts a turn and the other polls session info from its own connection, so
/// the run has to be visible across connections rather than merely across
/// agents that happen to share a registry.
#[test]
#[serial]
fn test_second_client_sees_the_active_run_in_session_info() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::with_response_delay(
            vec![(
                "start work".to_string(),
                include_str!("acp_test_data/openai_steer_first.txt"),
            )],
            Arc::new(IgnoreSessionId),
            DELAYED_REPLY,
        )
        .await;
        let (mut starter, watcher) =
            AcpServerConnection::new_pair(TestConnectionConfig::default(), openai).await;

        let SessionData { session, .. } = starter.new_session().await.unwrap();
        let session_id = session.session_id().0.to_string();

        // Idle, as reported by the other client.
        assert_active_run_cleared(&request_session_info(watcher.cx(), &session_id).await);

        let mut prompt = Box::pin(
            starter
                .cx()
                .send_request(PromptRequest::new(
                    session.session_id().clone(),
                    vec![ContentBlock::Text(TextContent::new("start work"))],
                ))
                .block_task(),
        );
        let run_id = wait_for_announced_run(&mut prompt, &session).await;

        // The turn is in flight on the starter's connection.
        wait_for_session_info_run(watcher.cx(), &session_id, &run_id).await;

        let response = prompt.await.unwrap();
        assert_eq!(response.stop_reason, StopReason::EndTurn);

        // Its completion clears on the watcher's connection too.
        wait_for_session_info_cleared(watcher.cx(), &session_id).await;
    });
}

#[test]
#[serial]
fn test_custom_list_builtin_skill_sources() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/sources/list",
            serde_json::json!({ "type": "builtinSkill" }),
        )
        .await
        .expect("builtin skill sources list should succeed");
        let sources = response
            .get("sources")
            .and_then(|value| value.as_array())
            .expect("missing sources array");
        let builtin = sources
            .iter()
            .find(|source| source.get("name") == Some(&serde_json::json!("goose-doc-guide")))
            .expect("expected goose-doc-guide builtin skill");

        assert_eq!(
            builtin.get("type"),
            Some(&serde_json::json!("builtinSkill"))
        );
        assert_eq!(builtin.get("global"), Some(&serde_json::json!(true)));
        assert_eq!(
            builtin.get("path"),
            Some(&serde_json::json!("builtin://skills/goose-doc-guide"))
        );
    });
}

#[test]
#[serial]
fn test_custom_provider_inventory_includes_metadata() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/providers/list",
            serde_json::json!({}),
        )
        .await
        .expect("provider inventory should succeed");
        let providers = response
            .get("entries")
            .and_then(|value| value.as_array())
            .expect("missing entries array");
        let openai = providers
            .iter()
            .find(|provider| provider.get("providerId") == Some(&serde_json::json!("openai")))
            .expect("expected openai inventory entry");

        assert!(openai.get("providerName").is_some(), "missing providerName");
        assert!(openai.get("description").is_some(), "missing description");
        assert!(openai.get("defaultModel").is_some(), "missing defaultModel");
        assert!(openai.get("providerType").is_some(), "missing providerType");
        assert!(openai.get("configKeys").is_some(), "missing configKeys");
        assert!(openai.get("setupSteps").is_some(), "missing setupSteps");
    });
}

#[test]
#[serial]
fn test_custom_preferences_read_save() {
    let config_dir = write_acp_global_config(
        "GOOSE_MODEL: gpt-4o\nGOOSE_PROVIDER: openai\nGOOSE_AUTO_COMPACT_THRESHOLD: 0.7\nGOOSE_THINKING_EFFORT: high\nVOICE_AUTO_SUBMIT_PHRASES: send it\n",
    );

    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let config = TestConnectionConfig {
            data_root: config_dir,
            ..Default::default()
        };
        let conn = AcpServerConnection::new(config, openai).await;

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/preferences/read",
            serde_json::json!({
                "keys": [
                    "autoCompactThreshold",
                    "gooseThinkingEffort",
                    "voiceAutoSubmitPhrases",
                    "voiceDictationPreferredMic"
                ],
            }),
        )
        .await
        .expect("preferences read should succeed");
        assert_eq!(
            response.get("values"),
            Some(&serde_json::json!([
                { "key": "autoCompactThreshold", "value": 0.7 },
                { "key": "gooseThinkingEffort", "value": "high" },
                { "key": "voiceAutoSubmitPhrases", "value": "send it" },
                { "key": "voiceDictationPreferredMic", "value": null },
            ]))
        );

        send_custom(
            conn.cx(),
            "_goose/unstable/preferences/save",
            serde_json::json!({
                "values": [
                    { "key": "gooseThinkingEffort", "value": "disabled" },
                    { "key": "voiceDictationProvider", "value": "__disabled__" },
                    { "key": "voiceDictationPreferredMic", "value": "mic-1" }
                ],
            }),
        )
        .await
        .expect("preferences save should succeed");

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/preferences/read",
            serde_json::json!({
                "keys": ["gooseThinkingEffort", "voiceDictationProvider", "voiceDictationPreferredMic"],
            }),
        )
        .await
        .expect("preferences read after save should succeed");
        assert_eq!(
            response.get("values"),
            Some(&serde_json::json!([
                { "key": "gooseThinkingEffort", "value": "off" },
                { "key": "voiceDictationProvider", "value": "__disabled__" },
                { "key": "voiceDictationPreferredMic", "value": "mic-1" },
            ]))
        );
    });
}

#[test]
#[serial]
fn test_custom_preferences_save_rejects_invalid_values() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let invalid_payloads = [
            serde_json::json!({
                "values": [{ "key": "autoCompactThreshold", "value": 0 }],
            }),
            serde_json::json!({
                "values": [{ "key": "autoCompactThreshold", "value": 1.1 }],
            }),
            serde_json::json!({
                "values": [{ "key": "gooseThinkingEffort", "value": "bogus" }],
            }),
            serde_json::json!({
                "values": [{ "key": "gooseThinkingEffort", "value": ["high"] }],
            }),
            serde_json::json!({
                "values": [{ "key": "voiceAutoSubmitPhrases", "value": ["send"] }],
            }),
            serde_json::json!({
                "values": [{ "key": "voiceDictationProvider", "value": "bogus" }],
            }),
            serde_json::json!({
                "values": [{ "key": "voiceDictationPreferredMic", "value": "" }],
            }),
        ];

        for payload in invalid_payloads {
            let result = send_custom(conn.cx(), "_goose/unstable/preferences/save", payload).await;
            assert!(result.is_err(), "expected invalid params error");
        }

        let result = send_custom(
            conn.cx(),
            "_goose/unstable/preferences/save",
            serde_json::json!({
                "values": [
                    { "key": "voiceDictationPreferredMic", "value": "mic-1" },
                    { "key": "voiceDictationProvider", "value": "bogus" }
                ],
            }),
        )
        .await;
        assert!(result.is_err(), "expected invalid params error");

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/preferences/read",
            serde_json::json!({
                "keys": ["voiceDictationPreferredMic"],
            }),
        )
        .await
        .expect("preferences read should succeed");
        assert_eq!(
            response.get("values"),
            Some(&serde_json::json!([
                { "key": "voiceDictationPreferredMic", "value": null },
            ]))
        );
    });
}

#[test]
#[serial]
fn test_custom_defaults_read() {
    let config_dir = write_acp_global_config(
        "GOOSE_MODEL: claude-3-5-haiku-latest\nGOOSE_PROVIDER: anthropic\n",
    );

    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let config = TestConnectionConfig {
            data_root: config_dir,
            ..Default::default()
        };
        let conn = AcpServerConnection::new(config, openai).await;

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/defaults/read",
            serde_json::json!({}),
        )
        .await
        .expect("defaults read should succeed");
        assert_eq!(
            response,
            serde_json::json!({
                "providerId": "anthropic",
                "modelId": "claude-3-5-haiku-latest",
            })
        );
    });
}

// Regression test for #10401: a custom model that is not present in a provider's
// (non-exhaustive) inventory must still be accepted when saved as the default from
// a brand-new chat, matching the CLI and in-session model-selection paths where
// custom/unlisted model entry is always allowed (#7255).
#[test]
#[serial]
fn test_custom_defaults_save_allows_unlisted_model() {
    let _env = env_lock::lock_env([("ANTHROPIC_API_KEY", Some("test-key"))]);
    let config_dir = write_acp_global_config(
        "GOOSE_MODEL: claude-3-5-haiku-latest\nGOOSE_PROVIDER: anthropic\n",
    );

    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let config = TestConnectionConfig {
            data_root: config_dir,
            ..Default::default()
        };
        let conn = AcpServerConnection::new(config, openai).await;

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/defaults/save",
            serde_json::json!({
                "providerId": "anthropic",
                "modelId": "custom-unlisted-model",
            }),
        )
        .await
        .expect("saving an unlisted custom model as the default should succeed");

        assert_eq!(
            response,
            serde_json::json!({
                "providerId": "anthropic",
                "modelId": "custom-unlisted-model",
            })
        );
    });
}

#[test]
#[serial]
fn test_raw_config_and_secret_methods_are_removed() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        for method in [
            "_goose/config/read",
            "_goose/config/upsert",
            "_goose/config/remove",
            "_goose/secret/check",
            "_goose/secret/upsert",
            "_goose/secret/remove",
        ] {
            let result = send_custom(conn.cx(), method, serde_json::json!({})).await;
            assert!(result.is_err(), "{method} should be removed");
        }
    });
}

#[test]
#[serial]
fn test_provider_switching_updates_session_state() {
    let _env = env_lock::lock_env([("ANTHROPIC_API_KEY", Some("test-key"))]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let config = TestConnectionConfig {
            current_model: "gpt-4o".to_string(),
            ..Default::default()
        };
        let mut conn = AcpServerConnection::new(config, openai).await;

        let SessionData { session, .. } = conn.new_session().await.unwrap();
        let session_id = session.session_id().0.clone();

        conn.set_config_option(&session_id, "provider", "anthropic")
            .await
            .expect("provider switch to anthropic should succeed");

        conn.set_config_option(&session_id, "provider", "openai")
            .await
            .expect("provider switch to openai should succeed");

        conn.set_config_option(&session_id, "provider", "goose")
            .await
            .expect("provider reset to goose should succeed");
    });
}

#[test]
#[serial]
fn test_custom_unknown_method() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let result = send_custom(conn.cx(), "_unknown/method", serde_json::json!({})).await;
        assert!(result.is_err(), "expected method_not_found error");
    });
}

#[test]
#[serial]
fn test_custom_provider_supported_models_lists_raw_provider_models() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connect_with_mock_provider(
            vec!["canonical-filtered-model".to_string()],
            Duration::ZERO,
            Ok(vec![
                "goose-claude-opus-4-8".to_string(),
                "raw-databricks-endpoint".to_string(),
            ]),
        )
        .await;

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/providers/supported-models/list",
            serde_json::json!({ "providerId": "openai" }),
        )
        .await
        .expect("provider supported models list should succeed");

        assert_eq!(
            response.get("providerId"),
            Some(&serde_json::json!("openai"))
        );
        assert_eq!(
            response.get("models"),
            Some(&serde_json::json!([
                "goose-claude-opus-4-8",
                "raw-databricks-endpoint"
            ]))
        );
    });
}

#[test]
#[serial]
fn test_provider_inventory_refresh_responds_after_models_are_saved() {
    let _guard = env_lock::lock_env([("OPENAI_API_KEY", Some("test-key"))]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connect_with_mock_provider(
            vec!["new-model".to_string()],
            Duration::from_millis(200),
            Ok(Vec::new()),
        )
        .await;

        send_custom(
            conn.cx(),
            "_goose/unstable/providers/inventory/refresh",
            serde_json::json!({ "providerIds": ["openai"] }),
        )
        .await
        .expect("provider inventory refresh should succeed");

        let list = send_custom(
            conn.cx(),
            "_goose/unstable/providers/list",
            serde_json::json!({ "providerIds": ["openai"] }),
        )
        .await
        .expect("provider list should succeed");
        let entry = &list["entries"][0];
        assert_eq!(entry["refreshing"], serde_json::json!(false));
        assert_eq!(entry["models"][0]["id"], serde_json::json!("new-model"));
    });
}

#[test]
#[serial]
fn test_custom_provider_supported_models_maps_not_configured_error() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connect_with_mock_provider(
            Vec::new(),
            Duration::ZERO,
            Err(ProviderError::NotConfigured),
        )
        .await;

        let error = send_custom(
            conn.cx(),
            "_goose/unstable/providers/supported-models/list",
            serde_json::json!({ "providerId": "openai" }),
        )
        .await
        .expect_err("not configured should be returned to the client");

        assert_eq!(error.code, agent_client_protocol::ErrorCode::InvalidParams);
        assert!(error.to_string().contains("Provider is not configured"));
    });
}

#[test]
#[serial]
fn test_custom_provider_supported_models_maps_authentication_error() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connect_with_mock_provider(
            Vec::new(),
            Duration::ZERO,
            Err(ProviderError::Authentication(
                "credentials rejected".to_string(),
            )),
        )
        .await;

        let error = send_custom(
            conn.cx(),
            "_goose/unstable/providers/supported-models/list",
            serde_json::json!({ "providerId": "openai" }),
        )
        .await
        .expect_err("authentication failure should be returned to the client");

        assert_eq!(error.code, agent_client_protocol::ErrorCode::AuthRequired);
        assert!(error.to_string().contains("credentials rejected"));
    });
}

const APP_TOOL: &str = "mcp-fixture__get_code";

async fn connect_with_mcp_fixture(mcp_url: &str, mode: &str) -> (AcpServerConnection, String) {
    let openai = OpenAiFixture::new(vec![], Arc::new(IgnoreSessionId)).await;
    let mcp_servers = vec![McpServer::Http(McpServerHttp::new("mcp-fixture", mcp_url))];
    let config = TestConnectionConfig {
        mcp_servers,
        ..Default::default()
    };
    let mut conn = AcpServerConnection::new(config, openai).await;
    let SessionData { session, .. } = conn.new_session().await.unwrap();
    let session_id = session.session_id().0.to_string();
    conn.set_mode(&session_id, mode).await.unwrap();
    (conn, session_id)
}

async fn call_app_tool(
    conn: &AcpServerConnection,
    session_id: &str,
) -> Result<serde_json::Value, agent_client_protocol::Error> {
    send_custom(
        conn.cx(),
        "_goose/unstable/tools/call",
        serde_json::json!({
            "sessionId": session_id,
            "extensionName": "mcp-fixture",
            "name": APP_TOOL
        }),
    )
    .await
}

#[test]
#[serial]
fn test_app_tool_call_requires_auto_mode() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let mcp = McpFixture::new().await;

        for mode in ["approve", "smart_approve"] {
            let (conn, session_id) = connect_with_mcp_fixture(&mcp.url, mode).await;
            let error = call_app_tool(&conn, &session_id)
                .await
                .expect_err("app tool call should be rejected outside auto mode");
            assert_eq!(error.code, agent_client_protocol::ErrorCode::InvalidParams);
            assert!(error
                .to_string()
                .contains("app tool calls require auto mode"));
        }
    });
}

#[test]
#[serial]
fn test_app_tool_call_dispatched_in_auto_mode() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let mcp = McpFixture::new().await;
        let (conn, session_id) = connect_with_mcp_fixture(&mcp.url, "auto").await;

        let response = call_app_tool(&conn, &session_id)
            .await
            .expect("app tool call should dispatch in auto mode");
        let text = response["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|block| block.get("text").and_then(|text| text.as_str()))
            .collect::<String>();
        assert!(text.contains(FAKE_CODE));
    });
}

#[test]
#[serial]
fn test_custom_context_report() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::new(
            vec![(
                "start work".to_string(),
                include_str!("acp_test_data/openai_steer_first.txt"),
            )],
            Arc::new(IgnoreSessionId),
        )
        .await;
        let mut conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        let SessionData { mut session, .. } = conn.new_session().await.unwrap();
        let session_id = session.session_id().0.to_string();

        let empty = send_custom(
            conn.cx(),
            "_goose/unstable/context/report",
            serde_json::json!({ "sessionId": session_id }),
        )
        .await
        .expect("context report on an empty session should succeed");
        assert!(empty["totalTokens"].as_u64().unwrap() > 0);
        let turn_context = empty["segments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|segment| segment["category"] == "turn_context")
            .expect("report should include turn context");
        assert!(turn_context["tokenCount"].as_u64().unwrap() > 0);

        session
            .prompt("start work", PermissionDecision::Cancel)
            .await
            .expect("prompt should succeed");

        let report = send_custom(
            conn.cx(),
            "_goose/unstable/context/report",
            serde_json::json!({ "sessionId": session_id }),
        )
        .await
        .expect("context report should succeed");

        let segments = report["segments"].as_array().expect("segments array");
        let categories: Vec<&str> = segments
            .iter()
            .map(|segment| segment["category"].as_str().unwrap())
            .collect();
        for expected in ["system_prompt", "tool_definitions", "messages"] {
            assert!(
                categories.contains(&expected),
                "missing {expected} in {categories:?}"
            );
        }

        let assistant = segments
            .iter()
            .find(|segment| segment["label"] == "Assistant messages")
            .expect("assistant segment");
        let preview = assistant["parts"][0]["contentPreview"].as_str().unwrap();
        assert!(preview.contains("first response"), "preview: {preview}");

        let attributed: u64 = segments
            .iter()
            .map(|segment| segment["tokenCount"].as_u64().unwrap())
            .sum();
        assert_eq!(report["totalTokens"].as_u64().unwrap(), attributed);
        assert!(report["model"]["contextLimit"].as_u64().unwrap() > 0);
    });
}

#[test]
#[serial]
fn test_app_tool_call_applies_extension_mutation() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(IgnoreSessionId)).await;
        let mut conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;
        let SessionData { session, .. } = conn.new_session().await.unwrap();
        let session_id = session.session_id().0.to_string();
        conn.set_mode(&session_id, "auto").await.unwrap();

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/tools/list",
            serde_json::json!({
                "sessionId": session_id,
                "extensionName": "analyze"
            }),
        )
        .await
        .expect("tools should be listed");
        assert!(!response["tools"].as_array().unwrap().is_empty());

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/tools/call",
            serde_json::json!({
                "sessionId": session_id,
                "extensionName": "Extension Manager",
                "name": "extensionmanager__manage_extensions",
                "arguments": {
                    "action": "disable",
                    "extension_name": "analyze"
                }
            }),
        )
        .await
        .expect("extension mutation should succeed");
        assert_eq!(response["isError"], false);

        let response = send_custom(
            conn.cx(),
            "_goose/unstable/tools/list",
            serde_json::json!({
                "sessionId": session_id,
                "extensionName": "analyze"
            }),
        )
        .await
        .expect("tools should be listed");
        assert_eq!(response["tools"], serde_json::json!([]));
    });
}
