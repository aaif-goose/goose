#![recursion_limit = "256"]
#[cfg(feature = "mcp-connection-test")]
#[path = "fixtures/binary.rs"]
mod binary;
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
use goose::agents::provider_manager::Backend;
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
            Ok(Backend::Provider(Arc::new(MockProvider {
                name: provider_name,
                recommended_models,
                recommended_models_delay,
                supported_models,
            })))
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

const TEST_CONNECTION: &str = "_goose/unstable/config/extensions/test";

async fn connection_test_client() -> AcpServerConnection {
    let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
    AcpServerConnection::new(TestConnectionConfig::default(), openai).await
}

fn http_connection_test(name: &str, url: &str, timeout: u64) -> serde_json::Value {
    serde_json::json!({
        "extension": {
            "type": "mcp",
            "server": McpServer::Http(McpServerHttp::new(name, url)),
            "timeout": timeout
        }
    })
}

#[cfg(not(feature = "mcp-connection-test"))]
#[test]
#[serial]
fn test_config_extension_connection_unavailable_in_lean_build() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async {
        let conn = connection_test_client().await;
        let params = http_connection_test("fixture", "http://127.0.0.1:1/mcp", 1);
        let error = send_custom(conn.cx(), TEST_CONNECTION, params)
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            agent_client_protocol::Error::method_not_found().code
        );
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[serial]
fn test_config_extension_connection_uses_draft_without_persisting_it() {
    use serde_json::json;

    const KEY: &str = "GOOSE_TEST_CONNECTION_TOKEN";
    const INHERITED_KEY: &str = "GOOSE_TEST_CONNECTION_INHERITED_TOKEN";
    let _guard = env_lock::lock_env([(KEY, None), (INHERITED_KEY, Some("stored-value"))]);
    let config_path = write_acp_global_config(DEFAULT_ACP_TEST_CONFIG)
        .join(goose::config::base::CONFIG_YAML_NAME);
    let config = goose::config::Config::global();
    config.set_secret(KEY, &"stored-value").unwrap();

    run_test(async move {
        let conn = connection_test_client().await;
        let before = std::fs::read(&config_path).unwrap();
        let saved = McpFixture::requiring_header("x-fixture-token", "stored-value").await;
        let draft = McpFixture::requiring_header("x-fixture-token", "draft-value").await;
        let mut params = json!({
            "extension": {
                "type": "mcp",
                "server": {
                    "type": "http",
                    "name": "test-connection",
                    "url": saved.url,
                    "headers": [{"name": "x-fixture-token", "value": format!("${KEY}")}]
                },
                "envKeys": [KEY],
                "timeout": 5
            }
        });
        let connected = json!({"status": "connected", "protocolVersion": "2026-07-28"});
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, params.clone())
                .await
                .unwrap(),
            connected
        );
        params["extension"]["server"]["url"] = json!(draft.url);
        let rejected = send_custom(conn.cx(), TEST_CONNECTION, params.clone())
            .await
            .unwrap();
        assert_eq!(rejected["status"], "failed");
        assert!(rejected["message"].as_str().unwrap().contains("401"));
        params["envOverrides"] = json!({ (KEY): "draft-value" });
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, params.clone())
                .await
                .unwrap(),
            connected
        );
        params["extension"]["envKeys"] = json!([INHERITED_KEY]);
        params["extension"]["server"]["url"] = json!(saved.url);
        params["extension"]["server"]["headers"][0]["value"] = json!(format!("${INHERITED_KEY}"));
        params["envOverrides"] = json!({ (INHERITED_KEY): "draft-value" });
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, params)
                .await
                .unwrap(),
            connected
        );
        let legacy =
            McpFixture::with_max_protocol_version(rmcp::model::ProtocolVersion::V_2025_11_25).await;
        let mut simple = http_connection_test("local", &legacy.url, 5);
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, simple.clone())
                .await
                .unwrap(),
            json!({"status":"connected","protocolVersion":"2025-11-25"})
        );
        assert_eq!(legacy.active_session_count().await, 0);
        let oauth = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(401)
                    .insert_header("WWW-Authenticate", "Bearer realm=\"fixture\""),
            )
            .mount(&oauth)
            .await;
        simple["extension"]["server"]["url"] = json!(oauth.uri());
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, simple.clone())
                .await
                .unwrap(),
            json!({"status":"signInRequired"})
        );
        oauth.reset().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(401)
                    .insert_header("WWW-Authenticate", "Basic realm=\"fixture\""),
            )
            .mount(&oauth)
            .await;
        let basic = send_custom(conn.cx(), TEST_CONNECTION, simple)
            .await
            .unwrap();
        assert_eq!(basic["status"], "failed");
        assert!(basic["message"].as_str().unwrap().contains("401"));
        assert_eq!(config.get_secret::<String>(KEY).unwrap(), "stored-value");
        assert_eq!(std::fs::read(config_path).unwrap(), before);
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[serial]
fn test_config_extension_connection_preserves_inline_environment_on_save() {
    use serde_json::json;

    const KEY: &str = "GOOSE_TEST_EXTENSION_URL";
    let _guard = env_lock::lock_env([(KEY, None::<&str>)]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let saved = McpFixture::new().await;
        let endpoint = format!("${KEY}");
        goose::config::extensions::set_extension(
            serde_json::from_value(json!({
                "enabled": false,
                "type": "streamable_http",
                "name": "saved-inline-env",
                "uri": endpoint,
                "envs": { (KEY): saved.url }
            }))
            .unwrap(),
        );
        let mut params = http_connection_test("saved-inline-env", &endpoint, 5);
        params["configKey"] = json!("saved-inline-env");
        params["extension"]["description"] = json!("Edited description");
        let before = send_custom(conn.cx(), TEST_CONNECTION, params.clone())
            .await
            .unwrap();
        assert_eq!(before["status"], "connected");
        send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/add",
            json!({"extension":params["extension"],"configKey":params["configKey"],"enabled":false}),
        )
        .await
        .unwrap();
        let after = send_custom(conn.cx(), TEST_CONNECTION, params.clone())
            .await
            .unwrap();
        assert_eq!(after, before);

        let replacement =
            McpFixture::with_max_protocol_version(rmcp::model::ProtocolVersion::V_2025_11_25).await;
        params["extension"]["envKeys"] = json!([KEY]);
        params["envOverrides"] = json!({ (KEY): replacement.url });
        let before = send_custom(conn.cx(), TEST_CONNECTION, params.clone())
            .await
            .unwrap();
        assert_eq!(
            before,
            json!({"status":"connected","protocolVersion":"2025-11-25"})
        );
        goose::config::Config::global()
            .set_secret(KEY, &replacement.url)
            .unwrap();
        send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/add",
            json!({"extension":params["extension"],"configKey":params["configKey"],"enabled":false}),
        )
        .await
        .unwrap();
        params.as_object_mut().unwrap().remove("envOverrides");
        let after = send_custom(conn.cx(), TEST_CONNECTION, params)
            .await
            .unwrap();
        assert_eq!(after, before);
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[serial]
fn test_config_extension_connection_retains_inline_environment_until_replaced() {
    use serde_json::json;

    const KEY: &str = "GOOSE_TEST_RETAINED_EXTENSION_URL";
    const NAME: &str = "retained-inline-env";
    let _guard = env_lock::lock_env([(KEY, None::<&str>)]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let fixture = McpFixture::new().await;
        let endpoint = format!("${KEY}");
        goose::config::extensions::set_extension(
            serde_json::from_value(json!({
                "enabled": false,
                "type": "streamable_http",
                "name": NAME,
                "uri": endpoint,
                "envs": { (KEY): fixture.url },
                "env_keys": [KEY],
            }))
            .unwrap(),
        );
        let mut params = http_connection_test(NAME, &endpoint, 5);
        params["configKey"] = json!(NAME);
        params["extension"]["envKeys"] = json!([KEY]);
        let expected = json!({"status":"connected","protocolVersion":"2026-07-28"});
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, params.clone())
                .await
                .unwrap(),
            expected
        );
        send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/add",
            json!({"extension":params["extension"],"configKey":NAME}),
        )
        .await
        .unwrap();
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, params.clone())
                .await
                .unwrap(),
            expected
        );

        let replacement =
            McpFixture::with_max_protocol_version(rmcp::model::ProtocolVersion::V_2025_11_25).await;
        params["envOverrides"] = json!({ (KEY): replacement.url });
        let expected = json!({"status":"connected","protocolVersion":"2025-11-25"});
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, params.clone())
                .await
                .unwrap(),
            expected
        );
        goose::config::Config::global()
            .set_secret(KEY, &replacement.url)
            .unwrap();
        send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/add",
            json!({"extension":params["extension"],"configKey":NAME,"updatedEnvKeys":[KEY]}),
        )
        .await
        .unwrap();
        let saved = goose::config::extensions::get_extension_by_name(NAME).unwrap();
        assert_eq!(serde_json::to_value(saved).unwrap()["envs"], json!({}));
        params.as_object_mut().unwrap().remove("envOverrides");
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, params)
                .await
                .unwrap(),
            expected
        );
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[serial]
fn test_config_extension_connection_does_not_restore_removed_inline_environment() {
    use serde_json::json;

    const KEY: &str = "GOOSE_TEST_REMOVED_EXTENSION_URL";
    const NAME: &str = "removed-inline-env";
    let _guard = env_lock::lock_env([(KEY, None::<&str>)]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let fixture = McpFixture::new().await;
        let endpoint = format!("${KEY}");
        goose::config::extensions::set_extension(
            serde_json::from_value(json!({
                "enabled": false,
                "type": "streamable_http",
                "name": NAME,
                "uri": endpoint,
                "envs": { (KEY): fixture.url },
                "env_keys": [KEY],
            }))
            .unwrap(),
        );
        let mut params = http_connection_test(NAME, &endpoint, 5);
        params["configKey"] = json!(NAME);
        let result = send_custom(conn.cx(), TEST_CONNECTION, params.clone())
            .await
            .unwrap();
        assert_eq!(result["status"], "failed", "{result}");

        send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/add",
            json!({"extension":params["extension"],"configKey":params["configKey"],"enabled":false}),
        )
        .await
        .unwrap();
        let saved = goose::config::extensions::get_extension_by_name(NAME).unwrap();
        let saved = serde_json::to_value(saved).unwrap();
        assert_eq!(saved["envs"], json!({}));
        assert_eq!(saved["env_keys"], json!([]));
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[serial]
fn test_config_extension_connection_binds_stored_grant_to_saved_endpoint() {
    use serde_json::json;
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let saved =
            McpFixture::requiring_header("authorization", "Bearer fixture-access-token").await;
        let other =
            McpFixture::requiring_header("authorization", "Bearer fixture-access-token").await;
        // This legacy inline value is intentionally absent from the Desktop's wire draft.
        let mut entry = json!({
            "enabled": false,
            "type": "streamable_http",
            "name": "saved-oauth",
            "uri": "$FIXTURE_URL",
            "envs": {"FIXTURE_URL": saved.url},
            "client_id": "fixture",
            "scopes": ["scope.read", "scope.write"]
        });
        goose::config::extensions::set_extension(serde_json::from_value(entry.clone()).unwrap());
        let mut credentials = json!({
            "client_id": "fixture",
            "requested_scopes": ["scope.read", "scope.write"],
            "granted_scopes": ["scope.read"],
            "token_response": {"access_token": "fixture-access-token", "token_type": "bearer"}
        });
        let config = goose::config::Config::global();
        config
            .set_secret("oauth_creds_saved-oauth", &credentials)
            .unwrap();
        let mut params = http_connection_test("saved-oauth", "$FIXTURE_URL", 5);
        params["configKey"] = json!("saved-oauth");
        params["extension"]["clientId"] = json!("fixture");
        params["extension"]["scopes"] = json!(["scope.write", "scope.read"]);
        // A legacy grant has no recorded endpoint.
        let legacy = send_custom(conn.cx(), TEST_CONNECTION, params.clone())
            .await
            .unwrap();
        assert_eq!(legacy["status"], "failed");
        credentials["resource_url"] = json!(saved.url);
        config
            .set_secret("oauth_creds_saved-oauth", &credentials)
            .unwrap();
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, params.clone())
                .await
                .unwrap()["status"],
            "connected"
        );
        for (key, value) in [
            ("clientId", json!("edited-client")),
            ("scopes", json!(["scope.read"])),
        ] {
            let mut edited = params.clone();
            edited["extension"][key] = value;
            let result = send_custom(conn.cx(), TEST_CONNECTION, edited.clone())
                .await
                .unwrap();
            assert_eq!(result["status"], "failed", "edited {key}: {result}");
            assert!(result["message"].as_str().unwrap().contains("401"));

            send_custom(
                conn.cx(),
                "_goose/unstable/config/extensions/add",
                json!({"extension":edited["extension"],"configKey":edited["configKey"]}),
            )
            .await
            .unwrap();
            let reopened = send_custom(conn.cx(), TEST_CONNECTION, edited)
                .await
                .unwrap();
            assert_eq!(reopened["status"], "failed", "saved {key}: {reopened}");
            assert!(reopened["message"].as_str().unwrap().contains("401"));
            send_custom(
                conn.cx(),
                "_goose/unstable/config/extensions/add",
                json!({"extension":params["extension"],"configKey":params["configKey"]}),
            )
            .await
            .unwrap();
        }
        params["envOverrides"] = json!({"FIXTURE_URL":other.url});
        let rejected = send_custom(conn.cx(), TEST_CONNECTION, params.clone())
            .await
            .unwrap();
        assert_eq!(rejected["status"], "failed");
        assert!(rejected["message"].as_str().unwrap().contains("401"));
        // The name and URL template are unchanged, but now resolve to a different server.
        entry["envs"]["FIXTURE_URL"] = json!(other.url);
        goose::config::extensions::set_extension(serde_json::from_value(entry).unwrap());
        params.as_object_mut().unwrap().remove("envOverrides");
        let moved = send_custom(conn.cx(), TEST_CONNECTION, params)
            .await
            .unwrap();
        assert_eq!(moved["status"], "failed");
        assert!(moved["message"].as_str().unwrap().contains("401"));
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[cfg(unix)]
#[serial]
fn test_config_extension_connection_uses_working_dir_and_redacts_process_errors() {
    use serde_json::json;
    let default_dir = tempfile::tempdir().unwrap();
    let saved_dir = tempfile::tempdir().unwrap();
    for (dir, label) in [
        (&default_dir, "default directory"),
        (&saved_dir, "saved directory"),
    ] {
        std::fs::write(
            dir.path().join("diagnose.sh"),
            format!(
                "echo 'Missing addon in {label}:' \"$TEST_VALUE\" \"$GOOSE_FIXTURE_DATABASE_URL\" >&2\n\
                 echo 'Authentication rejected' \"$PGPASSWORD\" 'after' \"$GOOSE_FIXTURE_ATTEMPTS\" 'attempts' >&2\n\
                 exit 1"
            ),
        )
        .unwrap();
    }
    let _guard = env_lock::lock_env([
        ("GOOSE_WORKING_DIR", default_dir.path().to_str()),
        (
            "GOOSE_FIXTURE_DATABASE_URL",
            Some("postgresql://fixture:db-fixture-pass@host/data"),
        ),
        ("PGPASSWORD", Some("vxz")),
        ("GOOSE_FIXTURE_ATTEMPTS", Some("17")),
    ]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let saved = json!({
            "enabled": false, "type": "stdio", "name": "exits-early",
            "cmd": "sh", "args": ["diagnose.sh"], "cwd": saved_dir.path(),
            "envs": {"TEST_VALUE": "saved-fixture-secret"}
        });
        goose::config::extensions::set_extension(serde_json::from_value(saved).unwrap());
        let mut params = json!({"configKey":"exits-early","extension":{
            "type":"mcp","server":{"name":"exits-early","command":"sh","args":["diagnose.sh"],"env":[]},"timeout":5
        }});
        for (label, secret) in [
            ("saved directory", "saved-fixture-secret"),
            ("default directory", "draft-fixture-secret"),
        ] {
            let result = send_custom(
                conn.cx(),
                "_goose/unstable/config/extensions/test",
                params.clone(),
            )
            .await
            .unwrap();
            assert_eq!(result["status"], "failed");
            let message = result["message"].as_str().unwrap();
            assert!(
                message.contains(&format!("Missing addon in {label}: [REDACTED]")),
                "{message}"
            );
            assert!(
                message.contains("Authentication rejected [REDACTED] after 17 attempts"),
                "{message}"
            );
            assert!(!message.contains(secret) && !message.contains("db-fixture-pass"));
            params.as_object_mut().unwrap().remove("configKey");
            params["envOverrides"] = json!({"TEST_VALUE":"draft-fixture-secret"});
        }

        params["configKey"] = json!("exits-early");
        params["extension"]["server"]["args"] = json!(["diagnose.sh", "edited"]);
        let draft = send_custom(conn.cx(), TEST_CONNECTION, params.clone())
            .await
            .unwrap();
        assert!(draft["message"]
            .as_str()
            .unwrap()
            .contains("saved directory"));
        send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/add",
            json!({"extension":params["extension"],"configKey":params["configKey"],"enabled":false}),
        )
        .await
        .unwrap();
        let saved = send_custom(conn.cx(), TEST_CONNECTION, params.clone())
            .await
            .unwrap();
        assert!(saved["message"]
            .as_str()
            .unwrap()
            .contains("saved directory"));

        params["extension"]["server"]["name"] = json!("renamed");
        let renamed = send_custom(conn.cx(), TEST_CONNECTION, params.clone())
            .await
            .unwrap();
        assert!(renamed["message"]
            .as_str()
            .unwrap()
            .contains("default directory"));

        params["extension"]["server"]["name"] = json!("exits-early");
        send_custom(
            conn.cx(),
            "_goose/unstable/config/extensions/add",
            json!({"extension":params["extension"],"enabled":false}),
        )
        .await
        .unwrap();
        let replacement = send_custom(conn.cx(), TEST_CONNECTION, params)
            .await
            .unwrap();
        assert!(
            replacement["message"]
                .as_str()
                .unwrap()
                .contains("default directory"),
            "{replacement}"
        );
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[serial]
fn test_config_extension_connection_keeps_json_rpc_reason_without_credentials() {
    use base64::prelude::{Engine as _, BASE64_STANDARD};
    use serde_json::{json, Value};
    use wiremock::{matchers::method, Mock, MockServer, Request, ResponseTemplate};

    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let message: Value = request.body_json().unwrap();
                ResponseTemplate::new(200).set_body_json(json!({
                    "jsonrpc":"2.0", "id":message["id"], "error":{
                        "code":-32602, "message":concat!(
                            "Unknown tenant fixture-header-value\n",
                            "Authentication rejected basic-fixture-pass\n",
                            "Session expired cookie-fixture-token\n",
                            "Authorization: Bearer private-server-value"
                        )
                    }
                }))
            })
            .mount(&server)
            .await;
        let mut params = http_connection_test("rejects", &server.uri(), 5);
        params["extension"]["server"]["headers"] = json!([
            {"name": "x-tenant", "value": "fixture-header-value"},
            {"name": "Authorization", "value": format!("bAsIc {}", BASE64_STANDARD.encode("fixture:basic-fixture-pass"))},
            {"name": "coOkie", "value": "session=cookie-fixture-token; preference=dark"},
        ]);
        let result = send_custom(conn.cx(), TEST_CONNECTION, params)
            .await
            .unwrap();
        assert_eq!(result["status"], "failed");
        let diagnostic = result["message"].as_str().unwrap();
        assert!(
            diagnostic.contains("-32602")
                && diagnostic.contains("Unknown tenant [REDACTED]")
                && diagnostic.contains("Authentication rejected [REDACTED]")
                && diagnostic.contains("Session expired [REDACTED]"),
            "{diagnostic}"
        );
        assert!(
            !diagnostic.contains("fixture-header-value")
                && !diagnostic.contains("private-server-value")
        );
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[serial]
fn test_config_extension_connection_inherited_timeout_closes_stalled_transport() {
    use tokio::io::AsyncReadExt;
    let _guard = env_lock::lock_env([("GOOSE_DEFAULT_EXTENSION_TIMEOUT", Some("2"))]);
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
        let closed = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            stream.read_to_end(&mut request).await.unwrap();
            assert!(request.starts_with(b"POST "));
        });
        let params = serde_json::json!({
            "extension": {
                "type": "mcp",
                "server": McpServer::Http(McpServerHttp::new("slow", endpoint)),
            }
        });
        let result = send_custom(conn.cx(), TEST_CONNECTION, params)
            .await
            .unwrap();
        assert_eq!(result["status"], "failed");
        assert!(result["message"]
            .as_str()
            .unwrap()
            .contains("timed out after 2 seconds"));
        tokio::time::timeout(Duration::from_secs(3), closed)
            .await
            .expect("test transport stayed open")
            .unwrap();
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[serial]
fn test_config_extension_connection_negotiates_stdio_before_a_session() {
    use serde_json::json;
    let fixture = binary::build_bin("goose-test-support", "mcp_fixture_server");
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let dir = tempfile::tempdir().unwrap();
        let exit_marker = dir.path().join("closed");
        let args = if cfg!(unix) {
            json!(["stdio", "2025-11-25", exit_marker])
        } else {
            json!(["stdio", "2025-11-25"])
        };
        let params = json!({"extension":{
            "type":"mcp", "server":{"name":"fixture","command":fixture,"env":[],
            "args":args}, "timeout":5
        }});
        assert_eq!(
            send_custom(conn.cx(), TEST_CONNECTION, params)
                .await
                .unwrap(),
            json!({"status":"connected","protocolVersion":"2025-11-25"})
        );
        if cfg!(unix) {
            assert_eq!(
                std::fs::read_to_string(exit_marker).expect("stdio fixture did not exit on EOF"),
                "closed"
            );
        }
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[cfg(unix)]
#[serial]
fn test_config_extension_connection_timeout_stops_stdio_process_group() {
    use serde_json::json;
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let params = json!({"extension":{
            "type":"mcp", "server":{"name":"stalled","command":"sh","env":[],
            "args":["-c", "sleep 15 & printf '%s\\n' \"$$\" \"$!\" > \"$1\"; wait", "fixture", pid_file]}, "timeout":1
        }});
        let result = send_custom(conn.cx(), TEST_CONNECTION, params).await;
        assert_stdio_process_group_stopped(&pid_file).await;
        let result = result.unwrap();
        assert_eq!(result["status"], "failed");
        assert!(result["message"].as_str().unwrap().contains("timed out"));
    });
}

