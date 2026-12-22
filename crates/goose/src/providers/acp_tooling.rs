use crate::config::search_path::SearchPaths;
use crate::config::Config;
use crate::providers::cursor_agent::CURSOR_AGENT_PROVIDER_NAME;
use anyhow::Result;
use std::path::PathBuf;

pub fn acp_adapter_installed(command: &str) -> bool {
    resolved_acp_command(command).is_ok()
}

pub fn resolved_acp_command(command: &str) -> Result<PathBuf> {
    if command == CURSOR_AGENT_PROVIDER_NAME {
        let command: String = Config::global()
            .get_cursor_agent_command()
            .unwrap_or_default()
            .into();
        return SearchPaths::builder().with_npm().resolve(&command);
    }
    SearchPaths::builder().with_npm().resolve(command)
}
