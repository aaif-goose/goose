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

pub(crate) const VIBE_ACP_PROVIDER_NAME: &str = "vibe-acp";
const VIBE_ACP_DOC_URL: &str = "https://github.com/mistralai/mistral-vibe";
pub(crate) const VIBE_ACP_BINARY: &str = "vibe-acp";

pub(crate) fn metadata() -> ProviderMetadata {
    ProviderMetadata::new(
        VIBE_ACP_PROVIDER_NAME,
        "Mistral Vibe CLI",
        "Use PatBeam with Mistral Vibe via the vibe-acp adapter.",
        VIBE_ACP_DOC_URL,
        vec![],
    )
    .with_setup_steps(vec![
        "Install Mistral Vibe: `curl -LsSf https://mistral.ai/vibe/install.sh | bash`",
        "Authenticate with Mistral AI Studio or configure your Mistral API key (`vibe-acp --setup`)",
    ])
    .with_setup(
        ProviderSetupMetadata::cli_agent(
            VIBE_ACP_BINARY,
            &["vibe-acp", "mistral-vibe", "vibe"],
        )
        .with_docs_url(VIBE_ACP_DOC_URL)
        .with_capabilities(true, true, true),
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
        configured_model_for_provider(Config::global(), VIBE_ACP_PROVIDER_NAME)
    };

    let session_config_options = if model == ACP_CURRENT_MODEL {
        vec![]
    } else {
        vec![("model".to_string(), model)]
    };

    Ok(AgentConfig {
        command: SearchPaths::builder().with_npm().resolve(VIBE_ACP_BINARY)?,
        args: vec![],
        env_remove: vec![],
        work_dir: working_dir,
        mcp_servers: extension_configs_to_mcp_servers(extensions),
        session_config_options,
        model_config_option_id: Some("model".to_string()),
        mode_mapping: HashMap::from([
            (GooseMode::Auto, vec!["auto-approve".to_string()]),
            (GooseMode::SmartApprove, vec!["accept-edits".to_string()]),
            (GooseMode::Approve, vec!["ask".to_string()]),
        ]),
    })
}
