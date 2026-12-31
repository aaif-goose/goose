use anyhow::{anyhow, Result};
use console::measure_text_width;
use goose::config::search_path::SearchPaths;
use goose::config::ConfiguredCommand;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

pub struct ResolvedCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub env: BTreeMap<String, String>,
}

pub fn resolve_configured_command(
    command: &ConfiguredCommand,
    goose_exe: &Path,
    trailing_args: &[OsString],
) -> ResolvedCommand {
    let goose_path = goose_exe.to_string_lossy();
    let expand = |value: &str| value.replace("${goose}", &goose_path);
    let program = match &command.cmd {
        Some(cmd) => OsString::from(expand(cmd)),
        None => goose_exe.as_os_str().to_os_string(),
    };
    let args = command
        .args
        .iter()
        .map(|arg| OsString::from(expand(arg)))
        .chain(trailing_args.iter().cloned())
        .collect();
    let env = command
        .env
        .iter()
        .map(|(key, value)| (key.clone(), expand(value)))
        .collect();

    ResolvedCommand { program, args, env }
}

pub fn format_configured_commands_help(
    commands: &BTreeMap<String, ConfiguredCommand>,
) -> Option<String> {
    let width = commands.keys().map(|name| measure_text_width(name)).max()?;
    let mut help = String::from("Configured commands:");

    for (name, command) in commands {
        help.push_str("\n  ");
        help.push_str(name);
        if let Some(description) = command
            .description
            .as_deref()
            .map(str::trim)
            .filter(|description| !description.is_empty())
        {
            help.push_str(&" ".repeat(width - measure_text_width(name) + 2));
            help.push_str(description);
        }
    }
    Some(help)
}

pub fn exit_code_from_status(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    1
}

#[cfg(unix)]
pub fn run_configured_command(
    name: &str,
    command: &ConfiguredCommand,
    trailing_args: &[OsString],
) -> Result<ExitStatus> {
    exec_configured_command_with_exe(name, command, &std::env::current_exe()?, trailing_args)
}

#[cfg(not(unix))]
pub fn run_configured_command(
    name: &str,
    command: &ConfiguredCommand,
    trailing_args: &[OsString],
) -> Result<ExitStatus> {
    run_configured_command_with_exe(name, command, &std::env::current_exe()?, trailing_args)
}

fn has_path_override(env: &BTreeMap<String, String>) -> bool {
    env.keys().any(|key| {
        if cfg!(windows) {
            key.eq_ignore_ascii_case("PATH")
        } else {
            key == "PATH"
        }
    })
}

fn build_command(
    program: &OsStr,
    args: &[OsString],
    env: &BTreeMap<String, String>,
    fallback_path: Option<&OsStr>,
) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args);
    if let Some(path) = fallback_path {
        if !has_path_override(env) {
            cmd.env("PATH", path);
        }
    }
    cmd.envs(env)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    cmd
}

fn is_bare_command_name(program: &OsStr) -> bool {
    let path = Path::new(program);
    let mut components = path.components();
    matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
        && !program
            .to_string_lossy()
            .chars()
            .any(std::path::is_separator)
}

fn resolve_search_path_fallback(
    command: &ConfiguredCommand,
    resolved: &ResolvedCommand,
) -> Option<(PathBuf, Option<OsString>)> {
    if command.cmd.is_none() || !is_bare_command_name(&resolved.program) {
        return None;
    }
    let found = SearchPaths::builder()
        .with_npm()
        .resolve(&resolved.program)
        .ok()?;
    if found.as_os_str() == resolved.program {
        return None;
    }
    let fallback_path = if has_path_override(&resolved.env) {
        None
    } else {
        SearchPaths::builder().with_npm().path().ok()
    };
    Some((found, fallback_path))
}

