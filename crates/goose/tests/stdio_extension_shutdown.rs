#![cfg(unix)]

use goose::action_required_manager::ActionRequiredManager;
use goose::agents::extension_runtime::spawn_stdio;
use goose::subprocess::stop_extension_processes;
use goose_test_support::mcp::McpFixtureServer;
use oi_kit_agent::extension::ExtensionResult;
use oi_kit_agent::mcp::client::{ConnectContext, McpClient};
use rmcp::ServiceExt;
use serial_test::serial;
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SERVER_ENV: &str = "GOOSE_STDIO_SHUTDOWN_TEST_SERVER";

/// Exits when its stdin closes.
const COOPERATIVE: &str = r#"
echo "leader $$" >> "$1"
trap 'echo TERM >> "$1"; exit 0' TERM
"$2"
echo exited >> "$1"
"#;

/// Ignores stdin EOF, as does the child it started; both exit on SIGTERM.
const IGNORES_EOF: &str = r#"
(trap 'echo child-TERM >> "$1"; exit 0' TERM; while :; do sleep 0.1; done) &
echo "child $!" >> "$1"
echo "leader $$" >> "$1"
trap 'echo TERM >> "$1"; exit 0' TERM
"$2"
while :; do sleep 0.1; done
"#;

/// Ignores stdin EOF and SIGTERM, as does the child it started.
const IGNORES_EOF_AND_SIGTERM: &str = r#"
trap '' TERM
(while :; do sleep 0.1; done) &
echo "child $!" >> "$1"
echo "leader $$" >> "$1"
"$2"
while :; do sleep 0.1; done
"#;

/// Starts a child, then answers the handshake with garbage and exits.
const FAILS_HANDSHAKE: &str = r#"
sleep 300 < /dev/null > /dev/null 2>&1 &
echo "child $!" >> "$1"
echo garbage
"#;

/// Exits when its stdin closes, leaving a child behind.
const LEAVES_CHILD: &str = r#"
sleep 300 &
echo "child $!" >> "$1"
exec "$2"
"#;

#[ctor::ctor]
unsafe fn maybe_run_server() {
    if std::env::var_os(SERVER_ENV).is_none() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        McpFixtureServer::new()
            .serve(rmcp::transport::stdio())
            .await
            .expect("serve")
            .waiting()
            .await
            .expect("wait");
    });
    std::process::exit(0);
}

async fn spawn_extension(script: &str, log: &Path) -> ExtensionResult<McpClient> {
    let mut command = tokio::process::Command::new("sh");
    command
        .arg("-c")
        .arg(script)
        .arg("sh")
        .arg(log)
        .arg(std::env::current_exe().expect("test binary"))
        .env(SERVER_ENV, "1");
    let ctx = ConnectContext {
        timeout: Duration::from_secs(30),
        client_name: "goose-test".to_string(),
        client_version: "0.0.0".to_string(),
        capabilities: Default::default(),
        working_dir: std::env::temp_dir(),
        docker_container: None,
        action_required: Arc::new(ActionRequiredManager::new()),
        tools_version: Arc::new(AtomicU64::new(0)),
        trace_context: None,
    };
    spawn_stdio(command, ctx).await
}

async fn start_extension(script: &str, log: &Path) -> McpClient {
    spawn_extension(script, log).await.expect("start extension")
}

/// Starts the extension, then exits the way goose does: the client drops,
/// the extension processes are stopped, and the runtime shuts down.
fn run_and_exit(script: &str) -> Vec<String> {
    exit_with(script, drop)
}

/// `before_stop` gets the client and returns whatever must outlive the stop.
fn exit_with<T>(script: &str, before_stop: impl FnOnce(McpClient) -> T) -> Vec<String> {
    let dir = tempfile::tempdir().expect("temp dir");
    let log = dir.path().join("log");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let kept = before_stop(start_extension(script, &log).await);
        stop_extension_processes().await;
        drop(kept);
    });
    drop(runtime);
    read_log(&log)
}

fn count(log: &[String], line: &str) -> usize {
    log.iter().filter(|logged| *logged == line).count()
}

fn read_log(log: &Path) -> Vec<String> {
    let log = std::fs::read_to_string(log).expect("read log");
    log.lines().map(str::to_string).collect()
}

fn pid(log: &[String], label: &str) -> u32 {
    log.iter()
        .find_map(|line| line.strip_prefix(label)?.trim().parse().ok())
        .unwrap_or_else(|| panic!("no {label} pid in {log:?}"))
}

fn assert_exits(pid: u32, within: Duration) {
    let deadline = Instant::now() + within;
    while process_is_running(pid) {
        if Instant::now() > deadline {
            unsafe {
                libc::killpg(libc::getpgid(pid as libc::pid_t), libc::SIGKILL);
            }
            panic!("process {pid} is still running");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn process_is_running(pid: u32) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&output.stdout);
    !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
}

#[test]
#[serial]
fn cooperative_extension_exits_on_eof_without_signals() {
    let log = run_and_exit(COOPERATIVE);
    assert_exits(pid(&log, "leader"), Duration::from_secs(1));
    assert_eq!(count(&log, "exited"), 1, "log: {log:?}");
    assert_eq!(count(&log, "TERM"), 0, "log: {log:?}");
}

#[test]
#[serial]
fn live_client_extension_gets_eof_on_exit() {
    let log = exit_with(COOPERATIVE, |client| client);
    assert_exits(pid(&log, "leader"), Duration::from_secs(1));
    assert_eq!(count(&log, "exited"), 1, "log: {log:?}");
    assert_eq!(count(&log, "TERM"), 0, "log: {log:?}");
}

#[test]
#[serial]
fn extension_ignoring_eof_and_its_child_get_one_sigterm() {
    let log = run_and_exit(IGNORES_EOF);
    assert_exits(pid(&log, "leader"), Duration::from_secs(1));
    assert_exits(pid(&log, "child"), Duration::from_secs(1));
    assert_eq!(count(&log, "TERM"), 1, "log: {log:?}");
    assert_eq!(count(&log, "child-TERM"), 1, "log: {log:?}");
}

#[test]
#[serial]
fn extension_ignoring_sigterm_and_its_child_are_killed() {
    let log = run_and_exit(IGNORES_EOF_AND_SIGTERM);
    assert_exits(pid(&log, "leader"), Duration::from_secs(1));
    assert_exits(pid(&log, "child"), Duration::from_secs(1));
}

#[test]
#[serial]
fn child_of_extension_is_stopped_on_exit() {
    let log = run_and_exit(LEAVES_CHILD);
    assert_exits(pid(&log, "child"), Duration::from_secs(1));
}

#[test]
#[serial]
fn child_of_removed_extension_is_stopped() {
    let dir = tempfile::tempdir().expect("temp dir");
    let log = dir.path().join("log");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        drop(start_extension(LEAVES_CHILD, &log).await);
        let child = pid(&read_log(&log), "child");
        tokio::task::spawn_blocking(move || assert_exits(child, Duration::from_secs(15)))
            .await
            .expect("child check");
    });
}

#[test]
#[serial]
fn child_of_extension_that_failed_to_start_is_stopped() {
    let dir = tempfile::tempdir().expect("temp dir");
    let log = dir.path().join("log");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        assert!(spawn_extension(FAILS_HANDSHAKE, &log).await.is_err());
        stop_extension_processes().await;
    });
    drop(runtime);
    assert_exits(pid(&read_log(&log), "child"), Duration::from_secs(1));
}
