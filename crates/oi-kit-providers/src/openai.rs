use super::api_client::ApiClient;
use super::base::{find_declared_model, ConfigKey, ModelInfo, Provider, ProviderMetadata};
use super::retry::ProviderRetry;
use crate::api_client::{AuthMethod, TlsConfig};
use crate::canonical::{maybe_get_canonical_model, CanonicalModel};
use crate::conversation::message::Message;
use crate::conversation::token_usage::{CostSource, ProviderUsage};
use crate::declarative::{DeclarativeProviderConfig, KeyResolver};
use crate::errors::ProviderError;
use crate::formats::openai::is_openai_responses_model;
use crate::formats::openai::{
    closest_reasoning_effort, create_request_with_options, get_cost, get_usage,
    is_reserved_request_param_key, record_response_metadata, response_to_message,
    OpenAiFormatOptions,
};
use crate::formats::openai_responses::{
    apply_prompt_cache_disabled, create_responses_request_for_model, get_responses_usage,
    is_encrypted_reasoning_error, responses_api_to_message, strip_reasoning_items,
    ResponsesApiResponse,
};
use crate::http_status::{extract_request_id, read_json_response};
use crate::images::ImageFormat;
use crate::openai_compatible::{
    annotate_request_id, handle_status, stream_openai_compat, stream_responses_compat,
};
use crate::request_log::{start_log, LoggerHandleExt};
use crate::thinking::ThinkingEffort;
use anyhow::Result;
use async_trait::async_trait;
use reqwest::StatusCode;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::base::{MessageStream, ProviderDescriptor, ReasoningFormat, ThinkingPreservationFormat};
use crate::model::ModelConfig;
use rmcp::model::Tool;

pub const OPEN_AI_PROVIDER_NAME: &str = "openai";
pub const OPEN_AI_DEFAULT_BASE_PATH: &str = "v1/chat/completions";
pub const OPEN_AI_VERSIONLESS_BASE_PATH: &str = "chat/completions";
const OPEN_AI_DEFAULT_RESPONSES_PATH: &str = "v1/responses";
const OPEN_AI_DEFAULT_MODELS_PATH: &str = "v1/models";
const N_CTX_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const N_CTX_FAILURE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
enum CachedContextLimit {
    Success(Option<usize>),
    Failure(Instant),
}

impl CachedContextLimit {
    fn value(self) -> Option<Option<usize>> {
        match self {
            Self::Success(limit) => Some(limit),
            Self::Failure(fetched_at) if fetched_at.elapsed() < N_CTX_FAILURE_TTL => Some(None),
            Self::Failure(_) => None,
        }
    }
}

pub const OPEN_AI_DOC_URL: &str = "https://platform.openai.com/docs/models";
const DEFAULT_TIMEOUT_SECONDS: u64 = 600;

type OpenAiBaseUrlParts = (String, Vec<(String, String)>, bool);

pub type OpenAiSessionIdProvider = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The `url` crate parses `localhost:1234` as `scheme="localhost"`,
/// `path="1234"`, silently dropping both the host and the port.
pub fn ensure_url_scheme(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.contains("://") {
        return trimmed.to_string();
    }

    let host_part = trimmed.split(['/', '?']).next().unwrap_or(trimmed);
    let bare_host = if let Some(rest) = host_part.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        host_part.split(':').next().unwrap_or(host_part)
    };
    let is_local = bare_host == "localhost"
        || bare_host == "127.0.0.1"
        || bare_host == "0.0.0.0"
        || bare_host == "::1";

    let scheme = if is_local { "http" } else { "https" };
    format!("{}://{}", scheme, trimmed)
}

pub fn parse_openai_base_url(raw_url: &str) -> Result<OpenAiBaseUrlParts> {
    let raw_url = ensure_url_scheme(raw_url);
    let raw_url = raw_url.as_str();
    let parsed = url::Url::parse(raw_url)
        .map_err(|e| anyhow::anyhow!("Invalid OPENAI_BASE_URL '{}': {}", raw_url, e))?;

    let authority = parsed[..url::Position::BeforePath].to_string();
    let query_params: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    let path = parsed.path().trim_end_matches('/');
    if path.is_empty() || path == "/" {
        return Ok((authority, query_params, true));
    }

    if path == "/v1" {
        return Ok((authority, query_params, true));
    }
    if let Some(prefix) = path.strip_suffix("/v1") {
        return Ok((format!("{}{}", authority, prefix), query_params, true));
    }

    Ok((format!("{}{}", authority, path), query_params, false))
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpenAiCompatibility {
    /// Use Chat Completions with system messages even for OpenAI reasoning models.
    pub standard_chat: bool,
    /// The endpoint rejects `max_completion_tokens` and expects `max_tokens`.
    pub use_max_tokens: bool,
    /// Streaming tool calls require an explicit `tool_stream` flag.
    pub tool_stream: bool,
    /// Send `thinking: {"type": "disabled"}` when the model has no `none` effort.
    pub thinking_toggle: bool,
    /// Send all five effort levels via Responses, mapping `off` to `minimal`.
    pub map_responses_effort: bool,
    pub thinking_preservation_format: Option<ThinkingPreservationFormat>,
    /// Endpoint aliases, not a list of available models.
    pub aliases: HashMap<String, AliasCapabilities>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AliasCapabilities {
    pub context_limit: Option<usize>,
    pub supports_vision: Option<bool>,
}

impl OpenAiCompatibility {
    pub(crate) fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    fn alias(&self, model: &str) -> Option<&AliasCapabilities> {
        self.aliases
            .iter()
            .find(|(alias, _)| alias.eq_ignore_ascii_case(model))
            .map(|(_, caps)| caps)
    }
}

#[derive(serde::Serialize)]
pub struct OpenAiProvider {
    #[serde(skip)]
    api_client: ApiClient,
    base_path: String,
    organization: Option<String>,
    project: Option<String>,
    custom_headers: Option<HashMap<String, String>>,
    supports_streaming: bool,
    name: String,
    catalog_provider_id: Option<String>,
    custom_models: Option<Vec<ModelInfo>>,
    dynamic_models: Option<bool>,
    skip_canonical_filtering: bool,
    preserve_thinking_context: bool,
    reasoning_format: ReasoningFormat,
    compat: OpenAiCompatibility,
    native_openai: bool,
    #[serde(skip)]
    session_id_provider: Option<OpenAiSessionIdProvider>,
    #[serde(skip)]
    n_ctx_cache: Arc<Mutex<HashMap<String, CachedContextLimit>>>,
}

impl std::fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiProvider")
            .field("name", &self.name)
            .field("base_path", &self.base_path)
            .finish_non_exhaustive()
    }
}

pub struct OpenAiProviderBuilder {
    api_client: ApiClient,
    base_path: String,
    organization: Option<String>,
    project: Option<String>,
    custom_headers: Option<HashMap<String, String>>,
    supports_streaming: bool,
    name: String,
    catalog_provider_id: Option<String>,
    custom_models: Option<Vec<ModelInfo>>,
    dynamic_models: Option<bool>,
    skip_canonical_filtering: bool,
    preserve_thinking_context: bool,
    session_id_provider: Option<OpenAiSessionIdProvider>,
    reasoning_format: ReasoningFormat,
    compat: OpenAiCompatibility,
    native_openai: bool,
}

