//! Reading `GOOSE_SANDBOX_COMMAND` and `GOOSE_SANDBOX_STATUS_COMMAND` from goose's config.

use std::path::{Component, Path};

use super::paths::passes_through;
use super::{
    CWD_PLACEHOLDER, READONLY_FLAG_PLACEHOLDER, SANDBOX_COMMAND_KEY, SANDBOX_CWD_ENV,
    SANDBOX_STATUS_COMMAND_KEY,
};
use crate::config::search_path::SearchPaths;
use crate::config::{Config, ConfigError};

#[derive(Debug)]
pub(super) struct SandboxConfig {
    pub(super) command: Vec<String>,
    pub(super) status_command: Option<Vec<String>>,
}

impl SandboxConfig {
    /// The launcher runs outside the sandbox, so a command could rewrite any part of it that is
    /// in the directory it works in.
    pub(super) fn check_outside(&self, cwd: &Path) -> Result<(), String> {
        for (key, argv) in [
            (SANDBOX_COMMAND_KEY, Some(&self.command)),
            (SANDBOX_STATUS_COMMAND_KEY, self.status_command.as_ref()),
        ] {
            let Some(argv) = argv else { continue };
            if let Some(arg) = argv.iter().find(|arg| names_part_of(arg, cwd)) {
                return Err(format!(
                    "{key}: {arg} names something inside the working directory {}, which a \
                     command could change. Keep the launcher and its files outside it, start the \
                     session in another directory, or put the arguments in a launcher script",
                    cwd.display()
                ));
            }
        }
        Ok(())
    }
}

/// Exact for a whole argument or the value of a `--flag=value`. A path inside a longer argument
/// isn't looked for: the documentation leaves that to whoever writes the command.
fn names_part_of(arg: &str, cwd: &Path) -> bool {
    let path = Path::new(argument_value(arg));
    if path.is_absolute() {
        passes_through(path, cwd)
    } else {
        // The launcher runs in the working directory, so `sh run` finds `run` there.
        cwd.join(path).is_file()
    }
}

/// All of the argument, or the value of a `--flag=value`.
fn argument_value(arg: &str) -> &str {
    match arg.split_once('=') {
        Some((flag, value)) if flag.starts_with('-') => value,
        _ => arg,
    }
}

/// `Ok(None)` when unset. Anything set but unusable is an error, so the caller refuses.
pub(super) fn configured() -> Result<Option<SandboxConfig>, String> {
    let config = Config::global();
    let Some(command) = read_argv(config, SANDBOX_COMMAND_KEY)? else {
        return Ok(None);
    };
    let status_command = read_argv(config, SANDBOX_STATUS_COMMAND_KEY)?;
    Ok(Some(SandboxConfig {
        command,
        status_command,
    }))
}

/// Whether a sandbox was asked for, valid or not, without probing it.
pub(crate) fn requested() -> bool {
    !matches!(configured(), Ok(None))
}

/// Read like any other setting. A confined command can't break the config files (they are
/// protected paths), but a person can, and goose skips a file it can't parse for every
/// setting. One that names this key, or that couldn't be read at all, may set it: neither
/// another file's value nor none at all is what it asked for.
fn read_argv(config: &Config, key: &str) -> Result<Option<Vec<String>>, String> {
    // `get_param` treats a variable it can't decode as unset and falls back to the files.
    if std::env::var_os(key).is_some_and(|value| value.to_str().is_none()) {
        return Err(format!("{key} is not valid UTF-8"));
    }
    let (value, unreadable) = config.get_param_reporting_unreadable::<Vec<String>>(key);
    if let Some(file) = unreadable.iter().find(|file| file.may_set(key)) {
        let path = file.path.display();
        return Err(if file.was_read() {
            format!("{path} can't be parsed and names {key}; fix the file")
        } else {
            format!("{path} can't be read, so it may set {key}; fix its permissions")
        });
    }
    match value {
        Err(ConfigError::NotFound(_)) => Ok(None),
        Err(error) => Err(format!(
            "{key} must be a list such as [\"my-sandbox\", \"--\"]: {error}"
        )),
        Ok(argv) => validate_argv(key, argv)
            .and_then(|argv| resolve_program(key, argv))
            .and_then(|argv| check_arguments(key, argv))
            .map(Some),
    }
}

