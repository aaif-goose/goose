use super::Config;
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use std::collections::{BTreeMap, HashSet};

pub const COMMANDS_CONFIG_KEY: &str = "commands";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfiguredCommand {
    #[serde(default)]
    pub cmd: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub install: Option<String>,
}

pub fn load_configured_commands(
    config: &Config,
    builtin_names: &HashSet<String>,
) -> Result<BTreeMap<String, ConfiguredCommand>> {
    let value = match config.load_yaml_value(COMMANDS_CONFIG_KEY)? {
        None | Some(Value::Null) => return Ok(BTreeMap::new()),
        Some(value) => value,
    };
    let commands: BTreeMap<String, ConfiguredCommand> = serde_yaml::from_value(value)
        .map_err(|error| anyhow!("Invalid commands config: {error}"))?;

    for (name, command) in &commands {
        if name.is_empty() || name.chars().any(char::is_whitespace) || name.starts_with('-') {
            bail!("Invalid configured command name: {name:?}");
        }
        if builtin_names.contains(name) {
            bail!("Configured command {name:?} collides with a built-in command");
        }
        if command
            .cmd
            .as_ref()
            .is_some_and(|cmd| cmd.trim().is_empty())
        {
            bail!("Configured command {name:?} has an empty cmd");
        }
        if command.env.contains_key("") {
            bail!("Configured command {name:?} has an empty env key");
        }
    }

    Ok(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_commands(
        layers: &[&str],
        builtin_names: &HashSet<String>,
    ) -> Result<BTreeMap<String, ConfiguredCommand>> {
        let dir = tempfile::tempdir()?;
        let mut paths = Vec::new();
        for (index, content) in layers.iter().enumerate() {
            let path = dir.path().join(format!("config-{index}.yaml"));
            std::fs::write(&path, content)?;
            paths.push(path);
        }
        let config = Config::new_with_config_paths(paths, dir.path().join("secrets.yaml"))?;
        load_configured_commands(&config, builtin_names)
    }

    #[test]
    fn empty_commands() {
        for content in ["{}", "commands: null", "commands: {}"] {
            assert!(load_commands(&[content], &HashSet::new())
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn configured_command_examples() {
        let commands = load_commands(
            &[r#"
commands:
  web:
    cmd: acp2web
    args: ["--agent-command", "${goose} acp"]
    description: Browser UI via acp2web
    install: npm install -g acp2web
  discord:
    cmd: openab
    env:
      OPENAB_AGENT_COMMAND: "${goose} acp"
  jupyter:
    cmd: jupyter
    args: ["lab"]
    env:
      ACP_AGENT_COMMAND: "${goose}"
      ACP_AGENT_ARGS: acp
  review:
    args: ["run", "--recipe", "review.yaml"]
"#],
            &HashSet::new(),
        )
        .unwrap();

        assert_eq!(commands.len(), 4);
        assert_eq!(
            commands["web"],
            ConfiguredCommand {
                cmd: Some("acp2web".into()),
                args: vec!["--agent-command".into(), "${goose} acp".into()],
                description: Some("Browser UI via acp2web".into()),
                install: Some("npm install -g acp2web".into()),
                ..Default::default()
            }
        );
        assert_eq!(
            commands["discord"],
            ConfiguredCommand {
                cmd: Some("openab".into()),
                env: BTreeMap::from([("OPENAB_AGENT_COMMAND".into(), "${goose} acp".into())]),
                ..Default::default()
            }
        );
        assert_eq!(
            commands["jupyter"],
            ConfiguredCommand {
                cmd: Some("jupyter".into()),
                args: vec!["lab".into()],
                env: BTreeMap::from([
                    ("ACP_AGENT_COMMAND".into(), "${goose}".into()),
                    ("ACP_AGENT_ARGS".into(), "acp".into()),
                ]),
                ..Default::default()
            }
        );
        assert_eq!(
            commands["review"],
            ConfiguredCommand {
                args: vec!["run".into(), "--recipe".into(), "review.yaml".into()],
                ..Default::default()
            }
        );
    }

    #[test]
    fn layered_commands_override_entire_entries() {
        let commands = load_commands(
            &[
                "commands: {web: {cmd: acp2web}, review: {cmd: external, install: install-external}}",
                "commands: {review: {args: [run]}, discord: {cmd: openab}}",
            ],
            &HashSet::new(),
        )
        .unwrap();

        assert_eq!(commands.len(), 3);
        assert_eq!(commands["web"].cmd.as_deref(), Some("acp2web"));
        assert_eq!(commands["discord"].cmd.as_deref(), Some("openab"));
        assert_eq!(
            commands["review"],
            ConfiguredCommand {
                args: vec!["run".into()],
                ..Default::default()
            }
        );
    }

    #[test]
    fn builtin_name_collision() {
        let error = load_commands(
            &["commands: {run: {args: [session]}}"],
            &HashSet::from(["run".into()]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("run"));
        assert!(error.to_string().contains("built-in"));
    }

    #[test]
    fn invalid_schema() {
        for content in [
            "commands: [web]",
            "commands: {web: {args: single-arg}}",
            "commands: {web: {serve: true}}",
            "commands: {web: {command: acp2web}}",
        ] {
            let error = load_commands(&[content], &HashSet::new()).unwrap_err();
            assert!(error.to_string().contains("Invalid commands config"));
        }
    }

    #[test]
    fn invalid_names() {
        for name in ["", "two words", "two\twords", "-flag"] {
            let content = format!("commands: {{ {name:?}: {{}} }}");
            let error = load_commands(&[&content], &HashSet::new()).unwrap_err();
            assert!(error
                .to_string()
                .contains("Invalid configured command name"));
        }
    }

    #[test]
    fn empty_cmd() {
        for content in ["commands: {web: {cmd: ''}}", "commands: {web: {cmd: '  '}}"] {
            let error = load_commands(&[content], &HashSet::new()).unwrap_err();
            assert!(error.to_string().contains("empty cmd"));
        }
    }

    #[test]
    fn empty_env_key() {
        let error =
            load_commands(&["commands: {web: {env: {'': value}}}"], &HashSet::new()).unwrap_err();
        assert!(error.to_string().contains("empty env key"));
    }

    #[test]
    fn ignores_commands_environment_variable() {
        let _guard = env_lock::lock_env([("COMMANDS", Some(r#"{"other":{"cmd":"external"}}"#))]);
        assert!(load_commands(&["{}"], &HashSet::new()).unwrap().is_empty());

        let commands =
            load_commands(&["commands: {web: {cmd: acp2web}}"], &HashSet::new()).unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands["web"].cmd.as_deref(), Some("acp2web"));
    }
}
