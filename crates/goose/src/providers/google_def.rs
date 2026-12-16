use std::time::Duration;

use anyhow::Result;
use futures::future::BoxFuture;
use oi_kit_providers::api_client::TlsConfig;
use oi_kit_providers::base::{ProviderDescriptor, ProviderMetadata};
use oi_kit_providers::google::{GoogleProvider, GOOGLE_API_HOST};

use crate::config::{Config, ExtensionConfig};
use crate::providers::base::ProviderDef;

pub struct GoogleProviderDef;

impl ProviderDescriptor for GoogleProviderDef {
    fn metadata() -> ProviderMetadata {
        GoogleProvider::metadata().with_setup(
            crate::providers::catalog::ProviderSetupMetadata::api_key(
                crate::providers::catalog::ProviderSetupGroup::Default,
            )
            .with_docs_url("https://aistudio.google.com/apikey"),
        )
    }
}

impl ProviderDef for GoogleProviderDef {
    type Provider = GoogleProvider;

    fn from_env(
        _extensions: Vec<ExtensionConfig>,
        tls_config: Option<TlsConfig>,
    ) -> BoxFuture<'static, Result<Self::Provider>> {
        Box::pin(from_env(tls_config))
    }
}

pub async fn from_env(tls_config: Option<TlsConfig>) -> Result<GoogleProvider> {
    let config = Config::global();
    let api_key: String = config.get_secret("GOOGLE_API_KEY")?;
    let host: String = config
        .get_param("GOOGLE_HOST")
        .unwrap_or_else(|_| GOOGLE_API_HOST.to_string());

    let thinking_budget = config.get_param("GEMINI25_THINKING_BUDGET").ok();

    let mut provider = GoogleProvider::new(
        host,
        api_key,
        tls_config,
        Some(crate::session_context::session_id_request_builder()),
        thinking_budget,
    )?;

    if let Ok(timeout_secs) = config.get_param::<u64>("GOOGLE_TIMEOUT") {
        provider = provider.with_timeout(Duration::from_secs(timeout_secs))?;
    }

    Ok(provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oi_kit_providers::base::Provider;

    #[tokio::test]
    async fn from_env_applies_google_timeout() {
        let _guard = env_lock::lock_env([
            ("GOOGLE_API_KEY", Some("test-google-key")),
            ("GOOGLE_TIMEOUT", Some("900")),
        ]);
        let provider = from_env(None).await.expect("GoogleProvider should build");
        assert_eq!(provider.get_name(), "google");
    }
}
