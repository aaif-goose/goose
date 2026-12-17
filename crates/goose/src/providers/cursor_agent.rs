use anyhow::Result;
use futures::future::BoxFuture;
use std::path::PathBuf;

use super::acp_tooling::resolved_acp_command;
use super::base::{
    current_working_dir, ConfigKey, ProviderDef, ProviderDescriptor, ProviderMetadata,
};
use super::catalog::ProviderSetupMetadata;
use crate::acp::{extension_configs_to_mcp_servers, AcpProvider, AcpProviderConfig};
use crate::config::{Config, ExtensionConfig};

pub(crate) const CURSOR_AGENT_PROVIDER_NAME: &str = "cursor-agent";
const CURSOR_AGENT_DOC_URL: &str = "https://cursor.com/cli";

pub struct CursorAgentProvider;

impl ProviderDescriptor for CursorAgentProvider {
    fn metadata() -> ProviderMetadata {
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
            "Choose a project you trust. goose starts Cursor with `--trust` for that directory.",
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
}

impl ProviderDef for CursorAgentProvider {
    type Provider = AcpProvider;
    const SESSION_BOUND: bool = true;
    const RUNS_OWN_TOOL_LOOP: bool = true;

    fn from_env(
        extensions: Vec<ExtensionConfig>,
        tls_config: Option<super::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        Self::from_env_with_working_dir(extensions, current_working_dir(), tls_config)
    }

    fn from_env_with_working_dir(
        extensions: Vec<ExtensionConfig>,
        working_dir: PathBuf,
        _tls_config: Option<super::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        Box::pin(async move { Self::connect(working_dir, &extensions).await })
    }

    fn from_env_with_default_model(
        extensions: Vec<ExtensionConfig>,
        tls_config: Option<super::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        if !extensions.is_empty() {
            return Self::from_env(extensions, tls_config);
        }
        Box::pin(async {
            // Model discovery has no project. Don't trust the desktop process's working directory.
            let workspace = tempfile::tempdir()?;
            Self::connect(workspace.path().canonicalize()?, &[]).await
        })
    }
}

impl CursorAgentProvider {
    async fn connect(work_dir: PathBuf, extensions: &[ExtensionConfig]) -> Result<AcpProvider> {
        let config = AcpProviderConfig {
            command: resolved_acp_command(CURSOR_AGENT_PROVIDER_NAME)?,
            args: vec![
                "--workspace".into(),
                work_dir.to_string_lossy().into_owned(),
                "--trust".into(),
                "acp".into(),
            ],
            env: vec![],
            env_remove: vec![],
            work_dir,
            mcp_servers: extension_configs_to_mcp_servers(extensions),
            session_mode_id: Some("agent".into()),
            session_config_options: vec![],
            model_config_option_id: Some("model".into()),
            mode_mapping: Default::default(),
            notification_callback: None,
        };
        AcpProvider::connect(
            CURSOR_AGENT_PROVIDER_NAME.into(),
            Config::global().resolve_goose_mode()?,
            config,
        )
        .await
    }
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
