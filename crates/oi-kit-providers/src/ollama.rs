use super::api_client::ApiClient;
use super::base::{ConfigKey, MessageStream, ModelInfo, Provider, ProviderMetadata};
use super::openai_compatible::handle_status;
use super::retry::{ProviderRetry, RetryConfig};
use crate::api_client::{AuthMethod, TlsConfig};
use crate::base::ProviderDescriptor;
use crate::conversation::message::Message;
use crate::declarative::{DeclarativeProviderConfig, KeyResolver};
use crate::errors::ProviderError;
use crate::formats::ollama::{create_request, response_to_streaming_message_ollama};
use crate::images::ImageFormat;
use crate::model::ModelConfig;
use crate::request_log::{start_log, LoggerHandleExt, RequestLogHandle};
use crate::thinking::ThinkingEffort;
use anyhow::{Error, Result};
use async_stream::try_stream;
use async_trait::async_trait;
use futures::TryStreamExt;
use reqwest::{Response, StatusCode};
use rmcp::model::Tool;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tokio::pin;
use tokio_stream::StreamExt;
use tokio_util::codec::{FramedRead, LinesCodec};
use tokio_util::io::StreamReader;
use url::Url;

pub const OLLAMA_PROVIDER_NAME: &str = "ollama";
pub const OLLAMA_HOST: &str = "localhost";
pub const OLLAMA_TIMEOUT: u64 = 600;
pub const OLLAMA_DEFAULT_PORT: u16 = 11434;
pub const OLLAMA_DEFAULT_MODEL: &str = "qwen3";
pub const OLLAMA_KNOWN_MODELS: &[&str] = &[
    OLLAMA_DEFAULT_MODEL,
    "qwen3-vl",
    "qwen3-coder:30b",
    "qwen3-coder:480b-cloud",
];
pub const OLLAMA_DOC_URL: &str = "https://ollama.com/library";

// Ollama-specific retry config: large models can take 30-120s to load into memory,
// during which Ollama returns 500 errors. Use more retries with gradual backoff
// to wait for the model to become ready.
const OLLAMA_MAX_RETRIES: usize = 10;
const OLLAMA_INITIAL_RETRY_INTERVAL_MS: u64 = 2000;
const OLLAMA_BACKOFF_MULTIPLIER: f64 = 1.5;
const OLLAMA_MAX_RETRY_INTERVAL_MS: u64 = 15_000;
const SHOW_INFO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
struct OllamaCapabilities {
    thinking: bool,
    vision: bool,
}

/// Provider settings resolved from `config::Config` at construction time.
///
/// All values that the Ollama provider reads out of the global config are
/// resolved once, up front, and carried here. This keeps the streaming hot
/// path free of config lookups and makes the provider's config dependencies
/// explicit at the construction boundary.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OllamaOptions {
    /// Context cap from `GOOSE_INPUT_LIMIT`: limits what goose sends to
    /// Ollama. `None` when unset, zero, or invalid. It never changes the
    /// context window Ollama loads; set `OLLAMA_CONTEXT_LENGTH` or a Modelfile
    /// `num_ctx` for that.
    pub input_limit: Option<usize>,
    /// Whether to keep `stream_options` in the request (`OLLAMA_STREAM_USAGE`,
    /// default `true`).
    pub stream_usage: bool,
    /// Per-chunk stream timeout in seconds, resolved from
    /// `OLLAMA_STREAM_TIMEOUT` > `GOOSE_STREAM_TIMEOUT` > `OLLAMA_TIMEOUT` >
    /// default (120s).
    pub chunk_timeout_secs: u64,
}

impl Default for OllamaOptions {
    fn default() -> Self {
        Self {
            input_limit: None,
            stream_usage: true,
            chunk_timeout_secs: OLLAMA_DEFAULT_CHUNK_TIMEOUT_SECS,
        }
    }
}

#[derive(serde::Serialize)]
pub struct OllamaProvider {
    #[serde(skip)]
    api_client: ApiClient,
    name: String,
    catalog_provider_id: Option<String>,
    custom_models: Option<Vec<ModelInfo>>,
    dynamic_models: Option<bool>,
    skip_canonical_filtering: bool,
    options: OllamaOptions,
    #[serde(skip)]
    capabilities: Mutex<HashMap<String, OllamaCapabilities>>,
    #[serde(skip)]
    context_limits: Mutex<HashMap<String, usize>>,
}

pub struct OllamaProviderBuilder {
    api_client: ApiClient,
    name: String,
    catalog_provider_id: Option<String>,
    custom_models: Option<Vec<ModelInfo>>,
    dynamic_models: Option<bool>,
    skip_canonical_filtering: bool,
    options: OllamaOptions,
}

impl OllamaProviderBuilder {
    pub fn new(api_client: ApiClient) -> Self {
        Self {
            api_client,
            name: OLLAMA_PROVIDER_NAME.to_string(),
            catalog_provider_id: None,
            custom_models: None,
            dynamic_models: None,
            skip_canonical_filtering: false,
            options: OllamaOptions::default(),
        }
    }

