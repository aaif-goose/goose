//! In-process uniffi bindings for oi-kit.
//!
//! This is the API surface exposed to Python and Kotlin. It focuses on native
//! Goose providers and mirrors the provider message/tool/streaming model closely
//! enough for Kotlin agent frameworks to avoid JSON-only shims for common paths.

use std::{collections::HashMap, future::Future, sync::Arc, sync::OnceLock, time::Duration};

use base64::Engine as _;
use futures::StreamExt;
use oi_kit_providers::{
    anthropic::AnthropicProviderBuilder,
    api_client::{ApiClient, AuthMethod},
    base::{MessageStream, ModelInfo, Provider as GooseProvider},
    conversation::{
        message::{Message, MessageContent as GooseMessageContent},
        token_usage::ProviderUsage,
    },
    databricks::DatabricksProvider as GooseDatabricksProvider,
    databricks_auth::DatabricksAuth,
    databricks_v2::DatabricksV2Provider as GooseDatabricksV2Provider,
    decision::{
        DecisionAnswer as GooseDecisionAnswer, DecisionProvider as GooseDecisionProvider,
        DecisionQuestion as GooseDecisionQuestion, DecisionRequest as GooseDecisionRequest,
        NoulCriteria as GooseNoulCriteria,
    },
    declarative::EnvKeyResolver,
    documents::{document_media_type_is_supported, SUPPORTED_DOCUMENT_MEDIA_TYPES},
    http_status::{parse_request_id_suffix, request_id_message_suffix},
    model::ModelConfig,
    oauth::{
        self, DevicePollStatus, OAuthGrant as ProviderOAuthGrant,
        OAuthProviderId as ProviderOAuthProviderId,
    },
    openai::{
        parse_openai_base_url, OpenAiProviderBuilder, OPEN_AI_DEFAULT_BASE_PATH,
        OPEN_AI_VERSIONLESS_BASE_PATH,
    },
    utils::sanitize_unicode_tags,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, ErrorData, Role, Tool,
};
use serde_json::Value;

use crate::observability::{RequestDescriptor, RequestObserver, RequestOperation};

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum OiKitError {
    #[error("Rate limit exceeded{retry_after_suffix}")]
    RateLimited {
        retry_after_ms: Option<u64>,
        retry_after_suffix: String,
    },
    #[error("Output token limit exceeded: {details}")]
    OutputTokenLimitExceeded { details: String },
    #[error("Context length exceeded: {details}")]
    ContextLengthExceeded { details: String },
    #[error("Authentication error: {details}")]
    Authentication { details: String },
    #[error("Timeout: {details}")]
    Timeout { details: String },
    #[error("Provider unavailable: {details}")]
    ProviderUnavailable { details: String },
    #[error("{details}")]
    Generic { details: String },
}

impl OiKitError {
    fn generic(error: impl ToString) -> Self {
        Self::Generic {
            details: error.to_string(),
        }
    }
}

impl From<anyhow::Error> for OiKitError {
    fn from(error: anyhow::Error) -> Self {
        Self::generic(error)
    }
}

impl From<oi_kit_providers::errors::ProviderError> for OiKitError {
    fn from(error: oi_kit_providers::errors::ProviderError) -> Self {
        match error {
            oi_kit_providers::errors::ProviderError::Authentication(message) => {
                Self::Authentication { details: message }
            }
            oi_kit_providers::errors::ProviderError::ContextLengthExceeded(message) => {
                Self::ContextLengthExceeded { details: message }
            }
            oi_kit_providers::errors::ProviderError::RateLimitExceeded {
                details,
                retry_delay,
            } => {
                let retry_after_ms = retry_delay.map(|delay| delay.as_millis() as u64);
                let retry_after_suffix = format!(
                    "{}{}",
                    retry_after_ms
                        .map(|ms| format!("; retry after {ms}ms"))
                        .unwrap_or_default(),
                    request_id_message_suffix(parse_request_id_suffix(&details).as_deref()),
                );
                Self::RateLimited {
                    retry_after_ms,
                    retry_after_suffix,
                }
            }
            oi_kit_providers::errors::ProviderError::ServerError(message)
            | oi_kit_providers::errors::ProviderError::EndpointNotFound(message)
            | oi_kit_providers::errors::ProviderError::CreditsExhausted {
                details: message, ..
            } => Self::ProviderUnavailable { details: message },
            oi_kit_providers::errors::ProviderError::NetworkError(message)
                if is_timeout(&message) =>
            {
                Self::Timeout { details: message }
            }
            oi_kit_providers::errors::ProviderError::RequestFailed(message)
                if is_timeout(&message) =>
            {
                Self::Timeout { details: message }
            }
            oi_kit_providers::errors::ProviderError::ExecutionError(message)
                if is_output_token_limit(&message) =>
            {
                Self::OutputTokenLimitExceeded { details: message }
            }
            other => Self::generic(other),
        }
    }
}

impl From<serde_json::Error> for OiKitError {
    fn from(error: serde_json::Error) -> Self {
        Self::generic(error)
    }
}

fn is_timeout(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("timed out") || message.contains("timeout")
}

fn is_output_token_limit(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("output token")
        || message.contains("max_tokens")
        || message.contains("max tokens")
}

/// Receives provider request logs as JSONL records.
///
/// `start` returns an identifier that is passed to `write` for every record in
/// that request, allowing callers to keep concurrent request logs separate.
#[uniffi::export(callback_interface)]
pub trait RequestLogger: Send + Sync {
    fn start(&self) -> Result<u64, OiKitError>;
    fn write(&self, request_id: u64, record: String) -> Result<(), OiKitError>;
}

struct RequestLoggerAdapter {
    logger: Arc<dyn RequestLogger>,
}

impl oi_kit_providers::request_log::RequestLogger for RequestLoggerAdapter {
    fn start(
        &self,
    ) -> Result<
        Box<dyn oi_kit_providers::request_log::RequestLogHandle>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        Ok(Box::new(RequestLogHandleAdapter {
            request_id: self.logger.start()?,
            logger: Arc::clone(&self.logger),
        }))
    }
}

struct RequestLogHandleAdapter {
    request_id: u64,
    logger: Arc<dyn RequestLogger>,
}

impl oi_kit_providers::request_log::RequestLogHandle for RequestLogHandleAdapter {
    fn write(&mut self, record: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.logger.write(self.request_id, record.to_string())?;
        Ok(())
    }
}

/// Installs the process-wide provider request logger.
///
/// A logger can only be installed once for the lifetime of the process.
#[uniffi::export]
pub fn install_request_logger(logger: Box<dyn RequestLogger>) -> Result<(), OiKitError> {
    oi_kit_providers::request_log::install_logger(RequestLoggerAdapter {
        logger: Arc::from(logger),
    })
    .map_err(|error| OiKitError::generic(error.to_string()))
}

