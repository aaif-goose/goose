use crate::api_client::{ApiClient, AuthMethod, DEFAULT_PROVIDER_TIMEOUT_SECS};
use crate::base::MessageStream;
use crate::conversation::message::Message;
use crate::errors::ProviderError;
use crate::openai_compatible::handle_status;
use crate::retry::ProviderRetry;

use crate::base::{known_models_from_registry, ConfigKey, Provider, ProviderMetadata};
use crate::formats::google::{
    create_request_with_thinking_budget, normalize_service_tier, response_to_streaming_message,
    SERVICE_TIER_KEY,
};
use crate::model::ModelConfig;
use crate::request_log::{start_log, LoggerHandleExt};
use anyhow::Result;
use async_stream::try_stream;
use async_trait::async_trait;
use futures::TryStreamExt;
use rmcp::model::Tool;
use serde_json::Value;
use std::collections::HashSet;
use std::io;
use std::time::Duration;
use tokio::pin;
use tokio_stream::StreamExt;
use tokio_util::codec::{FramedRead, LinesCodec};
use tokio_util::io::StreamReader;

pub const GOOGLE_PROVIDER_NAME: &str = "google";
pub const GOOGLE_API_HOST: &str = "https://generativelanguage.googleapis.com";
pub const GOOGLE_DEFAULT_MODEL: &str = "gemini-2.5-pro";

pub const GOOGLE_DOC_URL: &str = "https://ai.google.dev/gemini-api/docs/models";

#[derive(Debug, serde::Serialize)]
pub struct GoogleProvider {
    #[serde(skip)]
    api_client: ApiClient,
    #[serde(skip)]
    name: String,
    #[serde(skip)]
    thinking_budget: Option<i32>,
}

impl GoogleProvider {
    pub fn new(
        host: String,
        api_key: String,
        tls_config: Option<crate::api_client::TlsConfig>,
        request_builder: Option<crate::api_client::RequestBuilderDecorator>,
        thinking_budget: Option<i32>,
    ) -> Result<Self> {
        let auth = AuthMethod::ApiKey {
            header_name: "x-goog-api-key".to_string(),
            key: api_key,
        };

        let mut api_client = ApiClient::new_with_tls(host, auth, tls_config)?
            .with_header("Content-Type", "application/json")?;
        if let Some(request_builder) = request_builder {
            api_client = api_client.with_request_builder(request_builder);
        }

        Ok(Self {
            api_client,
            name: GOOGLE_PROVIDER_NAME.to_string(),
            thinking_budget,
        })
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Result<Self> {
        self.api_client = self.api_client.with_timeout(timeout)?;
        Ok(self)
    }

    async fn post_stream(
        &self,
        model_config: &ModelConfig,
        payload: &Value,
    ) -> Result<reqwest::Response, ProviderError> {
        let path = format!(
            "v1beta/models/{}:streamGenerateContent?alt=sse",
            model_config.model_name
        );
        let response = self
            .api_client
            .request(&path)
            .model_headers(model_config)?
            .streaming(true)
            .response_post(payload)
            .await?;
        handle_status(response).await
    }
}

impl crate::base::ProviderDescriptor for GoogleProvider {
    fn metadata() -> ProviderMetadata {
        ProviderMetadata::with_models(
            GOOGLE_PROVIDER_NAME,
            "Google Gemini (API Key)",
            "Gemini models from Google AI",
            GOOGLE_DEFAULT_MODEL,
            known_models_from_registry(GOOGLE_PROVIDER_NAME, GOOGLE_PROVIDER_NAME),
            GOOGLE_DOC_URL,
            vec![
                ConfigKey::new("GOOGLE_API_KEY", true, true, None, true),
                ConfigKey::new("GOOGLE_HOST", false, false, Some(GOOGLE_API_HOST), false),
                ConfigKey::new("GOOGLE_SERVICE_TIER", false, false, None, false),
                ConfigKey::new(
                    "GOOGLE_TIMEOUT",
                    false,
                    false,
                    Some(&DEFAULT_PROVIDER_TIMEOUT_SECS.to_string()),
                    false,
                ),
            ],
        )
        .with_setup_steps(vec![
            "Go to https://aistudio.google.com and sign in with your Google account",
            "Click 'Get API key' on the left sidebar",
            "Create a new API key or select an existing one",
            "Copy the key and paste it above",
        ])
    }
}

#[async_trait]
impl Provider for GoogleProvider {
    fn get_name(&self) -> &str {
        &self.name
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        let mut models = Vec::new();
        let mut seen_page_tokens = HashSet::new();
        let mut path = "v1beta/models".to_string();

        loop {
            let response = self.api_client.request(&path).response_get().await?;
            let json: Value = handle_status(response).await?.json().await?;
            let page_models = json
                .get("models")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ProviderError::RequestFailed(
                        "Missing 'models' array in Google models response".to_string(),
                    )
                })?;
            models.extend(
                page_models
                    .iter()
                    .filter_map(|model| model.get("name").and_then(Value::as_str))
                    .map(|name| name.rsplit('/').next().unwrap_or(name).to_string()),
            );

