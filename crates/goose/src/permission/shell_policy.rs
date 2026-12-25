use crate::config::permission::PermissionLevel;
use regex::Regex;
use rmcp::model::CallToolRequestParams;
use serde::Deserialize;
use std::{fs, path::Path};

pub(crate) const CONFIG_KEY: &str = "GOOSE_SHELL_POLICY";
pub(crate) const APPROVAL_PROMPT: &str = "Shell policy requires approval for this call.";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuleAction {
    Allow,
    Ask,
    Deny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    rules: Vec<RuleConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleConfig {
    pattern: String,
    action: RuleAction,
}

pub(crate) enum ShellPolicy {
    Unconfigured,
    Invalid(String),
    Configured(Vec<(Regex, RuleAction)>),
}

impl ShellPolicy {
    pub(crate) fn snapshot() -> Self {
        match std::env::var_os(CONFIG_KEY) {
            None => Self::Unconfigured,
            Some(path) => Self::load(Path::new(&path)),
        }
    }

    pub(crate) fn load(path: &Path) -> Self {
        if !path.is_absolute() {
            return Self::Invalid(format!("{CONFIG_KEY} must be an absolute file path"));
        }
        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) => {
                return Self::Invalid(format!(
                    "Unable to read configured shell policy: {}",
                    error.kind()
                ));
            }
        };
        match Self::parse(&contents) {
            Ok(rules) => Self::Configured(rules),
            Err(_) => Self::Invalid("Configured shell policy has invalid YAML or regex.".into()),
        }
    }

    fn parse(contents: &str) -> anyhow::Result<Vec<(Regex, RuleAction)>> {
        let config: PolicyFile = serde_yaml::from_str(contents)?;
        config
            .rules
            .into_iter()
            .map(|rule| {
                Ok((
                    Regex::new(&format!(r"\A(?:{})\z", rule.pattern))?,
                    rule.action,
                ))
            })
            .collect()
    }

    pub(crate) fn decision_for_call(
        &self,
        call: &CallToolRequestParams,
        user_permission: Option<&PermissionLevel>,
    ) -> Option<(RuleAction, String)> {
        let command = call
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("command"))
            .and_then(serde_json::Value::as_str);
        // An explicitly selected shell is treated as unknown.
        let recognized_shell = std::env::var_os("GOOSE_SHELL").is_none();
        let (action, reason) = self.decision(command, recognized_shell)?;
        Some(match (action, user_permission) {
            (RuleAction::Deny, _) => (RuleAction::Deny, reason),
            (_, Some(PermissionLevel::NeverAllow)) => {
                (RuleAction::Deny, "User permission denies this tool.".into())
            }
            (RuleAction::Ask, _) | (_, Some(PermissionLevel::AskBefore)) => {
                (RuleAction::Ask, APPROVAL_PROMPT.into())
            }
            (RuleAction::Allow, _) => (RuleAction::Allow, reason),
        })
    }

    pub(crate) fn decision(
        &self,
        command: Option<&str>,
        recognized_shell: bool,
    ) -> Option<(RuleAction, String)> {
        let rules = match self {
            Self::Unconfigured => return None,
            Self::Invalid(reason) => return Some((RuleAction::Deny, reason.clone())),
            Self::Configured(rules) => rules,
        };
        let Some(command) = command else {
            return Some((RuleAction::Deny, "Missing shell command".into()));
        };
        let simple = recognized_shell && is_simple(command);
        // Only normalize spacing when it separates literal words in a known shell.
        let normalized = simple.then(|| {
            command
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        });
        let matched = rules
            .iter()
            .filter_map(|(pattern, action)| {
                (pattern.is_match(command)
                    || (*action != RuleAction::Allow
                        && normalized
                            .as_ref()
                            .is_some_and(|command| pattern.is_match(command))))
                .then_some(*action)
            })
            .max();
        let action = match matched {
            Some(RuleAction::Deny) => RuleAction::Deny,
            _ if !simple => RuleAction::Ask,
            Some(action) => action,
            None => return None,
        };
        let reason = match action {
            RuleAction::Deny => "Shell policy denies this call.",
            RuleAction::Ask => APPROVAL_PROMPT,
            RuleAction::Allow => "Shell policy allows this call.",
        };
        Some((action, reason.into()))
    }
}

