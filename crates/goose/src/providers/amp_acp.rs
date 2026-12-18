use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::acp::{extension_configs_to_mcp_servers, AgentConfig, ACP_CURRENT_MODEL};
use crate::config::search_path::SearchPaths;
use crate::config::{ExtensionConfig, GooseMode};
use crate::providers::base::ProviderMetadata;
use crate::providers::catalog::ProviderSetupMetadata;

pub(crate) const AMP_ACP_PROVIDER_NAME: &str = "amp-acp";
const AMP_ACP_DOC_URL: &str = "https://ampcode.com";
pub(crate) const AMP_ACP_BINARY: &str = "amp-acp";

pub(crate) fn metadata() -> ProviderMetadata {
    ProviderMetadata::new(
        AMP_ACP_PROVIDER_NAME,
        "Amp",
        "Use goose with your Amp subscription via the amp-acp adapter.",
        ACP_CURRENT_MODEL,
        vec![],
        AMP_ACP_DOC_URL,
        vec![],
    )
    .with_setup_steps(vec![
        "Install the Amp CLI: `curl -fsSL https://ampcode.com/install.sh | bash`",
        "Install the ACP adapter: `npm install -g amp-acp`",
        "Ensure your Amp CLI is authenticated (run `amp` to verify)",
    ])
    .with_setup(
        ProviderSetupMetadata::cli_agent(AMP_ACP_BINARY, &["amp-acp", "amp"])
            .with_acp()
            .with_docs_url("https://ampcode.com")
            .with_capabilities(true, true, true),
    )
}

pub(crate) fn agent_config(
    extensions: &[ExtensionConfig],
    working_dir: PathBuf,
    _use_default_model: bool,
) -> Result<AgentConfig> {
    Ok(AgentConfig {
        command: SearchPaths::builder().with_npm().resolve(AMP_ACP_BINARY)?,
        args: vec![],
        env_remove: vec![],
        work_dir: working_dir,
        mcp_servers: extension_configs_to_mcp_servers(extensions),
        session_config_options: vec![],
        model_config_option_id: None,
        mode_mapping: HashMap::from([
            // "bypass" skips confirmations, closest to autonomous mode.
            (GooseMode::Auto, vec!["bypass".to_string()]),
            // "default" prompts before risky actions.
            (GooseMode::Approve, vec!["default".to_string()]),
            (GooseMode::SmartApprove, vec!["default".to_string()]),
        ]),
    })
}
