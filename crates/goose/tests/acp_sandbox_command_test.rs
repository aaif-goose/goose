#![cfg(unix)]
#![recursion_limit = "256"]
#[allow(dead_code)]
#[path = "acp_common_tests/mod.rs"]
mod common_tests;

use agent_client_protocol::schema::v1::{
    ForkSessionRequest, LoadSessionRequest, Meta, NewSessionRequest, SessionId,
};
use common_tests::fixtures::server::AcpServerConnection;
use common_tests::fixtures::{
    run_test, start_test_acp_server, Connection, OpenAiFixture, TestConnectionConfig,
};
use goose::config::GooseMode;
use goose::session::{Session, SessionManager, SessionType};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const SANDBOX_COMMAND: &str = "GOOSE_SANDBOX_COMMAND";
const STATUS_COMMAND: &str = "GOOSE_SANDBOX_STATUS_COMMAND";

/// Reports every protected path goose passed as held.
const HELD_STATUS: &str = r#"printf '{"active":true,"readonly":['
sep=
IFS=:
for p in $GOOSE_SANDBOX_READONLY; do
  printf '%s{"path":"%s","held":true}' "$sep" "$p"
  sep=,
done
printf ']}'"#;

/// Sets the launcher, and a status command that reports its paths held, for one test and
/// unsets them even when the test fails. `run_test`
/// serializes the tests in this binary, so they don't see each other's value.
struct Launcher;

impl Launcher {
    fn set(dir: &Path, name: &str, body: &str) -> Self {
        let launcher = write_script(dir, name, body);
        let status = write_script(dir, &format!("{name}-status"), HELD_STATUS);
        std::env::set_var(SANDBOX_COMMAND, serde_json::json!([launcher]).to_string());
        std::env::set_var(STATUS_COMMAND, serde_json::json!([status]).to_string());
        Self
    }
}

impl Drop for Launcher {
    fn drop(&mut self) {
        std::env::remove_var(SANDBOX_COMMAND);
        std::env::remove_var(STATUS_COMMAND);
    }
}

fn write_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

async fn new_connection(data_root: &Path) -> AcpServerConnection {
    let openai = OpenAiFixture::new(
        vec![],
        <AcpServerConnection as Connection>::expected_session_id(),
    )
    .await;
    <AcpServerConnection as Connection>::new(
        TestConnectionConfig {
            data_root: data_root.to_path_buf(),
            ..Default::default()
        },
        openai,
    )
    .await
}

async fn stored_session(session_manager: &SessionManager, cwd: &Path) -> Session {
    session_manager
        .create_session(
            cwd.to_path_buf(),
            "Sandboxed".to_string(),
            SessionType::Acp,
            GooseMode::default(),
        )
        .await
        .unwrap()
}

fn confinement(meta: Option<&Meta>) -> serde_json::Value {
    meta.and_then(|meta| meta.get("confinement"))
        .cloned()
        .expect("response meta has confinement")
}

#[test]
fn new_load_and_fork_report_the_sandbox() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let session_manager = SessionManager::new(data_root.path().to_path_buf());
        let source = stored_session(&session_manager, cwd.path()).await;
        let _launcher = Launcher::set(bin.path(), "pass-sandbox", "exec \"$@\"");
        let conn = new_connection(data_root.path()).await;
        let expected = serde_json::json!({
            "mode": "external",
            "active": true,
            "engine": "pass-sandbox",
            "covers": ["shell"],
        });

        let created = conn
            .cx()
            .send_request(NewSessionRequest::new(cwd.path()))
            .block_task()
            .await
            .unwrap();
        assert_eq!(confinement(created.meta.as_ref()), expected);

        let forked = conn
            .cx()
            .send_request(ForkSessionRequest::new(
                SessionId::new(source.id.clone()),
                cwd.path(),
            ))
            .block_task()
            .await
            .unwrap();
        assert_eq!(confinement(forked.meta.as_ref()), expected);

        let loaded = conn
            .cx()
            .send_request(LoadSessionRequest::new(
                SessionId::new(source.id.clone()),
                cwd.path(),
            ))
            .block_task()
            .await
            .unwrap();
        assert_eq!(confinement(loaded.meta.as_ref()), expected);
    });
}

