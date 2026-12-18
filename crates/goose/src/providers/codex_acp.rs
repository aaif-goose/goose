use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::acp::{extension_configs_to_mcp_servers, AgentConfig, ACP_CURRENT_MODEL};
use crate::config::search_path::SearchPaths;
use crate::config::{ExtensionConfig, GooseMode};
use crate::providers::base::ProviderMetadata;
use crate::providers::catalog::ProviderSetupMetadata;

pub(crate) const CODEX_ACP_PROVIDER_NAME: &str = "codex-acp";
const CODEX_ACP_DOC_URL: &str = "https://github.com/agentclientprotocol/codex-acp";

pub(crate) fn metadata() -> ProviderMetadata {
    ProviderMetadata::new(
        CODEX_ACP_PROVIDER_NAME,
        "Codex ACP",
        "Use goose with ChatGPT Plus/Pro or OpenAI API credits via the codex-acp adapter.",
        ACP_CURRENT_MODEL,
        vec![],
        CODEX_ACP_DOC_URL,
        vec![],
    )
    .with_setup_steps(vec![
        "Verify `codex-acp --version` shows `@agentclientprotocol/codex-acp`",
        "If `--version` is rejected, remove `@agentclientprotocol/codex-acp`: `npm uninstall -g @agentclientprotocol/codex-acp`",
        "If `codex-acp` is missing or was removed, install `@agentclientprotocol/codex-acp`: `npm install -g @agentclientprotocol/codex-acp`",
        "Authenticate with OpenAI: run `codex` and follow the prompts",
    ])
    .with_setup(
        ProviderSetupMetadata::cli_agent(CODEX_ACP_PROVIDER_NAME, &["codex-acp", "codex_cli", "codex"])
            .with_acp()
            .with_docs_url("https://github.com/openai/codex")
            .with_capabilities(true, true, true),
    )
}

pub(crate) fn agent_config(
    extensions: &[ExtensionConfig],
    working_dir: PathBuf,
    _use_default_model: bool,
) -> Result<AgentConfig> {
    Ok(AgentConfig {
        // with_npm() includes npm global bin dir (desktop app PATH may not)
        command: SearchPaths::builder()
            .with_npm()
            .resolve(CODEX_ACP_PROVIDER_NAME)?,
        args: vec![],
        env_remove: vec![],
        work_dir: working_dir,
        mcp_servers: extension_configs_to_mcp_servers(extensions),
        session_config_options: vec![],
        model_config_option_id: Some("model".to_string()),
        mode_mapping: HashMap::from([
            (GooseMode::Auto, vec!["agent-full-access".to_string()]),
            (GooseMode::SmartApprove, vec!["agent".to_string()]),
            (GooseMode::Approve, vec!["read-only".to_string()]),
        ]),
    })
}
