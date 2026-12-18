use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::acp::{
    configured_model_for_provider, extension_configs_to_mcp_servers, AgentConfig, ACP_CURRENT_MODEL,
};
use crate::config::search_path::SearchPaths;
use crate::config::{Config, ExtensionConfig, GooseMode};
use crate::providers::base::ProviderMetadata;
use crate::providers::catalog::ProviderSetupMetadata;

pub(crate) const COPILOT_ACP_PROVIDER_NAME: &str = "copilot-acp";
const COPILOT_ACP_DOC_URL: &str = "https://github.com/github/copilot-cli";
pub(crate) const COPILOT_ACP_BINARY: &str = "copilot";

const MODE_AGENT: &str = "https://agentclientprotocol.com/protocol/session-modes#agent";

pub(crate) fn metadata() -> ProviderMetadata {
    ProviderMetadata::new(
        COPILOT_ACP_PROVIDER_NAME,
        "GitHub Copilot CLI (ACP)",
        "Use goose with your GitHub Copilot subscription via the Copilot CLI.",
        ACP_CURRENT_MODEL,
        vec![],
        COPILOT_ACP_DOC_URL,
        vec![],
    )
    .with_setup_steps(vec![
        "Install the Copilot CLI: `npm install -g @github/copilot`",
        "Run `copilot login` to authenticate with your GitHub account",
    ])
    .with_setup(
        ProviderSetupMetadata::cli_agent(
            COPILOT_ACP_BINARY,
            &["copilot-acp", "github_copilot", "github_copilot_cli"],
        )
        .with_acp()
        .with_docs_url("https://docs.github.com/en/copilot/github-copilot-in-the-cli")
        .with_capabilities(true, true, false),
    )
}

pub(crate) fn agent_config(
    extensions: &[ExtensionConfig],
    working_dir: PathBuf,
    use_default_model: bool,
) -> Result<AgentConfig> {
    let model = if use_default_model {
        ACP_CURRENT_MODEL.to_string()
    } else {
        configured_model_for_provider(Config::global(), COPILOT_ACP_PROVIDER_NAME)
    };
    let session_config_options = if model == ACP_CURRENT_MODEL {
        vec![]
    } else {
        vec![("model".to_string(), model)]
    };

    Ok(AgentConfig {
        // with_npm() includes npm global bin dir (desktop app PATH may not)
        command: SearchPaths::builder()
            .with_npm()
            .resolve(COPILOT_ACP_BINARY)?,
        args: vec!["--acp".to_string()],
        env_remove: vec![],
        work_dir: working_dir,
        mcp_servers: extension_configs_to_mcp_servers(extensions),
        session_config_options,
        model_config_option_id: Some("model".to_string()),
        mode_mapping: HashMap::from([
            (GooseMode::Auto, vec![MODE_AGENT.to_string()]),
            (GooseMode::Approve, vec![MODE_AGENT.to_string()]),
            (GooseMode::SmartApprove, vec![MODE_AGENT.to_string()]),
        ]),
    })
}
