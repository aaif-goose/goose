use crate::conversation::token_usage::{CostSource, ProviderUsage};
use crate::http_status::read_json_response;
use crate::images::ImageFormat;
use anyhow::Error;
use async_stream::try_stream;
use futures::stream::BoxStream;
use futures::{Stream, TryStreamExt};
use reqwest::Response;
#[cfg(test)]
use reqwest::StatusCode;
use serde_json::Value;
use std::time::Duration;
use tokio::pin;
use tokio::time::Instant;
use tokio_stream::StreamExt;
use tokio_util::codec::{FramedRead, LinesCodec};
use tokio_util::io::StreamReader;

use super::api_client::ApiClient;
use super::base::{stream_from_single_message, MessageStream, Provider};
use super::retry::ProviderRetry;
use crate::conversation::message::Message;
use crate::errors::ProviderError;
use crate::formats::openai::{
    create_request, create_request_for_model_with_options, get_cost, get_usage,
    record_response_metadata, response_to_message, response_to_streaming_message,
    OpenAiFormatOptions,
};
use crate::formats::openai_responses::responses_api_to_streaming_message;
use crate::model::ModelConfig;
use crate::request_log::{start_log, LoggerHandleExt, RequestLogHandle};
use rmcp::model::Tool;

pub struct OpenAiCompatibleProvider {
    name: String,
    catalog_provider_id: Option<String>,
    /// Client targeted at the base URL (e.g. `https://api.x.ai/v1`)
    api_client: ApiClient,
    /// Path prefix prepended to `chat/completions` (e.g. `"deployments/{name}/"` for Azure).
    completions_prefix: String,
    supports_streaming: bool,
}

impl OpenAiCompatibleProvider {
    pub fn new(name: String, api_client: ApiClient, completions_prefix: String) -> Self {
        Self {
            name,
            catalog_provider_id: None,
            api_client,
            completions_prefix,
            supports_streaming: true,
        }
    }

    pub fn with_catalog_provider_id(mut self, catalog_provider_id: &str) -> Self {
        self.catalog_provider_id = Some(catalog_provider_id.to_string());
        self
    }

    pub fn with_supports_streaming(mut self, supports_streaming: bool) -> Self {
        self.supports_streaming = supports_streaming;
        self
    }

    #[allow(clippy::too_many_arguments)]
    fn build_request_for_model(
        &self,
        model_config: &ModelConfig,
        wire_model: &str,
        capability_model: &str,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
        for_streaming: bool,
    ) -> Result<Value, ProviderError> {
        create_request_for_model_with_options(
            model_config,
            wire_model,
            capability_model,
            system,
            messages,
            tools,
            &ImageFormat::OpenAi,
            for_streaming,
            OpenAiFormatOptions {
                preserve_thinking_context: true,
                supports_vision: model_config.supports_vision.unwrap_or_default(),
                ..Default::default()
            },
        )
        .map_err(|e| ProviderError::RequestFailed(format!("Failed to create request: {}", e)))
    }

    pub async fn stream_for_model(
        &self,
        model_config: &ModelConfig,
        wire_model: &str,
        capability_model: &str,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let payload = self.build_request_for_model(
            model_config,
            wire_model,
            capability_model,
            system,
            messages,
            tools,
            self.supports_streaming,
        )?;
        self.stream_payload(model_config, payload).await
    }

    async fn stream_payload(
        &self,
        model_config: &ModelConfig,
        payload: Value,
    ) -> Result<MessageStream, ProviderError> {
        let mut log = start_log(model_config, &payload)?;
        let path = format!("{}chat/completions", self.completions_prefix);
        let response = self
            .with_retry(|| async {
                handle_status(
                    self.api_client
                        .request(&path)
                        .model_headers(model_config)?
                        .streaming(self.supports_streaming)
                        .response_post(&payload)
                        .await?,
                )
                .await
            })
            .await
            .inspect_err(|e| {
                let _ = log.error(e);
            })?;
        if self.supports_streaming {
            stream_openai_compat_with_idle_timeout(response, log, self.api_client.timeout())
        } else {
            let request_id = extract_request_id(response.headers());
            let annotate = |e| annotate_request_id(e, request_id.as_deref());
            let json = read_json_response(response).await.map_err(annotate)?;
            let message = response_to_message(&json).map_err(|e| {
                annotate(ProviderError::RequestFailed(format!(
                    "Failed to parse message: {}",
                    e
                )))
            })?;
            let usage_json = json.get("usage").unwrap_or(&Value::Null);
            let usage_data = get_usage(usage_json);
            let mut usage = ProviderUsage::new(model_config.model_name.clone(), usage_data);
            usage.request_id = request_id;
            record_response_metadata(&mut usage, &json);
            if let Some(cost) = get_cost(usage_json) {
                usage = usage.with_cost(cost, CostSource::ProviderReported);
            }
            log.write(
                &serde_json::to_value(&message).unwrap_or_default(),
                Some(&usage.usage),
            )?;
            Ok(stream_from_single_message(message, usage))
        }
    }