#[cfg(feature = "mcp-connection-test")]
#[test]
#[cfg(unix)]
#[serial]
fn test_config_extension_connection_stops_stdio_group_when_shutdown_stalls() {
    use serde_json::json;
    let fixture = binary::build_bin("goose-test-support", "mcp_fixture_server");
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let params = json!({"extension":{
            "type":"mcp", "server":{"name":"stalled-shutdown","command":"sh","env":[],
            "args":["-c", r#"sleep 15 & printf '%s\n' "$$" "$!" > "$1"; "$2" stdio 2025-11-25; wait"#, "fixture", pid_file, fixture]},
            "timeout":5
        }});
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            send_custom(conn.cx(), TEST_CONNECTION, params),
        )
        .await;
        assert_stdio_process_group_stopped(&pid_file).await;
        let result = result
            .expect("connection test waited too long for stdio shutdown")
            .unwrap();
        assert_eq!(
            result,
            json!({"status":"connected","protocolVersion":"2025-11-25"})
        );
    });
}

#[cfg(feature = "mcp-connection-test")]
#[cfg(unix)]
#[test]
#[serial]
fn test_config_extension_connection_stops_stdio_group_when_launcher_exits() {
    use serde_json::json;
    let fixture = binary::build_bin("goose-test-support", "mcp_fixture_server");
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let conn = connection_test_client().await;
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let exit_marker = dir.path().join("closed");
        let params = json!({"extension":{
            "type":"mcp", "server":{"name":"exiting-launcher","command":"sh","env":[],
            "args":["-c", r#"sleep 15 </dev/null >/dev/null 2>&1 & printf '%s\n' "$$" "$!" > "$1"; "$2" stdio 2025-11-25 "$3"; exit"#, "fixture", pid_file, fixture, exit_marker]},
            "timeout":5
        }});
        let result = send_custom(conn.cx(), TEST_CONNECTION, params).await;
        assert_stdio_process_group_stopped(&pid_file).await;
        assert_eq!(
            result.unwrap(),
            json!({"status":"connected","protocolVersion":"2025-11-25"})
        );
        assert_eq!(std::fs::read_to_string(exit_marker).unwrap(), "closed");
    });
}