    pub fn api_client(mut self, api_client: ApiClient) -> Self {
        self.api_client = api_client;
        self
    }

    pub fn map_api_client(mut self, f: impl FnOnce(ApiClient) -> ApiClient) -> Self {
        self.api_client = f(self.api_client);
        self
    }

    pub fn try_map_api_client(
        mut self,
        f: impl FnOnce(ApiClient) -> Result<ApiClient>,
    ) -> Result<Self> {
        self.api_client = f(self.api_client)?;
        Ok(self)
    }

    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn catalog_provider_id(mut self, catalog_provider_id: impl Into<String>) -> Self {
        self.catalog_provider_id = Some(catalog_provider_id.into());
        self
    }

    pub fn custom_models(mut self, custom_models: Option<Vec<ModelInfo>>) -> Self {
        self.custom_models = custom_models;
        self
    }

    pub fn dynamic_models(mut self, dynamic_models: Option<bool>) -> Self {
        self.dynamic_models = dynamic_models;
        self
    }

    pub fn skip_canonical_filtering(mut self, skip_canonical_filtering: bool) -> Self {
        self.skip_canonical_filtering = skip_canonical_filtering;
        self
    }

    pub fn options(mut self, options: OllamaOptions) -> Self {
        self.options = options;
        self
    }

    pub fn build(self) -> OllamaProvider {
        OllamaProvider {
            api_client: self.api_client,
            name: self.name,
            catalog_provider_id: self.catalog_provider_id,
            custom_models: self.custom_models,
            dynamic_models: self.dynamic_models,
            skip_canonical_filtering: self.skip_canonical_filtering,
            options: self.options,
            capabilities: Mutex::new(HashMap::new()),
            context_limits: Mutex::new(HashMap::new()),
        }
    }
}

impl OllamaProvider {
    pub fn new(
        api_client: ApiClient,
        name: String,
        skip_canonical_filtering: bool,
        options: OllamaOptions,
    ) -> Self {
        OllamaProviderBuilder::new(api_client)
            .name(name)
            .skip_canonical_filtering(skip_canonical_filtering)
            .options(options)
            .build()
    }

    pub fn with_options(mut self, options: OllamaOptions) -> Self {
        self.options = options;
        self
    }

    async fn fetch_models_from_api(&self) -> Result<Vec<String>, ProviderError> {
        fetch_ollama_model_names(&self.api_client)
            .await?
            .ok_or_else(|| ProviderError::RequestFailed("No models array in response".to_string()))
    }

    async fn reasoning_effort(&self, model_config: &ModelConfig) -> Option<&'static str> {
        let level = match model_config.thinking_effort()? {
            ThinkingEffort::Off => return Some("none"),
            ThinkingEffort::Low => "low",
            ThinkingEffort::Medium => "medium",
            ThinkingEffort::High | ThinkingEffort::Max => "high",
        };
        let supports_thinking = match self.model_capabilities(&model_config.model_name).await {
            Some(capabilities) => capabilities.thinking,
            None => model_config.is_reasoning_model(),
        };
        supports_thinking.then_some(level)
    }

    async fn model_capabilities(&self, model: &str) -> Option<OllamaCapabilities> {
        if let Some(cached) = cached(&self.capabilities, model) {
            return Some(cached);
        }
        self.cache_show_info(model).await;
        cached(&self.capabilities, model)
    }

    async fn model_context_limit(&self, model: &str) -> Option<usize> {
        if let Some(cached) = cached(&self.context_limits, model) {
            return Some(cached);
        }
        self.cache_show_info(model).await;
        cached(&self.context_limits, model)
    }

    async fn cache_show_info(&self, model: &str) {
        let Some(json) = tokio::time::timeout(SHOW_INFO_TIMEOUT, self.fetch_show_json(model))
            .await
            .ok()
            .flatten()
        else {
            return;
        };
        if let Some(capabilities) = Self::parse_capabilities(&json) {
            if let Ok(mut cache) = self.capabilities.lock() {
                cache.insert(model.to_string(), capabilities);
            }
        }
        if let Some(limit) = Self::parse_context_limit(&json) {
            if let Ok(mut cache) = self.context_limits.lock() {
                cache.insert(model.to_string(), limit);
            }
        }
    }

    async fn fetch_show_json(&self, model: &str) -> Option<Value> {
        let response = self
            .api_client
            .request("api/show")
            .response_post(&json!({ "model": model }))
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json().await.ok()
    }

    fn parse_capabilities(json: &Value) -> Option<OllamaCapabilities> {
        let capabilities = json.get("capabilities")?.as_array()?;
        let has = |name| {
            capabilities
                .iter()
                .any(|capability| capability.as_str() == Some(name))
        };
        Some(OllamaCapabilities {
            thinking: has("thinking"),
            vision: has("vision"),
        })
    }

    fn parse_context_limit(json: &Value) -> Option<usize> {
        json.get("model_info")?
            .as_object()?
            .iter()
            .find(|(key, _)| key.ends_with(".context_length"))?
            .1
            .as_u64()
            .map(|limit| limit as usize)
    }

    /// Context window Ollama currently serves for `model`, from `/api/ps`.
    ///
    /// `/api/show` reports the trained maximum, which can be larger than the
    /// window the daemon actually loads. `/api/ps` reports the loaded window,
    /// so it is the only trustworthy source once the model is running.
    async fn loaded_context_limit(&self, model: &str) -> Option<usize> {
        let response = tokio::time::timeout(
            SHOW_INFO_TIMEOUT,
            self.api_client.request("api/ps").response_get(),
        )
        .await
        .ok()?
        .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let json: Value = response.json().await.ok()?;
        Self::parse_loaded_context_limit(&json, model)
    }

    fn parse_loaded_context_limit(json: &Value, model: &str) -> Option<usize> {
        let models = json.get("models")?.as_array()?;
        models.iter().find_map(|entry| {
            let name = entry.get("name").or_else(|| entry.get("model"))?.as_str()?;
            let matches =
                name == model || (!model.contains(':') && name == format!("{model}:latest"));
            if !matches {
                return None;
            }
            entry
                .get("context_length")?
                .as_u64()
                .filter(|limit| *limit > 0)
                .map(|limit| limit as usize)
        })
    }
}