fn validate_argv(key: &str, argv: Vec<String>) -> Result<Vec<String>, String> {
    if argv.first().is_none_or(|program| program.trim().is_empty()) {
        return Err(format!("{key} is set but names no program"));
    }
    Ok(argv)
}

/// A relative program would resolve against the session's working directory, which the
/// workspace (or an ACP client) controls.
fn check_program_path(key: &str, program: &str) -> Result<(), String> {
    let path = Path::new(program);
    if program.contains(CWD_PLACEHOLDER) || program.starts_with(READONLY_FLAG_PLACEHOLDER.0) {
        return Err(format!("{key} cannot take its program from a placeholder"));
    }
    if !path.is_absolute() && path.components().count() > 1 {
        return Err(format!(
            "{key} names {program}: use an absolute path or a name on PATH"
        ));
    }
    Ok(())
}

/// A path that depends on the working directory is another file in each session, and below it one
/// a command could change.
fn check_arguments(key: &str, argv: Vec<String>) -> Result<Vec<String>, String> {
    let relative = |arg: &str| {
        Path::new(argument_value(arg))
            .components()
            .next()
            .is_some_and(|first| matches!(first, Component::CurDir | Component::ParentDir))
    };
    // `{cwd}/x`, `{cwd}-x`; not `{cwd}`, `{cwd}:/work` or a quoted `"{cwd}"`.
    let below_cwd = |arg: &str| {
        arg.split(CWD_PLACEHOLDER)
            .skip(1)
            .any(|rest| !rest.is_empty() && !rest.starts_with([':', ',', ';', '"', '\'', ')', ' ']))
    };
    match argv.iter().find(|arg| relative(arg) || below_cwd(arg)) {
        Some(arg) => Err(format!(
            "{key}: {arg} depends on the working directory; use an absolute path, or \
             {CWD_PLACEHOLDER} alone for the directory itself. A launcher script can take it \
             from {SANDBOX_CWD_ENV} instead"
        )),
        None => Ok(argv),
    }
}