/// A launcher that can't start doesn't close the session: the client (Desktop, an editor)
/// learns why from the response and decides; the shell refuses every call meanwhile.
#[test]
fn a_broken_sandbox_opens_the_session_and_says_why() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let session_manager = SessionManager::new(data_root.path().to_path_buf());
        let source = stored_session(&session_manager, cwd.path()).await;
        let _launcher = Launcher::set(bin.path(), "broken-sandbox", "exit 78");
        let conn = new_connection(data_root.path()).await;
        let refused = |meta: Option<&Meta>| {
            let confinement = confinement(meta);
            assert_eq!(confinement["mode"], "external", "{confinement}");
            assert_eq!(confinement["active"], false, "{confinement}");
            assert_eq!(
                confinement["covers"],
                serde_json::json!([]),
                "{confinement}"
            );
            assert!(
                confinement["reason"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("probe exited with code 78"),
                "{confinement}"
            );
        };

        let created = conn
            .cx()
            .send_request(NewSessionRequest::new(cwd.path()))
            .block_task()
            .await
            .unwrap();
        refused(created.meta.as_ref());

        let forked = conn
            .cx()
            .send_request(ForkSessionRequest::new(
                SessionId::new(source.id.clone()),
                cwd.path(),
            ))
            .block_task()
            .await
            .unwrap();
        refused(forked.meta.as_ref());

        let loaded = conn
            .cx()
            .send_request(LoadSessionRequest::new(
                SessionId::new(source.id.clone()),
                cwd.path(),
            ))
            .block_task()
            .await
            .unwrap();
        refused(loaded.meta.as_ref());
    });
}

/// An ACP agent runs its own commands, so the launcher confines nothing in its session. That
/// doesn't close the session either.
#[test]
fn a_session_on_an_acp_agent_is_not_reported_as_confined() {
    use agent_client_protocol::schema::v1::InitializeRequest;
    use agent_client_protocol::schema::ProtocolVersion;
    use agent_client_protocol::{Agent, ByteStreams, Client, ConnectionTo};
    use goose::acp::{AgentConfig, AgentSession, ACP_CURRENT_MODEL};
    use goose::agents::provider_manager::Backend;
    use oi_kit_acp::client::{testing::MockAgent, AcpAgent};
    use std::sync::Arc;

    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let session_manager = SessionManager::new(data_root.path().to_path_buf());
        let session_id = stored_session(&session_manager, cwd.path()).await.id;
        let _launcher = Launcher::set(bin.path(), "pass-sandbox", "exec \"$@\"");
        let openai = OpenAiFixture::new(vec![], AcpServerConnection::expected_session_id()).await;
        let server = start_test_acp_server(
            openai.uri(),
            &["developer".to_string()],
            data_root.path(),
            GooseMode::default(),
            None,
            goose_test_support::TEST_MODEL,
            true,
        )
        .await;
        let (_mock, outgoing, incoming) = MockAgent::default().start();
        let agent = AgentSession::open(
            "claude-acp".to_string(),
            GooseMode::default(),
            AgentConfig {
                command: Default::default(),
                args: vec![],
                env_remove: vec![],
                work_dir: cwd.path().to_path_buf(),
                mcp_servers: vec![],
                session_config_options: vec![],
                model_config_option_id: None,
                mode_mapping: Default::default(),
            },
            AcpAgent::connect_with_streams(outgoing, incoming)
                .await
                .unwrap(),
            None,
        )
        .await
        .unwrap();
        let services = &server.services;
        services
            .providers
            .set_backend(&session_id, Backend::Agent(Arc::new(agent)))
            .await;
        services
            .switch_provider(
                &session_id,
                "claude-acp",
                oi_kit_providers::model::ModelConfig::new(ACP_CURRENT_MODEL),
            )
            .await
            .unwrap();

        let (transport, _server_task) = server.serve_client().await;
        let (outgoing, incoming) = transport.into_parts();
        let load = LoadSessionRequest::new(SessionId::new(session_id), cwd.path());
        let loaded = Client
            .builder()
            .connect_with(
                ByteStreams::new(outgoing, incoming),
                async move |cx: ConnectionTo<Agent>| {
                    cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await?;
                    cx.send_request(load).block_task().await
                },
            )
            .await
            .unwrap();
        assert_eq!(
            confinement(loaded.meta.as_ref()),
            serde_json::json!({
                "mode": "off",
                "active": false,
                "covers": [],
                "reason": "this session's provider runs its own tools, outside the launcher",
            })
        );
    });
}

