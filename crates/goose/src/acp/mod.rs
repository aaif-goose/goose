mod agent_session;
mod common;
pub(crate) mod handoff;
#[cfg(feature = "acp-http")]
mod mcp_app_proxy;
mod response_builder;
pub mod server;
pub mod server_factory;
pub(crate) mod tool_call_notifier;
#[cfg(feature = "acp-http")]
pub mod transport;

pub(crate) use agent_session::resolve_extensions_for_mcp;
pub use agent_session::{
    extension_configs_to_mcp_servers, AgentConfig, AgentSession, ACP_CURRENT_MODEL,
};
pub use common::PermissionDecision;
pub use goose_acp_types::{custom_notifications, custom_requests};

pub(crate) const CREDITS_EXHAUSTED_REASON: &str = "credits_exhausted";
pub(crate) const TURN_FAILED_REASON: &str = "turn_failed";

pub(crate) fn configured_model_for_provider(
    config: &crate::config::Config,
    provider_name: &str,
) -> String {
    if config.get_goose_provider().ok().as_deref() == Some(provider_name) {
        config
            .get_goose_model()
            .unwrap_or_else(|_| ACP_CURRENT_MODEL.to_string())
    } else {
        ACP_CURRENT_MODEL.to_string()
    }
}

// The text repeats `error` for callers that print only the top of the chain. The chain
// keeps it, because that is where `is_auth_required` looks for the agent's own error.
pub(crate) fn explained(what: impl std::fmt::Display, error: anyhow::Error) -> anyhow::Error {
    let message = format!("{what}: {error}");
    error.context(message)
}

pub(crate) fn is_auth_required(error: &anyhow::Error) -> bool {
    error.chain().any(|source| {
        source
            .downcast_ref::<oi_kit_acp::client::Error>()
            .is_some_and(oi_kit_acp::client::Error::is_auth_required)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_model_is_not_reused_for_another_provider() {
        let directory = tempfile::tempdir().unwrap();
        let config =
            crate::config::Config::new(directory.path().join("config.yaml"), "test").unwrap();
        config.set_goose_provider("openai").unwrap();
        config.set_goose_model("gpt-5").unwrap();

        assert_eq!(
            configured_model_for_provider(&config, "copilot-acp"),
            ACP_CURRENT_MODEL
        );
    }

    #[test]
    fn configured_model_is_used_for_the_active_provider() {
        let directory = tempfile::tempdir().unwrap();
        let config =
            crate::config::Config::new(directory.path().join("config.yaml"), "test").unwrap();
        config.set_goose_provider("pi-acp").unwrap();
        config.set_goose_model("anthropic/claude-sonnet-4").unwrap();

        assert_eq!(
            configured_model_for_provider(&config, "pi-acp"),
            "anthropic/claude-sonnet-4"
        );
    }

    #[test]
    fn identifies_typed_auth_required_errors() {
        let error = anyhow::Error::new(oi_kit_acp::client::Error {
            code: -32000,
            message: "Authentication required".to_string(),
            data: None,
        });

        assert!(is_auth_required(&error));
    }

    #[test]
    fn does_not_classify_other_acp_errors_as_authentication() {
        let error = anyhow::Error::new(oi_kit_acp::client::Error {
            code: -32603,
            message: "Internal error".to_string(),
            data: None,
        });

        assert!(!is_auth_required(&error));
    }
}
