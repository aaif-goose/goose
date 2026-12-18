//! Generic ACP agents declared in config, so any ACP-speaking CLI (agy, claude-agent-acp,
//! codex-acp, gemini --acp, ...) runs its own agent loop behind goose without a dedicated
//! Rust provider. goose forwards MCP servers at session/new and its context (hints, skills,
//! recipe instructions) on the first prompt.
//!
//! ```yaml
//! acp_agents:
//!   agy:
//!     display_name: Antigravity CLI
//!     command: agy
//!     args: [acp, --stdio, --process-per-session]
//! ```

use anyhow::Result;
use indexmap::IndexMap;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::acp::{
    configured_model_for_provider, extension_configs_to_mcp_servers, AcpProvider,
    AcpProviderConfig, ACP_CURRENT_MODEL,
};
use crate::agents::provider_manager::provider_name_for;
use crate::config::{Config, ExtensionConfig, GooseMode};
use crate::hints::load_hints::build_gitignore;
use crate::hints::{get_context_filenames, load_hint_files};
use crate::providers::acp_tooling::resolved_acp_command;
use crate::providers::base::{current_working_dir, Provider, ProviderMetadata};
use crate::providers::catalog::ProviderSetupMetadata;
use crate::providers::inventory::registrations::acp_inventory;
use crate::providers::provider_registry::{ProviderConstructor, ProviderRegistry};
use crate::session::Session;
use crate::utils::sanitize_unicode_tags;
use oi_kit_acp::client::McpServer;

pub const ACP_AGENTS_CONFIG_KEY: &str = "acp_agents";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpAgentConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env_remove: Vec<String>,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub docs_url: Option<String>,
    #[serde(default)]
    pub setup_steps: Vec<String>,
    /// Session config option that selects the model; `null` disables model forwarding.
    #[serde(default = "default_model_option")]
    pub model_option: Option<String>,
    /// Agent mode ids per goose mode, tried in order against the modes the agent offers.
    #[serde(default)]
    pub modes: HashMap<GooseMode, Vec<String>>,
    /// Serve goose's own session tools (extension manager, built-ins, extensions enabled
    /// mid-session) to the agent through one loopback MCP server instead of passing the
    /// external extensions directly.
    #[serde(default)]
    pub goose_mcp: bool,
}

fn default_model_option() -> Option<String> {
    Some("model".to_string())
}

/// Mode ids used by common ACP agents (claude-agent-acp, codex-acp, agy, gemini).
fn default_modes() -> HashMap<GooseMode, Vec<String>> {
    let ids = |list: &[&str]| list.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    HashMap::from([
        (
            GooseMode::Auto,
            ids(&["bypassPermissions", "agent-full-access", "auto", "yolo"]),
        ),
        (
            GooseMode::SmartApprove,
            ids(&[
                "acceptEdits",
                "accept-edits",
                "agent",
                "auto_edit",
                "default",
            ]),
        ),
        (GooseMode::Approve, ids(&["default", "read-only"])),
    ])
}

impl AcpAgentConfig {
    fn mode_mapping(&self) -> HashMap<GooseMode, Vec<String>> {
        let mut modes = default_modes();
        modes.extend(self.modes.clone());
        modes
    }

    fn metadata(&self, name: &str) -> ProviderMetadata {
        let display_name = self
            .display_name
            .clone()
            .unwrap_or_else(|| name.to_string());
        let description = self
            .description
            .clone()
            .unwrap_or_else(|| format!("Run the {display_name} agent loop over ACP."));
        let docs_url = self.docs_url.clone().unwrap_or_default();
        let mut setup = ProviderSetupMetadata::cli_agent(&self.command, &[name])
            .with_capabilities(false, false, false)
            .show_only_when_installed();
        if !docs_url.is_empty() {
            setup = setup.with_docs_url(&docs_url);
        }
        ProviderMetadata::new(name, &display_name, &description, &docs_url, vec![])
            .with_setup_steps(self.setup_steps.iter().map(String::as_str).collect())
            .with_setup(setup)
    }

    async fn connect(
        self,
        name: String,
        extensions: Vec<ExtensionConfig>,
        working_dir: PathBuf,
        use_default_model: bool,
    ) -> Result<AcpProvider> {
        let config = Config::global();
        let goose_mode = config.resolve_goose_mode()?;
        let model = if use_default_model {
            ACP_CURRENT_MODEL.to_string()
        } else {
            configured_model_for_provider(config, &name)
        };
        let session_config_options = match &self.model_option {
            Some(option) if model != ACP_CURRENT_MODEL => vec![(option.clone(), model)],
            _ => vec![],
        };
        let mode_mapping = self.mode_mapping();
        let provider_config = AcpProviderConfig {
            command: resolved_acp_command(&self.command)?,
            args: self.args,
            env_remove: self.env_remove,
            work_dir: working_dir,
            mcp_servers: sanitize_mcp_servers(extension_configs_to_mcp_servers(&extensions)),
            session_mode_id: None,
            session_config_options,
            model_config_option_id: self.model_option,
            mode_mapping,
        };
        AcpProvider::connect(name, goose_mode, provider_config).await
    }
}