    fn build_request(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
        for_streaming: bool,
    ) -> Result<Value, ProviderError> {
        create_request(
            model_config,
            system,
            messages,
            tools,
            &ImageFormat::OpenAi,
            for_streaming,
        )
        .map_err(|e| ProviderError::RequestFailed(format!("Failed to create request: {}", e)))
    }
}

#[async_trait::async_trait]
impl Provider for OpenAiCompatibleProvider {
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

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        let response = self
            .api_client
            .response_get("models")
            .await
            .map_err(|e| ProviderError::RequestFailed(e.to_string()))?;
        let json = handle_response_openai_compat(response).await?;

        if let Some(err_obj) = json.get("error") {
            let msg = err_obj
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            return Err(ProviderError::Authentication(msg.to_string()));
        }

        let arr = json.get("data").and_then(|v| v.as_array()).ok_or_else(|| {
            ProviderError::RequestFailed("Missing 'data' array in models response".to_string())
        })?;
        let mut models: Vec<String> = arr
            .iter()
            .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(str::to_string))
            .collect();
        models.sort();
        Ok(models)
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let payload = self.build_request(
            model_config,
            system,
            messages,
            tools,
            self.supports_streaming,
        )?;
        self.stream_payload(model_config, payload).await
    }
}

// Re-exported from the dedicated `http_status` module — these helpers are
// format-agnostic and used across all provider families.
pub use super::http_status::{
    extract_request_id, handle_response, handle_status, map_http_error_to_provider_error,
    parse_request_id_suffix, request_id_message_suffix, sanitize_url,
};

// Legacy alias kept for callers that haven't migrated their import path yet.
pub use super::http_status::handle_response as handle_response_openai_compat;

/// Errors raised after a 200 (SSE error frames, malformed bodies) bypass `handle_status`, so the
/// header id has to be folded in by the caller that still holds it.
pub(crate) fn annotate_request_id(
    mut error: ProviderError,
    request_id: Option<&str>,
) -> ProviderError {
    if let (Some(details), Some(id)) = (error.details_mut(), request_id) {
        if parse_request_id_suffix(details).is_none() {
            details.push_str(&request_id_message_suffix(Some(id)));
        }
    }
    error
}

pub fn stream_openai_compat(
    response: Response,
    log: Option<Box<dyn RequestLogHandle>>,
) -> Result<MessageStream, ProviderError> {
    stream_chat_completions(response, log, None)
}

/// Like [`stream_openai_compat`], but fails the stream once `idle_timeout` passes without an SSE
/// line that carries data. Gateways can keep a wedged upstream connection warm with comment
/// frames (`: ping`), which reset the HTTP read timeout forever.
pub fn stream_openai_compat_with_idle_timeout(
    response: Response,
    log: Option<Box<dyn RequestLogHandle>>,
    idle_timeout: Duration,
) -> Result<MessageStream, ProviderError> {
    stream_chat_completions(response, log, Some(idle_timeout))
}