impl OpenAiProviderBuilder {
    pub fn new(api_client: ApiClient) -> Self {
        Self {
            api_client,
            base_path: OPEN_AI_DEFAULT_BASE_PATH.to_string(),
            organization: None,
            project: None,
            custom_headers: None,
            supports_streaming: true,
            name: OPEN_AI_PROVIDER_NAME.to_string(),
            catalog_provider_id: None,
            custom_models: None,
            dynamic_models: None,
            skip_canonical_filtering: false,
            preserve_thinking_context: false,
            session_id_provider: None,
            reasoning_format: ReasoningFormat::default(),
            compat: Default::default(),
            native_openai: false,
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

    pub fn base_path(mut self, base_path: impl Into<String>) -> Self {
        self.base_path = base_path.into();
        self
    }

    pub fn organization(mut self, organization: Option<String>) -> Self {
        self.organization = organization;
        self
    }

    pub fn project(mut self, project: Option<String>) -> Self {
        self.project = project;
        self
    }

    pub fn custom_headers(mut self, custom_headers: Option<HashMap<String, String>>) -> Self {
        self.custom_headers = custom_headers;
        self
    }

    pub fn supports_streaming(mut self, supports_streaming: bool) -> Self {
        self.supports_streaming = supports_streaming;
        self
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

    pub fn preserve_thinking_context(mut self, preserve_thinking_context: bool) -> Self {
        self.preserve_thinking_context = preserve_thinking_context;
        self
    }

    pub fn session_id_provider(mut self, provider: OpenAiSessionIdProvider) -> Self {
        self.session_id_provider = Some(provider);
        self
    }

    pub fn reasoning_format(mut self, reasoning_format: ReasoningFormat) -> Self {
        self.reasoning_format = reasoning_format;
        self
    }

    pub fn compatibility(mut self, compat: OpenAiCompatibility) -> Self {
        self.compat = compat;
        self
    }

    pub fn native_openai(mut self, native_openai: bool) -> Self {
        self.native_openai = native_openai;
        self
    }

    pub fn build(self) -> OpenAiProvider {
        OpenAiProvider {
            api_client: self.api_client,
            base_path: self.base_path,
            organization: self.organization,
            project: self.project,
            custom_headers: self.custom_headers,
            supports_streaming: self.supports_streaming,
            name: self.name,
            catalog_provider_id: self.catalog_provider_id,
            custom_models: self.custom_models,
            dynamic_models: self.dynamic_models,
            skip_canonical_filtering: self.skip_canonical_filtering,
            preserve_thinking_context: self.preserve_thinking_context,
            session_id_provider: self.session_id_provider,
            reasoning_format: self.reasoning_format,
            compat: self.compat,
            native_openai: self.native_openai,
            n_ctx_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl OpenAiProvider {
    pub async fn stream_for_model(
        &self,
        model_config: &ModelConfig,
        wire_model: &str,
        capability_model: &str,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let mut request_config = model_config.clone();
        request_config.supports_vision = self.vision_support(model_config);
        if self.native_openai && request_config.reasoning.is_none() {
            let canonical = oi_kit_provider_types::canonical::maybe_get_canonical_model(
                "openai",
                capability_model,
            );
            request_config.reasoning =
                Some(canonical.and_then(|model| model.reasoning).unwrap_or(true));
        }
        let mut payload = create_responses_request_for_model(
            &request_config,
            wire_model,
            capability_model,
            system,
            messages,
            tools,
            self.reasoning_format(),
        )?;
        payload["stream"] = serde_json::Value::Bool(self.supports_streaming);
        if let Some(effort) = self.catalog_reasoning_effort(model_config) {
            payload["reasoning"]["effort"] = json!(effort);
        }
        if self.catalog_rejects_temperature(model_config) {
            payload.as_object_mut().unwrap().remove("temperature");
        }
        self.insert_responses_reasoning_effort(&mut payload, model_config);
        if self.native_openai {
            apply_prompt_cache_disabled(model_config, capability_model, &mut payload);
        }
        self.stream_responses_payload(model_config, payload).await
    }

    fn reasoning_format(&self) -> ReasoningFormat {
        if self.native_openai {
            ReasoningFormat::OpenAi
        } else {
            self.reasoning_format
        }
    }

    fn sets_reasoning_effort(&self, model_config: &ModelConfig) -> bool {
        let sets_effort = |params: &HashMap<String, serde_json::Value>| {
            params
                .get("reasoning_effort")
                .and_then(serde_json::Value::as_str)
                .is_some()
                || params
                    .get("reasoning")
                    .and_then(|reasoning| reasoning.get("effort"))
                    .is_some()
        };
        model_config
            .request_params
            .as_ref()
            .is_some_and(sets_effort)
            || self
                .declared_model(&model_config.model_name)
                .and_then(|model| model.request_params.as_ref())
                .is_some_and(sets_effort)
    }

    fn catalog_model(&self, model_config: &ModelConfig) -> Option<CanonicalModel> {
        maybe_get_canonical_model(self.catalog_provider_id(), &model_config.model_name)
    }

    fn catalog_reasoning_effort(&self, model_config: &ModelConfig) -> Option<String> {
        if model_config.reasoning == Some(false) || self.sets_reasoning_effort(model_config) {
            return None;
        }
        closest_reasoning_effort(
            self.catalog_model(model_config)?
                .reasoning_efforts
                .as_deref()?,
            model_config.thinking_effort()?,
        )
    }

    fn disables_thinking_with_toggle(&self, model_config: &ModelConfig) -> bool {
        self.compat.thinking_toggle
            && model_config.thinking_effort() == Some(ThinkingEffort::Off)
            && model_config.reasoning != Some(false)
            && !self.sets_reasoning_effort(model_config)
            && self.catalog_model(model_config).is_some_and(|model| {
                model.reasoning_toggle
                    && !model
                        .reasoning_efforts
                        .unwrap_or_default()
                        .iter()
                        .any(|effort| effort == "none")
            })
    }

    fn catalog_rejects_temperature(&self, model_config: &ModelConfig) -> bool {
        self.catalog_model(model_config)
            .is_some_and(|model| model.temperature == Some(false))
            && !model_config
                .request_params
                .as_ref()
                .is_some_and(|params| params.contains_key("temperature"))
    }

    fn insert_responses_reasoning_effort(
        &self,
        payload: &mut serde_json::Value,
        model_config: &ModelConfig,
    ) {
        if !self.compat.map_responses_effort
            || model_config.reasoning == Some(false)
            || self.sets_reasoning_effort(model_config)
        {
            return;
        }
        if let Some(effort) = model_config.thinking_effort() {
            payload["reasoning"]["effort"] = match effort {
                ThinkingEffort::Off => json!("minimal"),
                other => json!(other.to_string()),
            };
        }
    }

    fn insert_prompt_cache_key(&self, model_config: &ModelConfig, payload: &mut serde_json::Value) {
        if model_config.prompt_cache_disabled() {
            return;
        }
        let Some(session_id) = self
            .session_id_provider
            .as_ref()
            .and_then(|provider| provider())
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        payload
            .as_object_mut()
            .unwrap()
            .entry("prompt_cache_key")
            .or_insert_with(|| serde_json::Value::String(session_id));
    }

    async fn post_responses(
        &self,
        model_config: &ModelConfig,
        payload: &serde_json::Value,
    ) -> Result<reqwest::Response, ProviderError> {
        self.with_retry(|| async {
            handle_status(
                self.api_client
                    .request(&Self::map_base_path(
                        &self.base_path,
                        "responses",
                        OPEN_AI_DEFAULT_RESPONSES_PATH,
                    ))
                    .model_headers(model_config)?
                    .streaming(self.supports_streaming)
                    .response_post(payload)
                    .await?,
            )
            .await
        })
        .await
    }

    async fn stream_responses_payload(
        &self,
        model_config: &ModelConfig,
        mut payload: serde_json::Value,
    ) -> Result<MessageStream, ProviderError> {
        self.insert_prompt_cache_key(model_config, &mut payload);
        let mut log = start_log(model_config, &payload)?;
        let response = match self.post_responses(model_config, &payload).await {
            Err(ProviderError::RequestFailed(message))
                if is_encrypted_reasoning_error(&message) =>
            {
                tracing::warn!(
                    error = %message,
                    "API rejected replayed reasoning; retrying once without it"
                );
                let _ = log.error(&message);
                strip_reasoning_items(&mut payload);
                log = start_log(model_config, &payload)?;
                self.post_responses(model_config, &payload).await
            }
            other => other,
        }
        .inspect_err(|e| {
            let _ = log.error(e);
        })?;
        if self.supports_streaming {
            stream_responses_compat(response, log)
        } else {
            let request_id = extract_request_id(response.headers());
            let annotate = |e| annotate_request_id(e, request_id.as_deref());
            let json: serde_json::Value = read_json_response(response).await.map_err(annotate)?;
            let parsed: ResponsesApiResponse =
                serde_json::from_value(json.clone()).map_err(|e| {
                    annotate(ProviderError::ExecutionError(format!(
                        "Failed to parse responses API response: {}",
                        e
                    )))
                })?;
            let message =
                responses_api_to_message(&parsed).map_err(|e| annotate(ProviderError::from(e)))?;
            let usage_data = get_responses_usage(&parsed);
            let usage_json = json.get("usage").unwrap_or(&serde_json::Value::Null);
            let mut usage = ProviderUsage::new(model_config.model_name.clone(), usage_data);
            usage.request_id = request_id;
            usage.response_id = Some(parsed.id.clone());
            let finish_reason = json
                .pointer("/incomplete_details/reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&parsed.status);
            usage.finish_reasons = Some(vec![finish_reason.to_string()]);
            if let Some(cost) = get_cost(usage_json) {
                usage = usage.with_cost(cost, CostSource::ProviderReported);
            }
            log.write(
                &serde_json::to_value(&message).unwrap_or_default(),
                Some(&usage_data),
            )?;
            Ok(super::base::stream_from_single_message(message, usage))
        }
    }

    #[doc(hidden)]
    pub fn new(api_client: ApiClient) -> Self {
        Self {
            api_client,
            base_path: OPEN_AI_DEFAULT_BASE_PATH.to_string(),
            organization: None,
            project: None,
            custom_headers: None,
            supports_streaming: true,
            name: OPEN_AI_PROVIDER_NAME.to_string(),
            catalog_provider_id: None,
            custom_models: None,
            dynamic_models: None,
            skip_canonical_filtering: false,
            preserve_thinking_context: false,
            session_id_provider: None,
            reasoning_format: ReasoningFormat::default(),
            compat: Default::default(),
            native_openai: false,
            n_ctx_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn normalize_base_path(base_path: &str) -> String {
        if let Some(path) = base_path.strip_prefix('/') {
            format!("/{}", path.trim_end_matches('/'))
        } else {
            base_path.trim_end_matches('/').to_string()
        }
    }

    fn is_chat_completions_path(base_path: &str) -> bool {
        let normalized = Self::normalize_base_path(base_path).to_ascii_lowercase();
        normalized.contains("chat/completions")
    }

    fn is_responses_path(base_path: &str) -> bool {
        let normalized = Self::normalize_base_path(base_path).to_ascii_lowercase();
        normalized.ends_with("responses") || normalized.contains("/responses")
    }

    fn is_responses_model(model_name: &str) -> bool {
        is_openai_responses_model(model_name)
    }

    fn should_use_responses_api(model_name: &str, base_path: &str) -> bool {
        let normalized_base_path = Self::normalize_base_path(base_path);
        // Only the standard "v1/chat/completions" is treated as a default
        // path that defers to model-based routing.  The versionless
        // "chat/completions" (derived from an OPENAI_BASE_URL without /v1)
        // is treated as custom because versionless gateways typically do not
        // support the Responses API.
        let has_custom_base_path = normalized_base_path != OPEN_AI_DEFAULT_BASE_PATH;

        if has_custom_base_path {
            if Self::is_responses_path(&normalized_base_path) {
                return true;
            }
            if Self::is_chat_completions_path(&normalized_base_path) {
                return false;
            }
        }

        Self::is_responses_model(model_name)
    }

    fn declared_model(&self, model_name: &str) -> Option<&ModelInfo> {
        find_declared_model(
            self.custom_models.as_deref().unwrap_or_default(),
            model_name,
        )
    }

    fn vision_support(&self, model_config: &ModelConfig) -> Option<bool> {
        self.declared_model(&model_config.model_name)
            .and_then(|model| model.supports_vision)
            .or_else(|| self.compat.alias(&model_config.model_name)?.supports_vision)
            .or(model_config.supports_vision)
    }

    fn sanitize_request_for_compat(
        &self,
        mut payload: serde_json::Value,
        model_config: &ModelConfig,
    ) -> serde_json::Value {
        if let Some(obj) = payload.as_object_mut() {
            if self.disables_thinking_with_toggle(model_config) {
                obj.remove("reasoning_effort");
                obj.entry("thinking").or_insert(json!({"type": "disabled"}));
            } else if let Some(effort) = self.catalog_reasoning_effort(model_config) {
                obj.insert("reasoning_effort".to_string(), json!(effort));
            }
            if self.catalog_rejects_temperature(model_config) {
                obj.remove("temperature");
            }

            if self.compat.tool_stream && obj.get("stream") == Some(&json!(true)) {
                obj.entry("tool_stream").or_insert(json!(true));
            }

            if self.compat.use_max_tokens {
                if let Some(value) = obj.remove("max_completion_tokens") {
                    obj.entry("max_tokens").or_insert(value);
                }
            }

            if self.compat.standard_chat {
                let model_name = obj.get("model").and_then(|model| model.as_str());
                if !model_name.is_some_and(Self::is_responses_model) {
                    obj.remove("reasoning_effort");
                }

                if let Some(messages) = obj.get_mut("messages").and_then(|m| m.as_array_mut()) {
                    for message in messages {
                        if message
                            .get("role")
                            .and_then(|role| role.as_str())
                            .is_some_and(|role| role == "developer")
                        {
                            message["role"] = serde_json::Value::String("system".to_string());
                        }
                    }
                }
            }
        }

        payload
    }

    fn should_use_responses_api_for_provider(&self, model_name: &str) -> bool {
        if self.compat.standard_chat {
            return false;
        }

        if self
            .name
            .starts_with(crate::declarative::CATALOG_PROVIDER_PREFIX)
        {
            return Self::is_responses_path(&self.base_path);
        }

        let base_path = Self::normalize_base_path(&self.base_path);
        if self.native_openai && base_path == OPEN_AI_DEFAULT_BASE_PATH {
            return true;
        }
        Self::should_use_responses_api(model_name, &self.base_path)
    }

    fn map_base_path(base_path: &str, target: &str, fallback: &str) -> String {
        let normalized = Self::normalize_base_path(base_path);
        if normalized.ends_with(target) || normalized.contains(&format!("/{target}")) {
            return normalized;
        }

        if Self::is_chat_completions_path(&normalized) {
            return normalized.replacen("chat/completions", target, 1);
        }

        if Self::is_responses_path(&normalized) {
            return normalized.replacen("responses", target, 1);
        }

        if normalized.starts_with('/') {
            format!("/{}", fallback.trim_start_matches('/'))
        } else {
            fallback.to_string()
        }
    }

    async fn fetch_models_from_api(&self) -> Result<Vec<serde_json::Value>, ProviderError> {
        let models_path =
            Self::map_base_path(&self.base_path, "models", OPEN_AI_DEFAULT_MODELS_PATH);
        let response = self.api_client.request(&models_path).response_get().await?;

        if response.status() == StatusCode::NOT_FOUND {
            let body = response.text().await.unwrap_or_default();
            return Err(ProviderError::EndpointNotFound(body));
        }

        let response = handle_status(response).await?;

        let body = response.bytes().await.map_err(|e| {
            ProviderError::NetworkError(format!("Failed to read response body: {}", e))
        })?;
        let json: serde_json::Value = serde_json::from_slice(&body).map_err(|e| {
            ProviderError::EndpointNotFound(format!("Response body is not valid JSON: {}", e))
        })?;

        if let Some(err_obj) = json.get("error").filter(|error| !error.is_null()) {
            let msg = err_obj
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            return Err(ProviderError::Authentication(msg.to_string()));
        }

        let models = model_entries(json)?;
        if let Ok(mut cache) = self.n_ctx_cache.lock() {
            for model in &models {
                if let (Some(id), Some(limit)) =
                    (model["id"].as_str(), context_window_from_entry(model))
                {
                    cache.insert(id.to_owned(), CachedContextLimit::Success(Some(limit)));
                }
            }
        }
        Ok(models)
    }

    async fn model_ids(
        &self,
        include: impl Fn(&str, &serde_json::Value) -> bool,
    ) -> Result<Vec<String>, ProviderError> {
        if self.dynamic_models == Some(false) {
            return Ok(self.fallback_model_names());
        }
        let models = self.fetch_models_from_api().await?;
        let mut ids: Vec<_> = models
            .iter()
            .filter_map(|model| {
                let id = model["id"].as_str()?;
                include(id, model).then(|| id.to_owned())
            })
            .collect();
        ids.sort();
        Ok(ids)
    }

    fn model_info(&self, names: &[String]) -> Vec<ModelInfo> {
        let mut models = crate::base::merge_configured_model_info(
            self.catalog_provider_id(),
            names,
            self.configured_models(),
        );
        let Ok(cache) = self.n_ctx_cache.lock() else {
            return models;
        };
        for model in &mut models {
            if self.declared_model(&model.name).is_some()
                && model.context_limit.is_some_and(|limit| limit > 0)
            {
                continue;
            }
            if let Some(CachedContextLimit::Success(Some(limit))) = cache.get(&model.name) {
                model.context_limit = Some(*limit);
            }
        }
        models
    }

    /// Ask `/v1/models` for the context window actually served for `model_name`.
    /// llama.cpp and Ollama put that in `meta.n_ctx`; other OpenAI-compatible
    /// servers use `context_length`, `context_window`, and the other paths in
    /// `CONTEXT_WINDOW_FIELDS`. Returns `None` when the server advertises nothing
    /// (e.g. real OpenAI).
    async fn fetch_n_ctx_from_api(&self, model_name: &str) -> Result<Option<usize>, ProviderError> {
        let models = self.fetch_models_from_api().await?;
        Ok(parse_n_ctx_from_models(&models, model_name))
    }
}

// Plain OpenAI-compatible listings only promise IDs. Missing fields are not negative evidence.
fn advertises(values: &serde_json::Value, capability: &str) -> bool {
    values
        .as_array()
        .is_none_or(|items| items.iter().any(|item| item == capability))
}

fn model_entries(mut json: serde_json::Value) -> Result<Vec<serde_json::Value>, ProviderError> {
    if let Some(data) = json.get_mut("data") {
        json = data.take();
    }
    match json {
        serde_json::Value::Array(models) => Ok(models),
        _ => Err(ProviderError::RequestFailed(
            "Missing models array in JSON response".into(),
        )),
    }
}

/// Served-window fields on an OpenAI-compatible `/v1/models` entry, first match
/// wins. `meta.n_ctx` stays first so llama.cpp and Ollama keep today's result.
/// `max_model_len` is last: on vLLM it is the process launch ceiling, which can
/// be larger than the window actually served for an alias.
///
/// No upper bound. A window larger than anything in the catalog is the
/// provider's contract; capping it would fall back to 128k and recreate the
/// under-report this probe exists to remove.
const CONTEXT_WINDOW_FIELDS: &[&[&str]] = &[
    &["meta", "n_ctx"],
    &["context_window"],
    &["context_length"],
    &["recipe_options", "ctx_size"],
    &["max_context"],
    &["context_limit"],
    &["details", "context_window"],
    &["limit", "context"],
    &["max_model_len"],
];

fn parse_n_ctx_from_models(models: &[serde_json::Value], model_name: &str) -> Option<usize> {
    if let Some(entry) = models.iter().find(|entry| entry["id"] == model_name) {
        return context_window_from_entry(entry);
    }
    // llama.cpp can advertise a file path instead of the requested alias.
    match models {
        [only] => context_window_from_entry(only),
        _ => None,
    }
}

fn context_window_from_entry(entry: &serde_json::Value) -> Option<usize> {
    CONTEXT_WINDOW_FIELDS.iter().find_map(|path| {
        let advertised = path
            .iter()
            .try_fold(entry, |current, key| current.get(*key))?
            .as_u64()?;
        usize::try_from(advertised).ok().filter(|value| *value > 0)
    })
}

impl ProviderDescriptor for OpenAiProvider {
    fn metadata() -> ProviderMetadata {
        ProviderMetadata::new(
            OPEN_AI_PROVIDER_NAME,
            "OpenAI",
            "OpenAI models, including OpenAI compatible ones",
            OPEN_AI_DOC_URL,
            vec![
                ConfigKey::new("OPENAI_API_KEY", false, true, None, true),
                ConfigKey::new("OPENAI_BASE_URL", false, false, None, false),
                ConfigKey::new(
                    "OPENAI_HOST",
                    true,
                    false,
                    Some("https://api.openai.com"),
                    false,
                ),
                ConfigKey::new("OPENAI_BASE_PATH", false, false, None, false),
                ConfigKey::new("OPENAI_ORGANIZATION", false, false, None, false),
                ConfigKey::new("OPENAI_PROJECT", false, false, None, false),
                ConfigKey::new("OPENAI_CUSTOM_HEADERS", false, true, None, false),
                ConfigKey::new("OPENAI_TIMEOUT", false, false, Some("600"), false),
            ],
        )
        .with_setup_steps(vec![
            "Go to https://platform.openai.com and sign up or log in",
            "Navigate to API Keys in the left sidebar",
            "Click 'Create new secret key'",
            "Copy the key and paste it above",
        ])
    }
}

#[async_trait]
impl Provider for OpenAiProvider {
    fn get_name(&self) -> &str {
        &self.name
    }

    fn catalog_provider_id(&self) -> &str {
        self.catalog_provider_id.as_deref().unwrap_or(&self.name)
    }

    async fn refresh_credentials(&self) -> Result<(), ProviderError> {
        self.api_client
            .refresh_credentials()
            .await
            .map_err(|error| ProviderError::Authentication(error.to_string()))
    }

    fn skip_canonical_filtering(&self) -> bool {
        self.skip_canonical_filtering
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        let configured_limits = self
            .declared_model(model)
            .and_then(|declared| declared.context_limit)
            .filter(|limit| *limit > 0)
            .or_else(|| self.compat.alias(model)?.context_limit)
            .map(|limit| (model.to_string(), limit));
        let resolver = oi_kit_provider_types::context_limit::ContextLimitResolver::new(
            self.catalog_provider_id(),
        )
        .with_configured_limits(configured_limits);

        if self.dynamic_models == Some(false) {
            return resolver.resolve_local(model, override_limit);
        }

        resolver
            .resolve(model, override_limit, || async {
                if let Some(cached) = self
                    .n_ctx_cache
                    .lock()
                    .ok()
                    .and_then(|cache| cache.get(model).copied())
                    .and_then(CachedContextLimit::value)
                {
                    return Ok(cached);
                }

                let probed = match tokio::time::timeout(
                    N_CTX_PROBE_TIMEOUT,
                    self.fetch_n_ctx_from_api(model),
                )
                .await
                {
                    Ok(Ok(limit)) => Ok(limit),
                    Ok(Err(error)) if error.is_endpoint_not_found() => Ok(None),
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err(ProviderError::RequestFailed(
                        "Context-limit discovery timed out".into(),
                    )),
                };

                if let Ok(mut cache) = self.n_ctx_cache.lock() {
                    let cached = match probed.as_ref() {
                        Ok(limit) => CachedContextLimit::Success(*limit),
                        Err(_) => CachedContextLimit::Failure(Instant::now()),
                    };
                    cache.insert(model.to_string(), cached);
                }
                probed
            })
            .await
    }

    fn configured_models(&self) -> &[ModelInfo] {
        self.custom_models.as_deref().unwrap_or_default()
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        self.model_ids(|_, _| true).await
    }

    async fn fetch_recommended_models(&self, toolshim: bool) -> Result<Vec<String>, ProviderError> {
        let candidates = self
            .model_ids(|id, model| {
                let endpoint = if self.should_use_responses_api_for_provider(id) {
                    "responses"
                } else {
                    "chat.completions"
                };
                advertises(&model["supported_api_endpoints"], endpoint)
                    && advertises(&model["architecture"]["input_modalities"], "text")
                    && (toolshim || advertises(&model["supported_parameters"], "tools"))
            })
            .await?;
        crate::base::recommended_model_ids(
            self.catalog_provider_id(),
            candidates,
            self.skip_canonical_filtering(),
            toolshim,
        )
    }

    async fn fetch_supported_model_info(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let names = self.fetch_supported_models().await?;
        Ok(self.model_info(&names))
    }

    async fn fetch_recommended_model_info(
        &self,
        toolshim: bool,
    ) -> Result<Vec<ModelInfo>, ProviderError> {
        let names = self.fetch_recommended_models(toolshim).await?;
        Ok(self.model_info(&names))
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        if self.should_use_responses_api_for_provider(&model_config.model_name) {
            let (wire_model, _) =
                crate::formats::openai::extract_reasoning_effort(&model_config.model_name);
            self.stream_for_model(
                model_config,
                &wire_model,
                &model_config.model_name,
                system,
                messages,
                tools,
            )
            .await
        } else {
            let declared_model = self.declared_model(&model_config.model_name);
            let thinking_preservation_format = declared_model
                .and_then(|m| m.thinking_preservation_format)
                .or(self.compat.thinking_preservation_format);
            let supports_vision = self.vision_support(model_config).unwrap_or_default();

            let mut payload = create_request_with_options(
                model_config,
                system,
                messages,
                tools,
                &ImageFormat::OpenAi,
                self.supports_streaming,
                OpenAiFormatOptions {
                    preserve_thinking_context: self.preserve_thinking_context
                        || thinking_preservation_format.is_some(),
                    supports_vision,
                    thinking_preservation_format,
                    reasoning_format: self.reasoning_format(),
                },
            )?;

            if let Some(params) = declared_model.and_then(|m| m.request_params.as_ref()) {
                apply_declared_request_params(&mut payload, params);
            }

            let payload = self.sanitize_request_for_compat(payload, model_config);
            let mut log = start_log(model_config, &payload)?;

            let response = self
                .with_retry(|| async {
                    let resp = self
                        .api_client
                        .request(&self.base_path)
                        .model_headers(model_config)?
                        .streaming(self.supports_streaming)
                        .response_post(&payload)
                        .await?;
                    handle_status(resp).await
                })
                .await
                .inspect_err(|e| {
                    let _ = log.error(e);
                })?;

            if self.supports_streaming {
                stream_openai_compat(response, log)
            } else {
                let request_id = extract_request_id(response.headers());
                let annotate = |e| annotate_request_id(e, request_id.as_deref());
                let json: serde_json::Value =
                    read_json_response(response).await.map_err(annotate)?;

                let message = response_to_message(&json).map_err(|e| {
                    annotate(ProviderError::RequestFailed(format!(
                        "Failed to parse message: {}",
                        e
                    )))
                })?;

                let usage_json = json.get("usage").unwrap_or(&serde_json::Value::Null);
                let usage_data = get_usage(usage_json);
                let mut usage = ProviderUsage::new(model_config.model_name.clone(), usage_data);
                usage.request_id = request_id;
                record_response_metadata(&mut usage, &json);
                if let Some(cost) = get_cost(usage_json) {
                    usage = usage.with_cost(cost, CostSource::ProviderReported);
                }

                log.write(
                    &serde_json::to_value(&message).unwrap_or_default(),
                    Some(&usage_data),
                )?;

                Ok(super::base::stream_from_single_message(message, usage))
            }
        }
    }
}

fn apply_declared_request_params(
    payload: &mut serde_json::Value,
    params: &HashMap<String, serde_json::Value>,
) {
    let Some(object) = payload.as_object_mut() else {
        return;
    };

    for (key, value) in params {
        if !is_reserved_request_param_key(key) {
            object.insert(key.clone(), value.clone());
        }
    }
}

pub fn from_declarative_config(
    config: DeclarativeProviderConfig,
    tls_config: Option<TlsConfig>,
    key_resolver: impl KeyResolver,
) -> Result<OpenAiProviderBuilder> {
    let catalog_provider_id = config.catalog_id().to_string();
    let custom_models = if !config.models.is_empty() {
        Some(config.models.clone())
    } else {
        None
    };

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

    let normalized_base_url = ensure_url_scheme(&config.base_url);
    let url = url::Url::parse(&normalized_base_url)
        .map_err(|e| anyhow::anyhow!("Invalid base URL '{}': {}", config.base_url, e))?;

    let host = url[..url::Position::BeforePath].to_string();
    let base_path = if let Some(ref explicit_path) = config.base_path {
        explicit_path.trim_start_matches('/').to_string()
    } else {
        derive_base_path(url.path())
    };

    let timeout_secs = config.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS);

    let auth = match api_key {
        Some(key) if !key.is_empty() => AuthMethod::BearerToken(key),
        _ => AuthMethod::NoAuth,
    };
    let mut api_client = ApiClient::with_timeout_and_tls(
        host,
        auth,
        std::time::Duration::from_secs(timeout_secs),
        tls_config,
    )?;

    if config
        .name
        .starts_with(crate::declarative::CATALOG_PROVIDER_PREFIX)
    {
        api_client = api_client.with_same_origin_redirects()?;
    }

    if let Some(query) = url.query() {
        let query_params = url::form_urlencoded::parse(query.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        api_client = api_client.with_query(query_params);
    }

    if let Some(headers) = &config.headers {
        let mut header_map = reqwest::header::HeaderMap::new();
        for (key, value) in headers {
            let header_name = reqwest::header::HeaderName::from_bytes(key.as_bytes())?;
            let header_value = reqwest::header::HeaderValue::from_str(value)?;
            header_map.insert(header_name, header_value);
        }
        api_client = api_client.with_headers(header_map)?;
    }

    Ok(OpenAiProviderBuilder::new(api_client)
        .base_path(base_path)
        .custom_headers(config.headers)
        .supports_streaming(config.supports_streaming.unwrap_or(true))
        .catalog_provider_id(catalog_provider_id)
        .name(config.name.clone())
        .custom_models(custom_models)
        .dynamic_models(config.dynamic_models)
        .skip_canonical_filtering(config.skip_canonical_filtering)
        .preserve_thinking_context(config.preserves_thinking)
        .compatibility(config.openai_compat)
        .reasoning_format(config.reasoning_format))
}

pub fn parse_custom_headers(s: String) -> HashMap<String, String> {
    s.split(',')
        .filter_map(|header| {
            let mut parts = header.splitn(2, '=');
            let key = parts.next().map(|s| s.trim().to_string())?;
            let value = parts.next().map(|s| s.trim().to_string())?;
            Some((key, value))
        })
        .collect()
}

pub fn derive_base_path(url_path: &str) -> String {
    let stripped = url_path.trim_start_matches('/');
    let normalized = stripped.trim_end_matches('/');
    if normalized.is_empty() {
        "v1/chat/completions".to_string()
    } else if normalized.ends_with("chat/completions") || normalized.ends_with("responses") {
        stripped.to_string()
    } else if ends_with_version_segment(normalized) {
        format!("{}/chat/completions", normalized)
    } else {
        format!("{}/v1/chat/completions", normalized)
    }
}

fn ends_with_version_segment(path: &str) -> bool {
    let last = path.rsplit('/').next().unwrap_or(path);
    last.strip_prefix('v')
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_client::AuthMethod;
    use serde_json::json;

    fn make_provider(name: &str) -> OpenAiProvider {
        let client =
            ApiClient::new_with_tls("http://localhost".to_string(), AuthMethod::NoAuth, None)
                .unwrap();
        OpenAiProviderBuilder::new(client).name(name).build()
    }

    fn deepseek_payload(model_config: &ModelConfig) -> serde_json::Value {
        bundled_provider("custom_deepseek")
            .sanitize_request_for_compat(json!({"model": "deepseek-flash"}), model_config)
    }

    #[test]
    fn deepseek_thinking_off_sends_thinking_disabled() {
        for model in [
            "deepseek-flash",
            "deepseek-v4-flash",
            "deepseek-v4-flash-vision-exp",
        ] {
            let payload = deepseek_payload(
                &ModelConfig::new(model).with_thinking_effort(ThinkingEffort::Off),
            );
            assert_eq!(payload["thinking"], json!({"type": "disabled"}), "{model}");
            assert!(payload.get("reasoning_effort").is_none(), "{model}");
        }
    }

    #[test]
    fn deepseek_thinking_levels_keep_thinking_on() {
        for (effort, expected) in [
            (ThinkingEffort::Low, "low"),
            (ThinkingEffort::Medium, "high"),
            (ThinkingEffort::High, "high"),
            (ThinkingEffort::Max, "max"),
        ] {
            let payload =
                deepseek_payload(&ModelConfig::new("deepseek-flash").with_thinking_effort(effort));
            assert_eq!(payload["reasoning_effort"], json!(expected), "{effort:?}");
            assert!(payload.get("thinking").is_none(), "{effort:?}");
        }
    }

    #[test]
    fn deepseek_thinking_off_respects_explicit_thinking() {
        let payload = bundled_provider("custom_deepseek").sanitize_request_for_compat(
            json!({"model": "deepseek-flash", "thinking": {"type": "enabled"}}),
            &ModelConfig::new("deepseek-flash").with_thinking_effort(ThinkingEffort::Off),
        );
        assert_eq!(payload["thinking"], json!({"type": "enabled"}));
    }

    #[test]
    fn coding_plan_tool_stream_is_scoped_and_preserves_explicit_overrides() {
        let model = ModelConfig::new("glm-future");
        for (provider, payload, expected) in [
            (
                "zai_coding_plan",
                json!({"stream": true}),
                Some(json!(true)),
            ),
            ("zai_coding_plan", json!({"stream": false}), None),
            ("openai", json!({"stream": true}), None),
            (
                "zai_coding_plan",
                json!({"stream": true, "tool_stream": false}),
                Some(json!(false)),
            ),
        ] {
            let provider = if provider == "openai" {
                make_provider(provider)
            } else {
                bundled_provider(provider)
            };
            let request = provider.sanitize_request_for_compat(payload, &model);
            assert_eq!(request.get("tool_stream"), expected.as_ref());
        }
    }

    #[test]
    fn only_legacy_chat_endpoints_remap_max_completion_tokens() {
        for (name, key) in [
            ("mistral", "max_tokens"),
            ("groq", "max_completion_tokens"),
            ("cerebras", "max_completion_tokens"),
        ] {
            let result = bundled_provider(name).sanitize_request_for_compat(
                json!({"max_completion_tokens": 16384}),
                &ModelConfig::new("model"),
            );
            assert_eq!(result, json!({(key): 16384}), "{name}");
        }
    }

    #[test]
    fn sanitize_preserves_existing_max_tokens_for_compat_provider() {
        let provider = bundled_provider("mistral");
        let payload = json!({
            "model": "mistral-medium-latest",
            "messages": [],
            "max_tokens": 4096,
            "max_completion_tokens": 16384
        });

        let result = provider
            .sanitize_request_for_compat(payload, &ModelConfig::new("mistral-medium-latest"));
        let obj = result.as_object().unwrap();

        assert!(!obj.contains_key("max_completion_tokens"));
        assert_eq!(obj.get("max_tokens").unwrap(), &json!(4096));
    }

    #[test]
    fn sanitize_noop_for_native_openai_provider() {
        let provider = make_provider("openai");
        let payload = json!({
            "model": "o3",
            "messages": [],
            "max_completion_tokens": 16384
        });

        let result = provider.sanitize_request_for_compat(payload, &ModelConfig::new("o3"));
        let obj = result.as_object().unwrap();

        assert!(obj.contains_key("max_completion_tokens"));
        assert!(!obj.contains_key("max_tokens"));
    }

    #[test]
    fn sanitize_noop_for_unknown_provider() {
        let provider = make_provider("some_future_provider");
        let payload = json!({
            "model": "future-model",
            "messages": [],
            "max_completion_tokens": 16384
        });

        let result =
            provider.sanitize_request_for_compat(payload, &ModelConfig::new("future-model"));
        let obj = result.as_object().unwrap();

        assert!(obj.contains_key("max_completion_tokens"));
        assert!(!obj.contains_key("max_tokens"));
    }

    #[test]
    fn sanitize_no_token_params() {
        let provider = bundled_provider("groq");
        let payload = json!({
            "model": "llama-3.3-70b-versatile",
            "messages": []
        });

        let result = provider.sanitize_request_for_compat(
            payload.clone(),
            &ModelConfig::new("llama-3.3-70b-versatile"),
        );
        assert_eq!(result, payload);
    }

    #[test]
    fn sanitize_nearai_reasoning_chat_params() {
        let provider = bundled_provider("nearai");
        let payload = json!({
            "model": "Qwen/Qwen3.6-35B-A3B-FP8",
            "messages": [
                {
                    "role": "developer",
                    "content": "system instructions"
                },
                {
                    "role": "user",
                    "content": "hello"
                }
            ],
            "reasoning_effort": "medium",
            "max_completion_tokens": 16384
        });

        let result = provider
            .sanitize_request_for_compat(payload, &ModelConfig::new("Qwen/Qwen3.6-35B-A3B-FP8"));
        let obj = result.as_object().unwrap();

        assert!(!obj.contains_key("reasoning_effort"));
        assert!(!obj.contains_key("max_completion_tokens"));
        assert_eq!(obj.get("max_tokens").unwrap(), &json!(16384));
        assert_eq!(obj["messages"][0]["role"], "system");
        assert_eq!(obj["messages"][1]["role"], "user");
    }

    #[test]
    fn sanitize_nearai_preserves_openai_reasoning_effort() {
        let provider = bundled_provider("nearai");
        let payload = json!({
            "model": "openai/gpt-5",
            "messages": [],
            "reasoning_effort": "medium",
            "max_completion_tokens": 16384
        });

        let result =
            provider.sanitize_request_for_compat(payload, &ModelConfig::new("openai/gpt-5"));
        let obj = result.as_object().unwrap();

        assert_eq!(obj.get("reasoning_effort"), Some(&json!("medium")));
        assert!(!obj.contains_key("max_completion_tokens"));
        assert_eq!(obj.get("max_tokens").unwrap(), &json!(16384));
    }

    #[test]
    fn standard_chat_gateways_keep_openai_reasoning_models_on_chat_completions() {
        for name in ["nearai", "pleumrouter"] {
            let provider = bundled_provider(name);
            assert!(!provider.should_use_responses_api_for_provider("openai/gpt-5"));
            assert!(!provider.should_use_responses_api_for_provider("openai/o3"));
        }
    }

    #[test]
    fn native_openai_prefers_responses_without_changing_gateway_routing() {
        let mut provider = make_provider("openai");
        provider.native_openai = true;
        for model in [
            "gpt-4",
            "gpt-4o",
            "gpt-5-chat-latest",
            "gpt-6-astra",
            "future-model",
        ] {
            assert!(
                provider.should_use_responses_api_for_provider(model),
                "{model}"
            );
        }
        provider.base_path = "chat/completions".to_string();
        assert!(!provider.should_use_responses_api_for_provider("gpt-4o"));
        provider.base_path = "v1/chat/completions".to_string();
        assert!(provider.should_use_responses_api_for_provider("gpt-5.6-terra"));
        assert!(provider.should_use_responses_api_for_provider("gpt-4o"));
        provider.base_path = "v1/responses".to_string();
        assert!(provider.should_use_responses_api_for_provider("gpt-4o"));
        provider.base_path = "v1/chat/completions".to_string();
        provider.native_openai = false;
        assert!(!provider.should_use_responses_api_for_provider("gpt-4o"));
    }

    #[test]
    fn responses_api_routing_uses_model_family_unless_path_forces_chat() {
        for (model_name, base_path, expected) in [
            ("gpt-5.4", "v1/chat/completions", true),
            ("gpt-5.4-xhigh", "v1/chat/completions", true),
            ("gpt-5.6-sol", "v1/chat/completions", true),
            ("gpt-5.6-terra-xhigh", "v1/chat/completions", true),
            ("gpt-5.2-pro-2025-12-11", "v1/chat/completions", true),
            ("gpt-4o", "v1/chat/completions", false),
            ("gpt-5.2-codex", "openai/v1/chat/completions", false),
        ] {
            assert_eq!(
                OpenAiProvider::should_use_responses_api(model_name, base_path),
                expected,
                "unexpected routing for {model_name} via {base_path}"
            );
        }
    }

    #[test]
    fn custom_chat_path_maps_to_responses_path() {
        let responses_path = OpenAiProvider::map_base_path(
            "openai/v1/chat/completions",
            "responses",
            "v1/responses",
        );
        assert_eq!(responses_path, "openai/v1/responses");
    }

    #[test]
    fn responses_path_maps_to_models_path() {
        let models_path =
            OpenAiProvider::map_base_path("openai/v1/responses", "models", "v1/models");
        assert_eq!(models_path, "openai/v1/models");
    }

    #[test]
    fn model_entries_accepts_bare_arrays() {
        let models = model_entries(json!([{"id":"model-a", "type":"chat"}])).unwrap();
        assert_eq!(models[0]["id"], "model-a");
    }

    #[tokio::test]
    async fn discovery_only_filters_recommendations_using_advertised_capabilities() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let response = json!({"data": [
            {"id": "plain"},
            {"id": "embed", "supported_api_endpoints": ["embeddings"]},
            {"id": "audio", "architecture": {"input_modalities": ["audio"]}},
            {"id": "no-tools", "supported_parameters": ["stream"]},
            {
                "id": "chat",
                "supported_api_endpoints": ["chat.completions"],
                "supported_parameters": ["tools"],
                "context_length": 64000
            },
            {"id": "gpt-5", "supported_api_endpoints": ["responses"]}
        ]});
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .expect(3)
            .mount(&server)
            .await;
        let provider =
            make_provider_with_custom_models(&server.uri(), "v1/chat/completions", vec![]);
        assert_eq!(
            provider.fetch_supported_models().await.unwrap(),
            ["audio", "chat", "embed", "gpt-5", "no-tools", "plain"]
        );
        let mut recommended = provider.fetch_recommended_models(false).await.unwrap();
        recommended.sort_unstable();
        assert_eq!(recommended, ["chat", "gpt-5", "plain"]);

        let mut models = provider.fetch_recommended_model_info(true).await.unwrap();
        models.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(
            models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["chat", "gpt-5", "no-tools", "plain"]
        );
        assert_eq!(models[0].context_limit, Some(64000));
        assert_eq!(provider.get_context_limit("chat", None).await, 64000);
    }

    #[test]
    fn unknown_path_falls_back_to_default_models_path() {
        let models_path = OpenAiProvider::map_base_path("custom/path", "models", "v1/models");
        assert_eq!(models_path, "v1/models");
    }

    #[test]
    fn absolute_chat_path_maps_to_absolute_responses_path() {
        let responses_path =
            OpenAiProvider::map_base_path("/v1/chat/completions", "responses", "v1/responses");
        assert_eq!(responses_path, "/v1/responses");
    }

    #[test]
    fn unknown_absolute_path_falls_back_to_absolute_models_path() {
        let models_path = OpenAiProvider::map_base_path("/custom/path", "models", "v1/models");
        assert_eq!(models_path, "/v1/models");
    }
    #[test]
    fn versionless_base_path_opts_out_of_responses_for_codex_models() {
        assert!(!OpenAiProvider::should_use_responses_api(
            "gpt-5-codex",
            "chat/completions"
        ));
    }

    #[test]
    fn custom_host_with_chat_completions_path_avoids_responses_routing() {
        assert!(!OpenAiProvider::should_use_responses_api(
            "o3",
            "chat/completions"
        ));
        assert!(!OpenAiProvider::should_use_responses_api(
            "gpt-5",
            "chat/completions"
        ));
    }

    #[test]
    fn ensure_url_scheme_adds_http_for_local_hosts() {
        assert_eq!(ensure_url_scheme("localhost:1234"), "http://localhost:1234");
        assert_eq!(
            ensure_url_scheme("127.0.0.1:8080/v1"),
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(ensure_url_scheme("0.0.0.0:3000"), "http://0.0.0.0:3000");
        assert_eq!(ensure_url_scheme("[::1]:1234"), "http://[::1]:1234");
    }

    #[test]
    fn ensure_url_scheme_adds_https_for_remote_hosts() {
        assert_eq!(
            ensure_url_scheme("api.example.com:8443/v1"),
            "https://api.example.com:8443/v1"
        );
        assert_eq!(ensure_url_scheme("example.com"), "https://example.com");
    }

    #[test]
    fn ensure_url_scheme_preserves_existing_scheme() {
        assert_eq!(
            ensure_url_scheme("http://localhost:1234"),
            "http://localhost:1234"
        );
        assert_eq!(
            ensure_url_scheme("https://api.openai.com/v1"),
            "https://api.openai.com/v1"
        );
    }

    fn custom_config(base_url: &str) -> DeclarativeProviderConfig {
        DeclarativeProviderConfig {
            name: "test-openai".to_string(),
            engine: crate::declarative::ProviderEngine::OpenAI,
            display_name: "Test OpenAI".to_string(),
            description: None,
            api_key_env: String::new(),
            base_url: base_url.to_string(),
            models: vec![crate::base::ModelInfo::new("test-model").with_context_limit(4096)],
            headers: None,
            session_id_header_override: None,
            timeout_seconds: None,
            supports_streaming: None,
            requires_auth: false,
            catalog_provider_id: None,
            base_path: None,
            env_vars: None,
            auth: None,
            dynamic_models: Some(false),
            skip_canonical_filtering: false,
            model_doc_link: None,
            setup_steps: vec![],
            toolshim: false,
            preserves_thinking: false,
            openai_compat: Default::default(),
            emit_clear_thinking: false,
            reasoning_format: Default::default(),
            featured: false,
            setup: None,
        }
    }

    #[tokio::test]
    async fn fetch_supported_model_info_preserves_configured_metadata() {
        let mut config = custom_config("http://localhost:1234");
        config.models = vec![crate::base::ModelInfo {
            reasoning: true,
            ..crate::base::ModelInfo::new("unrecognized-static-model").with_context_limit(4096)
        }];

        let provider = from_declarative_config(config, None, crate::declarative::EnvKeyResolver {})
            .unwrap()
            .build();

        let models = provider.fetch_supported_model_info().await.unwrap();

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, "unrecognized-static-model");
        assert_eq!(models[0].context_limit, Some(4096));
        assert!(models[0].reasoning);
    }

    #[test]
    fn from_custom_config_preserves_ipv6_authority() {
        let provider = from_declarative_config(
            custom_config("http://[::1]:1234/v1"),
            None,
            crate::declarative::EnvKeyResolver,
        )
        .unwrap()
        .build();

        assert_eq!(provider.api_client.host(), "http://[::1]:1234");
    }

    #[test]
    fn from_custom_config_preserves_userinfo_authority() {
        let provider = from_declarative_config(
            custom_config("https://user:pass@gateway.example/v1"),
            None,
            crate::declarative::EnvKeyResolver,
        )
        .unwrap()
        .build();

        assert_eq!(
            provider.api_client.host(),
            "https://user:pass@gateway.example"
        );
    }

    #[test]
    fn parse_n_ctx_falls_back_to_sole_entry_when_id_differs() {
        let body = json!({
            "data": [
                { "id": "/models/qwen3.gguf", "meta": { "n_ctx": 32768 } }
            ]
        });
        assert_eq!(
            parse_n_ctx_from_models(&model_entries(body).unwrap(), "qwen3"),
            Some(32768)
        );
    }

    #[test]
    fn parse_n_ctx_no_fallback_with_multiple_unmatched_entries() {
        let body = json!({
            "data": [
                { "id": "model-a", "meta": { "n_ctx": 4096 } },
                { "id": "model-b", "meta": { "n_ctx": 8192 } }
            ]
        });
        assert_eq!(
            parse_n_ctx_from_models(&model_entries(body).unwrap(), "model-c"),
            None
        );
    }

    #[test]
    fn parse_n_ctx_reads_gateway_context_length() {
        // hedwig-router, Lemonade, and LM Studio advertise the served window
        // here, with no `meta.n_ctx`.
        let body = json!({
            "object": "list",
            "data": [
                { "id": "auto", "object": "model", "context_length": 262_144 },
                { "id": "glm", "object": "model", "context_length": 1_048_576 },
                { "id": "unknown", "object": "model", "context_length": 0 }
            ]
        });
        let body = model_entries(body).unwrap();
        assert_eq!(parse_n_ctx_from_models(&body, "auto"), Some(262_144));
        assert_eq!(parse_n_ctx_from_models(&body, "glm"), Some(1_048_576));
        // 0 means unknown, not a window of zero tokens.
        assert_eq!(parse_n_ctx_from_models(&body, "unknown"), None);
    }

    #[test]
    fn parse_n_ctx_accepts_bare_array_response() {
        let body = json!([
            { "id": "Qwen/Qwen3-Coder-480B", "context_length": 131_072 },
            { "id": "meta-llama/Llama-3.3-70B", "type": "chat" }
        ]);
        let body = model_entries(body).unwrap();
        assert_eq!(
            parse_n_ctx_from_models(&body, "Qwen/Qwen3-Coder-480B"),
            Some(131_072)
        );
        // A neighbour without a window must not borrow one.
        assert_eq!(
            parse_n_ctx_from_models(&body, "meta-llama/Llama-3.3-70B"),
            None
        );
    }

    #[test]
    fn parse_n_ctx_reads_each_provider_field_spelling() {
        for (label, entry, expected) in [
            (
                "meta.n_ctx",
                json!({ "id": "model", "meta": { "n_ctx": 32_768 } }),
                32_768,
            ),
            (
                "context_window",
                json!({ "id": "model", "context_window": 262_144 }),
                262_144,
            ),
            (
                "context_length",
                json!({ "id": "model", "context_length": 131_072 }),
                131_072,
            ),
            (
                "recipe_options.ctx_size",
                json!({ "id": "model", "recipe_options": { "ctx_size": 16_384 } }),
                16_384,
            ),
            (
                "max_context",
                json!({ "id": "model", "max_context": 8_192 }),
                8_192,
            ),
            (
                "context_limit",
                json!({ "id": "model", "context_limit": 65_536 }),
                65_536,
            ),
            (
                "details.context_window",
                json!({ "id": "model", "details": { "context_window": 4_096 } }),
                4_096,
            ),
            (
                "limit.context",
                json!({ "id": "model", "limit": { "context": 1_048_576 } }),
                1_048_576,
            ),
            (
                "max_model_len",
                json!({ "id": "model", "max_model_len": 40_960 }),
                40_960,
            ),
        ] {
            let body = json!({ "data": [entry] });
            let body = model_entries(body).unwrap();
            assert_eq!(
                parse_n_ctx_from_models(&body, "model"),
                Some(expected),
                "{label} should be recognized as a context window"
            );
        }
    }

    #[test]
    fn parse_n_ctx_prefers_fields_in_declared_order() {
        let body = json!({
            "data": [{
                "id": "model",
                "meta": { "n_ctx": 32_768 },
                "context_window": 262_144,
                "context_length": 131_072,
                "max_model_len": 1_048_576
            }]
        });
        let body = model_entries(body).unwrap();
        assert_eq!(parse_n_ctx_from_models(&body, "model"), Some(32_768));

        // Without llama.cpp's meta, the served window still outranks vLLM's
        // launch ceiling.
        let body = json!({
            "data": [{ "id": "model", "context_length": 262_144, "max_model_len": 1_048_576 }]
        });
        let body = model_entries(body).unwrap();
        assert_eq!(parse_n_ctx_from_models(&body, "model"), Some(262_144));
    }

    #[test]
    fn parse_n_ctx_skips_non_numeric_and_non_positive_values() {
        for (label, value) in [
            ("zero", json!(0)),
            ("negative", json!(-1)),
            ("float", json!(262_144.0)),
            ("null", json!(null)),
            ("string", json!("262144")),
            ("object", json!({ "n_ctx": 262_144 })),
            ("array", json!([262_144])),
        ] {
            let body = json!({ "data": [{ "id": "model", "context_length": value }] });
            let body = model_entries(body).unwrap();
            assert_eq!(
                parse_n_ctx_from_models(&body, "model"),
                None,
                "{label} should not be trusted as a context window"
            );
        }
    }

    #[test]
    fn parse_n_ctx_falls_through_an_unusable_strong_field() {
        let body = json!({
            "data": [{
                "id": "model",
                "meta": { "n_ctx": 0 },
                "context_length": 262_144
            }]
        });
        let body = model_entries(body).unwrap();
        assert_eq!(parse_n_ctx_from_models(&body, "model"), Some(262_144));
    }

    #[test]
    fn parse_n_ctx_trusts_windows_larger_than_the_catalog_max() {
        let body = json!({ "data": [{ "id": "model", "context_length": 20_000_000 }] });
        let body = model_entries(body).unwrap();
        assert_eq!(parse_n_ctx_from_models(&body, "model"), Some(20_000_000));
    }

    #[test]
    fn parse_n_ctx_sole_entry_fallback_reads_context_length() {
        let body = json!({
            "data": [{ "id": "/models/qwen3.gguf", "context_length": 262_144 }]
        });
        let body = model_entries(body).unwrap();
        assert_eq!(parse_n_ctx_from_models(&body, "qwen3"), Some(262_144));
    }

    #[test]
    fn derive_base_path_not_removing_api_path() {
        let r = derive_base_path("https://opencode.ai/zen/go");
        assert_eq!(r, "https://opencode.ai/zen/go/v1/chat/completions");
    }

    #[test]
    fn derive_base_path_should_support_v1() {
        let r = derive_base_path("https://opencode.ai/zen/go/v1");
        assert_eq!(r, "https://opencode.ai/zen/go/v1/chat/completions");
    }

    #[test]
    fn derive_base_path_should_support_no_base_path() {
        let r = derive_base_path("https://opencode.ai/");
        assert_eq!(r, "https://opencode.ai/v1/chat/completions");
    }

    #[test]
    fn derive_base_path_preserves_non_v1_version_prefix() {
        let r = derive_base_path("/api/paas/v4");
        assert_eq!(r, "api/paas/v4/chat/completions");
    }

    #[test]
    fn derive_base_path_does_not_treat_v_word_as_version() {
        let r = derive_base_path("/api/voice");
        assert_eq!(r, "api/voice/v1/chat/completions");
    }

    fn make_provider_with_custom_models(
        host: &str,
        base_path: &str,
        custom_models: Vec<String>,
    ) -> OpenAiProvider {
        OpenAiProvider {
            api_client: ApiClient::new_with_tls(host.to_string(), AuthMethod::NoAuth, None)
                .unwrap(),
            base_path: base_path.to_string(),
            organization: None,
            project: None,
            custom_headers: None,
            supports_streaming: true,
            name: "test-provider".to_string(),
            catalog_provider_id: None,
            custom_models: Some(
                custom_models
                    .into_iter()
                    .map(|model| ModelInfo::new(model).with_context_limit(4096))
                    .collect(),
            ),
            dynamic_models: Some(true),
            skip_canonical_filtering: false,
            preserve_thinking_context: false,
            session_id_provider: None,
            reasoning_format: ReasoningFormat::default(),
            compat: Default::default(),
            native_openai: false,
            n_ctx_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    #[tokio::test]
    async fn context_limit_discovers_provider_reported_context_length() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list",
                "data": [{ "id": "auto", "context_length": 262_144 }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let mut provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["other-model".to_string()],
        );
        // A declared models[].context_limit would outrank discovery. This is
        // the case the probe exists for: no override, server advertises the window.
        provider.custom_models = None;

        assert_eq!(provider.get_context_limit("auto", None).await, 262_144);
        // Cached: a second resolve must not hit /v1/models again.
        assert_eq!(provider.get_context_limit("auto", None).await, 262_144);
    }

    #[tokio::test]
    async fn context_limit_caches_failed_models_probe() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;

        let mut provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["other-model".to_string()],
        );
        provider.custom_models = None;

        for _ in 0..2 {
            assert_eq!(
                provider.get_context_limit("unknown-model", None).await,
                crate::model::DEFAULT_CONTEXT_LIMIT
            );
        }
    }

    #[tokio::test]
    async fn context_limit_retries_expired_models_probe_failure() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;

        let mut provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["other-model".to_string()],
        );
        provider.custom_models = None;
        provider.n_ctx_cache.lock().unwrap().insert(
            "unknown-model".to_string(),
            CachedContextLimit::Failure(Instant::now() - N_CTX_FAILURE_TTL),
        );

        assert_eq!(
            provider.get_context_limit("unknown-model", None).await,
            crate::model::DEFAULT_CONTEXT_LIMIT
        );
    }

    #[tokio::test]
    async fn context_limit_caches_unsupported_models_endpoint() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .expect(1)
            .mount(&server)
            .await;

        let mut provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["other-model".to_string()],
        );
        provider.custom_models = None;

        assert_eq!(
            provider.get_context_limit("unknown-model", None).await,
            crate::model::DEFAULT_CONTEXT_LIMIT
        );
        assert_eq!(
            provider.get_context_limit("unknown-model", None).await,
            crate::model::DEFAULT_CONTEXT_LIMIT
        );
    }

    #[tokio::test]
    async fn fetch_models_treats_invalid_json_as_endpoint_not_found() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("<html>not a models endpoint</html>"),
            )
            .expect(1)
            .mount(&server)
            .await;

        let provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["static-model".to_string()],
        );

        let err = provider.fetch_models_from_api().await.unwrap_err();
        assert!(err.is_endpoint_not_found(), "got: {:?}", err);
    }

