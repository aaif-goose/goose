mod acp_tooling;
pub mod amp_acp;
pub mod antigravity_acp;
pub mod anthropic {
    pub use oi_kit_providers::anthropic::*;
}
pub mod anthropic_def;
pub mod api_client {
    pub use oi_kit_providers::api_client::*;
}
pub mod avian;
pub mod azure;
pub mod azure_foundry_def;
pub mod azureauth;
pub mod base;
#[cfg(feature = "aws-providers")]
pub mod bedrock;
pub mod canonical {
    pub use oi_kit_providers::canonical::*;
}
pub mod canonical_cost;
mod catalog_util;
pub mod catalog {
    pub use super::catalog_util::*;
}
pub mod chatgpt_codex;
pub mod claude_acp;
pub mod claude_code;
pub(crate) mod cli_common;
pub mod codex;
pub mod codex_acp;
pub mod command_auth;
pub mod copilot_acp;
pub mod cursor_agent;
pub mod custom_provider_config;
pub mod databricks_def;
pub mod databricks_v2_def;
pub mod formats;
mod gcpauth;
pub mod gcpvertexai;
pub mod gemini_cli;
pub mod gemini_oauth;
pub mod githubcopilot;
pub mod google {
    pub use oi_kit_providers::google::*;
}
pub mod gondola;
pub mod google_def;
pub mod http_status {
    pub use oi_kit_providers::http_status::*;
}
pub mod huggingface;
pub mod huggingface_auth;
mod init;
pub mod inventory;
pub mod kimicode;
pub mod litellm;
#[cfg(feature = "local-inference")]
pub mod local_inference;
pub mod muse_code_def;
pub mod nanogpt;
pub mod oauth;
pub mod oauth_device_flow;
pub mod ollama {
    pub use oi_kit_providers::ollama::*;
}
pub mod ollama_cloud;
pub mod ollama_def;
pub mod openai {
    pub use oi_kit_providers::openai::*;
}
pub mod openai_compatible {
    pub use oi_kit_providers::openai_compatible::*;
}
pub mod openrouter {
    pub use oi_kit_providers::openrouter::*;
}
pub mod openrouter_def;
pub mod pi_acp;
pub(crate) mod private_file;
pub mod provider_registry;
pub mod provider_secrets;
pub mod provider_test;
mod retry {
    pub use oi_kit_providers::retry::*;
}
pub mod openai_def;
#[cfg(feature = "aws-providers")]
pub mod sagemaker_tgi;
pub mod snowflake {
    pub use oi_kit_providers::snowflake::*;
}
pub mod snowflake_def;
pub mod testprovider;
pub mod tetrate;
pub mod toolshim;
pub mod usage_estimator;
pub mod utils;
pub mod vibe_acp;

pub mod xai;
pub mod xai_oauth;

pub fn is_acp_provider(name: &str) -> bool {
    matches!(
        name,
        amp_acp::AMP_ACP_PROVIDER_NAME
            | antigravity_acp::ANTIGRAVITY_ACP_PROVIDER_NAME
            | claude_acp::CLAUDE_ACP_PROVIDER_NAME
            | codex_acp::CODEX_ACP_PROVIDER_NAME
            | copilot_acp::COPILOT_ACP_PROVIDER_NAME
            | cursor_agent::CURSOR_AGENT_PROVIDER_NAME
            | pi_acp::PI_ACP_PROVIDER_NAME
            | vibe_acp::VIBE_ACP_PROVIDER_NAME
    )
}

pub(crate) fn provider_managed_model(name: &str) -> Option<String> {
    let token = match name {
        claude_code::CLAUDE_CODE_PROVIDER_NAME => claude_code::CLAUDE_CODE_DEFAULT_MODEL,
        _ if is_acp_provider(name) => crate::acp::ACP_CURRENT_MODEL,
        _ => return None,
    };
    Some(token.to_owned())
}

pub(crate) use init::maps_all_responses_efforts;
pub use init::{
    catalog_provider_id, cleanup_provider, create, create_with_default_model, get_from_registry,
    inventory_identity, providers, refresh_custom_providers,
};
pub use retry::{retry_operation, RetryConfig};