fn stream_chat_completions(
    response: Response,
    mut log: Option<Box<dyn RequestLogHandle>>,
    idle_timeout: Option<Duration>,
) -> Result<MessageStream, ProviderError> {
    let request_id = extract_request_id(response.headers());
    let stream = response.bytes_stream().map_err(std::io::Error::other);

    Ok(Box::pin(try_stream! {
        let stream_reader = StreamReader::new(stream);
        let framed = FramedRead::new(stream_reader, LinesCodec::new())
            .map_err(Error::from);
        let lines: BoxStream<'static, Result<String, Error>> = match idle_timeout {
            Some(idle_timeout) => Box::pin(with_sse_idle_timeout(framed, idle_timeout)),
            None => Box::pin(framed),
        };

        let message_stream = response_to_streaming_message(lines);
        pin!(message_stream);
        while let Some(message) = message_stream.next().await {
            let (message, mut usage) = message.map_err(|e|
                annotate_request_id(
                    e.downcast::<ProviderError>()
                        .unwrap_or_else(ProviderError::stream_decode_error),
                    request_id.as_deref(),
                )
            )?;
            if let Some(usage) = usage.as_mut() {
                usage.request_id = request_id.clone();
            }
            log.write(&message, usage.as_ref().map(|f| f.usage).as_ref())?;
            yield (message, usage);
        }
    }))
}

fn is_sse_keepalive(line: &str) -> bool {
    line.is_empty() || line.starts_with(':')
}

/// Time to first line stays governed by the request timeout; the idle deadline starts with the
/// first line and is then pushed back only by lines that are not SSE keepalives.
fn with_sse_idle_timeout(
    lines: impl Stream<Item = Result<String, Error>> + Send + 'static,
    idle_timeout: Duration,
) -> impl Stream<Item = Result<String, Error>> + Send + 'static {
    try_stream! {
        pin!(lines);
        let mut deadline: Option<Instant> = None;
        loop {
            let next = match deadline {
                Some(deadline) => tokio::time::timeout_at(deadline, lines.next())
                    .await
                    .map_err(|_| stream_stalled(idle_timeout))?,
                None => lines.next().await,
            };
            let Some(line) = next else { break };
            let line = line?;
            if deadline.is_none() || !is_sse_keepalive(&line) {
                deadline = Some(Instant::now() + idle_timeout);
            }
            yield line;
        }
    }
}

fn stream_stalled(idle_timeout: Duration) -> Error {
    ProviderError::NetworkError(format!(
        "Stream stalled: the provider sent only keepalives for {}s",
        idle_timeout.as_secs_f32()
    ))
    .into()
}