    #[tokio::test]
    async fn fetch_models_returns_request_failed_for_missing_data_field() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
            .expect(1)
            .mount(&server)
            .await;

        let provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["static-model".to_string()],
        );

        let err = provider.fetch_models_from_api().await.unwrap_err();
        assert!(
            matches!(err, ProviderError::RequestFailed(_)),
            "expected RequestFailed, got: {:?}",
            err
        );
    }

    #[tokio::test]
    async fn configured_models_precede_catalog_when_endpoint_returns_non_json() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>error page</html>"))
            .mount(&server)
            .await;

        let mut provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["manual-model".into()],
        );
        provider.catalog_provider_id = Some("openai".into());
        let found = provider.fetch_supported_models().await;
        assert!(matches!(found, Err(ProviderError::EndpointNotFound(_))));
        let models =
            crate::base::with_catalog_fallback(found, || provider.fallback_model_names()).unwrap();
        assert_eq!(models, ["manual-model"]);
    }

    #[tokio::test]
    async fn fetch_supported_models_propagates_auth_error() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"message": "invalid api key"}
            })))
            .mount(&server)
            .await;

        let provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["static-model".to_string()],
        );

        let err = provider.fetch_supported_models().await.unwrap_err();
        assert!(
            matches!(err, ProviderError::Authentication(_)),
            "got: {:?}",
            err
        );
    }

    #[tokio::test]
    async fn fetch_supported_models_does_not_reclassify_400_as_endpoint_not_found() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": {"message": "request is not valid JSON"}
            })))
            .mount(&server)
            .await;

        let provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["static-model".to_string()],
        );

        let err = provider.fetch_supported_models().await.unwrap_err();
        assert!(!err.is_endpoint_not_found(), "got: {:?}", err);
    }

    #[tokio::test]
    async fn nonstreaming_chat_accepts_legitimate_response() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "hello"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            })))
            .mount(&server)
            .await;

        let mut provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["test-model".to_string()],
        );
        provider.supports_streaming = false;

        let _stream = provider
            .stream(&ModelConfig::new("test-model"), "", &[], &[])
            .await
            .expect("legitimate non-streaming response should be accepted");
    }

    #[tokio::test]
    async fn nonstreaming_chat_rejects_oversized_response_body() {
        use crate::http_status::MAX_PROVIDER_JSON_RESPONSE_BYTES;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "a".repeat(MAX_PROVIDER_JSON_RESPONSE_BYTES + 1)
                    },
                    "finish_reason": "stop"
                }]
            })))
            .mount(&server)
            .await;

        let mut provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["test-model".to_string()],
        );
        provider.supports_streaming = false;

        let err = match provider
            .stream(&ModelConfig::new("test-model"), "", &[], &[])
            .await
        {
            Ok(_) => panic!("oversized response should be rejected"),
            Err(err) => err,
        };
        assert!(
            err.to_string().contains("response body exceeds"),
            "got: {err}"
        );
    }

    #[tokio::test]
    async fn fetch_supported_models_accepts_payload_with_extra_fields() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"id": "model-a"}, {"id": "model-b"}],
                "message": "ok",
                "error": null
            })))
            .mount(&server)
            .await;

        let provider = make_provider_with_custom_models(
            &server.uri(),
            "v1/chat/completions",
            vec!["static-model".to_string()],
        );

        let models = provider.fetch_supported_models().await.unwrap();
        assert_eq!(models, vec!["model-a".to_string(), "model-b".to_string()]);
    }

    fn bundled_provider(name: &str) -> OpenAiProvider {
        struct StaticKeyResolver;
        impl KeyResolver for StaticKeyResolver {
            type Error = std::convert::Infallible;

            fn resolve_key(&self, _key: &str) -> Result<String, Self::Error> {
                Ok("test-key".to_string())
            }
        }

        let mut config = crate::declarative::fixed_provider_configs()
            .unwrap()
            .into_iter()
            .find(|config| config.name == name)
            .expect("bundled provider");
        if config.base_url.contains("${") {
            config.base_url = "https://example.invalid/v1".to_string();
        }
        from_declarative_config(config, None, StaticKeyResolver)
            .unwrap()
            .build()
    }

    #[tokio::test]
    async fn endpoint_aliases_supply_capabilities_without_populating_inventory() {
        let provider = bundled_provider("amazeeai");
        assert!(provider.configured_models().is_empty());
        assert!(provider.fallback_model_names().is_empty());
        for name in ["chat", "chat_with_image_vision"] {
            assert_eq!(provider.vision_support(&ModelConfig::new(name)), Some(true));
            assert_eq!(provider.get_context_limit(name, None).await, 200_000);
            assert_eq!(provider.get_context_limit(name, Some(4096)).await, 4096);
        }
        assert_eq!(provider.vision_support(&ModelConfig::new("other")), None);
    }

    #[tokio::test]
    async fn cerebras_replays_native_reasoning_without_rewriting_the_answer() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let mut provider = bundled_provider("cerebras");
        provider.api_client =
            ApiClient::new_with_tls(server.uri(), AuthMethod::NoAuth, None).unwrap();
        assert!(provider.configured_models().is_empty());
        let _ = provider
            .stream(
                &ModelConfig::new("deployment-id"),
                "system",
                &[
                    Message::user().with_text("first"),
                    Message::assistant()
                        .with_thinking("plan", "")
                        .with_text("answer"),
                    Message::user().with_text("next"),
                ],
                &[],
            )
            .await;
        let payload: serde_json::Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        let assistant = &payload["messages"][2];
        assert_eq!(assistant["reasoning"], "plan");
        assert_eq!(assistant["content"], "answer");
        assert!(assistant.get("reasoning_content").is_none());
    }

    #[test]
    fn perplexity_requests_agent_api_responses_endpoint() {
        let provider = bundled_provider("perplexity");

        assert_eq!(
            format!("{}/{}", provider.api_client.host(), provider.base_path),
            "https://api.perplexity.ai/v1/responses"
        );
        assert!(provider.should_use_responses_api_for_provider("anthropic/claude-opus-5-5"));

        let payload = create_responses_request_for_model(
            &ModelConfig::new("anthropic/claude-opus-5-5"),
            "anthropic/claude-opus-5-5",
            "anthropic/claude-opus-5-5",
            "system",
            &[Message::user().with_text("hello")],
            &[],
            ReasoningFormat::default(),
        )
        .expect("responses payload should build");
        assert!(payload["input"].is_array());
        assert!(payload.get("messages").is_none());
    }

    async fn perplexity_payload(model_config: &ModelConfig) -> serde_json::Value {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let mut provider = bundled_provider("perplexity");
        provider.api_client =
            ApiClient::new_with_tls(server.uri(), AuthMethod::NoAuth, None).unwrap();
        let _ = provider
            .stream(
                model_config,
                "system",
                &[Message::user().with_text("hello")],
                &[],
            )
            .await;

        let requests = server.received_requests().await.unwrap();
        requests[0]
            .body_json()
            .expect("request body should be JSON")
    }

    #[tokio::test]
    async fn perplexity_maps_thinking_effort_for_agent_api_models() {
        for model in ["anthropic/claude-opus-5-5", "perplexity/kimi-k3"] {
            for (effort, expected) in [
                (ThinkingEffort::Off, "minimal"),
                (ThinkingEffort::Low, "low"),
                (ThinkingEffort::Medium, "medium"),
                (ThinkingEffort::High, "high"),
                (ThinkingEffort::Max, "max"),
            ] {
                let payload =
                    perplexity_payload(&ModelConfig::new(model).with_thinking_effort(effort)).await;
                assert_eq!(
                    payload["reasoning"]["effort"],
                    json!(expected),
                    "{model} {effort:?} should map to {expected}"
                );
            }
        }
    }

    #[tokio::test]
    async fn perplexity_maps_thinking_effort_for_openai_models() {
        for (effort, expected) in [
            (ThinkingEffort::Off, "minimal"),
            (ThinkingEffort::Max, "max"),
        ] {
            let payload = perplexity_payload(
                &ModelConfig::new("openai/gpt-5.5").with_thinking_effort(effort),
            )
            .await;
            assert_eq!(
                payload["reasoning"]["effort"],
                json!(expected),
                "{effort:?} should map to {expected}"
            );
        }
    }

    #[tokio::test]
    async fn perplexity_omits_reasoning_without_thinking_effort() {
        let payload = perplexity_payload(&ModelConfig::new("anthropic/claude-opus-5-5")).await;
        assert!(payload.get("reasoning").is_none());
    }

    #[tokio::test]
    async fn perplexity_preserves_explicit_reasoning_request_param() {
        for (key, value) in [
            ("reasoning", json!({"effort": "low"})),
            ("reasoning_effort", json!("low")),
        ] {
            let model_config = ModelConfig::new("anthropic/claude-opus-5-5")
                .with_thinking_effort(ThinkingEffort::High)
                .with_merged_request_params(HashMap::from([(key.to_string(), value)]));
            let payload = perplexity_payload(&model_config).await;
            assert_eq!(
                payload["reasoning"]["effort"],
                json!("low"),
                "explicit {key} should be preserved"
            );
        }
    }

    #[tokio::test]
    async fn perplexity_adds_thinking_effort_to_reasoning_with_no_effort() {
        let model_config = ModelConfig::new("anthropic/claude-opus-5-5")
            .with_thinking_effort(ThinkingEffort::High)
            .with_merged_request_params(HashMap::from([(
                "reasoning".to_string(),
                json!({"summary": "detailed"}),
            )]));
        let payload = perplexity_payload(&model_config).await;
        assert_eq!(
            payload["reasoning"],
            json!({"effort": "high", "summary": "detailed"}),
            "the request keeps the summary and adds the high effort"
        );
    }

    #[tokio::test]
    async fn perplexity_adds_thinking_effort_when_reasoning_effort_is_not_a_string() {
        let model_config = ModelConfig::new("anthropic/claude-opus-5-5")
            .with_thinking_effort(ThinkingEffort::High)
            .with_merged_request_params(HashMap::from([(
                "reasoning_effort".to_string(),
                json!(1),
            )]));
        let payload = perplexity_payload(&model_config).await;
        assert_eq!(
            payload["reasoning"]["effort"],
            json!("high"),
            "a number in reasoning_effort does not set the effort"
        );
    }

    #[tokio::test]
    async fn perplexity_does_not_add_selected_effort_when_model_config_sets_reasoning_to_false() {
        let mut model_config = ModelConfig::new("perplexity/nemotron-3.5-super-120b-a12b")
            .with_thinking_effort(ThinkingEffort::High);
        model_config.reasoning = Some(false);
        let payload = perplexity_payload(&model_config).await;
        assert!(
            payload.get("reasoning").is_none(),
            "the mapper must not add the selected effort"
        );
    }

    #[test]
    fn responses_reasoning_effort_mapping_is_scoped_to_perplexity() {
        let model_config = ModelConfig::new("anthropic/claude-opus-5-5")
            .with_thinking_effort(ThinkingEffort::High);
        let mut payload = create_responses_request_for_model(
            &model_config,
            "anthropic/claude-opus-5-5",
            "anthropic/claude-opus-5-5",
            "system",
            &[Message::user().with_text("hello")],
            &[],
            ReasoningFormat::default(),
        )
        .expect("responses payload should build");
        make_provider("openai").insert_responses_reasoning_effort(&mut payload, &model_config);
        assert!(payload.get("reasoning").is_none());
    }

    #[test]
    fn apply_declared_request_params_skips_reserved_keys() {
        let mut payload = json!({
            "model": "zai-glm-4.7",
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [{"role": "user", "content": "hi"}]
        });

        let params = HashMap::from([
            ("reasoning_format".to_string(), json!("parsed")),
            ("model".to_string(), json!("hijacked")),
            ("stream".to_string(), json!(false)),
            ("stream_options".to_string(), json!(null)),
            ("messages".to_string(), json!([])),
        ]);

        apply_declared_request_params(&mut payload, &params);

        assert_eq!(payload["reasoning_format"], json!("parsed"));
        assert_eq!(payload["model"], json!("zai-glm-4.7"));
        assert_eq!(payload["stream"], json!(true));
        assert_eq!(payload["stream_options"], json!({"include_usage": true}));
        assert_eq!(payload["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn fallback_models_come_from_the_registry() {
        let models = crate::base::catalog_model_info("openai");
        let gpt_4o = models
            .iter()
            .find(|model| model.name == "gpt-4o")
            .expect("gpt-4o should come from the catalog");
        assert_eq!(gpt_4o.context_limit, Some(128_000));
        assert!(
            models.iter().any(|model| model.name == "gpt-6-sol"),
            "registry-only list should include models the old hardcoded list had drifted past"
        );
    }
}