fn cached<T: Copy>(cache: &Mutex<HashMap<String, T>>, model: &str) -> Option<T> {
    cache.lock().ok()?.get(model).copied()
}

pub async fn fetch_ollama_model_names(
    client: &ApiClient,
) -> Result<Option<Vec<String>>, ProviderError> {
    let response = client
        .request("api/tags")
        .response_get()
        .await
        .map_err(|e| ProviderError::RequestFailed(format!("Failed to fetch models: {}", e)))?;

    if response.status() == StatusCode::NOT_FOUND {
        return Err(ProviderError::EndpointNotFound(
            "Ollama models endpoint not found".to_string(),
        ));
    }

    if !response.status().is_success() {
        return Err(ProviderError::RequestFailed(format!(
            "Failed to fetch models: HTTP {}",
            response.status()
        )));
    }

    let json: Value = response
        .json()
        .await
        .map_err(|e| ProviderError::RequestFailed(format!("Failed to parse response: {}", e)))?;

    let Some(models) = json.get("models").and_then(|m| m.as_array()) else {
        return Ok(None);
    };

    let mut names: Vec<String> = models
        .iter()
        .filter_map(|m| m.get("name").and_then(|n| n.as_str()).map(String::from))
        .collect();

    names.sort();
    Ok(Some(names))
}

fn warn_input_limit_does_not_set_ollama_context_once() {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            "GOOSE_INPUT_LIMIT limits what goose sends, but Ollama's OpenAI-compatible \
             endpoint cannot change the context window Ollama loads. Set \
             OLLAMA_CONTEXT_LENGTH or a Modelfile num_ctx to configure the daemon window."
        );
    });
}

fn apply_ollama_options(
    payload: &mut Value,
    options: &OllamaOptions,
    reasoning_effort: Option<&str>,
) {
    if let Some(obj) = payload.as_object_mut() {
        obj.remove("reasoning_effort");
        if let Some(effort) = reasoning_effort {
            obj.insert("reasoning_effort".to_string(), json!(effort));
        }

        // Gate stream_options behind OLLAMA_STREAM_USAGE (default: true).
        // Older Ollama builds that don't support stream_options may stall before
        // emitting any SSE data, blocking until the client timeout (600s).
        // with_line_timeout() only protects after the first line arrives, so
        // users on older builds should set OLLAMA_STREAM_USAGE=false.
        if !options.stream_usage {
            obj.remove("stream_options");
        }

        // Ollama's OpenAI-compatible endpoint honours `max_tokens` at the top
        // level, but ignores the `options` object, so keep the output limit
        // where it is read. Reasoning models emit `max_completion_tokens`;
        // normalize it to `max_tokens` (an explicit `max_tokens` wins, as in
        // the OpenAI compatibility sanitizer).
        if let Some(max_completion_tokens) = obj.remove("max_completion_tokens") {
            obj.entry("max_tokens").or_insert(max_completion_tokens);
        }

        // GOOSE_INPUT_LIMIT only limits what goose sends. The OpenAI-compatible
        // endpoint cannot change the context window Ollama loads, so do not
        // send `options.num_ctx` here: OLLAMA_CONTEXT_LENGTH or a Modelfile
        // `num_ctx` sets the daemon-side window.
        if options.input_limit.is_some() {
            warn_input_limit_does_not_set_ollama_context_once();
        }
    }
}