pub fn stream_responses_compat(
    response: Response,
    mut log: Option<Box<dyn RequestLogHandle>>,
) -> Result<MessageStream, ProviderError> {
    let request_id = extract_request_id(response.headers());
    let stream = response.bytes_stream().map_err(std::io::Error::other);

    Ok(Box::pin(try_stream! {
        let stream_reader = StreamReader::new(stream);
        let framed = FramedRead::new(stream_reader, LinesCodec::new())
            .map_err(Error::from);

        let message_stream = responses_api_to_streaming_message(framed);
        pin!(message_stream);
        while let Some(message) = message_stream.next().await {
            let (message, mut usage) = message.map_err(|e|
                annotate_request_id(
                    e.downcast::<ProviderError>()
                        .unwrap_or_else(ProviderError::stream_decode_error),
                    request_id.as_deref(),
                )
            )?;
            if let Some(usage) = usage.as_mut() {
                usage.request_id = request_id.clone();
            }
            log.write(&message, usage.as_ref().map(|f| f.usage).as_ref())?;
            yield (message, usage);
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelConfig;
    use serde_json::json;
    use test_case::test_case;

    #[test]
    fn stream_errors_carry_request_id_once() {
        let error = annotate_request_id(
            ProviderError::ServerError("boom".to_string()),
            Some("req_stream"),
        );
        assert_eq!(
            parse_request_id_suffix(&error.to_string()).as_deref(),
            Some("req_stream")
        );
        let again = annotate_request_id(error, Some("req_other"));
        assert!(!again.to_string().contains("req_other"));
    }

    const CONTENT_CHUNK: &str =
        "data: {\"id\":\"c\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"index\":0}]}\n\n";
    const FINISH_CHUNK: &str =
        "data: {\"id\":\"c\",\"choices\":[{\"delta\":{},\"index\":0,\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

    /// Serves one SSE response over real TCP: a content chunk, `pings` keepalive comments spaced
    /// `ping_gap` apart, then either the terminal chunks or more keepalives forever.
    async fn spawn_keepalive_server(
        pings: usize,
        ping_gap: Duration,
        finishes: bool,
    ) -> std::net::SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn write_chunk(
            socket: &mut tokio::net::TcpStream,
            body: &str,
        ) -> std::io::Result<()> {
            let framed = format!("{:x}\r\n{body}\r\n", body.len());
            socket.write_all(framed.as_bytes()).await?;
            socket.flush().await
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request).await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .await
                .unwrap();
            write_chunk(&mut socket, CONTENT_CHUNK).await.unwrap();
            let mut sent = 0;
            while !finishes || sent < pings {
                tokio::time::sleep(ping_gap).await;
                if write_chunk(&mut socket, ": ping\n\n").await.is_err() {
                    return;
                }
                sent += 1;
            }
            write_chunk(&mut socket, FINISH_CHUNK).await.unwrap();
            let _ = socket.write_all(b"0\r\n\r\n").await;
        });
        addr
    }

    async fn drain(mut stream: MessageStream) -> Result<usize, ProviderError> {
        let mut items = 0;
        while let Some(item) = futures::StreamExt::next(&mut stream).await {
            item?;
            items += 1;
        }
        Ok(items)
    }

    #[tokio::test]
    async fn keepalive_masked_stall_fails_the_stream() {
        let addr = spawn_keepalive_server(0, Duration::from_millis(50), false).await;
        let response = reqwest::get(format!("http://{addr}/")).await.unwrap();
        let stream =
            stream_openai_compat_with_idle_timeout(response, None, Duration::from_millis(400))
                .unwrap();

        let error = tokio::time::timeout(Duration::from_secs(10), drain(stream))
            .await
            .expect("keepalive comments must not postpone the idle deadline")
            .expect_err("a stalled stream is not a completed turn");
        assert!(
            matches!(&error, ProviderError::NetworkError(msg) if msg.contains("Stream stalled")),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn keepalives_within_the_idle_window_do_not_fail_the_stream() {
        let addr = spawn_keepalive_server(4, Duration::from_millis(50), true).await;
        let response = reqwest::get(format!("http://{addr}/")).await.unwrap();
        let stream =
            stream_openai_compat_with_idle_timeout(response, None, Duration::from_secs(5)).unwrap();

        assert!(drain(stream).await.unwrap() > 0);
    }

    #[tokio::test]
    async fn stream_without_idle_timeout_ignores_keepalive_gaps() {
        let addr = spawn_keepalive_server(8, Duration::from_millis(50), true).await;
        let response = reqwest::get(format!("http://{addr}/")).await.unwrap();
        let stream = stream_openai_compat(response, None).unwrap();

        assert!(drain(stream).await.unwrap() > 0);
    }

    #[tokio::test]
    async fn streaming_usage_carries_request_id() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let body = concat!(
            "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"index\":0}]}\n\n",
            "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{},\"index\":0,\"finish_reason\":\"stop\"}],",
            "\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":2,\"total_tokens\":3}}\n\n",
            "data: [DONE]\n\n",
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-request-id", "req_stream")
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;

        let response = reqwest::Client::new()
            .get(server.uri())
            .send()
            .await
            .unwrap();
        let mut stream = stream_openai_compat(response, None).unwrap();

        let mut seen = false;
        while let Some(item) = futures::StreamExt::next(&mut stream).await {
            if let (_, Some(usage)) = item.unwrap() {
                seen |= usage.request_id.as_deref() == Some("req_stream");
            }
        }
        assert!(seen, "expected request id on streamed usage");
    }

    #[test_case(
        StatusCode::PAYMENT_REQUIRED,
        Some(json!({"error": {"message": "Insufficient credits to complete this request"}})),
        "CreditsExhausted"
        ; "402 with payload"
    )]
    #[test_case(
        StatusCode::PAYMENT_REQUIRED,
        None,
        "CreditsExhausted"
        ; "402 without payload"
    )]
    #[test_case(
        StatusCode::TOO_MANY_REQUESTS,
        Some(json!({"error": {"message": "Rate limit exceeded"}})),
        "RateLimitExceeded"
        ; "429 rate limit"
    )]
    #[test_case(
        StatusCode::UNAUTHORIZED,
        None,
        "Authentication"
        ; "401 unauthorized"
    )]
    #[test_case(
        StatusCode::BAD_REQUEST,
        Some(json!({"error": {"message": "This request exceeds the maximum context length"}})),
        "ContextLengthExceeded"
        ; "400 context length"
    )]
    #[test_case(
        StatusCode::INTERNAL_SERVER_ERROR,
        None,
        "ServerError"
        ; "500 server error"
    )]
    #[test_case(
        StatusCode::NOT_FOUND,
        None,
        "RequestFailed"
        ; "404 not found"
    )]
    #[test_case(
        StatusCode::NOT_FOUND,
        Some(json!({"error": {"message": "model not available"}})),
        "RequestFailed"
        ; "404 with error payload"
    )]
    fn http_status_maps_to_expected_error(
        status: StatusCode,
        payload: Option<Value>,
        expected_variant: &str,
    ) {
        let err = map_http_error_to_provider_error(status, payload, "http://test/endpoint");
        let actual = err.telemetry_type();
        let expected_telemetry = match expected_variant {
            "CreditsExhausted" => "credits_exhausted",
            "RateLimitExceeded" => "rate_limit",
            "Authentication" => "auth",
            "ContextLengthExceeded" => "context_length",
            "ServerError" => "server",
            "RequestFailed" => "request",
            other => panic!("Unknown variant: {other}"),
        };
        assert_eq!(
            actual, expected_telemetry,
            "Expected {expected_variant}, got error: {err:?}"
        );
    }

    #[test]
    fn build_request_respects_non_streaming_mode() {
        let provider = OpenAiCompatibleProvider::new(
            "test".to_string(),
            ApiClient::new_with_tls(
                "http://localhost".to_string(),
                super::super::api_client::AuthMethod::NoAuth,
                None,
            )
            .unwrap(),
            String::new(),
        )
        .with_supports_streaming(false);

        let model = ModelConfig::new("test-model");
        let payload = provider
            .build_request(&model, "", &[], &[], provider.supports_streaming)
            .unwrap();

        assert_eq!(payload.get("stream"), None);
        assert_eq!(payload.get("stream_options"), None);
    }

    #[tokio::test]
    async fn nonstreaming_completion_accepts_legitimate_response() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "message": {"role": "assistant", "content": "hello"}
                }]
            })))
            .mount(&server)
            .await;

        let provider = OpenAiCompatibleProvider::new(
            "test".to_string(),
            ApiClient::new_with_tls(server.uri(), crate::api_client::AuthMethod::NoAuth, None)
                .unwrap(),
            String::new(),
        )
        .with_supports_streaming(false);

        let _stream = provider
            .stream(&ModelConfig::new("test-model"), "", &[], &[])
            .await
            .expect("legitimate non-streaming response should be accepted");
    }

    #[test_case(wiremock::ResponseTemplate::new(200).set_body_string("not json") ; "malformed body")]
    #[test_case(wiremock::ResponseTemplate::new(200).set_body_json(json!({"choices": []})) ; "invalid completion")]
    #[tokio::test]
    async fn nonstreaming_decode_errors_carry_request_id(template: wiremock::ResponseTemplate) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(template.insert_header("x-request-id", "req_nonstream"))
            .mount(&server)
            .await;

        let provider = OpenAiCompatibleProvider::new(
            "test".to_string(),
            ApiClient::new_with_tls(server.uri(), crate::api_client::AuthMethod::NoAuth, None)
                .unwrap(),
            String::new(),
        )
        .with_supports_streaming(false);

        let Err(err) = provider
            .stream(&ModelConfig::new("test-model"), "", &[], &[])
            .await
        else {
            panic!("expected a decode error");
        };
        assert_eq!(
            parse_request_id_suffix(&err.to_string()).as_deref(),
            Some("req_nonstream")
        );
    }

    #[tokio::test]
    async fn nonstreaming_completion_rejects_oversized_response_body() {
        use crate::http_status::MAX_PROVIDER_JSON_RESPONSE_BYTES;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "a".repeat(MAX_PROVIDER_JSON_RESPONSE_BYTES + 1)
                    }
                }]
            })))
            .mount(&server)
            .await;

        let provider = OpenAiCompatibleProvider::new(
            "test".to_string(),
            ApiClient::new_with_tls(server.uri(), crate::api_client::AuthMethod::NoAuth, None)
                .unwrap(),
            String::new(),
        )
        .with_supports_streaming(false);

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
}