fn format_launch_error(
    name: &str,
    command: &ConfiguredCommand,
    program: &OsStr,
    error: io::Error,
) -> anyhow::Error {
    let program = program.to_string_lossy();
    if error.kind() == io::ErrorKind::NotFound {
        if let Some(install) = command
            .install
            .as_deref()
            .map(str::trim)
            .filter(|install| !install.is_empty())
        {
            anyhow!("`{program}` not found.\nInstall with: {install}")
        } else {
            anyhow!("`{program}` not found.")
        }
    } else {
        anyhow!("Failed to run configured command {name:?} (`{program}`): {error}")
    }
}

#[cfg(unix)]
fn exec_configured_command_with_exe(
    name: &str,
    command: &ConfiguredCommand,
    goose_exe: &Path,
    trailing_args: &[OsString],
) -> Result<ExitStatus> {
    use std::os::unix::process::CommandExt;

    let resolved = resolve_configured_command(command, goose_exe, trailing_args);
    let error = build_command(&resolved.program, &resolved.args, &resolved.env, None).exec();
    let error = if error.kind() == io::ErrorKind::NotFound {
        // Fall back to SearchPaths so npm-global bins and their runtimes resolve.
        match resolve_search_path_fallback(command, &resolved) {
            Some((found, fallback_path)) => build_command(
                found.as_os_str(),
                &resolved.args,
                &resolved.env,
                fallback_path.as_deref(),
            )
            .exec(),
            None => error,
        }
    } else {
        error
    };
    Err(format_launch_error(name, command, &resolved.program, error))
}