pub fn configured_acp_agents(config: &Config) -> BTreeMap<String, AcpAgentConfig> {
    match config.get_param::<BTreeMap<String, AcpAgentConfig>>(ACP_AGENTS_CONFIG_KEY) {
        Ok(agents) => agents,
        Err(crate::config::ConfigError::NotFound(_)) => BTreeMap::new(),
        Err(error) => {
            tracing::warn!("Ignoring invalid {ACP_AGENTS_CONFIG_KEY} config: {error}");
            BTreeMap::new()
        }
    }
}

pub fn is_configured_agent(provider_name: &str) -> bool {
    configured_acp_agents(Config::global()).contains_key(provider_name)
}

/// Built-in providers keep their names; an agent with the same name is skipped.
pub fn register_acp_agents(registry: &mut ProviderRegistry) {
    for (name, agent) in configured_acp_agents(Config::global()) {
        if registry.contains(&name) {
            tracing::warn!("ACP agent '{name}' clashes with a built-in provider and is skipped");
            continue;
        }
        let metadata = agent.metadata(&name);
        let inventory = acp_inventory(name.clone(), agent.command.clone(), true);
        let constructor: ProviderConstructor =
            Arc::new(move |extensions, working_dir, _tls, use_default_model| {
                let agent = agent.clone();
                let name = name.clone();
                let working_dir = working_dir.unwrap_or_else(current_working_dir);
                Box::pin(async move {
                    let provider = agent
                        .connect(name, extensions, working_dir, use_default_model)
                        .await?;
                    Ok(Arc::new(provider) as Arc<dyn Provider>)
                })
            });
        registry.register_own_loop_agent(metadata, inventory, constructor);
    }
}

/// Whether this agent reaches goose's session tools through the goose MCP bridge.
pub fn serves_goose_mcp(provider_name: &str) -> bool {
    configured_acp_agents(Config::global())
        .get(provider_name)
        .is_some_and(|agent| agent.goose_mcp)
}

/// The context an ACP agent gets in place of goose's system prompt, or `None` when the
/// session's provider is not a configured ACP agent. goose's tool-loop prompt and extension
/// blocks describe tools the agent does not have, so only hints, skills, recipe instructions
/// and project context are kept; skills point at their SKILL.md because goose's load_skill
/// tool is not available to the agent. With the goose MCP bridge the extension tools do reach
/// the agent, so their parts stay.
pub async fn agent_context(session: &Session, prompt_parts: &[(String, String)]) -> Option<String> {
    let name = provider_name_for(session).ok()?;
    let entry = crate::providers::get_from_registry(&name).await.ok()?;
    if !entry.is_acp_agent() {
        return None;
    }
    Some(build_agent_context(
        session,
        prompt_parts,
        serves_goose_mcp(&name),
    ))
}