pub fn from_declarative_config(
    config: DeclarativeProviderConfig,
    tls_config: Option<TlsConfig>,
    key_resolver: impl KeyResolver,
) -> Result<OllamaProviderBuilder> {
    let catalog_provider_id = config.catalog_id().to_string();
    let custom_models = if !config.models.is_empty() {
        Some(config.models.clone())
    } else {
        None
    };

    if config.dynamic_models == Some(false) && custom_models.is_none() {
        return Err(anyhow::anyhow!(
            "Provider '{}' has dynamic_models: false but no static models listed; \
             at least one entry in `models` is required.",
            config.name
        ));
    }

    let timeout = Duration::from_secs(config.timeout_seconds.unwrap_or(OLLAMA_TIMEOUT));

    let base_has_scheme =
        config.base_url.starts_with("http://") || config.base_url.starts_with("https://");
    let base = if base_has_scheme {
        config.base_url.clone()
    } else {
        format!("http://{}", config.base_url)
    };

    let mut base_url = Url::parse(&base)
        .map_err(|e| anyhow::anyhow!("Invalid base URL '{}': {}", config.base_url, e))?;

    let is_localhost = matches!(base_url.host_str(), Some("localhost" | "127.0.0.1" | "::1"));

    if base_url.port().is_none() && !base_has_scheme && is_localhost {
        base_url
            .set_port(Some(OLLAMA_DEFAULT_PORT))
            .map_err(|_| anyhow::anyhow!("Failed to set default port"))?;
    }

    config.validate_auth()?;

    let api_key = if config.api_key_env.is_empty() {
        None
    } else {
        match key_resolver.resolve_key(config.api_key_env.as_str()) {
            Ok(key) => Some(key),
            Err(err) => {
                if config.requires_auth {
                    anyhow::bail!("missing required key {}: {}", config.api_key_env, err);
                }
                None
            }
        }
    };

    let auth = match api_key {
        Some(key) if !key.is_empty() => AuthMethod::BearerToken(key),
        _ => AuthMethod::NoAuth,
    };

    let mut api_client =
        ApiClient::with_timeout_and_tls(base_url.to_string(), auth, timeout, tls_config)?;

    if let Some(headers) = &config.headers {
        let mut header_map = reqwest::header::HeaderMap::new();
        for (key, value) in headers {
            let header_name = reqwest::header::HeaderName::from_bytes(key.as_bytes())?;
            let header_value = reqwest::header::HeaderValue::from_str(value)?;
            header_map.insert(header_name, header_value);
        }
        api_client = api_client.with_headers(header_map)?;
    }

    let supports_streaming = config.supports_streaming.unwrap_or(true);

    if !supports_streaming {
        return Err(anyhow::anyhow!(
            "Ollama provider does not support non-streaming mode. All Ollama models support streaming. \
            Please remove 'supports_streaming: false' from your provider configuration."
        ));
    }

    Ok(OllamaProviderBuilder::new(api_client)
        .catalog_provider_id(catalog_provider_id)
        .name(config.name.clone())
        .custom_models(custom_models)
        .dynamic_models(config.dynamic_models)
        .skip_canonical_filtering(config.skip_canonical_filtering))
}

impl ProviderDescriptor for OllamaProvider {
    fn metadata() -> ProviderMetadata {
        ProviderMetadata::new(
            OLLAMA_PROVIDER_NAME,
            "Ollama",
            "Local open source models",
            OLLAMA_DEFAULT_MODEL,
            OLLAMA_KNOWN_MODELS.to_vec(),
            OLLAMA_DOC_URL,
            vec![
                ConfigKey::new("OLLAMA_HOST", true, false, Some(OLLAMA_HOST), true),
                ConfigKey::new(
                    "OLLAMA_TIMEOUT",
                    false,
                    false,
                    Some(&(OLLAMA_TIMEOUT.to_string())),
                    false,
                ),
            ],
        )
    }
}

#[async_trait]
impl Provider for OllamaProvider {
    fn get_name(&self) -> &str {
        &self.name
    }

    fn catalog_provider_id(&self) -> &str {
        self.catalog_provider_id.as_deref().unwrap_or(&self.name)
    }

    fn skip_canonical_filtering(&self) -> bool {
        self.skip_canonical_filtering
    }

