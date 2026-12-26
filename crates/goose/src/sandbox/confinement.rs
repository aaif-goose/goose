//! What goose reports about confinement, the same shape for the CLI and ACP.

use std::path::PathBuf;

use serde::Serialize;

use super::SANDBOX_COMMAND_KEY;
use crate::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxMode {
    Off,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Confinement {
    pub mode: SandboxMode,
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    pub covers: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// What holding the protected paths costs, as the launcher reported it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Confinement {
    pub fn off() -> Self {
        Self {
            mode: SandboxMode::Off,
            active: false,
            engine: None,
            covers: Vec::new(),
            reason: None,
            notes: Vec::new(),
        }
    }

    /// Off, but a config file could not be parsed, so a sandbox set there is not applied.
    fn off_unverified(unreadable: &[PathBuf]) -> Self {
        let files = unreadable
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        Self {
            reason: Some(format!(
                "could not parse {files}; a {SANDBOX_COMMAND_KEY} set there is not applied"
            )),
            ..Self::off()
        }
    }

    /// Status when no sandbox is configured. Finding the config files goose skips costs a read
    /// of each one, so it happens only when someone asks for the status.
    pub(super) fn unconfigured() -> Self {
        let unreadable: Vec<PathBuf> = Config::global()
            .unreadable_files()
            .into_iter()
            .map(|file| file.path)
            .collect();
        if unreadable.is_empty() {
            Self::off()
        } else {
            Self::off_unverified(&unreadable)
        }
    }

    pub fn refused(reason: impl Into<String>) -> Self {
        Self {
            mode: SandboxMode::External,
            active: false,
            engine: None,
            covers: Vec::new(),
            reason: Some(reason.into()),
            notes: Vec::new(),
        }
    }

    pub(super) fn active(
        engine: Option<String>,
        covers: Vec<&'static str>,
        notes: Vec<String>,
    ) -> Self {
        Self {
            mode: SandboxMode::External,
            active: true,
            engine,
            covers,
            reason: None,
            notes,
        }
    }

    /// For a session whose agent or CLI provider runs its own tools: goose's shell isn't used,
    /// so the launcher confines nothing there.
    pub(crate) fn unused(self) -> Self {
        if self.mode == SandboxMode::Off {
            return self;
        }
        Self {
            reason: Some(
                "this session's provider runs its own tools, outside the launcher".to_string(),
            ),
            ..Self::off()
        }
    }

    /// A sandbox was asked for and cannot be provided: callers must not run anything.
    pub fn is_refused(&self) -> bool {
        self.mode == SandboxMode::External && !self.active
    }

    /// One line for people (`goose info`, the CLI banner): what is confined and by what, or
    /// why nothing is.
    pub fn summary(&self) -> String {
        let notes = if self.notes.is_empty() {
            String::new()
        } else {
            format!("; {}", self.notes.join("; "))
        };
        match (self.active, &self.engine, &self.reason) {
            (true, Some(engine), _) => format!("{} ({engine}){notes}", self.covers.join(", ")),
            (true, None, _) => format!("{}{notes}", self.covers.join(", ")),
            (false, _, Some(reason)) if self.is_refused() => format!("refused: {reason}"),
            (false, _, Some(reason)) => format!("off ({reason})"),
            (false, _, None) => "off".to_string(),
        }
    }

    pub fn refusal_message(&self) -> String {
        format!(
            "Not run: {SANDBOX_COMMAND_KEY} is set but the sandbox is not available ({}). \
             goose does not run commands outside it. Fix the sandbox or unset {SANDBOX_COMMAND_KEY}.",
            self.reason.as_deref().unwrap_or("unknown reason")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn summary_says_what_is_confined_or_why_not() {
        let cases = [
            (
                Confinement::active(Some("landlock".into()), vec!["shell"], vec![]),
                "shell (landlock)",
            ),
            (Confinement::active(None, vec!["shell"], vec![]), "shell"),
            (
                Confinement::active(
                    Some("landlock".into()),
                    vec!["shell"],
                    vec!["/w/.git/hooks: no new entries in /w/.git".into()],
                ),
                "shell (landlock); /w/.git/hooks: no new entries in /w/.git",
            ),
            (
                Confinement::refused("probe exited with code 1"),
                "refused: probe exited with code 1",
            ),
            (
                Confinement::off_unverified(&[PathBuf::from("/c/config.yaml")]),
                "off (could not parse /c/config.yaml; a GOOSE_SANDBOX_COMMAND set there is not applied)",
            ),
            (Confinement::off(), "off"),
            (Confinement::off().unused(), "off"),
            (
                Confinement::active(None, vec!["shell"], vec![]).unused(),
                "off (this session's provider runs its own tools, outside the launcher)",
            ),
        ];
        for (confinement, expected) in cases {
            assert_eq!(confinement.summary(), expected, "{confinement:?}");
        }
    }

    #[test]
    fn refused_only_when_a_sandbox_was_asked_for() {
        assert!(!Confinement::off().is_refused());
        assert!(Confinement::refused("x").is_refused());
        assert!(!Confinement::active(None, vec!["shell"], vec![]).is_refused());
        assert_eq!(
            serde_json::to_value(Confinement::off()).unwrap()["mode"],
            json!("off")
        );
    }
}