fn build_agent_context(
    session: &Session,
    prompt_parts: &[(String, String)],
    keep_tool_parts: bool,
) -> String {
    let mut extras: IndexMap<String, String> = session.system_prompt_extras.clone();
    extras.extend(prompt_parts.iter().cloned());
    let hints = load_hint_files(
        &session.working_dir,
        &get_context_filenames(),
        &build_gitignore(&session.working_dir),
    );
    if !hints.is_empty() {
        extras.insert("hints".to_string(), hints);
    }
    if extras.contains_key("skills") {
        match skills_with_paths(&session.working_dir) {
            Some(skills) => extras.insert("skills".to_string(), skills),
            None => extras.shift_remove("skills"),
        };
    }
    extras
        .into_iter()
        .filter(|(key, _)| keep_tool_parts || !is_tool_loop_part(key))
        .map(|(_, part)| sanitize_unicode_tags(&part))
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn is_tool_loop_part(key: &str) -> bool {
    key == "extensions" || key == "mcp_tools" || key.starts_with("extension:")
}

fn skills_with_paths(working_dir: &Path) -> Option<String> {
    let skills = crate::skills::skills_for_session(working_dir).ok()?;
    let lines: Vec<String> = skills
        .iter()
        .filter(|skill| !skill.path.starts_with("builtin://"))
        .map(|skill| {
            let file = Path::new(&skill.path).join("SKILL.md");
            format!(
                "- {}: {} ({})",
                skill.name,
                skill.description,
                file.display()
            )
        })
        .collect();
    (!lines.is_empty()).then(|| {
        format!(
            "# Skills\n\nRead a skill's SKILL.md and follow it when the skill matches the task or the user asks for it:\n{}",
            lines.join("\n")
        )
    })
}

/// Some agents (agy) build tool names from server names and reject names outside
/// `^[a-zA-Z0-9_-]{1,64}$`; the restricted form is accepted by all of them.
fn sanitize_mcp_server_name(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if sanitized.is_empty() {
        "mcp".to_string()
    } else {
        sanitized
    }
}

fn unique_mcp_server_name(raw: &str, seen: &mut HashSet<String>) -> String {
    let base = sanitize_mcp_server_name(raw);
    if seen.insert(base.clone()) {
        return base;
    }
    (2usize..)
        .map(|index| {
            let suffix = format!("_{index}");
            let prefix: String = base.chars().take(64 - suffix.len()).collect();
            format!("{prefix}{suffix}")
        })
        .find(|candidate| seen.insert(candidate.clone()))
        .expect("unbounded suffix range")
}

fn sanitize_mcp_servers(servers: Vec<McpServer>) -> Vec<McpServer> {
    let mut seen = HashSet::new();
    servers
        .into_iter()
        .map(|mut server| {
            let (McpServer::Stdio { name, .. } | McpServer::Http { name, .. }) = &mut server;
            *name = unique_mcp_server_name(name, &mut seen);
            server
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stdio(name: &str) -> McpServer {
        McpServer::Stdio {
            name: name.to_string(),
            command: "npx".to_string(),
            args: vec![],
            env: vec![],
        }
    }

    #[test]
    fn config_overrides_modes_and_disables_model_option() {
        let agent: AcpAgentConfig = serde_yaml::from_str(
            "command: vibe-acp\nmodel_option: null\nmodes:\n  auto: [yolo-mode]\n",
        )
        .unwrap();
        assert_eq!(agent.model_option, None);
        let modes = agent.mode_mapping();
        assert_eq!(modes[&GooseMode::Auto], vec!["yolo-mode"]);
        assert_eq!(modes[&GooseMode::Approve], vec!["default", "read-only"]);
        let meta = agent.metadata("vibe");
        assert!(meta.setup.is_some_and(|s| s.show_only_when_installed));
    }

    #[test]
    fn agent_context_keeps_instructions_and_drops_tool_loop_text() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(
            project.path().join(crate::hints::AGENTS_MD_FILENAME),
            "Use tabs.",
        )
        .unwrap();
        let session = Session {
            working_dir: project.path().to_path_buf(),
            ..Session::default()
        };
        let part = |key: &str, text: &str| (key.to_string(), text.to_string());
        let parts = [
            part("extensions", "# Extensions"),
            part("extension:developer", "## developer"),
            part("mcp_tools", "Call enable_tools"),
            part("recipe", "Write a haiku."),
        ];

        let context = build_agent_context(&session, &parts, false);
        assert!(context.contains("Use tabs."));
        assert!(context.contains("Write a haiku."));
        for goose_only in ["# Extensions", "## developer", "enable_tools"] {
            assert!(!context.contains(goose_only), "{goose_only}");
        }
        assert!(build_agent_context(&session, &parts, true).contains("## developer"));
    }

    #[test]
    fn sanitize_mcp_server_name_enforces_agy_pattern() {
        assert_eq!(
            sanitize_mcp_server_name("Chrome DevTools"),
            "Chrome_DevTools"
        );
        assert_eq!(sanitize_mcp_server_name("my-server_1"), "my-server_1");
        assert_eq!(sanitize_mcp_server_name(""), "mcp");
        assert_eq!(sanitize_mcp_server_name(&"a".repeat(80)).len(), 64);
    }

    #[test]
    fn sanitize_mcp_servers_disambiguates_collisions() {
        let long_a = format!("{}a", "x".repeat(64));
        let long_b = format!("{}b", "x".repeat(64));
        let servers = sanitize_mcp_servers(vec![
            stdio("Chrome DevTools"),
            stdio("Chrome_DevTools"),
            stdio(&long_a),
            stdio(&long_b),
        ]);
        let names: Vec<&str> = servers
            .iter()
            .map(|s| match s {
                McpServer::Stdio { name, .. } => name.as_str(),
                _ => panic!("expected stdio"),
            })
            .collect();
        assert_eq!(names[0], "Chrome_DevTools");
        assert_eq!(names[1], "Chrome_DevTools_2");
        assert_eq!(names[2].len(), 64);
        assert_eq!(names[3].len(), 64);
        assert_ne!(names[2], names[3]);
    }
}