#[cfg(all(unix, feature = "mcp-connection-test"))]
async fn assert_stdio_process_group_stopped(pid_file: &std::path::Path) {
    let pids = std::fs::read_to_string(pid_file).unwrap();
    let pids: Vec<_> = pids.lines().collect();
    assert_eq!(pids.len(), 2);
    let pid_list = pids.join(",");
    let stopped = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let output = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid_list])
                .output()
                .unwrap();
            // The OS may still be reaping a terminated descendant.
            if String::from_utf8_lossy(&output.stdout)
                .lines()
                .all(|state| state.trim_start().starts_with(['X', 'Z']))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    if stopped.is_err() {
        let _ = std::process::Command::new("kill")
            .arg("-KILL")
            .args(pids)
            .output();
    }
    stopped.expect("stdio processes stayed alive after the connection test returned");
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
const STDIO_ENV_PROBE: &str = r#"#!/bin/sh
if [ "${1-}" = --report ]; then
    printf '%s' "${GOOSE_TEST_STDIO_LITERAL-}"
    exit 0
fi
printf '%s\n' "${GOOSE_TEST_STDIO_LITERAL-}" >> "$1"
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
"#;

fn assert_env_probe_started(meta: Option<agent_client_protocol::schema::v1::Meta>) {
    let meta = meta.unwrap();
    let results = meta["extensionResults"].as_array().unwrap();
    let probe = results
        .iter()
        .find(|result| result["name"] == "env-probe")
        .unwrap();
    assert_eq!(probe["success"], true, "{probe}");
}