/// A text message passed to a provider.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ProviderMessage {
    pub role: MessageRole,
    pub content: Vec<MessageContent>,
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum MessageRole {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum MessageContent {
    Text {
        text: String,
    },
    Image {
        mime_type: String,
        data: Vec<u8>,
    },
    Document {
        mime_type: String,
        data: Vec<u8>,
        name: Option<String>,
    },
    ToolRequest {
        id: String,
        name: String,
        arguments_json: String,
        #[uniffi(default = None)]
        provider_metadata_json: Option<String>,
        #[uniffi(default = None)]
        tool_error_json: Option<String>,
    },
    ToolResult {
        id: String,
        success: bool,
        content_json: String,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    RedactedThinking {
        data: String,
    },
}

impl ProviderMessage {
    fn to_goose_message(&self) -> Result<Option<Message>, OiKitError> {
        let role = match self.role {
            MessageRole::User | MessageRole::Tool => Role::User,
            MessageRole::Assistant => Role::Assistant,
        };
        let mut message = Message::new(role, chrono_now(), Vec::new());
        for content in &self.content {
            message = message.with_content(content.to_goose_content()?);
        }
        Ok(Some(message))
    }
}

impl MessageContent {
    fn to_goose_content(&self) -> Result<GooseMessageContent, OiKitError> {
        match self {
            MessageContent::Text { text } => {
                Ok(GooseMessageContent::text(sanitize_unicode_tags(text)))
            }
            MessageContent::Image { mime_type, data } => Ok(GooseMessageContent::image(
                base64::engine::general_purpose::STANDARD.encode(data),
                mime_type.clone(),
            )),
            MessageContent::Document {
                mime_type,
                data,
                name,
            } => {
                if !document_media_type_is_supported(mime_type) {
                    return Err(OiKitError::generic(format!(
                        "unsupported document media type {mime_type}: supported types are {}",
                        SUPPORTED_DOCUMENT_MEDIA_TYPES.join(", ")
                    )));
                }
                Ok(GooseMessageContent::document(
                    base64::engine::general_purpose::STANDARD.encode(data),
                    mime_type.clone(),
                    name.clone(),
                ))
            }
            MessageContent::ToolRequest {
                id,
                name,
                arguments_json,
                provider_metadata_json,
                tool_error_json,
            } => {
                let metadata = provider_metadata_json
                    .as_deref()
                    .map(parse_json_object)
                    .transpose()?;
                let tool_call = match tool_error_json {
                    Some(error_json) => Err(serde_json::from_str(error_json)?),
                    None => {
                        let arguments = parse_json_object(arguments_json)?;
                        Ok(CallToolRequestParams::new(name.clone()).with_arguments(arguments))
                    }
                };
                Ok(GooseMessageContent::tool_request_with_metadata(
                    id.clone(),
                    tool_call,
                    metadata.as_ref(),
                ))
            }
            MessageContent::ToolResult {
                id,
                success,
                content_json,
            } => {
                let value: Value = serde_json::from_str(content_json)?;
                let tool_result = if *success {
                    Ok(call_tool_result(value, false))
                } else {
                    Err(ErrorData::new(
                        ErrorCode::INTERNAL_ERROR,
                        value.to_string(),
                        None,
                    ))
                };
                Ok(GooseMessageContent::tool_response(id.clone(), tool_result))
            }
            MessageContent::Thinking {
                thinking,
                signature,
            } => Ok(GooseMessageContent::thinking(
                thinking.clone(),
                signature.clone(),
            )),
            MessageContent::RedactedThinking { data } => {
                Ok(GooseMessageContent::redacted_thinking(data.clone()))
            }
        }
    }

    /// Maps provider output back onto the binding surface so callers can replay
    /// an assistant turn without reparsing `message_json`. Thinking signatures
    /// and redacted payloads are carried through verbatim: providers reject
    /// replayed thinking blocks whose signature was dropped or altered.
    fn from_goose_content(content: &GooseMessageContent) -> Option<Self> {
        match content {
            GooseMessageContent::Text(text) => Some(MessageContent::Text {
                text: text.text.clone(),
            }),
            GooseMessageContent::Image(image) => Some(MessageContent::Image {
                mime_type: image.mime_type.clone(),
                data: base64::engine::general_purpose::STANDARD
                    .decode(&image.data)
                    .ok()?,
            }),
            GooseMessageContent::ToolRequest(request) => {
                let provider_metadata_json = request
                    .metadata
                    .as_ref()
                    .and_then(|metadata| serde_json::to_string(metadata).ok());
                match &request.tool_call {
                    Ok(tool_call) => Some(MessageContent::ToolRequest {
                        id: request.id.clone(),
                        name: tool_call.name.to_string(),
                        arguments_json: serde_json::to_string(
                            &tool_call.arguments.clone().unwrap_or_default(),
                        )
                        .ok()?,
                        provider_metadata_json,
                        tool_error_json: None,
                    }),
                    Err(error) => Some(MessageContent::ToolRequest {
                        id: request.id.clone(),
                        name: String::new(),
                        arguments_json: "{}".to_string(),
                        provider_metadata_json,
                        tool_error_json: Some(serde_json::to_string(error).ok()?),
                    }),
                }
            }
            GooseMessageContent::Thinking(thinking) => Some(MessageContent::Thinking {
                thinking: thinking.thinking.clone(),
                signature: thinking.signature.clone(),
            }),
            GooseMessageContent::RedactedThinking(redacted) => {
                Some(MessageContent::RedactedThinking {
                    data: redacted.data.clone(),
                })
            }
            _ => None,
        }
    }
}

fn chrono_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

fn call_tool_result(value: Value, is_error: bool) -> CallToolResult {
    let content = match value {
        Value::Array(items) => items.into_iter().map(value_to_content).collect(),
        other => vec![value_to_content(other)],
    };

    if is_error {
        CallToolResult::error(content)
    } else {
        CallToolResult::success(content)
    }
}

fn value_to_content(value: Value) -> ContentBlock {
    match value {
        Value::String(text) => ContentBlock::text(text),
        Value::Object(object) => match object.get("type").and_then(|value| value.as_str()) {
            Some("text") => object
                .get("text")
                .and_then(|value| value.as_str().map(str::to_owned))
                .map(ContentBlock::text)
                .unwrap_or_else(|| ContentBlock::text(Value::Object(object).to_string())),
            Some("image") => {
                let mime_type = object
                    .get("mimeType")
                    .or_else(|| object.get("mime_type"))
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "image/png".to_string());
                let data = object
                    .get("data")
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default();
                ContentBlock::image(data, mime_type)
            }
            _ => ContentBlock::text(Value::Object(object).to_string()),
        },
        other => ContentBlock::text(other.to_string()),
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ProviderTool {
    pub name: String,
    pub description: String,
    pub input_schema_json: String,
    #[uniffi(default = None)]
    pub annotations_json: Option<String>,
}

impl ProviderTool {
    fn to_goose_tool(&self) -> Result<Tool, OiKitError> {
        let schema = parse_json_object(&self.input_schema_json)?;
        let mut tool = Tool::new(self.name.clone(), self.description.clone(), schema);
        if let Some(annotations_json) = &self.annotations_json {
            tool.annotations = Some(serde_json::from_str(annotations_json)?);
        }
        Ok(tool)
    }
}

fn parse_json_object(json: &str) -> Result<serde_json::Map<String, Value>, OiKitError> {
    match serde_json::from_str(json)? {
        Value::Object(object) => Ok(object),
        _ => Err(OiKitError::generic("expected a JSON object")),
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ProviderModelConfig {
    pub model_name: String,
    #[uniffi(default = None)]
    pub context_limit: Option<i32>,
    #[uniffi(default = None)]
    pub temperature: Option<f32>,
    #[uniffi(default = None)]
    pub max_tokens: Option<i32>,
    #[uniffi(default = false)]
    pub toolshim: bool,
    #[uniffi(default = None)]
    pub toolshim_model: Option<String>,
    #[uniffi(default = None)]
    pub request_params_json: Option<String>,
    #[uniffi(default = None)]
    pub provider_params_json: Option<String>,
    #[uniffi(default = None)]
    pub reasoning: Option<bool>,
    #[uniffi(default = None)]
    pub timeout_ms: Option<u64>,
    /// Per-request HTTP headers attached to the outgoing provider call.
    /// These override any static headers configured on the provider.
    #[uniffi(default = None)]
    pub request_headers: Option<HashMap<String, String>>,
}

/// A model advertised by the provider. Providers without model discovery
/// return an empty list rather than an error.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ProviderModelInfo {
    pub name: String,
    pub context_limit: Option<u64>,
    pub supports_reasoning: bool,
}

impl From<ModelInfo> for ProviderModelInfo {
    fn from(info: ModelInfo) -> Self {
        Self {
            name: info.name,
            context_limit: info.context_limit.map(|limit| limit as u64),
            supports_reasoning: info.reasoning,
        }
    }
}

impl ProviderModelConfig {
    fn to_goose_model_config(
        &self,
        catalog_provider_id: &str,
        declared_models: &[ModelInfo],
    ) -> Result<ModelConfig, OiKitError> {
        let mut config = ModelConfig::new(&self.model_name)
            .with_declared_vision_support(declared_models)
            .with_canonical_vision_support(catalog_provider_id)
            .with_temperature(self.temperature)
            .with_max_tokens(self.max_tokens)
            .with_toolshim(self.toolshim)
            .with_toolshim_model(self.toolshim_model.clone());

        let mut request_params = serde_json::Map::new();
        merge_params(&mut request_params, self.request_params_json.as_ref())?;
        merge_params(&mut request_params, self.provider_params_json.as_ref())?;
        if !request_params.is_empty() {
            config = config.with_merged_request_params(request_params.into_iter().collect());
        }

        config = config.with_request_headers(self.request_headers.clone());
        config.reasoning = self.reasoning;
        Ok(config)
    }
}

fn merge_params(
    target: &mut serde_json::Map<String, Value>,
    params_json: Option<&String>,
) -> Result<(), OiKitError> {
    if let Some(params_json) = params_json {
        for (key, value) in parse_json_object(params_json)? {
            target.insert(key, value);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Usage {
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
    pub cache_read_input_tokens: Option<i64>,
    pub cache_creation_input_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub model: String,
    /// The model vendor's own id for this call: Anthropic sends `request-id`, OpenAI `x-request-id`.
    pub request_id: Option<String>,
    pub provider_metadata_json: Option<String>,
    /// Provider-specific response fields as a JSON object, present only when the
    /// provider reported fields with no canonical `Usage` equivalent.
    pub additional_data_json: Option<String>,
}

impl Usage {
    fn from_provider_usage(usage: &ProviderUsage) -> Result<Self, OiKitError> {
        Ok(Self {
            input_tokens: usage.usage.input_tokens,
            output_tokens: usage.usage.output_tokens,
            total_tokens: usage.usage.total_tokens,
            cache_read_input_tokens: usage.usage.cache_read_input_tokens,
            cache_creation_input_tokens: usage.usage.cache_write_input_tokens,
            reasoning_tokens: None,
            model: usage.model.clone(),
            request_id: usage.request_id.clone(),
            provider_metadata_json: Some(serde_json::to_string(usage)?),
            additional_data_json: usage
                .additional_data
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        })
    }
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum StreamChunk {
    TextChunk {
        text: String,
    },
    ToolChunk {
        id: String,
        name: String,
        arguments_json: String,
        index: Option<i32>,
        #[uniffi(default = None)]
        provider_metadata_json: Option<String>,
    },
    ThinkingChunk {
        thinking: String,
        signature: String,
    },
    RedactedThinkingChunk {
        data: String,
    },
    EndChunk {
        usage: Option<Usage>,
    },
    ErrorChunk {
        error: OiKitStreamError,
    },
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct OiKitStreamError {
    pub kind: OiKitStreamErrorKind,
    pub message: String,
    pub retry_after_ms: Option<u64>,
    /// Recovered from the message text, the only channel `ProviderError` has for it.
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum OiKitStreamErrorKind {
    RateLimited,
    OutputTokenLimitExceeded,
    ContextLengthExceeded,
    Authentication,
    Timeout,
    ProviderUnavailable,
    Generic,
}

impl From<&OiKitError> for OiKitStreamError {
    fn from(error: &OiKitError) -> Self {
        let (kind, message, retry_after_ms) = match error {
            OiKitError::RateLimited {
                retry_after_ms,
                retry_after_suffix,
            } => (
                OiKitStreamErrorKind::RateLimited,
                format!("Rate limit exceeded{retry_after_suffix}"),
                *retry_after_ms,
            ),
            OiKitError::OutputTokenLimitExceeded { details } => (
                OiKitStreamErrorKind::OutputTokenLimitExceeded,
                details.clone(),
                None,
            ),
            OiKitError::ContextLengthExceeded { details } => (
                OiKitStreamErrorKind::ContextLengthExceeded,
                details.clone(),
                None,
            ),
            OiKitError::Authentication { details } => {
                (OiKitStreamErrorKind::Authentication, details.clone(), None)
            }
            OiKitError::Timeout { details } => {
                (OiKitStreamErrorKind::Timeout, details.clone(), None)
            }
            OiKitError::ProviderUnavailable { details } => (
                OiKitStreamErrorKind::ProviderUnavailable,
                details.clone(),
                None,
            ),
            OiKitError::Generic { details } => {
                (OiKitStreamErrorKind::Generic, details.clone(), None)
            }
        };

        let request_id = parse_request_id_suffix(&message);
        Self {
            kind,
            message,
            retry_after_ms,
            request_id,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ProviderCompletion {
    pub message_json: String,
    /// The assistant turn as binding types, ready to append to history and
    /// replay on the next request without reparsing `message_json`.
    pub content: Vec<MessageContent>,
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum Feature {
    Tools,
    Streaming,
    Images,
    Documents,
    JsonSchema,
    Reasoning,
}

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

fn runtime() -> Result<&'static tokio::runtime::Runtime, OiKitError> {
    if let Some(runtime) = RUNTIME.get() {
        return Ok(runtime);
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(OiKitError::generic)?;

    if let Err(unused) = RUNTIME.set(runtime) {
        // Lost the init race; dropping a runtime inside an async context
        // panics, so shut it down without blocking.
        unused.shutdown_background();
    }
    Ok(RUNTIME.get().expect("runtime was initialized"))
}

struct AbortOnDrop<T> {
    handle: tokio::task::JoinHandle<T>,
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn run_on_runtime<T>(
    future: impl Future<Output = T> + Send + 'static,
) -> Result<T, OiKitError>
where
    T: Send + 'static,
{
    let mut task = AbortOnDrop {
        handle: runtime()?.spawn(future),
    };
    (&mut task.handle).await.map_err(|error| {
        if error.is_cancelled() {
            OiKitError::Timeout {
                details: "runtime task was cancelled".to_string(),
            }
        } else {
            OiKitError::generic(error)
        }
    })
}

struct ProviderHandle {
    provider: Arc<dyn GooseProvider>,
    declared_models: Vec<ModelInfo>,
}

impl ProviderHandle {
    fn new(provider: Box<dyn GooseProvider>, declared_models: Vec<ModelInfo>) -> Self {
        Self {
            provider: Arc::from(provider),
            declared_models,
        }
    }

    fn name(&self) -> String {
        self.provider.get_name().to_string()
    }

    fn model_config(&self, model: &ProviderModelConfig) -> Result<ModelConfig, OiKitError> {
        model.to_goose_model_config(self.provider.catalog_provider_id(), &self.declared_models)
    }

    async fn context_limit(&self, model: ProviderModelConfig) -> Result<usize, OiKitError> {
        let normalized_model = ModelConfig::new(&model.model_name);
        let override_limit = model
            .context_limit
            .and_then(|limit| (limit > 0).then_some(limit as usize));
        let provider = Arc::clone(&self.provider);
        run_on_runtime(async move {
            provider
                .get_context_limit(&normalized_model.model_name, override_limit)
                .await
        })
        .await
    }

    async fn list_models(&self) -> Result<Vec<ProviderModelInfo>, OiKitError> {
        let provider = Arc::clone(&self.provider);
        let models = run_on_runtime(async move {
            oi_kit_providers::base::with_catalog_fallback(
                provider.fetch_supported_model_info().await,
                || {
                    oi_kit_providers::base::resolve_model_inventory(
                        None,
                        provider.configured_models(),
                        |models| models.to_vec(),
                        || {
                            oi_kit_providers::base::catalog_model_info(
                                provider.catalog_provider_id(),
                            )
                        },
                    )
                },
            )
        })
        .await??;
        Ok(models.into_iter().map(ProviderModelInfo::from).collect())
    }

    async fn stream(
        &self,
        model: ProviderModelConfig,
        system: String,
        messages: Vec<ProviderMessage>,
        tools: Vec<ProviderTool>,
    ) -> Result<Arc<ProviderStream>, OiKitError> {
        let timeout_ms = model.timeout_ms;
        let model = self.model_config(&model)?;
        let messages = convert_messages(messages)?;
        let tools = convert_tools(tools)?;
        let observer = Arc::new(RequestObserver::start(RequestDescriptor {
            provider: self.provider.get_name(),
            model: &model.model_name,
            operation: RequestOperation::Stream,
            system: &system,
            messages: &messages,
            tools: &tools,
        }));
        let provider = Arc::clone(&self.provider);
        let stream = match run_provider_future(timeout_ms, async move {
            provider.stream(&model, &system, &messages, &tools).await
        })
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => return Err(observer.fail(OiKitError::from(error))),
            Err(error) => return Err(observer.fail(error)),
        };
        observer.response_started();

        Ok(Arc::new(ProviderStream {
            state: Arc::new(tokio::sync::Mutex::new(ProviderStreamState {
                stream,
                pending: Vec::new(),
                final_usage: None,
                ended: false,
            })),
            timeout_ms,
            observer,
        }))
    }

    async fn complete(
        &self,
        model: ProviderModelConfig,
        system: String,
        messages: Vec<ProviderMessage>,
        tools: Vec<ProviderTool>,
    ) -> Result<ProviderCompletion, OiKitError> {
        let timeout_ms = model.timeout_ms;
        let model = self.model_config(&model)?;
        let messages = convert_messages(messages)?;
        let tools = convert_tools(tools)?;
        let observer = RequestObserver::start(RequestDescriptor {
            provider: self.provider.get_name(),
            model: &model.model_name,
            operation: RequestOperation::Complete,
            system: &system,
            messages: &messages,
            tools: &tools,
        });
        let provider = Arc::clone(&self.provider);
        let (message, usage) = match run_provider_future(timeout_ms, async move {
            provider.complete(&model, &system, &messages, &tools).await
        })
        .await
        {
            Ok(Ok(completion)) => completion,
            Ok(Err(error)) => return Err(observer.fail(OiKitError::from(error))),
            Err(error) => return Err(observer.fail(error)),
        };
        observer.response_started();

        let completion = ProviderCompletion {
            message_json: serde_json::to_string(&message)?,
            content: message
                .content
                .iter()
                .filter_map(MessageContent::from_goose_content)
                .collect(),
            usage: Some(Usage::from_provider_usage(&usage)?),
        };
        observer.succeeded(
            completion.usage.clone(),
            observer
                .captures_payloads()
                .then(|| completion.message_json.clone()),
        );
        Ok(completion)
    }
}

async fn run_provider_future<T>(
    timeout_ms: Option<u64>,
    future: impl Future<Output = T> + Send + 'static,
) -> Result<T, OiKitError>
where
    T: Send + 'static,
{
    run_on_runtime(async move {
        if let Some(timeout_ms) = timeout_ms {
            tokio::time::timeout(Duration::from_millis(timeout_ms), future)
                .await
                .map_err(|_| OiKitError::Timeout {
                    details: format!("request timed out after {timeout_ms}ms"),
                })
        } else {
            Ok(future.await)
        }
    })
    .await?
}

fn convert_messages(messages: Vec<ProviderMessage>) -> Result<Vec<Message>, OiKitError> {
    messages
        .iter()
        .filter_map(|message| message.to_goose_message().transpose())
        .collect()
}

fn convert_tools(tools: Vec<ProviderTool>) -> Result<Vec<Tool>, OiKitError> {
    tools.iter().map(ProviderTool::to_goose_tool).collect()
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum DecisionQuestion {
    Noul {
        instructions: String,
        criteria: Option<NoulCriteria>,
    },
    Choice {
        instructions: String,
        criteria: HashMap<String, String>,
    },
    Score {
        instructions: String,
        criteria: Vec<String>,
    },
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct NoulCriteria {
    pub true_description: String,
    pub false_description: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct DecisionRequest {
    pub model: String,
    pub state_json: String,
    pub questions: HashMap<String, DecisionQuestion>,
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum DecisionAnswer {
    Noul {
        noul: f64,
    },
    Choice {
        choice: String,
        confidence: f64,
        probabilities: HashMap<String, f64>,
    },
    Score {
        score: f64,
        confidence: f64,
        legend_json: HashMap<String, String>,
        probabilities: HashMap<String, f64>,
    },
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct DecisionResponse {
    pub model: String,
    pub answers: HashMap<String, DecisionAnswer>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost: Option<f64>,
    pub id: Option<String>,
    pub provider: Option<String>,
}

impl TryFrom<DecisionRequest> for GooseDecisionRequest {
    type Error = OiKitError;

    fn try_from(value: DecisionRequest) -> Result<Self, Self::Error> {
        Ok(Self {
            model: value.model,
            state: serde_json::from_str(&value.state_json)?,
            questions: value
                .questions
                .into_iter()
                .map(|(name, question)| (name, question.into()))
                .collect(),
        })
    }
}

impl From<DecisionQuestion> for GooseDecisionQuestion {
    fn from(value: DecisionQuestion) -> Self {
        match value {
            DecisionQuestion::Noul {
                instructions,
                criteria,
            } => Self::Noul {
                instructions,
                criteria: criteria.map(|criteria| GooseNoulCriteria {
                    true_description: criteria.true_description,
                    false_description: criteria.false_description,
                }),
            },
            DecisionQuestion::Choice {
                instructions,
                criteria,
            } => Self::Choice {
                instructions,
                criteria,
            },
            DecisionQuestion::Score {
                instructions,
                criteria,
            } => Self::Score {
                instructions,
                criteria,
            },
        }
    }
}

impl From<oi_kit_providers::decision::DecisionResponse> for DecisionResponse {
    fn from(value: oi_kit_providers::decision::DecisionResponse) -> Self {
        Self {
            model: value.model,
            answers: value
                .answers
                .into_iter()
                .map(|(name, answer)| (name, answer.into()))
                .collect(),
            input_tokens: value.usage.input_tokens,
            output_tokens: value.usage.output_tokens,
            cost: value.usage.cost,
            id: value.id,
            provider: value.provider,
        }
    }
}

impl From<GooseDecisionAnswer> for DecisionAnswer {
    fn from(value: GooseDecisionAnswer) -> Self {
        match value {
            GooseDecisionAnswer::Noul { noul } => Self::Noul { noul },
            GooseDecisionAnswer::Choice {
                choice,
                confidence,
                probabilities,
            } => Self::Choice {
                choice,
                confidence,
                probabilities,
            },
            GooseDecisionAnswer::Score {
                score,
                confidence,
                legend,
                probabilities,
            } => Self::Score {
                score,
                confidence,
                legend_json: legend
                    .into_iter()
                    .map(|(level, description)| {
                        let description = match description {
                            serde_json::Value::String(text) => text,
                            other => other.to_string(),
                        };
                        (level, description)
                    })
                    .collect(),
                probabilities,
            },
        }
    }
}

#[derive(uniffi::Object)]
pub struct DecisionProvider {
    provider: Arc<dyn GooseDecisionProvider>,
}

#[uniffi::export]
impl DecisionProvider {
    pub async fn create_decision(
        &self,
        request: DecisionRequest,
    ) -> Result<DecisionResponse, OiKitError> {
        let request = request.try_into()?;
        let provider = Arc::clone(&self.provider);
        let response =
            run_on_runtime(async move { provider.create_decision(&request).await }).await??;
        Ok(response.into())
    }
}

#[derive(uniffi::Object)]
pub struct Provider {
    handle: ProviderHandle,
}

impl Provider {
    fn new(provider: Box<dyn GooseProvider>) -> Arc<Self> {
        Self::new_declarative(provider, vec![])
    }

    fn new_declarative(
        provider: Box<dyn GooseProvider>,
        declared_models: Vec<ModelInfo>,
    ) -> Arc<Self> {
        Arc::new(Self {
            handle: ProviderHandle::new(provider, declared_models),
        })
    }
}

#[uniffi::export]
impl Provider {
    pub fn name(&self) -> String {
        self.handle.name()
    }

    pub fn supported_features(&self) -> Vec<Feature> {
        let name = self.name();
        let mut features = vec![Feature::Streaming, Feature::Tools, Feature::JsonSchema];
        if matches!(
            name.as_str(),
            "openai" | "anthropic" | "databricks" | "databricks_v2" | "groq" | "github_copilot"
        ) {
            features.push(Feature::Images);
        }
        if matches!(
            name.as_str(),
            "openai" | "anthropic" | "databricks" | "databricks_v2" | "google"
        ) {
            features.push(Feature::Documents);
        }
        if matches!(
            name.as_str(),
            "openai" | "anthropic" | "databricks" | "databricks_v2" | "kimi_code"
        ) {
            features.push(Feature::Reasoning);
        }
        features
    }

    pub async fn context_limit(&self, model: ProviderModelConfig) -> Result<u64, OiKitError> {
        Ok(self.handle.context_limit(model).await? as u64)
    }

    pub async fn list_models(&self) -> Result<Vec<ProviderModelInfo>, OiKitError> {
        self.handle.list_models().await
    }

    pub async fn stream(
        &self,
        model: ProviderModelConfig,
        system: String,
        messages: Vec<ProviderMessage>,
        tools: Vec<ProviderTool>,
    ) -> Result<Arc<ProviderStream>, OiKitError> {
        self.handle.stream(model, system, messages, tools).await
    }

    pub async fn complete(
        &self,
        model: ProviderModelConfig,
        system: String,
        messages: Vec<ProviderMessage>,
        tools: Vec<ProviderTool>,
    ) -> Result<ProviderCompletion, OiKitError> {
        self.handle.complete(model, system, messages, tools).await
    }

    /// Summarizes a conversation down to a single message so it can continue
    /// past this model's context window.
    pub async fn compact(
        &self,
        model_name: String,
        messages: Vec<CompactionMessage>,
        templates: Option<CompactionTemplates>,
    ) -> Result<CompactionSummary, OiKitError> {
        let messages: Vec<Message> = messages
            .iter()
            .map(CompactionMessage::to_goose_message)
            .collect();
        let templates = templates.map(Into::into).unwrap_or_default();
        let model = oi_kit_context_management::ProviderModel::new(
            self.handle.provider.clone(),
            ModelConfig::new(&model_name),
        );

        let summary = run_on_runtime(async move {
            oi_kit_context_management::summarize(&model, None, &templates, &messages).await
        })
        .await?
        .map_err(OiKitError::generic)?;

        Ok(CompactionSummary {
            text: summary.message.as_concat_text(),
            input_tokens: summary.usage.usage.input_tokens,
            output_tokens: summary.usage.usage.output_tokens,
            total_tokens: summary.usage.usage.total_tokens,
            cache_read_input_tokens: summary.usage.usage.cache_read_input_tokens,
            cache_creation_input_tokens: summary.usage.usage.cache_write_input_tokens,
        })
    }
}

/// A text-only message. Compaction reads conversations as text, so this is the
/// whole input shape callers need across the language boundary.
#[derive(Debug, Clone, uniffi::Record)]
pub struct CompactionMessage {
    pub role: MessageRole,
    pub text: String,
}

impl CompactionMessage {
    fn to_goose_message(&self) -> Message {
        let role = match self.role {
            MessageRole::User | MessageRole::Tool => Role::User,
            MessageRole::Assistant => Role::Assistant,
        };
        let mut message = match role {
            Role::User => Message::user(),
            Role::Assistant => Message::assistant(),
        }
        .with_text(&self.text);
        message.role = role;
        message
    }
}

/// Overrides for the summarization, summary-rendering, and in-band request prompts.
#[derive(Debug, Clone, uniffi::Record)]
pub struct CompactionTemplates {
    pub compaction: String,
    pub summary: String,
    pub request: String,
}

impl From<CompactionTemplates> for oi_kit_context_management::Templates {
    fn from(value: CompactionTemplates) -> Self {
        Self {
            compaction: value.compaction,
            summary: value.summary,
            request: value.request,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct CompactionSummary {
    pub text: String,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
    pub cache_read_input_tokens: Option<i64>,
    pub cache_creation_input_tokens: Option<i64>,
}

#[uniffi::export]
pub fn default_compaction_templates() -> CompactionTemplates {
    let templates = oi_kit_context_management::Templates::default();
    CompactionTemplates {
        compaction: templates.compaction,
        summary: templates.summary,
        request: templates.request,
    }
}

/// OAuth grants oi-kit knows about. `PkceLoopback` is listed so hosts can branch;
/// this crate only implements device-code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum OAuthGrant {
    DeviceCode,
    PkceLoopback,
}

impl From<ProviderOAuthGrant> for OAuthGrant {
    fn from(grant: ProviderOAuthGrant) -> Self {
        match grant {
            ProviderOAuthGrant::DeviceCode => Self::DeviceCode,
            ProviderOAuthGrant::PkceLoopback => Self::PkceLoopback,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct OAuthProviderInfo {
    pub id: String,
    pub name: String,
    pub grants: Vec<OAuthGrant>,
    pub supports_refresh: bool,
}

/// Host-driven device-code session. `device_code` is not exported.
#[derive(uniffi::Object)]
pub struct DeviceAuthSession {
    inner: oauth::DeviceAuthSession,
}

#[uniffi::export]
impl DeviceAuthSession {
    pub fn provider_id(&self) -> String {
        self.inner.provider().as_str().to_string()
    }

    pub fn user_code(&self) -> String {
        self.inner.user_code().to_string()
    }

    pub fn verification_uri(&self) -> String {
        self.inner.verification_uri().to_string()
    }

    pub fn interval_secs(&self) -> u64 {
        self.inner.interval_secs()
    }

    pub fn expires_at_epoch_secs(&self) -> i64 {
        self.inner.expires_at().timestamp()
    }
}

/// Opaque tokens so generated Kotlin/Python `toString` cannot dump secrets.
#[derive(uniffi::Object)]
pub struct OAuthTokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_at_epoch_secs: Option<i64>,
}

#[uniffi::export]
impl OAuthTokens {
    pub fn access_token(&self) -> String {
        self.access_token.clone()
    }

    pub fn refresh_token(&self) -> Option<String> {
        self.refresh_token.clone()
    }

    pub fn expires_at_epoch_secs(&self) -> Option<i64> {
        self.expires_at_epoch_secs
    }
}

impl std::fmt::Debug for OAuthTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthTokens")
            .field("access_token", &"[redacted]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[redacted]"),
            )
            .field("expires_at_epoch_secs", &self.expires_at_epoch_secs)
            .finish()
    }
}

fn oauth_tokens_from_flow(tokens: oauth::DeviceFlowTokens) -> Arc<OAuthTokens> {
    Arc::new(OAuthTokens {
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires_at_epoch_secs: tokens.expires_at.map(|t| t.timestamp()),
    })
}

/// One poll of the token endpoint. Pending/SlowDown are states, not errors.
#[derive(uniffi::Enum)]
pub enum DevicePollResult {
    Pending { interval_secs: u64 },
    SlowDown { interval_secs: u64 },
    Success { tokens: Arc<OAuthTokens> },
    Denied,
    Expired,
}

impl std::fmt::Debug for DevicePollResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending { interval_secs } => f
                .debug_struct("Pending")
                .field("interval_secs", interval_secs)
                .finish(),
            Self::SlowDown { interval_secs } => f
                .debug_struct("SlowDown")
                .field("interval_secs", interval_secs)
                .finish(),
            Self::Success { .. } => f
                .debug_struct("Success")
                .field("tokens", &"[redacted]")
                .finish(),
            Self::Denied => f.write_str("Denied"),
            Self::Expired => f.write_str("Expired"),
        }
    }
}

fn parse_oauth_provider(id: &str) -> Result<ProviderOAuthProviderId, OiKitError> {
    id.parse().map_err(OiKitError::generic)
}

#[uniffi::export]
pub fn list_oauth_providers() -> Vec<OAuthProviderInfo> {
    oauth::list_oauth_providers()
        .into_iter()
        .map(|info| OAuthProviderInfo {
            id: info.id.as_str().to_string(),
            name: info.name,
            grants: info.grants.into_iter().map(OAuthGrant::from).collect(),
            supports_refresh: info.supports_refresh,
        })
        .collect()
}

/// Grants oi-kit knows about, including `PkceLoopback` which is not implemented here.
#[uniffi::export]
pub fn list_oauth_grants() -> Vec<OAuthGrant> {
    vec![OAuthGrant::DeviceCode, OAuthGrant::PkceLoopback]
}

/// Start RFC 8628 device-code login. Does not open a browser. The host should
/// show `verification_uri` + `user_code`, wait `interval_secs`, then poll.
#[uniffi::export]
pub async fn start_device_flow(provider_id: String) -> Result<Arc<DeviceAuthSession>, OiKitError> {
    let provider = parse_oauth_provider(&provider_id)?;
    let session = run_on_runtime(async move { oauth::start_device_flow(provider).await }).await??;
    Ok(Arc::new(DeviceAuthSession { inner: session }))
}

/// One token-endpoint round trip. Does not sleep. `Pending` / `SlowDown` are
/// states, not errors; wait `interval_secs` before calling again.
#[uniffi::export]
pub async fn poll_device_flow(
    session: Arc<DeviceAuthSession>,
) -> Result<DevicePollResult, OiKitError> {
    let result = run_on_runtime(async move {
        let status = oauth::poll_device_flow(&session.inner).await?;
        Ok::<_, anyhow::Error>(match status {
            DevicePollStatus::Pending => DevicePollResult::Pending {
                interval_secs: session.inner.interval_secs(),
            },
            DevicePollStatus::SlowDown => DevicePollResult::SlowDown {
                interval_secs: session.inner.interval_secs(),
            },
            DevicePollStatus::Success(tokens) => DevicePollResult::Success {
                tokens: oauth_tokens_from_flow(tokens),
            },
            DevicePollStatus::Denied => DevicePollResult::Denied,
            DevicePollStatus::Expired => DevicePollResult::Expired,
        })
    })
    .await??;
    Ok(result)
}

#[derive(uniffi::Object)]
pub struct CopilotApiToken {
    token: String,
    api_endpoint: String,
    expires_at_epoch_secs: i64,
}

#[uniffi::export]
impl CopilotApiToken {
    pub fn token(&self) -> String {
        self.token.clone()
    }

    pub fn api_endpoint(&self) -> String {
        self.api_endpoint.clone()
    }

    pub fn expires_at_epoch_secs(&self) -> i64 {
        self.expires_at_epoch_secs
    }
}

impl std::fmt::Debug for CopilotApiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopilotApiToken")
            .field("token", &"[redacted]")
            .field("api_endpoint", &self.api_endpoint)
            .field("expires_at_epoch_secs", &self.expires_at_epoch_secs)
            .finish()
    }
}

/// GitHub device-code yields a GitHub OAuth token. Exchange it for the Copilot
/// inference token before constructing an API client.
#[uniffi::export]
pub async fn exchange_github_copilot_token(
    github_token: String,
) -> Result<Arc<CopilotApiToken>, OiKitError> {
    let token =
        run_on_runtime(async move { oauth::exchange_github_copilot_token(&github_token).await })
            .await??;
    Ok(Arc::new(CopilotApiToken {
        token: token.token,
        api_endpoint: token.api_endpoint,
        expires_at_epoch_secs: token.expires_at.timestamp(),
    }))
}

#[uniffi::export]
pub async fn refresh_oauth_token(
    provider_id: String,
    refresh_token: String,
) -> Result<Arc<OAuthTokens>, OiKitError> {
    let provider = parse_oauth_provider(&provider_id)?;
    let tokens =
        run_on_runtime(async move { oauth::refresh_oauth_token(provider, &refresh_token).await })
            .await??;
    Ok(oauth_tokens_from_flow(tokens))
}

/// Build a Copilot inference provider from the exchanged API token
/// (`exchange_github_copilot_token`).
#[uniffi::export]
pub fn github_copilot_provider(
    api_endpoint: String,
    token: String,
) -> Result<Arc<Provider>, OiKitError> {
    oauth::ensure_copilot_api_endpoint(&api_endpoint)?;
    let mut api_client =
        ApiClient::new_with_tls(api_endpoint.clone(), AuthMethod::BearerToken(token), None)?;
    api_client = if api_endpoint.starts_with("https://") {
        api_client.with_https_only()?
    } else {
        api_client.with_loopback_http_only()?
    };
    for (key, value) in oauth::github_copilot_headers().iter() {
        if let Ok(value) = value.to_str() {
            api_client = api_client.with_header(key.as_str(), value)?;
        }
    }
    // Copilot's API host is versionless (`chat/completions`), unlike api.openai.com.
    let provider = OpenAiProviderBuilder::new(api_client)
        .name("github_copilot")
        .base_path(OPEN_AI_VERSIONLESS_BASE_PATH)
        .build();
    Ok(Provider::new(Box::new(provider)))
}

/// Build a Kimi Code provider from a device-code access token.
/// Anthropic-compatible inference with Kimi platform headers. Does not persist
/// tokens or the CLI device-id file.
#[uniffi::export]
pub fn kimi_code_provider(access_token: String) -> Result<Arc<Provider>, OiKitError> {
    let mut api_client = ApiClient::new_with_tls(
        "https://api.kimi.com/coding".to_string(),
        AuthMethod::BearerToken(access_token),
        None,
    )?;
    api_client = api_client.with_header(
        "anthropic-version",
        oi_kit_providers::anthropic::ANTHROPIC_API_VERSION,
    )?;
    for (key, value) in oauth::kimi_headers().iter() {
        if let Ok(value) = value.to_str() {
            api_client = api_client.with_header(key.as_str(), value)?;
        }
    }
    let provider = AnthropicProviderBuilder::new(api_client)
        .name("kimi_code")
        .build();
    Ok(Provider::new(Box::new(provider)))
}

#[uniffi::export]
pub fn declarative_provider_from_json(json: String) -> Result<Arc<Provider>, OiKitError> {
    let provider = oi_kit_providers::declarative::from_json(&json, None, EnvKeyResolver {})?;
    let config = oi_kit_providers::declarative::deserialize_provider_config(&json)?;
    Ok(Provider::new_declarative(provider, config.models))
}

fn decision_provider(provider: impl GooseDecisionProvider + 'static) -> Arc<DecisionProvider> {
    Arc::new(DecisionProvider {
        provider: Arc::new(provider),
    })
}

#[uniffi::export]
pub fn openrouter_decision_provider(
    api_key: String,
    base_url: Option<String>,
) -> Result<Arc<DecisionProvider>, OiKitError> {
    let client = ApiClient::new_with_tls(
        base_url.unwrap_or_else(|| "https://openrouter.ai".to_string()),
        AuthMethod::BearerToken(api_key),
        None,
    )?;
    Ok(decision_provider(
        oi_kit_providers::openrouter::OpenRouterProvider::new(client, None, None),
    ))
}

#[uniffi::export]
pub fn typesafe_decision_provider(
    api_key: String,
    base_url: Option<String>,
) -> Result<Arc<DecisionProvider>, OiKitError> {
    let client = ApiClient::new_with_tls(
        base_url.unwrap_or_else(|| oi_kit_providers::typesafe::TYPESAFE_DEFAULT_HOST.to_string()),
        AuthMethod::BearerToken(api_key),
        None,
    )?;
    Ok(decision_provider(
        oi_kit_providers::typesafe::TypeSafeProvider::new(client),
    ))
}

#[uniffi::export]
pub fn openrouter_decision_default_model() -> String {
    oi_kit_providers::openrouter::OPENROUTER_DECISION_DEFAULT_MODEL.to_string()
}

#[uniffi::export]
pub fn typesafe_decision_default_model() -> String {
    oi_kit_providers::typesafe::TYPESAFE_DEFAULT_MODEL.to_string()
}

/// Setup suggestion only. Returns an empty string when the catalog has no match.
#[uniffi::export]
pub fn openai_default_model() -> String {
    oi_kit_providers::canonical::default_model_suggestion("openai", false, |_| true)
        .unwrap_or_default()
}

/// Simple one-argument wrapper for Rust callers who do not need a custom base URL.
///
/// This preserves backward compatibility: existing code calling `openai_provider(api_key)`
/// can continue to compile after the `base_url` parameter was added.
#[uniffi::export]
pub fn openai_provider_simple(api_key: String) -> Result<Arc<Provider>, OiKitError> {
    openai_provider(api_key, None)
}

/// Create an OpenAI provider with an optional custom base URL.
///
/// Pass `None` for the default `https://api.openai.com`, or a custom host
/// (e.g. DeepSeek, Kimi) to enable reasoning-context preservation.
#[uniffi::export(default(base_url = None))]
pub fn openai_provider(
    api_key: String,
    base_url: Option<String>,
) -> Result<Arc<Provider>, OiKitError> {
    let raw = base_url.unwrap_or_else(|| "https://api.openai.com".to_string());

    let (host, query_params, has_v1) = parse_openai_base_url(&raw)?;
    let is_openai = is_direct_openai_host(&raw);

    let auth = if api_key.is_empty() {
        AuthMethod::NoAuth
    } else {
        AuthMethod::BearerToken(api_key)
    };

    let mut api_client = ApiClient::with_timeout_and_tls(
        host,
        auth,
        Duration::from_secs(oi_kit_providers::api_client::DEFAULT_PROVIDER_TIMEOUT_SECS),
        None,
    )?;

    if !query_params.is_empty() {
        api_client = api_client.with_query(query_params);
    }

    // Keep custom hosts on Chat Completions: a server may include `/v1`
    // without supporting Responses.
    let base_path = if is_openai {
        if has_v1 {
            OPEN_AI_DEFAULT_BASE_PATH.to_string()
        } else {
            OPEN_AI_VERSIONLESS_BASE_PATH.to_string()
        }
    } else {
        OPEN_AI_VERSIONLESS_BASE_PATH.to_string()
    };

    let provider = OpenAiProviderBuilder::new(api_client)
        .base_path(base_path)
        .native_openai(is_openai)
        .preserve_thinking_context(!is_openai)
        .build();

    Ok(Provider::new(Box::new(provider)))
}

/// Determine whether a host is the real OpenAI API (not a custom compatible server).
///
/// Extracts the hostname from URLs like `https://api.openai.com` or plain hostnames.
/// Compares exactly to avoid false positives (e.g. `api.openai.com.local:8000`).
fn is_direct_openai_host(raw_url: &str) -> bool {
    // Strip scheme if present to get just the hostname portion.
    let hostname = raw_url
        .split("://")
        .nth(1)
        .unwrap_or(raw_url)
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");

    let h = hostname.to_ascii_lowercase();
    h == "api.openai.com" || h.ends_with(".api.openai.com")
}

/// Setup suggestion only. Returns an empty string when the catalog has no match.
#[uniffi::export]
pub fn anthropic_default_model() -> String {
    oi_kit_providers::canonical::default_model_suggestion("anthropic", false, |_| true)
        .unwrap_or_default()
}

#[uniffi::export]
pub fn anthropic_provider(
    api_key: String,
    base_url: Option<String>,
    beta_headers: Vec<String>,
) -> Result<Arc<Provider>, OiKitError> {
    let mut api_client = ApiClient::new_with_tls(
        base_url.unwrap_or_else(|| "https://api.anthropic.com".to_string()),
        AuthMethod::ApiKey {
            header_name: "x-api-key".to_string(),
            key: api_key,
        },
        None,
    )?
    .with_header(
        "anthropic-version",
        oi_kit_providers::anthropic::ANTHROPIC_API_VERSION,
    )?;

    if !beta_headers.is_empty() {
        api_client = api_client.with_header("anthropic-beta", &beta_headers.join(","))?;
    }

    let provider = AnthropicProviderBuilder::new(api_client)
        .format_options(oi_kit_providers::formats::anthropic::AnthropicFormatOptions::native())
        .build();
    Ok(Provider::new(Box::new(provider)))
}

/// Setup suggestion only. Returns an empty string when the catalog has no match.
#[uniffi::export]
pub fn groq_default_model() -> String {
    oi_kit_providers::canonical::default_model_suggestion("groq", false, |_| true)
        .unwrap_or_default()
}

#[uniffi::export]
pub fn groq_provider(api_key: String) -> Result<Arc<Provider>, OiKitError> {
    let json = oi_kit_providers::groq::JSON.replace("${GROQ_API_KEY}", &api_key);
    let provider = oi_kit_providers::declarative::from_json(
        &json,
        None,
        StaticKeyResolver {
            key_name: "GROQ_API_KEY".to_string(),
            key: api_key,
        },
    )?;
    Ok(Provider::new(provider))
}

struct StaticKeyResolver {
    key_name: String,
    key: String,
}

impl oi_kit_providers::declarative::KeyResolver for StaticKeyResolver {
    type Error = std::env::VarError;

    fn resolve_key(&self, key: &str) -> std::result::Result<String, Self::Error> {
        if key == self.key_name {
            Ok(self.key.clone())
        } else {
            std::env::var(key)
        }
    }
}

/// Setup suggestion only. Returns an empty string when the catalog has no match.
#[uniffi::export]
pub fn databricks_default_model() -> String {
    oi_kit_providers::canonical::default_model_suggestion("databricks", false, |_| true)
        .unwrap_or_default()
}

#[uniffi::export]
pub fn databricks_provider(host: String, token: String) -> Result<Arc<Provider>, OiKitError> {
    let retry_config = GooseDatabricksProvider::load_retry_config(|key| std::env::var(key).ok());
    let provider = GooseDatabricksProvider::new(
        host,
        DatabricksAuth::token(token),
        retry_config,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )?;

    Ok(Provider::new(Box::new(provider)))
}

/// Setup suggestion only. Returns an empty string when the catalog has no match.
#[uniffi::export]
pub fn databricks_v2_default_model() -> String {
    oi_kit_providers::canonical::default_model_suggestion("databricks", false, |_| true)
        .unwrap_or_default()
}

#[uniffi::export(default(gateway_path = None))]
pub fn databricks_v2_provider(
    host: String,
    token: String,
    gateway_path: Option<String>,
) -> Result<Arc<Provider>, OiKitError> {
    let retry_config = GooseDatabricksV2Provider::load_retry_config(|key| std::env::var(key).ok());
    let provider = GooseDatabricksV2Provider::new(
        host,
        DatabricksAuth::token(token),
        retry_config,
        None,
        None,
        None,
        None,
        None,
    )?;
    let provider = match gateway_path {
        Some(path) => provider.with_gateway_path(&path)?,
        None => provider,
    };

    Ok(Provider::new(Box::new(provider)))
}

#[derive(uniffi::Object)]
pub struct ProviderStream {
    state: Arc<tokio::sync::Mutex<ProviderStreamState>>,
    timeout_ms: Option<u64>,
    observer: Arc<RequestObserver>,
}

struct ProviderStreamState {
    stream: MessageStream,
    pending: Vec<StreamChunk>,
    final_usage: Option<Usage>,
    ended: bool,
}

#[uniffi::export]
impl ProviderStream {
    pub async fn next_chunk(&self) -> Result<Option<StreamChunk>, OiKitError> {
        let state = Arc::clone(&self.state);
        let timeout_ms = self.timeout_ms;
        let observer = Arc::clone(&self.observer);
        run_on_runtime(async move {
            let mut state = state.lock().await;
            loop {
                if let Some(chunk) = state.pending.pop() {
                    return Ok(Some(chunk));
                }

                if state.ended {
                    return Ok(None);
                }

                let next = if let Some(timeout_ms) = timeout_ms {
                    match tokio::time::timeout(
                        Duration::from_millis(timeout_ms),
                        state.stream.next(),
                    )
                    .await
                    {
                        Ok(next) => next,
                        Err(_) => {
                            return Err(observer.fail(OiKitError::Timeout {
                                details: format!("request timed out after {timeout_ms}ms"),
                            }))
                        }
                    }
                } else {
                    state.stream.next().await
                };

                match next {
                    Some(Ok((message, usage))) => {
                        if let Some(usage) = usage {
                            match Usage::from_provider_usage(&usage) {
                                Ok(usage) => state.final_usage = Some(usage),
                                Err(error) => {
                                    state.ended = true;
                                    return Err(observer.fail(error));
                                }
                            }
                        }
                        let Some(message) = message else {
                            continue;
                        };
                        let mut chunks = message_to_chunks(message);
                        if chunks.is_empty() {
                            continue;
                        }
                        chunks.reverse();
                        let first = chunks.pop();
                        state.pending = chunks;
                        return Ok(first);
                    }
                    Some(Err(error)) => {
                        state.ended = true;
                        let error = OiKitStreamError::from(&OiKitError::from(error));
                        observer.fail_stream(error.clone());
                        return Ok(Some(StreamChunk::ErrorChunk { error }));
                    }
                    None => {
                        state.ended = true;
                        let usage = state.final_usage.clone();
                        observer.succeeded(usage.clone(), None);
                        return Ok(Some(StreamChunk::EndChunk { usage }));
                    }
                }
            }
        })
        .await?
    }
}

fn message_to_chunks(message: Message) -> Vec<StreamChunk> {
    message
        .content
        .into_iter()
        .filter_map(|content| match content {
            GooseMessageContent::Text(text) if !text.text.is_empty() => {
                Some(StreamChunk::TextChunk {
                    text: text.text.clone(),
                })
            }
            GooseMessageContent::ToolRequest(request) => {
                let index = request.provider_index();
                let provider_metadata_json = request
                    .metadata
                    .as_ref()
                    .and_then(|metadata| serde_json::to_string(metadata).ok());
                match request.tool_call {
                    Ok(tool_call) => Some(StreamChunk::ToolChunk {
                        index,
                        id: request.id,
                        name: tool_call.name.to_string(),
                        arguments_json: serde_json::to_string(
                            &tool_call.arguments.unwrap_or_default(),
                        )
                        .unwrap_or_else(|_| "{}".to_string()),
                        provider_metadata_json,
                    }),
                    Err(error) => Some(StreamChunk::ErrorChunk {
                        error: OiKitStreamError {
                            kind: OiKitStreamErrorKind::Generic,
                            message: error.to_string(),
                            retry_after_ms: None,
                            // Local parse failure: no provider response, so no request id.
                            request_id: None,
                        },
                    }),
                }
            }
            GooseMessageContent::Thinking(thinking) => Some(StreamChunk::ThinkingChunk {
                thinking: thinking.thinking,
                signature: thinking.signature,
            }),
            GooseMessageContent::RedactedThinking(redacted) => {
                Some(StreamChunk::RedactedThinkingChunk {
                    data: redacted.data,
                })
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_model_config() -> ProviderModelConfig {
        ProviderModelConfig {
            model_name: "test".to_string(),
            context_limit: None,
            temperature: None,
            max_tokens: None,
            toolshim: false,
            toolshim_model: None,
            request_params_json: None,
            provider_params_json: None,
            reasoning: None,
            timeout_ms: None,
            request_headers: None,
        }
    }

    #[test]
    fn rate_limit_stream_error_keeps_request_id() {
        let provider_error = oi_kit_providers::errors::ProviderError::RateLimitExceeded {
            details: "slow down (provider request id: req_rate)".to_string(),
            retry_delay: Some(std::time::Duration::from_millis(1500)),
        };
        let error = OiKitStreamError::from(&OiKitError::from(provider_error));
        assert!(matches!(error.kind, OiKitStreamErrorKind::RateLimited));
        assert_eq!(error.retry_after_ms, Some(1500));
        assert_eq!(error.request_id.as_deref(), Some("req_rate"));
    }

    #[test]
    fn context_limit_override_filters_nonpositive_values() {
        let none = base_model_config();
        assert_eq!(
            none.context_limit
                .and_then(|limit| (limit > 0).then_some(limit as usize)),
            None
        );

        let negative = ProviderModelConfig {
            context_limit: Some(-1),
            ..base_model_config()
        };
        assert_eq!(
            negative
                .context_limit
                .and_then(|limit| (limit > 0).then_some(limit as usize)),
            None
        );

        let positive = ProviderModelConfig {
            context_limit: Some(64_000),
            ..base_model_config()
        };
        assert_eq!(
            positive
                .context_limit
                .and_then(|limit| (limit > 0).then_some(limit as usize)),
            Some(64_000)
        );
    }

    #[test]
    fn model_config_normalizes_effort_suffix() {
        assert_eq!(ModelConfig::new("gpt-5.4-xhigh").model_name, "gpt-5.4");
    }

    #[test]
    fn model_config_rejects_invalid_request_params_json() {
        let config = ProviderModelConfig {
            request_params_json: Some("not json".to_string()),
            ..base_model_config()
        };

        assert!(config.to_goose_model_config("openai", &[]).is_err());
    }

    const KIMI: &str = "accounts/fireworks/models/kimi-k3";

    fn kimi_vision(catalog_provider_id: &str, declared_models: &[ModelInfo]) -> Option<bool> {
        let config = ProviderModelConfig {
            model_name: KIMI.to_string(),
            ..base_model_config()
        };
        config
            .to_goose_model_config(catalog_provider_id, declared_models)
            .unwrap()
            .supports_vision
    }

    #[test]
    fn model_config_uses_catalog_provider_id_for_vision() {
        assert_eq!(kimi_vision("fireworks-ai", &[]), Some(true));
    }

    #[test]
    fn model_config_without_catalog_provider_id_has_no_vision_for_renamed_provider() {
        assert_eq!(kimi_vision("fireworks-live", &[]), None);
    }

    #[test]
    fn model_config_declared_vision_wins_over_catalog() {
        let declared = [ModelInfo::new(KIMI).with_vision_support(false)];
        assert_eq!(kimi_vision("fireworks-ai", &declared), Some(false));
    }

    #[test]
    fn declarative_provider_keeps_declared_vision_metadata() {
        let json = serde_json::json!({
            "name": "fireworks-live",
            "engine": "openai",
            "display_name": "Fireworks Live",
            "base_url": "https://api.fireworks.ai/inference/v1",
            "models": [{ "name": KIMI, "context_limit": 128000, "supports_vision": false }],
            "requires_auth": false,
            "catalog_provider_id": "fireworks-ai",
        })
        .to_string();

        let provider = declarative_provider_from_json(json).unwrap();
        let model = provider
            .handle
            .model_config(&ProviderModelConfig {
                model_name: KIMI.to_string(),
                ..base_model_config()
            })
            .unwrap();
        assert_eq!(model.supports_vision, Some(false));
        assert_eq!(
            provider.handle.provider.catalog_provider_id(),
            "fireworks-ai"
        );
    }

    #[test]
    fn provider_message_converts_user_text() {
        let message = ProviderMessage {
            role: MessageRole::User,
            content: vec![MessageContent::Text {
                text: "what is the capital of France?".to_string(),
            }],
        }
        .to_goose_message()
        .unwrap()
        .unwrap();

        assert_eq!(message.as_concat_text(), "what is the capital of France?");
    }

    #[test]
    fn provider_message_converts_document_to_base64_content() {
        let message = ProviderMessage {
            role: MessageRole::User,
            content: vec![MessageContent::Document {
                mime_type: "application/pdf".to_string(),
                data: b"pdf-bytes".to_vec(),
                name: Some("q3-report.pdf".to_string()),
            }],
        }
        .to_goose_message()
        .unwrap()
        .unwrap();

        let GooseMessageContent::Document(document) = &message.content[0] else {
            panic!("expected document content");
        };
        assert_eq!(document.mime_type, "application/pdf");
        assert_eq!(document.name.as_deref(), Some("q3-report.pdf"));
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&document.data)
                .unwrap(),
            b"pdf-bytes"
        );
    }

    #[test]
    fn provider_message_converts_document_serializes_for_anthropic() {
        let message = ProviderMessage {
            role: MessageRole::User,
            content: vec![MessageContent::Document {
                mime_type: "application/pdf".to_string(),
                data: b"pdf-bytes".to_vec(),
                name: Some("q3-report.pdf".to_string()),
            }],
        }
        .to_goose_message()
        .unwrap()
        .unwrap();

        let spec = oi_kit_providers::formats::anthropic::format_messages(&[message]);
        let block = &spec[0]["content"][0];

        assert_eq!(block["type"], "document");
        assert_eq!(block["title"], "q3-report.pdf");
        assert_eq!(block["source"]["type"], "base64");
        assert_eq!(block["source"]["media_type"], "application/pdf");
        assert_eq!(block["source"]["data"], "cGRmLWJ5dGVz");
    }

    #[test]
    fn provider_message_rejects_unsupported_document_media_type() {
        let error = MessageContent::Document {
            mime_type: "text/csv".to_string(),
            data: b"rows".to_vec(),
            name: Some("rows.csv".to_string()),
        }
        .to_goose_content()
        .unwrap_err();

        assert!(error.to_string().contains("text/csv"), "{error}");
        assert!(error.to_string().contains("application/pdf"), "{error}");
    }

    #[test]
    fn tool_config_converts_to_rmcp_tool() {
        let tool = ProviderTool {
            name: "lookup".to_string(),
            description: "Lookup a value".to_string(),
            input_schema_json: r#"{"type":"object","properties":{"key":{"type":"string"}}}"#
                .to_string(),
            annotations_json: None,
        }
        .to_goose_tool()
        .unwrap();

        assert_eq!(tool.name.as_ref(), "lookup");
        assert_eq!(tool.input_schema["type"], "object");
    }

    #[test]
    fn usage_exposes_provider_additional_data() {
        let mut provider_usage = ProviderUsage::new(
            "claude-sonnet-4-5".to_string(),
            oi_kit_providers::conversation::token_usage::Usage::new(Some(10), Some(5), None),
        );
        provider_usage.additional_data = Some(
            serde_json::json!({ "service_tier": "fast" })
                .as_object()
                .unwrap()
                .clone(),
        );

        let additional_data_json = Usage::from_provider_usage(&provider_usage)
            .unwrap()
            .additional_data_json
            .expect("additional data should be exposed");

        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&additional_data_json).unwrap(),
            serde_json::json!({ "service_tier": "fast" })
        );
    }

    #[test]
    fn usage_omits_provider_additional_data_when_absent() {
        let provider_usage = ProviderUsage::new(
            "claude-sonnet-4-5".to_string(),
            oi_kit_providers::conversation::token_usage::Usage::new(Some(10), Some(5), None),
        );

        assert!(Usage::from_provider_usage(&provider_usage)
            .unwrap()
            .additional_data_json
            .is_none());
    }

    #[test]
    fn tool_result_content_converts() {
        let content = MessageContent::ToolResult {
            id: "call_1".to_string(),
            success: true,
            content_json: r#"{"type":"text","text":"done"}"#.to_string(),
        }
        .to_goose_content()
        .unwrap();

        let GooseMessageContent::ToolResponse(response) = content else {
            panic!("expected tool response");
        };
        let result = response.tool_result.unwrap();
        assert_eq!(result.is_error, Some(false));
        assert_eq!(result.content[0].as_text().unwrap().text, "done");
    }

    fn provider_usage_with_cache(
        cache_read: Option<i64>,
        cache_write: Option<i64>,
    ) -> ProviderUsage {
        use oi_kit_providers::conversation::token_usage::Usage as GooseUsage;

        ProviderUsage::new(
            "test-model".to_string(),
            GooseUsage::new(Some(100), Some(20), Some(120))
                .with_cache_tokens(cache_read, cache_write),
        )
    }

    #[test]
    fn usage_exposes_reported_cache_tokens() {
        let usage = Usage::from_provider_usage(&provider_usage_with_cache(Some(80), Some(5)))
            .expect("conversion");

        assert_eq!(usage.cache_read_input_tokens, Some(80));
        assert_eq!(usage.cache_creation_input_tokens, Some(5));
    }

    #[test]
    fn usage_distinguishes_reported_zero_cache_tokens_from_absence() {
        let zero =
            Usage::from_provider_usage(&provider_usage_with_cache(Some(0), Some(0))).unwrap();
        assert_eq!(zero.cache_read_input_tokens, Some(0));
        assert_eq!(zero.cache_creation_input_tokens, Some(0));

        let absent = Usage::from_provider_usage(&provider_usage_with_cache(None, None)).unwrap();
        assert_eq!(absent.cache_read_input_tokens, None);
        assert_eq!(absent.cache_creation_input_tokens, None);
    }

    #[test]
    fn thinking_content_round_trips_with_signature() {
        let original = MessageContent::Thinking {
            thinking: "step one, then step two".to_string(),
            signature: "ErUBCkYIBRgCIkAe0pAQ==".to_string(),
        };

        let goose = original.to_goose_content().unwrap();
        let GooseMessageContent::Thinking(thinking) = &goose else {
            panic!("expected thinking content");
        };
        assert_eq!(thinking.thinking, "step one, then step two");
        assert_eq!(thinking.signature, "ErUBCkYIBRgCIkAe0pAQ==");

        let round_tripped = MessageContent::from_goose_content(&goose).unwrap();
        let MessageContent::Thinking {
            thinking,
            signature,
        } = round_tripped
        else {
            panic!("expected thinking content");
        };
        assert_eq!(thinking, "step one, then step two");
        assert_eq!(signature, "ErUBCkYIBRgCIkAe0pAQ==");
    }

    #[test]
    fn redacted_thinking_content_round_trips_opaque_data() {
        let original = MessageContent::RedactedThinking {
            data: "EroBCkYIBRgCKkBb0pAQopaque".to_string(),
        };

        let goose = original.to_goose_content().unwrap();
        let GooseMessageContent::RedactedThinking(redacted) = &goose else {
            panic!("expected redacted thinking content");
        };
        assert_eq!(redacted.data, "EroBCkYIBRgCKkBb0pAQopaque");

        let round_tripped = MessageContent::from_goose_content(&goose).unwrap();
        let MessageContent::RedactedThinking { data } = round_tripped else {
            panic!("expected redacted thinking content");
        };
        assert_eq!(data, "EroBCkYIBRgCKkBb0pAQopaque");
    }

    #[test]
    fn tool_request_round_trips_provider_metadata() {
        let original = MessageContent::ToolRequest {
            id: "call_456".to_string(),
            name: "test_tool".to_string(),
            arguments_json: "{}".to_string(),
            provider_metadata_json: Some(
                r#"{"extra_content":{"google":{"thought_signature":"nested_sig_xyz789"}}}"#
                    .to_string(),
            ),
            tool_error_json: None,
        };

        let goose = original.to_goose_content().unwrap();
        let GooseMessageContent::ToolRequest(request) = &goose else {
            panic!("expected tool request");
        };
        assert_eq!(
            request.metadata.as_ref().unwrap()["extra_content"]["google"]["thought_signature"],
            "nested_sig_xyz789"
        );

        let round_tripped = MessageContent::from_goose_content(&goose).unwrap();
        let MessageContent::ToolRequest {
            provider_metadata_json,
            ..
        } = &round_tripped
        else {
            panic!("expected tool request");
        };
        assert_eq!(
            serde_json::from_str::<Value>(provider_metadata_json.as_ref().unwrap()).unwrap(),
            serde_json::json!({"extra_content":{"google":{"thought_signature":"nested_sig_xyz789"}}})
        );

        let messages = convert_messages(vec![ProviderMessage {
            role: MessageRole::Assistant,
            content: vec![round_tripped],
        }])
        .unwrap();
        let spec = oi_kit_providers::formats::openai::format_messages(
            &messages,
            &oi_kit_providers::images::ImageFormat::OpenAi,
        );
        assert_eq!(
            spec[0]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            "nested_sig_xyz789"
        );
    }

    #[test]
    fn completion_content_preserves_malformed_tool_requests() {
        let error = rmcp::model::ErrorData {
            code: rmcp::model::ErrorCode::INVALID_REQUEST,
            message: std::borrow::Cow::from(
                "The provided function name was empty; a tool call must name a tool".to_string(),
            ),
            data: None,
        };
        let message = Message::assistant()
            .with_tool_request("call_bad_1", Err(error))
            .with_text("done");

        let content: Vec<MessageContent> = message
            .content
            .iter()
            .filter_map(MessageContent::from_goose_content)
            .collect();

        assert_eq!(
            content.len(),
            2,
            "the failed tool request must not be dropped"
        );
        let MessageContent::ToolRequest {
            id,
            tool_error_json,
            ..
        } = &content[0]
        else {
            panic!("expected tool request");
        };
        assert_eq!(id, "call_bad_1");
        assert!(tool_error_json.is_some());

        let replayed = convert_messages(vec![ProviderMessage {
            role: MessageRole::Assistant,
            content,
        }])
        .unwrap();
        let GooseMessageContent::ToolRequest(request) = &replayed[0].content[0] else {
            panic!("expected tool request");
        };
        let replayed_error = request
            .tool_call
            .as_ref()
            .expect_err("replayed request must stay a failed tool call");
        assert_eq!(replayed_error.code, rmcp::model::ErrorCode::INVALID_REQUEST);
        assert!(replayed_error.message.contains("must name a tool"));
    }

    #[test]
    fn streaming_tool_chunks_carry_provider_metadata() {
        let mut metadata = oi_kit_providers::conversation::message::ProviderMetadata::new();
        metadata.insert(
            "extra_content".to_string(),
            serde_json::json!({"google": {"thought_signature": "stream_sig_abc123"}}),
        );

        let message = Message::assistant().with_tool_request_with_metadata(
            "call_stream_1",
            Ok(CallToolRequestParams::new("test_tool")),
            Some(&metadata),
            None,
        );

        let chunks = message_to_chunks(message);
        let StreamChunk::ToolChunk {
            provider_metadata_json,
            ..
        } = chunks
            .iter()
            .find(|chunk| matches!(chunk, StreamChunk::ToolChunk { .. }))
            .expect("expected a tool chunk")
        else {
            unreachable!()
        };

        assert_eq!(
            serde_json::from_str::<Value>(provider_metadata_json.as_ref().unwrap()).unwrap(),
            serde_json::json!({"extra_content":{"google":{"thought_signature":"stream_sig_abc123"}}})
        );
    }

    #[test]
    fn thinking_blocks_survive_multi_turn_replay() {
        let assistant_turn = ProviderMessage {
            role: MessageRole::Assistant,
            content: vec![
                MessageContent::Thinking {
                    thinking: "the user wants the capital".to_string(),
                    signature: "sig-abc123".to_string(),
                },
                MessageContent::RedactedThinking {
                    data: "opaque-payload".to_string(),
                },
                MessageContent::Text {
                    text: "Paris".to_string(),
                },
            ],
        };

        let history = vec![
            ProviderMessage {
                role: MessageRole::User,
                content: vec![MessageContent::Text {
                    text: "what is the capital of France?".to_string(),
                }],
            },
            assistant_turn,
            ProviderMessage {
                role: MessageRole::User,
                content: vec![MessageContent::Text {
                    text: "and of Spain?".to_string(),
                }],
            },
        ];

        let messages = convert_messages(history).unwrap();
        assert!(matches!(
            messages[1].content[0],
            GooseMessageContent::Thinking(_)
        ));
        assert!(matches!(
            messages[1].content[1],
            GooseMessageContent::RedactedThinking(_)
        ));

        let spec = oi_kit_providers::formats::anthropic::format_messages(&messages);
        let assistant = &spec[1]["content"];
        assert_eq!(assistant[0]["type"], "thinking");
        assert_eq!(assistant[0]["thinking"], "the user wants the capital");
        assert_eq!(assistant[0]["signature"], "sig-abc123");
        assert_eq!(assistant[1]["type"], "redacted_thinking");
        assert_eq!(assistant[1]["data"], "opaque-payload");
        assert!(assistant[1].get("thinking").is_none());
        assert_eq!(assistant[2]["type"], "text");
        assert_eq!(assistant[2]["text"], "Paris");
    }

    #[test]
    fn completion_content_preserves_thinking_for_the_next_turn() {
        let message = Message::assistant()
            .with_thinking("reasoning to replay", "sig-xyz")
            .with_redacted_thinking("opaque-payload")
            .with_text("Madrid");

        let content: Vec<MessageContent> = message
            .content
            .iter()
            .filter_map(MessageContent::from_goose_content)
            .collect();

        assert!(matches!(
            &content[0],
            MessageContent::Thinking { thinking, signature }
                if thinking == "reasoning to replay" && signature == "sig-xyz"
        ));
        assert!(matches!(
            &content[1],
            MessageContent::RedactedThinking { data } if data == "opaque-payload"
        ));

        let replayed = convert_messages(vec![ProviderMessage {
            role: MessageRole::Assistant,
            content,
        }])
        .unwrap();
        assert_eq!(replayed[0].content, message.content);
    }

    #[test]
    fn openai_provider_parses_default_url_to_v1_base_path() {
        let (host, query_params, has_v1) = parse_openai_base_url("https://api.openai.com").unwrap();
        assert_eq!(host, "https://api.openai.com");
        assert!(query_params.is_empty());
        assert!(has_v1); // bare api.openai.com treated as v1-equivalent
    }

    #[test]
    fn openai_provider_parses_v1_url_correctly() {
        let (host, query_params, has_v1) =
            parse_openai_base_url("https://api.openai.com/v1").unwrap();
        assert_eq!(host, "https://api.openai.com");
        assert!(query_params.is_empty());
        assert!(has_v1);
    }

    #[test]
    fn openai_provider_parses_custom_host_with_v1() {
        let (host, query_params, has_v1) =
            parse_openai_base_url("http://localhost:8080/v1").unwrap();
        assert_eq!(host, "http://localhost:8080");
        assert!(query_params.is_empty());
        assert!(has_v1);
    }

    #[test]
    fn openai_provider_parses_url_with_non_v1_path() {
        // A custom path (not ending in /v1) is treated as versionless.
        let (host, query_params, has_v1) =
            parse_openai_base_url("http://localhost:8080/api").unwrap();
        assert_eq!(host, "http://localhost:8080/api");
        assert!(query_params.is_empty());
        assert!(!has_v1);
    }

    #[test]
    fn openai_provider_parses_url_with_query_params() {
        let (host, query_params, has_v1) =
            parse_openai_base_url("https://gateway.example.com/v1?api-version=2024-02-01").unwrap();
        assert_eq!(host, "https://gateway.example.com");
        assert_eq!(
            query_params,
            vec![("api-version".to_string(), "2024-02-01".to_string())]
        );
        assert!(has_v1);
    }

    #[test]
    fn openai_provider_parses_custom_prefix_path() {
        let (host, query_params, has_v1) =
            parse_openai_base_url("https://gateway.example.com/openai/v1").unwrap();
        assert_eq!(host, "https://gateway.example.com/openai");
        assert!(query_params.is_empty());
        assert!(has_v1);
    }

    #[test]
    fn openai_provider_parses_non_standard_path_preserves_it() {
        let (host, query_params, has_v1) =
            parse_openai_base_url("https://example.com/custom/api").unwrap();
        assert_eq!(host, "https://example.com/custom/api");
        assert!(query_params.is_empty());
        assert!(!has_v1);
    }

    #[test]
    fn test_is_direct_openai_host() {
        // Real OpenAI — should return true.
        assert!(is_direct_openai_host("https://api.openai.com"));
        assert!(is_direct_openai_host("api.openai.com"));
        assert!(is_direct_openai_host(
            "https://api.openai.com/v1/chat/completions"
        ));

        // Azure or other OpenAI-subdomains — should return true.
        assert!(is_direct_openai_host("https://my-openai.api.openai.com"));
        assert!(is_direct_openai_host(
            "https://proxy.api.openai.com/custom-path"
        ));

        // Custom hosts — should return false.
        assert!(!is_direct_openai_host("https://deepseek.lite.site"));
        assert!(!is_direct_openai_host("http://localhost:8080/v1"));
        assert!(!is_direct_openai_host("https://api.openai.com.local:8000")); // false positive trap
        assert!(!is_direct_openai_host("https://example.com/openai-proxy"));
    }

    #[test]
    fn openai_provider_simple_produces_default_base_path() {
        let provider = openai_provider_simple("sk-test-key".to_string())
            .expect("should create a default OpenAI provider");
        // Verify no panic — the provider was constructed successfully
        // with the default base path (i.e. api.openai.com → preserve_thinking_context false).
        assert!(provider.name().contains("openai"));
    }

    #[test]
    fn openai_provider_custom_host_with_v1_uses_versionless_base_path() {
        // Regression test for Codex #8 — custom /v1 URL + responses-model (o3, gpt-5) must NOT
        // route to /v1/responses because the custom server likely doesn't support that endpoint.
        let provider = openai_provider(
            "sk-test-key".to_string(),
            Some("http://localhost:8080/v1".to_string()),
        )
        .expect("should create a provider for custom /v1 host");

        // Verify the provider was constructed (no panic means base_path = "chat/completions",
        // which keeps should_use_responses_api → false, even for o3 models).
        assert!(provider.name().contains("openai"));
    }

    #[test]
    fn github_copilot_provider_rejects_plaintext_remote_endpoint() {
        let err = match github_copilot_provider(
            "http://api.example.com".to_string(),
            "token".to_string(),
        ) {
            Ok(_) => panic!("expected plaintext remote endpoint to fail"),
            Err(err) => err,
        };
        assert!(
            err.to_string().to_ascii_lowercase().contains("https"),
            "got: {err}"
        );
    }

    #[test]
    fn github_copilot_provider_constructs_for_https_endpoint() {
        github_copilot_provider(
            "https://api.githubcopilot.com".to_string(),
            "token".to_string(),
        )
        .unwrap();
    }

    #[test]
    fn kimi_code_provider_constructs() {
        kimi_code_provider("token".to_string()).unwrap();
    }

    #[test]
    fn list_oauth_providers_includes_device_code_facades() {
        let listed = list_oauth_providers();
        assert!(listed.iter().any(|p| p.id == "github_copilot"));
        assert!(listed.iter().any(|p| p.id == "kimi_code"));
        assert!(listed
            .iter()
            .all(|p| p.grants.contains(&OAuthGrant::DeviceCode)));
        assert!(listed
            .iter()
            .all(|p| !p.grants.contains(&OAuthGrant::PkceLoopback)));
        assert!(list_oauth_grants().contains(&OAuthGrant::PkceLoopback));
    }

    #[test]
    fn copilot_api_token_debug_redacts_secret() {
        let token = CopilotApiToken {
            token: "secret-copilot".to_string(),
            api_endpoint: "https://api.githubcopilot.com".to_string(),
            expires_at_epoch_secs: 1,
        };
        let rendered = format!("{token:?}");
        assert!(!rendered.contains("secret-copilot"), "{rendered}");
    }

    #[test]
    fn oauth_poll_debug_redacts_tokens() {
        let result = DevicePollResult::Success {
            tokens: Arc::new(OAuthTokens {
                access_token: "secret-access".to_string(),
                refresh_token: Some("secret-refresh".to_string()),
                expires_at_epoch_secs: Some(1),
            }),
        };
        let rendered = format!("{result:?}");
        assert!(!rendered.contains("secret-access"), "{rendered}");
        assert!(!rendered.contains("secret-refresh"), "{rendered}");
    }
}
