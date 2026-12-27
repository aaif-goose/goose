use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;

use super::acp_tooling::resolved_acp_command;
use super::base::{ConfigKey, ProviderMetadata};
use super::catalog::ProviderSetupMetadata;
use crate::acp::{extension_configs_to_mcp_servers, AgentConfig};
use crate::config::paths::Paths;
use crate::config::{ExtensionConfig, GooseMode};

pub(crate) const CURSOR_AGENT_PROVIDER_NAME: &str = "cursor-agent";
const CURSOR_AGENT_DOC_URL: &str = "https://cursor.com/cli";
const MODE_AGENT: &str = "agent";

pub(crate) fn metadata() -> ProviderMetadata {
    ProviderMetadata::new(
        CURSOR_AGENT_PROVIDER_NAME,
        "Cursor Agent",
        "Use Cursor Agent through ACP.",
        CURSOR_AGENT_DOC_URL,
        vec![ConfigKey::new(
            "CURSOR_AGENT_COMMAND",
            true,
            false,
            Some("cursor-agent"),
            true,
        )],
    )
    .with_setup_steps(vec![
        "Install the Cursor CLI and run `cursor-agent login`.",
        "Choose a project you trust. PatBeam starts Cursor with `--trust` for that directory.",
    ])
    .with_setup(
        ProviderSetupMetadata::cli_agent(
            "cursor-agent",
            &["cursor-agent", "cursor_agent", "cursor"],
        )
        .with_docs_url(CURSOR_AGENT_DOC_URL)
        .with_capabilities(true, true, true),
    )
}

pub(crate) fn agent_config(
    extensions: &[ExtensionConfig],
    working_dir: PathBuf,
    use_default_model: bool,
) -> Result<AgentConfig> {
    // Model discovery has no project, and Cursor is started with `--trust` for its
    // workspace. The directory goose happens to run in is not one to trust for that.
    let work_dir = if use_default_model && extensions.is_empty() {
        let workspace = Paths::in_state_dir("cursor-agent");
        std::fs::create_dir_all(&workspace)?;
        workspace.canonicalize()?
    } else {
        working_dir
    };
    Ok(AgentConfig {
        command: resolved_acp_command(CURSOR_AGENT_PROVIDER_NAME)?,
        args: vec![
            "--workspace".into(),
            work_dir.to_string_lossy().into_owned(),
            "--trust".into(),
            "acp".into(),
        ],
        env_remove: vec![],
        work_dir,
        mcp_servers: extension_configs_to_mcp_servers(extensions),
        session_config_options: vec![],
        model_config_option_id: Some("model".into()),
        mode_mapping: HashMap::from([
            (GooseMode::Auto, vec![MODE_AGENT.to_string()]),
            (GooseMode::Approve, vec![MODE_AGENT.to_string()]),
            (GooseMode::SmartApprove, vec![MODE_AGENT.to_string()]),
        ]),
    })
}

pub(crate) fn resolve_model(name: &str, available: &[String]) -> String {
    if available.iter().any(|id| id == name) {
        return name.to_owned();
    }

    // Saved CLI selections predate Cursor's ACP variant IDs.
    available
        .iter()
        .find(|id| {
            if name == "auto" {
                return *id == "default[]";
            }
            if let Some(base) = name.strip_suffix("-fast") {
                return id.strip_suffix("[fast=true]") == Some(base);
            }
            matches!(id.strip_prefix(name), Some("[]" | "[fast=false]"))
        })
        .cloned()
        .unwrap_or_else(|| name.to_owned())
}

#[test]
fn resolve_saved_cursor_models() {
    let models = [
        "default[]".into(),
        "composer-2.5[fast=true]".into(),
        "composer-2.5[fast=false]".into(),
    ];
    for (saved, expected) in [
        ("auto", "default[]"),
        ("composer-2.5-fast", "composer-2.5[fast=true]"),
        ("composer-2.5", "composer-2.5[fast=false]"),
    ] {
        assert_eq!(resolve_model(saved, &models), expected);
    }
    let exact = ["default[]".into(), "auto".into()];
    assert_eq!(resolve_model("auto", &exact), "auto");
    assert_eq!(resolve_model("auto", &[]), "auto");
}