fn edit_env_probe_metadata() {
    goose::config::Config::global()
        .update_param::<serde_yaml::Value, _, _>("extensions", |mut extensions| {
            extensions["env-probe"]["description"] = "Updated extension description".into();
            extensions["env-probe"]["timeout"] = 10.into();
            extensions
        })
        .unwrap();
}

async fn assert_env_probe_value_is_not_saved(conn: &AcpServerConnection, id: &str, value: &str) {
    let session = goose::session::SessionManager::new(conn.data_root())
        .get_session(id, false)
        .await
        .unwrap();
    let saved = serde_json::to_string(&session).unwrap();
    assert!(saved.contains("env-probe"));
    assert!(!saved.contains(value));
    let exported = conn
        .cx()
        .send_request(goose::custom_requests::ExportSessionRequest {
            session_id: id.to_string(),
            format: Default::default(),
        })
        .block_task()
        .await
        .unwrap();
    assert!(exported.data.contains("env-probe"));
    assert!(!exported.data.contains(value));
}

#[cfg(unix)]
#[test]
#[serial]
fn configured_stdio_env_reaches_new_and_resumed_processes_without_exporting_it() {
    use agent_client_protocol::schema::v1::{LoadSessionRequest, NewSessionRequest};
    use serde_json::json;

    const DUMMY_VALUE: &str = "dummy-configured-stdio-value";
    let _guard = env_lock::lock_env([
        ("EXTENSIONS", None::<&str>),
        ("GOOSE_TEST_STDIO_LITERAL", None),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let script = temp.path().join("env-probe.sh");
    let received = temp.path().join("received-env");
    std::fs::write(&script, STDIO_ENV_PROBE).unwrap();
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
            (Some(vec![]), DUMMY_VALUE),
            (Some(vec![mismatched]), ""),
            (None, DUMMY_VALUE),
        ] {
            std::fs::write(&received, "").unwrap();
            let enable_after_creation = selection.as_ref().is_some_and(Vec::is_empty);
            let uses_configured_defaults = selection.is_none();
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
                assert_env_probe_started(response.meta);
            }

            for launches in 1..=2 {
                if launches == 2 {
                    conn.close_session(&session_id.0).await.unwrap();
                    if uses_configured_defaults {
                        edit_env_probe_metadata();
                    }
                    let response = conn
                        .cx()
                        .send_request(LoadSessionRequest::new(session_id.clone(), temp.path()))
                        .block_task()
                        .await
                        .unwrap();
                    assert_env_probe_started(response.meta);
                }
                assert_eq!(
                    std::fs::read_to_string(&received).unwrap(),
                    format!("{expected}\n").repeat(launches)
                );
                assert_env_probe_value_is_not_saved(&conn, &session_id.0, DUMMY_VALUE).await;
            }
            conn.close_session(&session_id.0).await.unwrap();
        }
    });
}

