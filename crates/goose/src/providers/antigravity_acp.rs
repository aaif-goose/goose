use anyhow::Result;
use futures::future::BoxFuture;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::acp::{
    configured_model_for_provider, extension_configs_to_mcp_servers, AcpProvider,
    AcpProviderConfig, ACP_CURRENT_MODEL,
};
use crate::config::search_path::SearchPaths;
use crate::config::{Config, GooseMode};
use crate::providers::base::{
    current_working_dir, ProviderDef, ProviderDescriptor, ProviderMetadata,
};
use crate::providers::catalog::ProviderSetupMetadata;

pub(crate) const ANTIGRAVITY_ACP_PROVIDER_NAME: &str = "antigravity-acp";
const ANTIGRAVITY_ACP_DOC_URL: &str = "https://antigravity.google/docs/cli";
pub(crate) const ANTIGRAVITY_ACP_BINARY: &str = "agy";

pub struct AntigravityAcpProvider;

impl oi_kit_providers::base::ProviderDescriptor for AntigravityAcpProvider {
    fn metadata() -> ProviderMetadata {
        ProviderMetadata::new(
            ANTIGRAVITY_ACP_PROVIDER_NAME,
            "Antigravity CLI",
            "Use PatBeam with your Google Antigravity account via the Antigravity CLI (ACP).",
            ANTIGRAVITY_ACP_DOC_URL,
            vec![],
        )
        .with_setup_steps(vec![
            "Install the Antigravity CLI: `curl -fsSL https://antigravity.google/cli/install.sh | bash`",
            "Sign in with your Google account: `agy login`",
        ])
        .with_setup(
            ProviderSetupMetadata::cli_agent(
                ANTIGRAVITY_ACP_BINARY,
                &["antigravity-acp", "antigravity", "agy"],
            )
            .with_docs_url(ANTIGRAVITY_ACP_DOC_URL)
            .with_capabilities(true, true, true),
        )
    }
}

impl AntigravityAcpProvider {
    fn create(
        extensions: Vec<crate::config::ExtensionConfig>,
        working_dir: PathBuf,
        use_default_model: bool,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        Box::pin(async move {
            let config = Config::global();
            let resolved_command = SearchPaths::builder()
                .with_npm()
                .resolve(ANTIGRAVITY_ACP_BINARY)?;
            let goose_mode = config.resolve_goose_mode()?;
            let model = if use_default_model {
                ACP_CURRENT_MODEL.to_string()
            } else {
                configured_model_for_provider(config, ANTIGRAVITY_ACP_PROVIDER_NAME)
            };

            let mut args = vec![
                "acp".to_string(),
                "--stdio".to_string(),
                "--disable-telemetry".to_string(),
            ];
            if goose_mode == GooseMode::Auto {
                args.push("--dangerously-skip-permissions".to_string());
            }

            let session_config_options = if model == ACP_CURRENT_MODEL {
                vec![]
            } else {
                vec![("model".to_string(), model)]
            };

            let mode_mapping = HashMap::from([
                (GooseMode::Auto, vec!["auto".to_string()]),
                (
                    GooseMode::SmartApprove,
                    vec!["accept-edits".to_string(), "default".to_string()],
                ),
                (GooseMode::Approve, vec!["default".to_string()]),
            ]);

            let provider_config = AcpProviderConfig {
                command: resolved_command,
                args,
                env_remove: vec![],
                work_dir: working_dir,
                mcp_servers: extension_configs_to_mcp_servers(&extensions),
                session_mode_id: mode_mapping[&goose_mode].first().cloned(),
                session_config_options,
                model_config_option_id: Some("model".to_string()),
                mode_mapping,
            };

            let metadata = Self::metadata();
            AcpProvider::connect(metadata.name, goose_mode, provider_config).await
        })
    }
}

impl ProviderDef for AntigravityAcpProvider {
    type Provider = AcpProvider;
    const SESSION_BOUND: bool = true;
    const RUNS_OWN_TOOL_LOOP: bool = true;

    fn from_env(
        extensions: Vec<crate::config::ExtensionConfig>,
        tls_config: Option<crate::providers::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        Self::from_env_with_working_dir(extensions, current_working_dir(), tls_config)
    }

    fn from_env_with_working_dir(
        extensions: Vec<crate::config::ExtensionConfig>,
        working_dir: PathBuf,
        _tls_config: Option<crate::providers::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        Self::create(extensions, working_dir, false)
    }

    fn from_env_with_default_model(
        extensions: Vec<crate::config::ExtensionConfig>,
        _tls_config: Option<crate::providers::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        Self::create(extensions, current_working_dir(), true)
    }
}
