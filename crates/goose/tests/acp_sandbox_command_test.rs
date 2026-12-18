#![cfg(unix)]
#![recursion_limit = "256"]
#[allow(dead_code)]
#[path = "acp_common_tests/mod.rs"]
mod common_tests;

use agent_client_protocol::schema::v1::{
    ForkSessionRequest, LoadSessionRequest, Meta, NewSessionRequest, SessionId,
};
use common_tests::fixtures::server::AcpServerConnection;
use common_tests::fixtures::{run_test, Connection, OpenAiFixture, TestConnectionConfig};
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
