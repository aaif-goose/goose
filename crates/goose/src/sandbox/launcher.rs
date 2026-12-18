//! Turning the configured argv into the launcher's argv and environment.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::{
    CWD_PLACEHOLDER, READONLY_FLAG_PLACEHOLDER, READONLY_PLACEHOLDER, SANDBOX_CWD_ENV,
    SANDBOX_READONLY_ENV,
};

pub(super) fn expand(argv: &[String], cwd: &Path, readonly: &[PathBuf]) -> Vec<OsString> {
    let mut expanded = Vec::with_capacity(argv.len());
    for arg in argv {
        if arg == READONLY_PLACEHOLDER {
            expanded.extend(readonly.iter().map(|path| path.clone().into_os_string()));
        } else if let Some(flag) = readonly_flag(arg) {
            for path in readonly {
                expanded.push(OsString::from(flag));
                expanded.push(path.clone().into_os_string());
            }
        } else {
            expanded.push(with_cwd(arg, cwd));
        }
    }
    expanded
}

/// Joins on the OS string, so a non-UTF-8 directory reaches the launcher unchanged.
pub(super) fn with_cwd(arg: &str, cwd: &Path) -> OsString {
    let mut expanded = OsString::new();
    for (index, part) in arg.split(CWD_PLACEHOLDER).enumerate() {
        if index > 0 {
            expanded.push(cwd.as_os_str());
        }
        expanded.push(part);
    }
    expanded
}

pub(super) fn readonly_flag(arg: &str) -> Option<&str> {
    let (prefix, suffix) = READONLY_FLAG_PLACEHOLDER;
    arg.strip_prefix(prefix)?
        .strip_suffix(suffix)
        .filter(|flag| !flag.is_empty())
}

/// Fails when a path cannot be written as an OS path list (a `:` in a Unix path): an
/// empty or partial list would silently leave those paths writable.
pub(super) fn launcher_env(
    cwd: &Path,
    readonly: &[PathBuf],
) -> Result<Vec<(OsString, OsString)>, String> {
    let readonly = std::env::join_paths(readonly)
        .map_err(|error| format!("{SANDBOX_READONLY_ENV} cannot list a protected path: {error}"))?;
    Ok(vec![
        (SANDBOX_CWD_ENV.into(), cwd.as_os_str().to_owned()),
        (SANDBOX_READONLY_ENV.into(), readonly),
    ])
}

/// The argv and environment to put in front of a confined program.
#[derive(Debug, Clone)]
pub(crate) struct Launcher {
    pub(super) argv: Vec<OsString>,
    pub(super) env: Vec<(OsString, OsString)>,
}

impl Launcher {
    pub(crate) fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.argv[0]);
        command
            .args(&self.argv[1..])
            .envs(self.env.iter().cloned())
            .arg(program);
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cwd_placeholder_expands_inside_arguments() {
        let argv = vec!["box".into(), "--write={cwd}".into(), "{cwd}".into()];
        assert_eq!(
            expand(&argv, Path::new("/w"), &[]),
            vec![
                OsString::from("box"),
                OsString::from("--write=/w"),
                OsString::from("/w")
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn cwd_placeholder_keeps_non_utf8_directories() {
        use std::os::unix::ffi::OsStrExt;
        let cwd = Path::new(std::ffi::OsStr::from_bytes(b"/w\xff"));
        assert_eq!(
            expand(&["--write={cwd}".into()], cwd, &[]),
            vec![OsString::from(std::ffi::OsStr::from_bytes(
                b"--write=/w\xff"
            ))]
        );
    }

    #[test]
    fn readonly_placeholder_becomes_the_launchers_own_flags() {
        let readonly = [PathBuf::from("/a"), PathBuf::from("/b")];
        let cwd = Path::new("/w");
        let os = |arg: &str| OsString::from(arg);
        assert_eq!(
            expand(
                &["box".into(), "{readonly:--deny-write}".into()],
                cwd,
                &readonly
            ),
            [
                os("box"),
                os("--deny-write"),
                os("/a"),
                os("--deny-write"),
                os("/b")
            ]
        );
        assert_eq!(
            expand(&["{readonly}".into()], cwd, &readonly),
            [os("/a"), os("/b")]
        );
        assert_eq!(
            expand(&["{readonly:}".into()], cwd, &readonly),
            [os("{readonly:}")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn unlistable_path_refuses_instead_of_sending_an_empty_list() {
        let cwd = Path::new("/w");
        assert!(launcher_env(cwd, &[PathBuf::from("/a")]).is_ok());
        assert!(launcher_env(cwd, &[PathBuf::from("/a:b")]).is_err());
    }
}