#[test]
#[serial]
fn configured_http_env_is_used_at_runtime_without_saving_it() {
    use agent_client_protocol::schema::v1::{LoadSessionRequest, NewSessionRequest};

    const DUMMY: &str = "dummy-configured-http-value";
    let _guard = env_lock::lock_env([
        ("EXTENSIONS", None::<&str>),
        ("GOOSE_TEST_HTTP_LITERAL", None),
    ]);
    let cwd = tempfile::tempdir().unwrap();
    run_test(async move {
        let fixture = McpFixture::requiring_header("x-fixture-token", DUMMY).await;
        let config_dir = write_acp_global_config(&format!(
            "{DEFAULT_ACP_TEST_CONFIG}extensions:\n  env-probe:\n    enabled: true\n    type: streamable_http\n    uri: {}\n    timeout: 5\n    headers: {{x-fixture-token: '${{GOOSE_TEST_HTTP_LITERAL}}'}}\n    envs:\n      GOOSE_TEST_HTTP_LITERAL: {DUMMY}\n",
            fixture.url
        ));
        let conn = AcpServerConnection::new(
            TestConnectionConfig {
                data_root: config_dir,
                ..Default::default()
            },
            OpenAiFixture::new(vec![], Arc::new(IgnoreSessionId)).await,
        )
        .await;
        let created = conn
            .cx()
            .send_request(NewSessionRequest::new(cwd.path()))
            .block_task()
            .await
            .unwrap();
        assert_env_probe_started(created.meta);
        assert!(fixture.request_count() > 0);
        assert_env_probe_value_is_not_saved(&conn, &created.session_id.0, DUMMY).await;

        conn.close_session(&created.session_id.0).await.unwrap();
        edit_env_probe_metadata();
        let requests = fixture.request_count();
        let resumed = conn
            .cx()
            .send_request(LoadSessionRequest::new(
                created.session_id.clone(),
                cwd.path(),
            ))
            .block_task()
            .await
            .unwrap();
        assert_env_probe_started(resumed.meta);
        assert!(fixture.request_count() > requests);
        assert_env_probe_value_is_not_saved(&conn, &created.session_id.0, DUMMY).await;
        conn.close_session(&created.session_id.0).await.unwrap();
    });
}

