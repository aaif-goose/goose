use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::acp::{
    configured_model_for_provider, extension_configs_to_mcp_servers, AgentConfig, ACP_CURRENT_MODEL,
};
use crate::config::search_path::SearchPaths;
use crate::config::{Config, ExtensionConfig};
use crate::providers::base::ProviderMetadata;
use crate::providers::catalog::ProviderSetupMetadata;

pub(crate) const PI_ACP_PROVIDER_NAME: &str = "pi-acp";
const PI_ACP_DOC_URL: &str = "https://github.com/anthropics/pi";
pub(crate) const PI_ACP_BINARY: &str = "pi-acp";

pub(crate) fn metadata() -> ProviderMetadata {
    ProviderMetadata::new(
        PI_ACP_PROVIDER_NAME,
        "Pi",
        "Use goose with Pi via the pi-acp adapter.",
        ACP_CURRENT_MODEL,
        vec![],
        PI_ACP_DOC_URL,
        vec![],
    )
    .with_setup_steps(vec![
        "Install the Pi CLI and the pi-acp adapter",
        "Ensure your Pi CLI is authenticated (run `pi` to verify)",
    ])
    .with_setup(
        ProviderSetupMetadata::cli_agent(PI_ACP_BINARY, &["pi-acp", "pi"])
            .with_acp()
            .with_docs_url("https://github.com/badlogic/pi-mono")
            .show_only_when_installed(),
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
        configured_model_for_provider(Config::global(), PI_ACP_PROVIDER_NAME)
    };
    let session_config_options = if model == ACP_CURRENT_MODEL {
        vec![]
    } else {
        vec![("model".to_string(), model)]
    };

    Ok(AgentConfig {
        command: SearchPaths::builder().with_npm().resolve(PI_ACP_BINARY)?,
        args: vec![],
        env_remove: vec![],
        work_dir: working_dir,
        mcp_servers: extension_configs_to_mcp_servers(extensions),
        session_config_options,
        model_config_option_id: Some("model".to_string()),
        mode_mapping: HashMap::new(),
    })
}
