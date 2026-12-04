use crate::config::{paths::Paths, Config};
use crate::conversation::message::Message;
use crate::providers::api_client::TlsConfig;
use crate::providers::base::{ConfigKey, MessageStream, Provider, ProviderDef, ProviderMetadata};
use crate::providers::private_file::write_private_file;
use anyhow::Result;
use async_trait::async_trait;
use futures::future::BoxFuture;
use oi_kit_providers::chatgpt_codex::{
    ChatGptCodexProvider as Codex, TokenCache, CHATGPT_CODEX_PROVIDER_NAME,
};
use oi_kit_providers::{errors::ProviderError, model::ModelConfig};
use rmcp::model::Tool;

pub use oi_kit_providers::chatgpt_codex::{
    reasoning_levels_for_model, ChatGptCodexModelAttrs, CHATGPT_CODEX_DEFAULT_MODEL,
    CHATGPT_CODEX_KNOWN_MODELS,
};

const CHATGPT_CODEX_DOC_URL: &str = "https://openai.com/chatgpt";

pub(crate) fn token_cache() -> TokenCache {
    TokenCache::new(
        Paths::in_config_dir("chatgpt_codex/tokens.json"),
        write_private_file,
    )
}

#[derive(serde::Serialize)]
pub struct ChatGptCodexProvider {
    #[serde(skip)]
    inner: Codex,
}

impl ChatGptCodexProvider {
    pub async fn cleanup() -> Result<()> {
        token_cache().clear();
        Ok(())
    }

    pub async fn from_env(_tls_config: Option<TlsConfig>) -> Result<Self> {
        Ok(Self {
            inner: Codex::new(
                token_cache(),
                "goose",
                Some(crate::session_context::session_id_request_builder()),
            ),
        })
    }
}

impl oi_kit_providers::base::ProviderDescriptor for ChatGptCodexProvider {
    fn metadata() -> ProviderMetadata {
        ProviderMetadata::new(
            CHATGPT_CODEX_PROVIDER_NAME,
            "ChatGPT Codex",
            "Use your ChatGPT Plus/Pro subscription for GPT-5 Codex models via OAuth",
            CHATGPT_CODEX_DEFAULT_MODEL,
            CHATGPT_CODEX_KNOWN_MODELS
                .iter()
                .map(|model| model.name)
                .collect(),
            CHATGPT_CODEX_DOC_URL,
            vec![ConfigKey::new_oauth(
                "CHATGPT_CODEX_TOKEN",
                true,
                true,
                None,
                false,
            )],
        )
        .with_setup(
            crate::providers::catalog::ProviderSetupMetadata::new(
                crate::providers::catalog::ProviderSetupCategory::Model,
                crate::providers::catalog::ProviderSetupMethod::OauthDeviceCode,
                crate::providers::catalog::ProviderSetupGroup::Default,
            )
            .with_docs_url("https://chatgpt.com")
            .with_native_connect_query("ChatGPT Codex")
            .with_capabilities(false, true, false),
        )
    }
}

impl ProviderDef for ChatGptCodexProvider {
    type Provider = Self;

    fn from_env(
        _extensions: Vec<crate::config::ExtensionConfig>,
        tls_config: Option<crate::providers::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<Self::Provider>> {
        Box::pin(Self::from_env(tls_config))
    }
}

#[async_trait]
impl Provider for ChatGptCodexProvider {
    fn get_name(&self) -> &str {
        self.inner.get_name()
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        if model_config.thinking_effort().is_some() {
            return self
                .inner
                .stream(model_config, system, messages, tools)
                .await;
        }

        let effort = Config::global()
            .get_chatgpt_codex_reasoning_effort()
            .map(String::from)
            .unwrap_or_else(|_| "medium".to_string());
        self.inner
            .stream_with_reasoning_effort(model_config, system, messages, tools, &effort)
            .await
    }

    async fn configure_oauth(&self) -> Result<(), ProviderError> {
        self.inner.configure_oauth().await
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        self.inner.fetch_supported_models().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::serial]
    fn inventory_configured_uses_oauth_token_cache() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().to_string_lossy();
        let _guard = env_lock::lock_env([("GOOSE_PATH_ROOT", Some(root_path.as_ref()))]);
        let cache = token_cache();
        cache.clear();
        assert!(!cache.has_token());

        let path = Paths::in_config_dir("chatgpt_codex/tokens.json");
        write_private_file(&path, r#"{"access_token":"access","refresh_token":"refresh","expires_at":"2099-01-01T00:00:00Z","account_id":"account"}"#).unwrap();
        assert!(cache.has_token());
    }
}