            let Some(token) = json
                .get("nextPageToken")
                .and_then(Value::as_str)
                .filter(|token| !token.is_empty())
            else {
                models.sort();
                return Ok(models);
            };
            if !seen_page_tokens.insert(token.to_string()) {
                return Err(ProviderError::RequestFailed(
                    "Google models response returned a repeated page token".to_string(),
                ));
            }
            path = format!("v1beta/models?pageToken={}", urlencoding::encode(token));
        }
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let payload = create_request_with_thinking_budget(
            model_config,
            system,
            messages,
            tools,
            self.thinking_budget,
        )?;
        let mut log = start_log(model_config, &payload)?;

        let response = self
            .with_retry(|| async { self.post_stream(model_config, &payload).await })
            .await
            .inspect_err(|e| {
                let _ = log.error(e);
            })?;

        let header_tier = response
            .headers()
            .get("x-gemini-service-tier")
            .and_then(|v| v.to_str().ok())
            .and_then(normalize_service_tier);
        let stream = response.bytes_stream().map_err(io::Error::other);

        Ok(Box::pin(try_stream! {
            let stream_reader = StreamReader::new(stream);
            let framed = FramedRead::new(stream_reader, LinesCodec::new())
                .map_err(anyhow::Error::from);
            let message_stream = response_to_streaming_message(framed);
            pin!(message_stream);
            while let Some(message) = message_stream.next().await {
                let (message, mut usage) = message.map_err(|e| {
                    e.downcast::<ProviderError>()
                        .unwrap_or_else(ProviderError::stream_decode_error)
                })?;
                if let (Some(usage), Some(tier)) = (usage.as_mut(), header_tier.as_ref()) {
                    let map = usage.additional_data.get_or_insert_with(serde_json::Map::new);
                    map.entry(SERVICE_TIER_KEY.to_string())
                        .or_insert_with(|| Value::String(tier.clone()));
                }
                if message.is_some() || usage.is_some() {
                    log.write(&message, usage.as_ref().map(|f| f.usage).as_ref())?;
                }
                yield (message, usage);
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::ProviderDescriptor;

    #[test]
    fn metadata_comes_from_the_registry() {
        let metadata = GoogleProvider::metadata();
        assert!(
            metadata
                .known_models
                .iter()
                .any(|model| model.name == GOOGLE_DEFAULT_MODEL),
            "default model should be in the catalog-backed picker"
        );
        let pro = metadata
            .known_models
            .iter()
            .find(|model| model.name == "gemini-2.5-pro")
            .unwrap();
        assert_eq!(pro.context_limit, Some(1_048_576));
        assert!(metadata
            .config_keys
            .iter()
            .any(|key| key.name == "GOOGLE_SERVICE_TIER" && !key.required));
        assert!(metadata
            .config_keys
            .iter()
            .any(|key| key.name == "GOOGLE_TIMEOUT"
                && !key.required
                && key.default.as_deref() == Some("600")));
    }

    #[test]
    fn with_timeout_updates_underlying_api_client() {
        let provider = GoogleProvider::new(
            GOOGLE_API_HOST.to_string(),
            "test-key".to_string(),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            provider.api_client.timeout(),
            Duration::from_secs(DEFAULT_PROVIDER_TIMEOUT_SECS)
        );
        let provider = provider.with_timeout(Duration::from_secs(900)).unwrap();
        assert_eq!(provider.api_client.timeout(), Duration::from_secs(900));
    }
}