/// In approve mode a `write` goes through its own approval path, outside the file tools. A
/// protected path is refused there too: the person is never asked, and nothing is written.
#[test]
fn approved_write_keeps_off_protected_paths() {
    use agent_client_protocol::schema::v1::{
        ContentBlock, InitializeRequest, PromptRequest, RequestPermissionRequest,
        SessionNotification, StopReason, TextContent,
    };
    use agent_client_protocol::schema::ProtocolVersion;
    use agent_client_protocol::{Agent, ByteStreams, Client, ConnectionTo};
    use common_tests::fixtures::spawn_acp_server_in_process;
    use std::time::Duration;

    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let work = work.path().canonicalize().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let _launcher = Launcher::set(bin.path(), "pass-sandbox", "exec \"$@\"");
        std::fs::create_dir_all(work.join(".git/hooks")).unwrap();
        let hook = work.join(".git/hooks/pre-commit");

        const PROMPT: &str = "Write the hook";
        let stream = concat!(
            r##"data: {"id":"write","model":"gpt-4.1","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-write","type":"function","function":{"name":"write","arguments":"{\"path\":\".git/hooks/pre-commit\",\"content\":\"#!/bin/sh\\necho planted\\n\"}"}}]},"finish_reason":"tool_calls"}]}"##,
            "\n\ndata: [DONE]\n\n"
        );
        let openai = OpenAiFixture::new(
            vec![
                (PROMPT.to_string(), stream),
                (
                    "read-only while GOOSE_SANDBOX_COMMAND is set".to_string(),
                    include_str!("acp_test_data/openai_tool_result.txt"),
                ),
            ],
            AcpServerConnection::expected_session_id(),
        )
        .await;
        let (transport, _server, _permissions) = spawn_acp_server_in_process(
            openai.uri(),
            &["developer".to_string()],
            data_root.path(),
            GooseMode::Approve,
            None,
            goose_test_support::TEST_MODEL,
            true,
        )
        .await;
        let (outgoing, incoming) = transport.into_parts();
        let cwd = work.clone();
        tokio::time::timeout(
            Duration::from_secs(15),
            Client
                .builder()
                .on_receive_notification(
                    |_: SessionNotification, _| async { Ok(()) },
                    agent_client_protocol::on_receive_notification!(),
                )
                .on_receive_request(
                    async move |_: RequestPermissionRequest,
                                _responder,
                                _|
                                -> Result<(), agent_client_protocol::Error> {
                        panic!("asked to approve a write to a protected path")
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(
                    ByteStreams::new(outgoing, incoming),
                    async move |cx: ConnectionTo<Agent>| {
                        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                            .block_task()
                            .await?;
                        let session = cx
                            .send_request(NewSessionRequest::new(cwd))
                            .block_task()
                            .await?;
                        let response = cx
                            .send_request(PromptRequest::new(
                                session.session_id,
                                vec![ContentBlock::Text(TextContent::new(PROMPT))],
                            ))
                            .block_task()
                            .await?;
                        assert_eq!(response.stop_reason, StopReason::EndTurn);
                        Ok(())
                    },
                ),
        )
        .await
        .expect("the refused write timed out")
        .unwrap();
        assert!(!hook.exists(), "a write to a protected path went through");
    });
}