#[cfg(unix)]
#[test]
#[serial]
fn legacy_codex_launches_stdio_with_configured_env_without_saving_it() {
    use agent_client_protocol::schema::v1::NewSessionRequest;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    const DUMMY: &str = "dummy-legacy-codex-stdio-value";
    let temp = tempfile::tempdir().unwrap();
    let codex = temp.path().join("codex");
    let probe = temp.path().join("env-probe");
    let received = temp.path().join("received-by-codex-extension");
    std::fs::write(&probe, STDIO_ENV_PROBE).unwrap();
    std::fs::write(&codex, r#"#!/bin/sh
cat >/dev/null
for arg do
    case "$arg" in
        mcp_servers.env-probe.command=*)
            command=${arg#mcp_servers.env-probe.command=\"}
            command=${command%\"} ;;
        mcp_servers.env-probe.env=*)
            value=$(printf '%s\n' "$arg" | sed -n 's/^mcp_servers\.env-probe\.env={"GOOSE_TEST_STDIO_LITERAL" = "\([^"]*\)"}$/\1/p') ;;
    esac
done
GOOSE_TEST_STDIO_LITERAL="${value-}" "$command" --report > "$GOOSE_TEST_CODEX_RECEIVED" || exit 1
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"Done"}}' \
    '{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}'