    fn retry_config(&self) -> RetryConfig {
        RetryConfig::new(
            OLLAMA_MAX_RETRIES,
            OLLAMA_INITIAL_RETRY_INTERVAL_MS,
            OLLAMA_BACKOFF_MULTIPLIER,
            OLLAMA_MAX_RETRY_INTERVAL_MS,
        )
        .transient_only()
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let mut effective_model_config = model_config.clone();
        if let Some(capabilities) = self.model_capabilities(&model_config.model_name).await {
            effective_model_config.supports_vision = Some(capabilities.vision);
        }

        let mut payload = create_request(
            &effective_model_config,
            system,
            messages,
            tools,
            &ImageFormat::OpenAi,
            true,
        )?;
        let reasoning_effort = self.reasoning_effort(model_config).await;
        apply_ollama_options(&mut payload, &self.options, reasoning_effort);
        let mut log = start_log(model_config, &payload)?;

        let response = self
            .with_retry(|| async {
                let resp = self
                    .api_client
                    .request("v1/chat/completions")
                    .model_headers(model_config)?
                    .streaming(true)
                    .response_post(&payload)
                    .await?;
                handle_status(resp).await
            })
            .await
            .inspect_err(|e| {
                let _ = log.error(e);
            })?;
        stream_ollama(response, self.options.chunk_timeout_secs, log)
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        let configured_limits = self
            .custom_models
            .iter()
            .flatten()
            .filter_map(|model| model.context_limit.map(|limit| (model.name.clone(), limit)));
        crate::context_limit::ContextLimitResolver::new(self.catalog_provider_id())
            .with_configured_limits(configured_limits)
            .resolve(model, override_limit, || async {
                let input_limit = self.options.input_limit;
                // For a local model /api/show reports its trained maximum, not
                // the window the daemon serves, so only trust it for cloud
                // models. A loaded local model reports its served window in
                // /api/ps; before it loads, keep the previous fallback.
                let discovered = if crate::canonical::strip_ollama_cloud_tag(model).is_some() {
                    self.model_context_limit(model).await
                } else {
                    self.loaded_context_limit(model).await
                };
                // GOOSE_INPUT_LIMIT caps what goose sends; it never widens a
                // window the daemon reports.
                Ok(match (discovered, input_limit) {
                    (Some(window), Some(cap)) => Some(window.min(cap)),
                    (window, cap) => window.or(cap),
                })
            })
            .await
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        if let Some(custom_models) = &self.custom_models {
            if self.dynamic_models == Some(false) {
                return Ok(custom_models
                    .iter()
                    .map(|model| model.name.clone())
                    .collect());
            }

            match self.fetch_models_from_api().await {
                Ok(models) => return Ok(models),
                Err(e) if e.is_endpoint_not_found() => {
                    tracing::debug!(
                        "Models endpoint not implemented for provider '{}' ({}), using predefined list",
                        self.name,
                        e
                    );
                    return Ok(custom_models
                        .iter()
                        .map(|model| model.name.clone())
                        .collect());
                }
                Err(e) => return Err(e),
            }
        }

        self.fetch_models_from_api().await
    }

    async fn fetch_supported_model_info(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let names = self.fetch_supported_models().await?;
        Ok(crate::base::merge_configured_model_info(
            self.catalog_provider_id(),
            &names,
            self.custom_models.as_deref().unwrap_or_default(),
        ))
    }
}

/// Default per-chunk timeout for Ollama streaming responses (seconds).
/// Configurable via OLLAMA_STREAM_TIMEOUT, GOOSE_STREAM_TIMEOUT, or falls back
/// to OLLAMA_TIMEOUT. Set high to accommodate slower models (CPU inference,
/// large parameter counts, complex reasoning).
pub const OLLAMA_DEFAULT_CHUNK_TIMEOUT_SECS: u64 = 120;

/// Wraps a line stream with a per-item timeout at the raw SSE level.
/// This detects dead connections without false-positive stalls during long
/// tool-call generations where response_to_streaming_message_ollama buffers.
fn with_line_timeout(
    stream: impl futures::Stream<Item = anyhow::Result<String>> + Unpin + Send + 'static,
    timeout_secs: u64,
) -> std::pin::Pin<Box<dyn futures::Stream<Item = anyhow::Result<String>> + Send>> {
    let timeout = Duration::from_secs(timeout_secs);
    Box::pin(try_stream! {
        let mut stream = stream;

        // Allow time-to-first-token to be governed by the request timeout.
        // Only enforce per-chunk timeout after first SSE line arrives.
        match stream.next().await {
            Some(first_item) => yield first_item?,
            None => return,
        }
        loop {
            match tokio::time::timeout(timeout, stream.next()).await {
                Ok(Some(item)) => yield item?,
                Ok(None) => break,
                Err(_) => {
                    Err::<(), anyhow::Error>(anyhow::anyhow!(
                        "Ollama stream stalled: no data received for {}s. \
                         This may indicate the model is overwhelmed by the request payload. \
                         Try a smaller model, reduce the number of tools, or increase the \
                         timeout via OLLAMA_STREAM_TIMEOUT, GOOSE_STREAM_TIMEOUT, or \
                         OLLAMA_TIMEOUT in your config.",
                        timeout_secs
                    ))?;
                }
            }
        }
    })
}