fn is_simple(command: &str) -> bool {
    // Intentionally conservative: this is not a shell parser. Only literal,
    // whitespace-delimited words in known shells are eligible for automatic allow.
    let Some(first) = command.split_ascii_whitespace().next() else {
        return false;
    };
    first.starts_with(|c: char| c.is_ascii_alphabetic())
        && command.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'\t' | b'_' | b'-' | b'/' | b'.')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(yaml: &str) -> ShellPolicy {
        ShellPolicy::Configured(ShellPolicy::parse(yaml).unwrap())
    }

    fn action(policy: &ShellPolicy, command: &str) -> Option<RuleAction> {
        policy
            .decision(Some(command), true)
            .map(|(action, _)| action)
    }

    #[test]
    fn full_match_and_restrictive_precedence() {
        let rules = policy("rules:\n  - {pattern: 'echo.*', action: allow}\n  - {pattern: 'echo hello.*', action: ask}\n  - {pattern: 'echo hello world', action: deny}");
        assert_eq!(action(&rules, "echo one"), Some(RuleAction::Allow));
        assert_eq!(action(&rules, "echo hello"), Some(RuleAction::Ask));
        assert_eq!(action(&rules, "echo hello world"), Some(RuleAction::Deny));
        assert_eq!(action(&rules, "printf echo"), None);
    }

    #[test]
    fn simple_spacing_keeps_policy_precedence() {
        let rules = policy("rules:\n  - {pattern: 'echo sample', action: deny}\n  - {pattern: 'echo  sample', action: allow}");
        for command in [
            "echo sample",
            "  echo sample",
            "echo  sample",
            "echo\tsample",
        ] {
            assert_eq!(action(&rules, command), Some(RuleAction::Deny));
        }
        let rules = policy("rules:\n  - {pattern: 'echo sample', action: allow}");
        assert_eq!(action(&rules, "echo sample"), Some(RuleAction::Allow));
        assert_eq!(action(&rules, " echo  sample "), None);
        assert_eq!(action(&rules, "echo 'sample'"), Some(RuleAction::Ask));
    }

    #[test]
    fn only_known_simple_commands_can_be_auto_approved() {
        let rules = policy("rules:\n  - {pattern: 'echo.*', action: allow}");
        assert_eq!(action(&rules, "echo a; echo b"), Some(RuleAction::Ask));
        assert_eq!(action(&rules, "echo $(echo a)"), Some(RuleAction::Ask));
        assert_eq!(action(&rules, "echo 'a'"), Some(RuleAction::Ask));
        assert_eq!(
            rules.decision(Some("echo a"), false).unwrap().0,
            RuleAction::Ask
        );
    }

    #[test]
    fn configured_policy_fails_closed_and_is_a_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell.yaml");
        assert_eq!(action(&ShellPolicy::Unconfigured, "echo one"), None);
        assert_eq!(
            action(&ShellPolicy::load(&path), "echo one"),
            Some(RuleAction::Deny)
        );
        fs::write(&path, "rules:\n  - {pattern: '[', action: allow}").unwrap();
        assert_eq!(
            action(&ShellPolicy::load(&path), "echo one"),
            Some(RuleAction::Deny)
        );
        fs::write(&path, "rules:\n  - {pattern: 'echo one', action: allow}").unwrap();
        let snapshot = ShellPolicy::load(&path);
        fs::write(&path, "rules:\n  - {pattern: 'echo one', action: deny}").unwrap();
        assert_eq!(action(&snapshot, "echo one"), Some(RuleAction::Allow));
        assert_eq!(
            action(&ShellPolicy::load(&path), "echo one"),
            Some(RuleAction::Deny)
        );
    }
}