#[cfg(any(not(unix), test))]
fn run_configured_command_with_exe(
    name: &str,
    command: &ConfiguredCommand,
    goose_exe: &Path,
    trailing_args: &[OsString],
) -> Result<ExitStatus> {
    let resolved = resolve_configured_command(command, goose_exe, trailing_args);

    let status =
        match build_command(&resolved.program, &resolved.args, &resolved.env, None).status() {
            Ok(status) => Ok(status),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Fall back to SearchPaths so npm-global bins and Windows `.cmd` wrappers resolve.
                match resolve_search_path_fallback(command, &resolved) {
                    Some((found, fallback_path)) => build_command(
                        found.as_os_str(),
                        &resolved.args,
                        &resolved.env,
                        fallback_path.as_deref(),
                    )
                    .status(),
                    None => Err(error),
                }
            }
            Err(error) => Err(error),
        };

    status.map_err(|error| format_launch_error(name, command, &resolved.program, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_goose_in_program_args_and_env() {
        let goose_exe = Path::new("some path/goose");
        let command = ConfiguredCommand {
            cmd: Some("${goose}/${goose}".into()),
            args: vec![
                "--agent-command".into(),
                "${goose} acp".into(),
                "${goose}:${goose}".into(),
            ],
            env: BTreeMap::from([("AGENT".into(), "${goose} ${goose}".into())]),
            ..Default::default()
        };
        let resolved = resolve_configured_command(&command, goose_exe, &[]);

        assert_eq!(resolved.program, "some path/goose/some path/goose");
        assert_eq!(
            resolved.args,
            [
                "--agent-command",
                "some path/goose acp",
                "some path/goose:some path/goose"
            ]
        );
        assert_eq!(resolved.env["AGENT"], "some path/goose some path/goose");
    }

    #[test]
    fn defaults_to_goose_and_preserves_trailing_args() {
        let goose_exe = Path::new("some path/goose");
        let command = ConfiguredCommand {
            args: vec!["run".into(), "--recipe".into(), "review.yaml".into()],
            ..Default::default()
        };
        let trailing_args =
            ["--help", "--port", "8000", "${goose}", "two words", ""].map(OsString::from);
        let resolved = resolve_configured_command(&command, goose_exe, &trailing_args);

        assert_eq!(resolved.program, goose_exe.as_os_str());
        assert_eq!(resolved.args[..3], ["run", "--recipe", "review.yaml"]);
        assert_eq!(resolved.args[3..], trailing_args);
        assert!(resolved.env.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn preserves_non_unicode_executable_and_trailing_arg() {
        use std::os::unix::ffi::OsStringExt;

        let goose_exe = OsString::from_vec(b"/path/goose-\xff".to_vec());
        let trailing_args = [OsString::from_vec(b"arg-\xff".to_vec())];
        let resolved = resolve_configured_command(
            &ConfiguredCommand::default(),
            Path::new(&goose_exe),
            &trailing_args,
        );

        assert_eq!(resolved.program, goose_exe);
        assert_eq!(resolved.args, trailing_args);
    }

    #[test]
    fn formats_help_in_alphabetical_order_with_aligned_descriptions() {
        assert_eq!(format_configured_commands_help(&BTreeMap::new()), None);

        let commands = BTreeMap::from([
            (
                "web".into(),
                ConfiguredCommand {
                    description: Some(" Browser UI ".into()),
                    ..Default::default()
                },
            ),
            ("discord".into(), ConfiguredCommand::default()),
            (
                "review".into(),
                ConfiguredCommand {
                    description: Some("Review code".into()),
                    ..Default::default()
                },
            ),
            (
                "jupyter".into(),
                ConfiguredCommand {
                    description: Some("  ".into()),
                    ..Default::default()
                },
            ),
        ]);

        assert_eq!(
            format_configured_commands_help(&commands).as_deref(),
            Some("Configured commands:\n  discord\n  jupyter\n  review   Review code\n  web      Browser UI")
        );
    }

    #[test]
    fn missing_binary_error_includes_optional_install_hint() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-configured-command");
        let program = missing.to_string_lossy();
        for install in [None, Some("  "), Some(" install-client ")] {
            let command = ConfiguredCommand {
                cmd: Some(program.to_string()),
                install: install.map(str::to_owned),
                ..Default::default()
            };
            let error = run_configured_command_with_exe("web", &command, Path::new("goose"), &[])
                .unwrap_err();
            let expected = match install {
                Some(" install-client ") => {
                    format!("`{program}` not found.\nInstall with: install-client")
                }
                _ => format!("`{program}` not found."),
            };
            assert_eq!(error.to_string(), expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn runs_child_with_expanded_arguments_and_environment() {
        let command = ConfiguredCommand {
            cmd: Some("/bin/sh".into()),
            args: vec![
                "-c".into(),
                r#"test "$1" = "/some path/goose acp" &&
test "$AGENT" = "/some path/goose" &&
test "$2" = "--help" &&
test "$3" = "--port" &&
test "$4" = "8000" || exit 1
exit "$5""#
                    .into(),
                "configured-command".into(),
                "${goose} acp".into(),
            ],
            env: BTreeMap::from([("AGENT".into(), "${goose}".into())]),
            ..Default::default()
        };
        for code in [0, 42] {
            let trailing_args = [
                OsString::from("--help"),
                OsString::from("--port"),
                OsString::from("8000"),
                OsString::from(code.to_string()),
            ];
            let status = run_configured_command_with_exe(
                "web",
                &command,
                Path::new("/some path/goose"),
                &trailing_args,
            )
            .unwrap();
            assert_eq!(exit_code_from_status(status), code);
        }
    }

    #[test]
    fn distinguishes_bare_command_names_from_explicit_paths() {
        assert!(is_bare_command_name(OsStr::new("acp2web")));
        for explicit in [
            "./review",
            "../review",
            "bin/review",
            "/usr/local/bin/review",
            "review/",
        ] {
            assert!(
                !is_bare_command_name(OsStr::new(explicit)),
                "{explicit} should be treated as an explicit path"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn resolves_bare_command_from_search_paths_fallback() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let runtime_name = "goose-configured-search-path-test-runtime";
        let runtime_path = dir.path().join(runtime_name);
        std::fs::write(&runtime_path, "#!/bin/sh\nexit \"$1\"\n").unwrap();
        std::fs::set_permissions(&runtime_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let script_name = "goose-configured-search-path-test-client";
        let script_path = dir.path().join(script_name);
        std::fs::write(
            &script_path,
            format!("#!/bin/sh\nexec {runtime_name} \"$1\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let search_paths = serde_json::to_string(&[dir.path()]).unwrap();
        let _guard = env_lock::lock_env([
            ("PATH", Some("/usr/bin:/bin")),
            ("GOOSE_SEARCH_PATHS", Some(search_paths.as_str())),
        ]);

        let command = ConfiguredCommand {
            cmd: Some(script_name.into()),
            ..Default::default()
        };
        let status = run_configured_command_with_exe(
            "web",
            &command,
            Path::new("goose"),
            &[OsString::from("42")],
        )
        .unwrap();
        assert_eq!(exit_code_from_status(status), 42);

        let override_dir = tempfile::tempdir().unwrap();
        let override_runtime = override_dir.path().join(runtime_name);
        std::fs::write(&override_runtime, "#!/bin/sh\nexit 23\n").unwrap();
        std::fs::set_permissions(&override_runtime, std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let override_path = format!("{}:/usr/bin:/bin", override_dir.path().display());

        let with_path_override = ConfiguredCommand {
            cmd: Some(script_name.into()),
            env: BTreeMap::from([("PATH".into(), override_path)]),
            ..Default::default()
        };
        let status = run_configured_command_with_exe(
            "web",
            &with_path_override,
            Path::new("goose"),
            &[OsString::from("42")],
        )
        .unwrap();
        assert_eq!(exit_code_from_status(status), 23);

        let relative_cmd = format!("./{script_name}");
        let explicit = ConfiguredCommand {
            cmd: Some(relative_cmd.clone()),
            ..Default::default()
        };
        let error =
            run_configured_command_with_exe("web", &explicit, Path::new("goose"), &[]).unwrap_err();
        assert_eq!(error.to_string(), format!("`{relative_cmd}` not found."));
    }

    #[cfg(unix)]
    #[test]
    fn maps_signal_to_exit_code() {
        use std::os::unix::process::ExitStatusExt;

        assert_eq!(exit_code_from_status(ExitStatus::from_raw(15)), 143);
    }

    #[cfg(windows)]
    #[test]
    fn propagates_child_exit_codes() {
        let command = ConfiguredCommand {
            cmd: Some("cmd.exe".into()),
            args: vec!["/C".into(), "exit".into(), "/b".into()],
            ..Default::default()
        };
        for code in [0, 42] {
            let status = run_configured_command_with_exe(
                "web",
                &command,
                Path::new("goose.exe"),
                &[OsString::from(code.to_string())],
            )
            .unwrap();
            assert_eq!(exit_code_from_status(status), code);
        }
    }

    #[cfg(windows)]
    #[test]
    fn resolves_bare_cmd_wrapper_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let wrapper_name = "goose-configured-cmd-wrapper-test";
        let wrapper_path = dir.path().join(format!("{wrapper_name}.cmd"));
        std::fs::write(&wrapper_path, "@echo off\r\nexit /b %1\r\n").unwrap();

        let existing_path = std::env::var_os("PATH");
        let combined_path = std::env::join_paths(
            std::iter::once(dir.path().to_path_buf()).chain(
                existing_path
                    .as_ref()
                    .map(std::env::split_paths)
                    .into_iter()
                    .flatten(),
            ),
        )
        .unwrap();
        let combined_path_str = combined_path.to_str().unwrap().to_owned();
        let _guard = env_lock::lock_env([("PATH", Some(combined_path_str.as_str()))]);

        let command = ConfiguredCommand {
            cmd: Some(wrapper_name.into()),
            ..Default::default()
        };
        let status = run_configured_command_with_exe(
            "web",
            &command,
            Path::new("goose.exe"),
            &[OsString::from("42")],
        )
        .unwrap();
        assert_eq!(exit_code_from_status(status), 42);
    }
}