/// Ollama-specific streaming handler with XML tool call fallback.
/// Uses the Ollama format module which buffers text when XML tool calls are detected,
/// preventing duplicate content from being emitted to the UI.
/// Timeout is applied at the raw SSE line level via with_line_timeout so that
/// buffering inside response_to_streaming_message_ollama does not cause false stalls.
fn stream_ollama(
    response: Response,
    chunk_timeout: u64,
    mut log: Option<Box<dyn RequestLogHandle>>,
) -> Result<MessageStream, ProviderError> {
    let stream = response.bytes_stream().map_err(std::io::Error::other);

    Ok(Box::pin(try_stream! {
        let stream_reader = StreamReader::new(stream);
        let framed = FramedRead::new(stream_reader, LinesCodec::new())
            .map_err(Error::from);

        let timed_lines = with_line_timeout(framed, chunk_timeout);
        let message_stream = response_to_streaming_message_ollama(timed_lines);
        pin!(message_stream);

        while let Some(message) = message_stream.next().await {
            let (message, usage) = message.map_err(ProviderError::from_stream_error)?;
            log.write(&message, usage.as_ref().map(|f| f.usage).as_ref())?;
            yield (message, usage);
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::ModelInfo;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn ollama_config(
        dynamic_models: Option<bool>,
        models: Vec<ModelInfo>,
    ) -> DeclarativeProviderConfig {
        ollama_config_with_base_url(dynamic_models, models, "http://localhost:11434")
    }

    fn ollama_config_with_base_url(
        dynamic_models: Option<bool>,
        models: Vec<ModelInfo>,
        base_url: &str,
    ) -> DeclarativeProviderConfig {
        DeclarativeProviderConfig {
            name: "test-ollama".to_string(),
            engine: crate::declarative::ProviderEngine::Ollama,
            display_name: "Test Ollama".to_string(),
            description: None,
            api_key_env: String::new(),
            base_url: base_url.to_string(),
            models,
            headers: None,
            session_id_header_override: None,
            timeout_seconds: None,
            supports_streaming: None,
            requires_auth: false,
            catalog_provider_id: None,
            base_path: None,
            env_vars: None,
            auth: None,
            dynamic_models,
            skip_canonical_filtering: false,
            model_doc_link: None,
            setup_steps: vec![],
            toolshim: false,
            preserves_thinking: false,
            emit_clear_thinking: false,
            reasoning_format: Default::default(),
            featured: false,
            setup: None,
        }
    }

    #[tokio::test]
    async fn fetch_supported_models_uses_static_models_when_dynamic_models_false() {
        let provider = from_declarative_config(
            ollama_config(
                Some(false),
                vec![ModelInfo::new("static-model").with_context_limit(4096)],
            ),
            None,
            crate::declarative::EnvKeyResolver,
        )
        .unwrap()
        .build();

        assert_eq!(
            provider.fetch_supported_models().await.unwrap(),
            vec!["static-model".to_string()]
        );
    }

    #[tokio::test]
    async fn fetch_supported_model_info_preserves_configured_metadata() {
        let declared = ModelInfo {
            reasoning: true,
            ..ModelInfo::new("unrecognized-static-model").with_context_limit(4096)
        };

        let provider = from_declarative_config(
            ollama_config(Some(false), vec![declared]),
            None,
            crate::declarative::EnvKeyResolver,
        )
        .unwrap()
        .build();

        let models = provider.fetch_supported_model_info().await.unwrap();

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, "unrecognized-static-model");
        assert_eq!(models[0].context_limit, Some(4096));
        assert!(models[0].reasoning);
    }

    #[test]
    fn from_custom_config_requires_static_models_when_dynamic_models_false() {
        let err = from_declarative_config(
            ollama_config(Some(false), vec![]),
            None,
            crate::declarative::EnvKeyResolver,
        )
        .err()
        .expect("expected static models validation error");

        assert!(err
            .to_string()
            .contains("dynamic_models: false but no static models listed"));
    }

    #[tokio::test]
    async fn fetch_supported_models_falls_back_to_static_models_on_404() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;

        let provider = from_declarative_config(
            ollama_config_with_base_url(
                None,
                vec![ModelInfo::new("static-model").with_context_limit(4096)],
                &server.uri(),
            ),
            None,
            crate::declarative::EnvKeyResolver,
        )
        .unwrap()
        .build();

        assert_eq!(
            provider.fetch_supported_models().await.unwrap(),
            vec!["static-model".to_string()]
        );
    }

    #[test]
    fn test_apply_ollama_options_does_not_send_input_limit_as_num_ctx() {
        let options = OllamaOptions {
            input_limit: Some(8192),
            ..Default::default()
        };
        let mut payload = json!({});
        apply_ollama_options(&mut payload, &options, None);
        assert!(
            payload.get("options").is_none(),
            "GOOSE_INPUT_LIMIT must not be sent as options.num_ctx"
        );
    }

    #[test]
    fn test_apply_ollama_options_keeps_max_tokens_at_top_level() {
        let mut payload = json!({ "max_tokens": 512 });
        apply_ollama_options(&mut payload, &OllamaOptions::default(), None);
        assert_eq!(payload["max_tokens"], 512);
        assert!(payload.get("options").is_none());
    }

    #[test]
    fn test_apply_ollama_options_maps_max_completion_tokens_to_max_tokens() {
        let mut payload = json!({ "max_completion_tokens": 512 });
        apply_ollama_options(&mut payload, &OllamaOptions::default(), None);
        assert_eq!(payload["max_tokens"], 512);
        assert!(payload.get("max_completion_tokens").is_none());
        assert!(payload.get("options").is_none());
    }

    #[test]
    fn test_apply_ollama_options_keeps_explicit_max_tokens_when_both_present() {
        let mut payload = json!({ "max_tokens": 256, "max_completion_tokens": 512 });
        apply_ollama_options(&mut payload, &OllamaOptions::default(), None);
        assert_eq!(payload["max_tokens"], 256);
        assert!(payload.get("max_completion_tokens").is_none());
    }

    #[test]
    fn test_apply_ollama_options_ignores_context_management_limit() {
        let options = OllamaOptions::default();
        let mut payload = json!({});
        apply_ollama_options(&mut payload, &options, None);
        assert!(payload.get("options").is_none());
    }

    async fn mock_show_server(show_response: ResponseTemplate, expected_calls: u64) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/show"))
            .respond_with(show_response)
            .expect(expected_calls)
            .mount(&server)
            .await;
        server
    }

    fn provider_for(server: &MockServer) -> OllamaProvider {
        from_declarative_config(
            ollama_config_with_base_url(None, vec![], &server.uri()),
            None,
            crate::declarative::EnvKeyResolver,
        )
        .unwrap()
        .build()
    }

    fn show_capabilities(capabilities: &[&str]) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({ "capabilities": capabilities }))
    }

    fn show_context_length(context_length: usize) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "model_info": { "muse-spark.context_length": context_length }
        }))
    }

    #[tokio::test]
    async fn cloud_model_context_limit_comes_from_the_daemon() {
        let server = mock_show_server(show_context_length(777_777), 1).await;
        let provider = provider_for(&server);

        assert_eq!(
            provider
                .get_context_limit("muse-spark-open:cloud", None)
                .await,
            777_777
        );
    }

    async fn mock_ps_server(models: Value) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/ps"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "models": models })))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn local_model_context_limit_comes_from_the_served_window() {
        let server = mock_ps_server(json!([
            { "name": "qwen3:0.6b", "model": "qwen3:0.6b", "context_length": 16_384 }
        ]))
        .await;
        let provider = provider_for(&server);

        assert_eq!(provider.get_context_limit("qwen3:0.6b", None).await, 16_384);
    }

    #[tokio::test]
    async fn local_model_context_limit_matches_the_default_tag() {
        let server = mock_ps_server(json!([
            { "name": "qwen3:latest", "model": "qwen3:latest", "context_length": 8_192 }
        ]))
        .await;
        let provider = provider_for(&server);

        assert_eq!(provider.get_context_limit("qwen3", None).await, 8_192);
    }

    #[tokio::test]
    async fn local_model_context_limit_falls_back_when_not_loaded() {
        let server = mock_ps_server(json!([])).await;
        let provider = provider_for(&server);

        assert_eq!(
            provider.get_context_limit("qwen3", None).await,
            crate::model::DEFAULT_CONTEXT_LIMIT
        );
    }

    #[tokio::test]
    async fn input_limit_caps_the_served_window() {
        let server = mock_ps_server(json!([
            { "name": "qwen3:0.6b", "context_length": 16_384 }
        ]))
        .await;

        let wider = provider_for(&server).with_options(OllamaOptions {
            input_limit: Some(32_768),
            ..Default::default()
        });
        assert_eq!(wider.get_context_limit("qwen3:0.6b", None).await, 16_384);

        let narrower = provider_for(&server).with_options(OllamaOptions {
            input_limit: Some(4_096),
            ..Default::default()
        });
        assert_eq!(narrower.get_context_limit("qwen3:0.6b", None).await, 4_096);
    }

    #[tokio::test]
    async fn reasoning_effort_disables_thinking_without_checking_capabilities() {
        let server = mock_show_server(show_capabilities(&["completion"]), 0).await;
        let model_config = ModelConfig::new("qwen2.5:7b").with_thinking_effort(ThinkingEffort::Off);

        assert_eq!(
            provider_for(&server).reasoning_effort(&model_config).await,
            Some("none")
        );
    }

    #[tokio::test]
    async fn reasoning_effort_sends_level_for_thinking_models_and_caches_capability() {
        let server = mock_show_server(show_capabilities(&["completion", "thinking"]), 1).await;
        let provider = provider_for(&server);
        let model_config =
            ModelConfig::new("gpt-oss:20b").with_thinking_effort(ThinkingEffort::Max);

        assert_eq!(provider.reasoning_effort(&model_config).await, Some("high"));
        assert_eq!(provider.reasoning_effort(&model_config).await, Some("high"));
    }

    #[tokio::test]
    async fn reasoning_effort_omits_level_for_models_without_thinking() {
        let server = mock_show_server(show_capabilities(&["completion", "tools"]), 1).await;
        let model_config = ModelConfig::new("qwen2.5:7b").with_thinking_effort(ThinkingEffort::Low);

        assert_eq!(
            provider_for(&server).reasoning_effort(&model_config).await,
            None
        );
    }

    #[tokio::test]
    async fn reasoning_effort_falls_back_to_model_config_when_show_fails() {
        let server = mock_show_server(ResponseTemplate::new(404), 2).await;
        let provider = provider_for(&server);
        let mut model_config =
            ModelConfig::new("kimi-k3:cloud").with_thinking_effort(ThinkingEffort::Medium);

        assert_eq!(
            provider.reasoning_effort(&model_config).await,
            Some("medium")
        );
        model_config.model_name = "llama3.1".to_string();
        assert_eq!(provider.reasoning_effort(&model_config).await, None);
    }

    #[tokio::test]
    async fn stream_uses_ollama_vision_capability_before_formatting_images() {
        for (capabilities, supports_vision) in [
            (vec!["completion", "vision"], true),
            (vec!["completion"], false),
        ] {
            let server = mock_show_server(show_capabilities(&capabilities), 1).await;
            Mock::given(method("POST"))
                .and(path("/v1/chat/completions"))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server)
                .await;

            let model_config = ModelConfig::new("qwen3-vl:2b");
            let message = Message::user()
                .with_text("What is in this image?")
                .with_image("aW1hZ2VkYXRh", "image/png");
            let provider = provider_for(&server);
            let _stream = provider
                .stream(&model_config, "system", &[message], &[])
                .await
                .unwrap();

            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 2);
            let request = requests
                .iter()
                .find(|request| request.url.path() == "/v1/chat/completions")
                .unwrap();
            let payload: Value = serde_json::from_slice(&request.body).unwrap();

            if supports_vision {
                assert_eq!(payload["messages"][1]["content"][1]["type"], "image_url");
                assert_eq!(
                    payload["messages"][1]["content"][1]["image_url"]["url"],
                    "data:image/png;base64,aW1hZ2VkYXRh"
                );
            } else {
                assert!(payload["messages"][1]["content"]
                    .as_str()
                    .unwrap()
                    .contains("[image omitted: model does not support vision]"));
            }
        }
    }

    #[test]
    fn test_apply_ollama_options_sets_reasoning_effort() {
        let mut payload = json!({});
        apply_ollama_options(&mut payload, &OllamaOptions::default(), Some("none"));
        assert_eq!(payload["reasoning_effort"], "none");
    }

    #[test]
    fn test_apply_ollama_options_drops_name_derived_reasoning_effort() {
        let model_config =
            ModelConfig::new("gpt-5-mini").with_thinking_effort(ThinkingEffort::High);
        let messages = vec![crate::conversation::message::Message::user().with_text("hi")];
        let mut payload = create_request(
            &model_config,
            "You are a helpful assistant.",
            &messages,
            &[],
            &ImageFormat::OpenAi,
            true,
        )
        .unwrap();
        assert!(payload.get("reasoning_effort").is_some());

        apply_ollama_options(&mut payload, &OllamaOptions::default(), None);

        assert!(payload.get("reasoning_effort").is_none());
    }

    #[test]
    fn test_raw_create_request_contains_unsupported_ollama_fields() {
        use crate::formats::ollama::create_request;

        let model_config = ModelConfig::new("llama3.1").with_max_tokens(Some(4096));
        let messages = vec![crate::conversation::message::Message::user().with_text("hi")];

        let payload = create_request(
            &model_config,
            "You are a helpful assistant.",
            &messages,
            &[],
            &ImageFormat::OpenAi,
            true,
        )
        .unwrap();

        assert!(
            payload.get("stream_options").is_some(),
            "create_request should produce stream_options for usage tracking"
        );
        assert!(
            payload.get("max_tokens").is_some(),
            "create_request should produce max_tokens (unsupported by Ollama)"
        );
    }

    #[test]
    fn test_apply_ollama_options_preserves_stream_options_by_default() {
        use crate::formats::ollama::create_request;

        let options = OllamaOptions::default();
        let model_config = ModelConfig::new("llama3.1").with_max_tokens(Some(4096));
        let messages = vec![crate::conversation::message::Message::user().with_text("hi")];

        let mut payload = create_request(
            &model_config,
            "You are a helpful assistant.",
            &messages,
            &[],
            &ImageFormat::OpenAi,
            true,
        )
        .unwrap();

        apply_ollama_options(&mut payload, &options, None);

        assert!(
            payload.get("stream_options").is_some(),
            "stream_options should be preserved by default for usage tracking"
        );
        assert_eq!(
            payload["max_tokens"], 4096,
            "max_tokens should stay at the top level for Ollama's OpenAI-compatible endpoint"
        );
        assert!(
            payload.get("max_completion_tokens").is_none(),
            "max_completion_tokens should be normalized to max_tokens for Ollama"
        );
        assert!(
            payload.get("options").is_none(),
            "Ollama's OpenAI-compatible endpoint ignores options"
        );
        assert_eq!(payload["stream"], true, "stream field should be preserved");
    }

    #[test]
    fn test_apply_ollama_options_strips_stream_options_when_disabled() {
        use crate::formats::ollama::create_request;

        let options = OllamaOptions {
            input_limit: None,
            stream_usage: false,
            chunk_timeout_secs: 120,
        };
        let model_config = ModelConfig::new("llama3.1").with_max_tokens(Some(4096));
        let messages = vec![crate::conversation::message::Message::user().with_text("hi")];

        let mut payload = create_request(
            &model_config,
            "You are a helpful assistant.",
            &messages,
            &[],
            &ImageFormat::OpenAi,
            true,
        )
        .unwrap();

        apply_ollama_options(&mut payload, &options, None);

        assert!(
            payload.get("stream_options").is_none(),
            "stream_options should be removed when OLLAMA_STREAM_USAGE=false"
        );
    }
}
