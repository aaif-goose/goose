#[cfg(unix)]
#[test]
fn configured_command_exec_preserves_sigint_handling() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let root = tempfile::tempdir().unwrap();
    let config_dir = root.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();

    let script = r#"trap 'kill "$pid" 2>/dev/null || true; printf caught > "$1"; exit 0' INT
sleep 30 &
pid=$!
printf ready > "$2"
wait "$pid""#;

    let config = serde_yaml::to_string(&serde_json::json!({
        "commands": {
            "trap-int": {
                "cmd": "/bin/sh",
                "args": ["-c", script, "trap-int"]
            }
        }
    }))
    .unwrap();
    std::fs::write(config_dir.join("config.yaml"), config).unwrap();

    let result_file = root.path().join("result.txt");
    let ready_file = root.path().join("ready.txt");

    let mut child = Command::new(env!("CARGO_BIN_EXE_goose"))
        .args(["trap-int"])
        .arg(&result_file)
        .arg(&ready_file)
        .env("GOOSE_PATH_ROOT", root.path())
        .env("GOOSE_DISABLE_KEYRING", "1")
        .env_remove("GOOSE_ADDITIONAL_CONFIG_FILES")
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready_file.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("configured command exited before ready: {status:?}");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("configured command did not become ready in time");
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    // Sending SIGINT directly to the launched PID verifies goose exec'd into the target process.
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
    assert_eq!(rc, 0, "failed to send SIGINT to configured command");

    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "expected SIGINT-trapping command to exit 0, got {status:?}"
    );
    assert_eq!(std::fs::read_to_string(&result_file).unwrap(), "caught");
}

#[cfg(unix)]
#[test]
fn configured_command_exec_fallback_passes_expanded_search_path() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let root = tempfile::tempdir().unwrap();
    let config_dir = root.path().join("config");
    let tools_dir = root.path().join("tools");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&tools_dir).unwrap();

    let runtime_name = "goose-configured-exec-test-runtime";
    let runtime_path = tools_dir.join(runtime_name);
    std::fs::write(&runtime_path, "#!/bin/sh\nexit \"$1\"\n").unwrap();
    std::fs::set_permissions(&runtime_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let launcher_name = "goose-configured-exec-test-launcher";
    let launcher_path = tools_dir.join(launcher_name);
    std::fs::write(
        &launcher_path,
        format!("#!/bin/sh\nexec {runtime_name} \"$1\"\n"),
    )
    .unwrap();
    std::fs::set_permissions(&launcher_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let config = serde_yaml::to_string(&serde_json::json!({
        "commands": {
            "fallback-tool": {
                "cmd": launcher_name
            }
        }
    }))
    .unwrap();
    std::fs::write(config_dir.join("config.yaml"), config).unwrap();

    let search_paths = serde_json::to_string(&[&tools_dir]).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_goose"))
        .args(["fallback-tool", "42"])
        .env("PATH", "/usr/bin:/bin")
        .env("GOOSE_SEARCH_PATHS", search_paths)
        .env("GOOSE_PATH_ROOT", root.path())
        .env("GOOSE_DISABLE_KEYRING", "1")
        .env_remove("GOOSE_ADDITIONAL_CONFIG_FILES")
        .status()
        .unwrap();

    assert_eq!(status.code(), Some(42));
}