fn resolve_program(key: &str, mut argv: Vec<String>) -> Result<Vec<String>, String> {
    check_program_path(key, &argv[0])?;
    let resolved = SearchPaths::builder()
        .resolve(&argv[0])
        .map_err(|error| format!("{key}: cannot find {}: {error}", argv[0]))?;
    match resolved.to_str() {
        Some(path) if resolved.is_absolute() => argv[0] = path.to_string(),
        _ => {
            return Err(format!(
                "{key}: {} resolved to {}, not an absolute path",
                argv[0],
                resolved.display()
            ))
        }
    }
    Ok(argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_names_a_program() {
        assert!(validate_argv("K", vec!["box".into(), "--".into()]).is_ok());
        assert!(validate_argv("K", vec![]).is_err());
        assert!(validate_argv("K", vec![" ".into()]).is_err());
    }

    #[test]
    fn program_never_resolves_against_the_workspace() {
        assert!(check_program_path("K", "my-sandbox").is_ok());
        #[cfg(not(windows))]
        assert!(check_program_path("K", "/usr/bin/sandbox-exec").is_ok());
        #[cfg(windows)]
        assert!(check_program_path("K", r"C:\tools\sandbox.exe").is_ok());
        assert!(check_program_path("K", "./sandbox").is_err());
        assert!(check_program_path("K", "bin/sandbox").is_err());
        assert!(check_program_path("K", "{cwd}/sandbox").is_err());
        assert!(check_program_path("K", "{readonly:--x}").is_err());
    }

    #[test]
    fn arguments_never_depend_on_the_working_directory() {
        let check = |arg: &str| check_arguments("K", vec!["box".into(), arg.into()]);
        for arg in [
            "{cwd}/adapter.mjs",
            "--config={cwd}/policy.json",
            "{cwd}/../adapter.mjs",
            "{cwd}-policy.json",
            "{cwd}+policy.json",
            "./run",
            "../adapter.mjs",
            "--config=../policy.json",
            ".",
        ] {
            assert!(check(arg).is_err(), "{arg}");
        }
        for arg in [
            "--",
            "run",
            "{cwd}",
            "--write={cwd}",
            "--volume={cwd}:/work",
            "(allow file-write* (subpath \"{cwd}\"))",
            "{readonly:--deny}",
            "/opt/box/policy.json",
            "exec bwrap --bind / / \"$@\"",
        ] {
            assert!(check(arg).is_ok(), "{arg}");
        }
    }

    #[test]
    fn a_launcher_in_the_working_directory_is_unusable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let work = root.join("work");
        std::fs::create_dir_all(work.join("tools")).unwrap();
        for name in ["run", "adapter.mjs", "tools/adapter.mjs"] {
            std::fs::write(work.join(name), "").unwrap();
        }
        let text = |path: std::path::PathBuf| path.to_str().unwrap().to_string();
        let usable = |argv: Vec<String>, status: Option<Vec<String>>| {
            SandboxConfig {
                command: argv,
                status_command: status,
            }
            .check_outside(&work)
            .is_ok()
        };
        let node = || text(root.join("bin/node"));
        for arg in [
            text(work.join("adapter.mjs")),
            text(work.join("not-there-yet")),
            text(work.join("tools")),
            format!("--config={}", text(work.join("policy.json"))),
            "adapter.mjs".into(),
            "tools/adapter.mjs".into(),
            "run".into(),
        ] {
            assert!(!usable(vec![node(), arg.clone()], None), "{arg}");
            assert!(
                !usable(vec![node()], Some(vec![node(), arg.clone()])),
                "{arg}"
            );
        }
        assert!(!usable(vec![text(work.join("box"))], None));
        for arg in [
            "exec".into(),
            // A subcommand, though the directory has a subdirectory with that name.
            "tools".into(),
            text(root.join("opt/work/bin/box")),
            "elsewhere.mjs".into(),
            "{cwd}".into(),
            "--".into(),
            text(work.clone()),
            text(root.join("adapter.mjs")),
        ] {
            assert!(usable(vec![node(), arg.clone()], None), "{arg}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_broken_file_naming_the_key_wins_over_another_files_value() {
        let key = "GOOSE_SANDBOX_LAYERS_TEST";
        let dir = tempfile::tempdir().unwrap();
        let [readable, broken] = ["readable.yaml", "broken.yaml"].map(|name| dir.path().join(name));
        std::fs::write(&readable, format!("{key}: [\"/bin/sh\"]\n")).unwrap();
        let config = Config::new_with_config_paths(
            vec![readable, broken.clone()],
            dir.path().join("secrets"),
        )
        .unwrap();

        std::fs::write(&broken, format!("{key}: [unclosed")).unwrap();
        let error = read_argv(&config, key).unwrap_err();
        assert!(error.contains("can't be parsed"), "{error}");

        std::fs::write(&broken, "OTHER: [unclosed").unwrap();
        assert!(read_argv(&config, key).unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cant_be_read_may_set_the_key() {
        use std::os::unix::fs::PermissionsExt;

        let key = "GOOSE_SANDBOX_UNREADABLE_TEST";
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked.yaml");
        std::fs::write(&locked, format!("{key}: [\"/bin/sh\"]\n")).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&locked).is_ok() {
            // Running as root: the file stays readable.
            return;
        }
        let config =
            Config::new_with_config_paths(vec![locked.clone()], dir.path().join("secrets"))
                .unwrap();

        let error = read_argv(&config, key).unwrap_err();
        assert!(error.contains("can't be read"), "{error}");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).unwrap();

        // Inside a directory that can't be searched, the file can't even be seen.
        let hidden_dir = dir.path().join("hidden");
        std::fs::create_dir(&hidden_dir).unwrap();
        let hidden = hidden_dir.join("config.yaml");
        std::fs::write(&hidden, format!("{key}: [\"/bin/sh\"]\n")).unwrap();
        std::fs::set_permissions(&hidden_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let config =
            Config::new_with_config_paths(vec![hidden], dir.path().join("secrets")).unwrap();
        let error = read_argv(&config, key).unwrap_err();
        std::fs::set_permissions(&hidden_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(error.contains("can't be read"), "{error}");
    }
}