"#).unwrap();
    for executable in [&codex, &probe] {
        std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let _guard = env_lock::lock_env([
        ("CODEX_COMMAND", codex.to_str()),
        ("EXTENSIONS", None),
        ("GOOSE_TEST_CODEX_RECEIVED", received.to_str()),
        ("GOOSE_TEST_STDIO_LITERAL", None),
    ]);
    let command = json!(probe);
    let args = json!([temp.path().join("received-by-goose-extension")]);
    let config_dir = write_acp_global_config(&format!(
        "GOOSE_PROVIDER: codex\nGOOSE_MODEL: gpt-5.2-codex\nGOOSE_MODE: approve\nextensions:\n  env-probe:\n    enabled: true\n    type: stdio\n    cmd: {command}\n    args: {args}\n    timeout: 5\n    envs:\n      GOOSE_TEST_STDIO_LITERAL: {DUMMY}\n"
    ));

    run_test(async move {
        let conn = AcpServerConnection::new(
            TestConnectionConfig {
                data_root: config_dir,
                ..Default::default()
            },
            OpenAiFixture::new(vec![], Arc::new(IgnoreSessionId)).await,
        )
        .await;
        let session = conn
            .cx()
            .send_request(NewSessionRequest::new(temp.path()))
            .block_task()
            .await
            .unwrap()
            .session_id;
        let turn = conn
            .cx()
            .send_request(PromptRequest::new(
                session.clone(),
                vec![ContentBlock::Text(TextContent::new("Run the fixture"))],
            ))
            .block_task();
        let response = tokio::time::timeout(Duration::from_secs(10), turn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        assert_eq!(std::fs::read_to_string(received).unwrap(), DUMMY);
        assert_env_probe_value_is_not_saved(&conn, &session.0, DUMMY).await;
        conn.close_session(&session.0).await.unwrap();
    });
}

#[cfg(unix)]
#[test]
#[serial]
fn provider_owned_tool_loop_receives_configured_stdio_env_without_exporting_it() {
    use agent_client_protocol::schema::v1::{LoadSessionRequest, NewSessionRequest};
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
            assert_env_probe_value_is_not_saved(&conn, &session.0, DUMMY).await;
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
fn test_custom_agent_source_mutations_reject_project_scopes() {
    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let project_dir = tempfile::tempdir().unwrap();
        let project = goose::sources::create_source(
            goose_acp_types::custom_requests::SourceType::Project,
            "agent-scope-regression",
            "Project scope regression",
            "",
            true,
            None,
            std::collections::HashMap::from([(
                "workingDirs".to_owned(),
                serde_json::json!([project_dir.path()]),
            )]),
        )
        .unwrap();
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(TestConnectionConfig::default(), openai).await;

        for target in [
            serde_json::json!({ "scope": "projectDir", "projectDir": project_dir.path() }),
            serde_json::json!({ "scope": "projectId", "projectId": project.name }),
        ] {
            for (method, request) in [
                (
                    "_goose/unstable/sources/create",
                    serde_json::json!({
                        "type": "agent",
                        "name": "Project Agent",
                        "description": "An agent",
                        "content": "Instructions",
                        "target": target
                    }),
                ),
                (
                    "_goose/unstable/sources/import",
                    serde_json::json!({
                        "data": serde_json::json!({
                            "version": 1,
                            "type": "agent",
                            "name": "Imported Agent",
                            "content": "Instructions"
                        }).to_string(),
                        "target": target
                    }),
                ),
            ] {
                let error = send_custom(conn.cx(), method, request).await.unwrap_err();
                assert_eq!(error.code, agent_client_protocol::ErrorCode::InvalidParams);
                assert!(error.to_string().contains("Project-scoped Agent"));
            }
        }
        assert_eq!(std::fs::read_dir(project_dir.path()).unwrap().count(), 0);
        goose::sources::delete_source(
            goose_acp_types::custom_requests::SourceType::Project,
            &project.path,
        )
        .unwrap();
    });
}

#[test]
#[serial]
fn new_session_accepts_an_explicit_model_without_a_saved_provider_selection() {
    let _env = env_lock::lock_env([("ANTHROPIC_API_KEY", Some("test-key"))]);
    let data_root = write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(
            TestConnectionConfig {
                data_root,
                ..Default::default()
            },
            openai,
        )
        .await;
        let cwd = tempfile::tempdir().unwrap();
        let response = send_custom(
            conn.cx(),
            "session/new",
            serde_json::json!({
                "cwd": cwd.path(), "mcpServers": [],
                "_meta": { "provider": "anthropic", "model": "custom-claude" }
            }),
        )
        .await
        .unwrap();
        let options = response["configOptions"].as_array().unwrap();
        for (id, value) in [("provider", "anthropic"), ("model", "custom-claude")] {
            assert_eq!(
                options.iter().find(|o| o["id"] == id).unwrap()["currentValue"],
                value
            );
        }
    });
}

#[test]
#[serial]
fn test_custom_provider_inventory_includes_metadata() {
    let data_root = write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let conn = AcpServerConnection::new(
            TestConnectionConfig {
                data_root,
                ..Default::default()
            },
            openai,
        )
        .await;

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
        assert_eq!(openai["configuredModel"], "gpt-4o");
        let anthropic = providers
            .iter()
            .find(|p| p["providerId"] == "anthropic")
            .unwrap();
        assert!(anthropic.get("configuredModel").is_none());
        assert!(anthropic["suggestedModel"].is_string());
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
fn provider_switch_waits_for_an_explicit_model() {
    let _env = env_lock::lock_env([("ANTHROPIC_API_KEY", Some("test-key"))]);
    let config_dir = write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let mut conn = AcpServerConnection::new(
            TestConnectionConfig {
                data_root: config_dir,
                current_model: "gpt-4o".to_string(),
                ..Default::default()
            },
            openai,
        )
        .await;
        let SessionData { session, .. } = conn.new_session().await.unwrap();
        let id = session.session_id().0.clone();
        let set = async |key: &str, value: &str| {
            let response = send_custom(
                conn.cx(),
                "session/set_config_option",
                serde_json::json!({"sessionId": id, "configId": key, "value": value}),
            )
            .await
            .unwrap();
            response["configOptions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| (o["id"].as_str().unwrap().to_owned(), o.clone()))
                .collect::<std::collections::HashMap<_, _>>()
        };
        let pending = set("provider", "anthropic").await;
        assert_eq!(pending["provider"]["currentValue"], "anthropic");
        assert_eq!(pending["model"]["currentValue"], "unset");
        assert_eq!(pending["model"]["options"][0]["name"], "Select a model");
        assert!(conn.set_config_option(&id, "model", "unset").await.is_err());
        assert!(!pending.contains_key("thinking_effort"));
        let choice = pending["model"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["value"].as_str())
            .find(|id| id.starts_with("claude-"))
            .unwrap();
        let error = send_custom(
            conn.cx(),
            "session/prompt",
            serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "hello"}]}),
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("Select a model for anthropic"),
            "{error}"
        );
        let applied = set("model", choice).await;
        assert_eq!(applied["provider"]["currentValue"], "anthropic");
        assert_eq!(applied["model"]["currentValue"], choice);
        assert!(applied.contains_key("thinking_effort"));
    });
}

