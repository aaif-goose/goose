//! A headless `goose run` whose sandbox launcher is not ready exits nonzero before the agent
//! starts, answers in the requested output format, and on resume checks the saved session's
//! working directory rather than the one goose was started from.
//!
//! No provider is configured: a run that got past the check would fail differently.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use goose::config::GooseMode;
use goose::session::{SessionManager, SessionType};

const REFUSAL_DEADLINE: Duration = Duration::from_secs(30);

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    broken: PathBuf,
    ready: PathBuf,
    launcher: String,
    /// Reports every protected path as held, so only the launcher decides.
    status: String,
}

const HELD_STATUS: &str = r#"#!/bin/sh
printf '{"active":true,"readonly":['
sep=
IFS=:
for p in $GOOSE_SANDBOX_READONLY; do
  printf '%s{"path":"%s","held":true}' "$sep" "$p"
  sep=,
done
printf ']}'
"#;

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let broken = root.join("broken");
        let ready = root.join("ready");
        for path in [&broken, &ready, &root.join("home")] {
            std::fs::create_dir_all(path).unwrap();
        }
        let launcher = root.join("launcher");
        std::fs::write(
            &launcher,
            format!(
                "#!/bin/sh\nif [ \"$(pwd -P)\" = '{}' ]; then\n  echo \"launcher not ready in $(pwd -P)\" >&2\n  exit 78\nfi\nexec \"$@\"\n",
                broken.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        let status = root.join("status");
        std::fs::write(&status, HELD_STATUS).unwrap();
        std::fs::set_permissions(&status, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            launcher: launcher.display().to_string(),
            status: status.display().to_string(),
            _dir: dir,
            root,
            broken,
            ready,
        }
    }

    fn sessions(&self) -> SessionManager {
        SessionManager::new(self.root.join("goose-root/data"))
    }

    /// A run that gets past the check goes on to look for a provider, which can take a while;
    /// the refusal itself is immediate, so anything slower is a failure.
    fn goose(&self, cwd: &Path, args: &[&str]) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_goose"))
            .args(args)
            .current_dir(cwd)
            .env("HOME", self.root.join("home"))
            .env("GOOSE_PATH_ROOT", self.root.join("goose-root"))
            .env("GOOSE_DISABLE_KEYRING", "1")
            .env(
                "GOOSE_SANDBOX_COMMAND",
                serde_json::to_string(&[&self.launcher]).unwrap(),
            )
            .env(
                "GOOSE_SANDBOX_STATUS_COMMAND",
                serde_json::to_string(&[&self.status]).unwrap(),
            )
            .env_remove("GOOSE_ADDITIONAL_CONFIG_FILES")
            .env_remove("GOOSE_PROVIDER")
            .env_remove("GOOSE_MODEL")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run goose");
        let deadline = Instant::now() + REFUSAL_DEADLINE;
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                child.kill().unwrap();
                let output = child.wait_with_output().unwrap();
                panic!("goose {args:?} was not refused within {REFUSAL_DEADLINE:?}: {output:?}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        child.wait_with_output().unwrap()
    }
}

fn refusal_reason(json: &serde_json::Value) -> String {
    let confinement = &json["metadata"]["confinement"];
    assert_eq!(json["metadata"]["status"], "error", "{json}");
    assert_eq!(confinement["active"], false, "{json}");
    confinement["reason"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[tokio::test]
async fn fresh_headless_run_exits_before_starting_in_every_format() {
    let fx = Fixture::new();
    let not_ready = format!("launcher not ready in {}", fx.broken.display());

    let out = fx.goose(&fx.broken, &["run", "-t", "hi", "--output-format", "json"]);
    assert!(!out.status.success(), "{out:?}");
    let json: serde_json::Value = serde_json::from_str(stdout(&out).trim())
        .unwrap_or_else(|e| panic!("json output: {e}: {out:?}"));
    assert!(refusal_reason(&json).contains(&not_ready), "{json}");

    let out = fx.goose(
        &fx.broken,
        &["run", "-t", "hi", "--output-format", "stream-json"],
    );
    assert!(!out.status.success(), "{out:?}");
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "one error event and nothing else: {text}");
    let event: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(event["type"], "error", "{event}");
    assert!(
        event["error"].as_str().unwrap().contains(&not_ready),
        "{event}"
    );

    let out = fx.goose(&fx.broken, &["run", "-t", "hi"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(stdout(&out).contains(&not_ready), "{out:?}");

    // Refused before a session was stored.
    assert!(fx.sessions().list_sessions().await.unwrap().is_empty());
}

#[tokio::test]
async fn plugin_directories_are_checked_before_a_session_is_stored() {
    let mut fx = Fixture::new();
    // `.agents` is protected as a whole; a plugin linked from elsewhere is a path of its own.
    let outside = fx.root.join("elsewhere/unheld-plugin");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(fx.ready.join(".agents/plugins")).unwrap();
    std::os::unix::fs::symlink(&outside, fx.ready.join(".agents/plugins/unheld-plugin")).unwrap();
    let status = fx.root.join("status-without-plugin");
    std::fs::write(
        &status,
        HELD_STATUS.replace(
            r#"printf '%s{"path":"%s","held":true}' "$sep" "$p""#,
            r#"case "$p" in */unheld-plugin) h=false ;; *) h=true ;; esac
  printf '%s{"path":"%s","held":%s}' "$sep" "$p" "$h""#,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&status, std::fs::Permissions::from_mode(0o755)).unwrap();
    fx.status = status.display().to_string();

    let out = fx.goose(&fx.ready, &["run", "-t", "hi", "--output-format", "json"]);
    assert!(!out.status.success(), "{out:?}");
    let json: serde_json::Value = serde_json::from_str(stdout(&out).trim())
        .unwrap_or_else(|e| panic!("json output: {e}: {out:?}"));
    assert!(refusal_reason(&json).contains("unheld-plugin"), "{json}");
    assert!(fx.sessions().list_sessions().await.unwrap().is_empty());
}

#[tokio::test]
async fn resume_checks_the_saved_sessions_directory() {
    let fx = Fixture::new();
    let saved = fx
        .sessions()
        .create_session(
            fx.broken.clone(),
            "saved".to_string(),
            SessionType::User,
            GooseMode::default(),
        )
        .await
        .unwrap();

    // Started from a directory where the launcher works, resuming a session saved where it
    // doesn't: the check runs in the saved directory.
    let out = fx.goose(
        &fx.ready,
        &[
            "run",
            "--resume",
            "--session-id",
            &saved.id,
            "-t",
            "hi",
            "--output-format",
            "json",
        ],
    );
    assert!(!out.status.success(), "{out:?}");
    let json: serde_json::Value = serde_json::from_str(stdout(&out).trim())
        .unwrap_or_else(|e| panic!("json output: {e}: {out:?}"));
    let reason = refusal_reason(&json);
    assert!(
        reason.contains(&format!("launcher not ready in {}", fx.broken.display())),
        "{json}"
    );

    // Nothing was added to the saved session.
    let after = fx.sessions().get_session(&saved.id, true).await.unwrap();
    assert_eq!(after.message_count, 0, "{after:?}");
}