#[test]
#[serial]
fn test_provider_switching_updates_session_state() {
    let _env = env_lock::lock_env([("ANTHROPIC_API_KEY", Some("test-key"))]);
    let config_dir = write_acp_global_config(&format!(
        "{DEFAULT_ACP_TEST_CONFIG}providers:\n  anthropic:\n    enabled: true\n    configured: true\n    model: claude-3-5-haiku-latest\n"
    ));
    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let config = TestConnectionConfig {
            data_root: config_dir,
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

#[test]
#[serial]
fn test_provider_requests_about_an_acp_agent_are_answered_by_a_session_opened_for_them() {
    use agent_client_protocol::schema::v1::{
        SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
    };
    use goose::acp::{AgentConfig, AgentSession};
    use oi_kit_acp::client::testing::MockAgent;

    // The inventory identifies an agent by the path of its command, so the command has
    // to resolve on a machine without the adapter. The agent itself is the mock below.
    let bin = tempfile::tempdir().unwrap();
    let command = bin.path().join(if cfg!(windows) {
        "claude-agent-acp.exe"
    } else {
        "claude-agent-acp"
    });
    std::fs::write(&command, "").unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(
        &command,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let path = std::env::join_paths(std::iter::once(bin.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let _guard = env_lock::lock_env([("PATH", Some(path.to_str().unwrap()))]);

    write_acp_global_config(DEFAULT_ACP_TEST_CONFIG);
    let data_root = tempfile::tempdir().unwrap();
    std::fs::write(
        data_root.path().join(goose::config::base::CONFIG_YAML_NAME),
        format!(
            "{DEFAULT_ACP_TEST_CONFIG}providers:\n  claude-acp:\n    enabled: true\n    configured: true\n"
        ),
    )
    .unwrap();

    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default())).await;
        let provider_factory: AcpProviderFactory = Arc::new(|provider_name| {
            Box::pin(async move {
                if provider_name != "claude-acp" {
                    return Err(anyhow::Error::new(oi_kit_acp::client::Error {
                        code: -32000,
                        message: "Authentication required".to_string(),
                        data: None,
                    })
                    .context("the agent is not signed in"));
                }
                let models = ["sonnet", "opus"]
                    .map(|model| SessionConfigSelectOption::new(model, model))
                    .to_vec();
                let (_mock, outgoing, incoming) = MockAgent {
                    config_options: vec![SessionConfigOption::select(
                        "model", "model", "sonnet", models,
                    )
                    .category(SessionConfigOptionCategory::Model)],
                    ..Default::default()
                }
                .start();
                let agent = AgentSession::open(
                    provider_name,
                    goose::config::GooseMode::default(),
                    AgentConfig {
                        command: PathBuf::new(),
                        args: vec![],
                        env_remove: vec![],
                        work_dir: PathBuf::new(),
                        mcp_servers: vec![],
                        session_config_options: vec![],
                        model_config_option_id: Some("model".to_string()),
                        mode_mapping: Default::default(),
                    },
                    oi_kit_acp::client::AcpAgent::connect_with_streams(outgoing, incoming).await?,
                    None,
                )
                .await?;
                Ok(Backend::Agent(Arc::new(agent)))
            })
        });
        let conn = AcpServerConnection::new(
            TestConnectionConfig {
                provider_factory: Some(provider_factory),
                data_root: data_root.path().to_path_buf(),
                ..Default::default()
            },
            openai,
        )
        .await;
        let ask = |method: &'static str, provider: &'static str| {
            send_custom(
                conn.cx(),
                method,
                serde_json::json!({ "providerId": provider }),
            )
        };
        const SUPPORTED_MODELS: &str = "_goose/unstable/providers/supported-models/list";
        const READINESS: &str = "_goose/unstable/providers/readiness/check";

        let supported = ask(SUPPORTED_MODELS, "claude-acp").await.unwrap();
        assert_eq!(supported["models"], serde_json::json!(["sonnet", "opus"]));
        let readiness = ask(READINESS, "claude-acp").await.unwrap();
        assert_eq!(readiness["ready"], serde_json::json!(true));

        send_custom(
            conn.cx(),
            "_goose/unstable/providers/inventory/refresh",
            serde_json::json!({ "providerIds": ["claude-acp"] }),
        )
        .await
        .unwrap();
        let list = send_custom(
            conn.cx(),
            "_goose/unstable/providers/list",
            serde_json::json!({ "providerIds": ["claude-acp"] }),
        )
        .await
        .unwrap();
        let listed: Vec<_> = list["entries"][0]["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|model| model["id"].as_str().unwrap())
            .collect();
        assert_eq!(listed, ["sonnet", "opus"]);

        let error = ask(SUPPORTED_MODELS, "codex-acp").await.unwrap_err();
        assert_eq!(error.code, agent_client_protocol::ErrorCode::AuthRequired);
        let readiness = ask(READINESS, "codex-acp").await.unwrap();
        assert_eq!(readiness["ready"], serde_json::json!(false));
        assert_eq!(
            readiness["error"],
            serde_json::json!("the agent is not signed in")
        );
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
#[cfg(feature = "tree-sitter")]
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
