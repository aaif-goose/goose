use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::Engine;
use futures::StreamExt;
use goose::agents::platform_extensions::developer::image::{ImageReadParams, ImageTool};
use goose::agents::{
    AgentEvent, GoosePlatform, SessionConfig, StateMachineServices, StateMachineServicesConfig,
};
use goose::config::permission::PermissionManager;
use goose::config::GooseMode;
use goose::conversation::message::{Message, MessageContent};
use goose::session::session_manager::SessionType;
use goose::session::SessionManager;
use oi_kit_providers::api_client::{ApiClient, AuthMethod};
use oi_kit_providers::base::ModelInfo;
use oi_kit_providers::model::ModelConfig;
use oi_kit_providers::openai::OpenAiProviderBuilder;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use serde_json::{json, Value};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const MAX_ENCODED_IMAGE_BYTES: usize = 512 * 1024;

fn noisy_png(width: u32, height: u32) -> Vec<u8> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let image = image::RgbImage::from_fn(width, height, |_, _| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let bytes = state.to_le_bytes();
        image::Rgb([bytes[0], bytes[1], bytes[2]])
    });
    let mut buffer = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut buffer, image::ImageFormat::Png)
        .unwrap();
    buffer.into_inner()
}

fn oversized_png_base64() -> String {
    let data = base64::prelude::BASE64_STANDARD.encode(noisy_png(1200, 900));
    assert!(data.len() > MAX_ENCODED_IMAGE_BYTES);
    data
}

fn scan_images(value: &Value, max_len: &mut usize, count: &mut usize) {
    match value {
        Value::String(text) => {
            if let Some((_, payload)) = text.split_once(";base64,") {
                *max_len = (*max_len).max(payload.len());
                *count += 1;
            }
        }
        Value::Array(items) => items
            .iter()
            .for_each(|item| scan_images(item, max_len, count)),
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("base64") {
                if let Some(data) = map.get("data").and_then(Value::as_str) {
                    *max_len = (*max_len).max(data.len());
                    *count += 1;
                }
            }
            map.values()
                .for_each(|value| scan_images(value, max_len, count));
        }
        _ => {}
    }
}

/// Returns (largest base64 image payload, number of images) in a request body.
fn body_images(body: &Value) -> (usize, usize) {
    let mut max_len = 0;
    let mut count = 0;
    scan_images(body, &mut max_len, &mut count);
    (max_len, count)
}

struct MockProvider {
    server: MockServer,
    observed: Arc<Mutex<Vec<(usize, usize)>>>,
}

impl MockProvider {
    /// Fake OpenAI-compatible provider that rejects any image over the cap with
    /// a 400, the same way a real provider rejects an oversized image.
    async fn start() -> Self {
        let server = MockServer::start().await;
        let observed = Arc::new(Mutex::new(Vec::new()));
        let recorder = observed.clone();
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
                    return ResponseTemplate::new(400);
                };
                if !body.get("messages").is_some_and(Value::is_array) {
                    return ResponseTemplate::new(400);
                }
                let (max_len, count) = body_images(&body);
                recorder.lock().unwrap().push((max_len, count));
                if max_len > MAX_ENCODED_IMAGE_BYTES {
                    ResponseTemplate::new(400).set_body_json(json!({
                        "error": {
                            "message": format!("image payload of {max_len} bytes exceeds the {MAX_ENCODED_IMAGE_BYTES} byte limit"),
                            "type": "invalid_request_error",
                            "code": "image_too_large"
                        }
                    }))
                } else {
                    ResponseTemplate::new(200).set_body_json(json!({
                        "id": "chatcmpl-1",
                        "object": "chat.completion",
                        "created": 0,
                        "model": "gpt-4o",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "seen"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
                    }))
                }
            })
            .mount(&server)
            .await;
        Self { server, observed }
    }

    fn provider(&self) -> Arc<dyn goose::providers::base::Provider> {
        let client = ApiClient::new_with_tls(self.server.uri(), AuthMethod::NoAuth, None)
            .unwrap()
            .with_loopback_http_only()
            .unwrap();
        Arc::new(
            OpenAiProviderBuilder::new(client)
                .name("image-cap-mock")
                .base_path("v1/chat/completions")
                .custom_models(Some(vec![
                    ModelInfo::new("gpt-4o").with_vision_support(true)
                ]))
                .dynamic_models(Some(false))
                .supports_streaming(false)
                .build(),
        )
    }

    fn observed(&self) -> Vec<(usize, usize)> {
        self.observed.lock().unwrap().clone()
    }
}

struct SessionHarness {
    services: Arc<StateMachineServices>,
    session_manager: Arc<SessionManager>,
    session_id: String,
    _temp: tempfile::TempDir,
}

async fn harness(mock: &MockProvider) -> SessionHarness {
    let temp = tempfile::tempdir().unwrap();
    let session_manager = Arc::new(SessionManager::new(temp.path().join("data")));
    let services = StateMachineServices::with_config(StateMachineServicesConfig::new(
        session_manager.clone(),
        Arc::new(PermissionManager::new(temp.path().join("config"))),
        None,
        true,
        GoosePlatform::GooseCli,
    ));
    let session = session_manager
        .create_session(
            PathBuf::from("."),
            "image-size-cap".to_string(),
            SessionType::Hidden,
            GooseMode::Auto,
        )
        .await
        .unwrap();
    services
        .update_provider(
            mock.provider(),
            ModelConfig::new("gpt-4o").with_vision_support(true),
            &session.id,
        )
        .await
        .unwrap();
    SessionHarness {
        services,
        session_manager,
        session_id: session.id,
        _temp: temp,
    }
}

impl SessionHarness {
    async fn add_history_message(&self, mut message: Message, timestamp: i64) {
        message.created = timestamp;
        self.session_manager
            .add_message(&self.session_id, &message)
            .await
            .unwrap();
    }

    async fn add_tool_round(&self, call_id: &str, result: CallToolResult, base_timestamp: i64) {
        self.add_history_message(
            Message::assistant()
                .with_tool_request(call_id, Ok(CallToolRequestParams::new("read_image")))
                .with_generated_id(),
            base_timestamp,
        )
        .await;
        self.add_history_message(
            Message::user()
                .with_tool_response(call_id, Ok(result))
                .with_generated_id(),
            base_timestamp,
        )
        .await;
    }

    async fn reply(&self, text: &str) -> Vec<Message> {
        let reply_stream = self
            .services
            .reply(
                Message::user().with_text(text),
                SessionConfig {
                    id: self.session_id.clone(),
                    schedule_id: None,
                    max_turns: Some(1),
                },
                None,
            )
            .await
            .unwrap();
        tokio::pin!(reply_stream);
        let mut messages = Vec::new();
        while let Some(event) = reply_stream.next().await {
            if let AgentEvent::Message(message) = event.unwrap() {
                messages.push(message);
            }
        }
        messages
    }
}

fn assistant_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| message.role == rmcp::model::Role::Assistant)
        .map(Message::as_concat_text)
        .collect()
}

fn saved_tool_image_data(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .flat_map(|message| &message.content)
        .flat_map(|content| match content {
            MessageContent::ToolResponse(response) => response
                .tool_result
                .as_ref()
                .map(|result| {
                    result
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::Image(image) => Some(image.data.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        })
        .collect()
}

#[tokio::test]
async fn read_image_result_stays_under_cap_on_the_wire_and_later_turns_succeed() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("big.png");
    std::fs::write(&path, noisy_png(1200, 900)).unwrap();

    let tool_result = ImageTool::new()
        .image_read_with_cwd(
            ImageReadParams {
                source: path.to_string_lossy().into_owned(),
                crop: None,
            },
            None,
        )
        .await;
    assert_eq!(tool_result.is_error, Some(false));
    let tool_image = tool_result
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Image(image) => Some(image.clone()),
            _ => None,
        })
        .expect("read_image should return an image");
    assert!(
        tool_image.data.len() <= MAX_ENCODED_IMAGE_BYTES,
        "read_image returned {} encoded bytes",
        tool_image.data.len()
    );

    let mock = MockProvider::start().await;
    let harness = harness(&mock).await;
    let base_ts = chrono::Utc::now().timestamp() - 100;
    harness
        .add_history_message(Message::user().with_text("read the big image"), base_ts)
        .await;
    harness
        .add_tool_round("big-image-1", tool_result, base_ts + 1)
        .await;

    let first = harness.reply("what is in the image?").await;
    assert!(
        assistant_texts(&first)
            .iter()
            .any(|text| text.contains("seen")),
        "first turn should succeed: {first:?}"
    );

    let second = harness.reply("hello again").await;
    assert!(
        assistant_texts(&second)
            .iter()
            .any(|text| text.contains("seen")),
        "later turn should succeed: {second:?}"
    );

    let observed = mock.observed();
    assert_eq!(
        observed.len(),
        2,
        "one provider request per turn: {observed:?}"
    );
    for (max_len, count) in &observed {
        assert!(*count >= 1, "the history image should still be sent");
        assert!(
            *max_len <= MAX_ENCODED_IMAGE_BYTES,
            "wire image payload was {max_len} bytes"
        );
    }
}

#[tokio::test]
async fn oversized_image_already_in_saved_history_is_fitted_and_later_turns_succeed() {
    let big = oversized_png_base64();
    let mock = MockProvider::start().await;
    let harness = harness(&mock).await;
    let base_ts = chrono::Utc::now().timestamp() - 100;
    harness
        .add_history_message(Message::user().with_text("read the big image"), base_ts)
        .await;
    harness
        .add_tool_round(
            "old-image-1",
            CallToolResult::success(vec![
                ContentBlock::text(
                    "Loaded image from big.png (3300000 bytes, image/png, 1200x900).",
                ),
                ContentBlock::image(big.clone(), "image/png"),
            ]),
            base_ts + 1,
        )
        .await;

    let first = harness.reply("what is in the image?").await;
    assert!(
        assistant_texts(&first)
            .iter()
            .any(|text| text.contains("seen")),
        "turn with oversized history image should succeed: {first:?}"
    );
    let second = harness.reply("plain text follow-up").await;
    assert!(
        assistant_texts(&second)
            .iter()
            .any(|text| text.contains("seen")),
        "later text-only turn should succeed: {second:?}"
    );

    let observed = mock.observed();
    assert_eq!(
        observed.len(),
        2,
        "one provider request per turn: {observed:?}"
    );
    assert!(observed[0].1 >= 1, "image should be sent after conversion");
    for (max_len, _) in &observed {
        assert!(
            *max_len <= MAX_ENCODED_IMAGE_BYTES,
            "wire image payload was {max_len} bytes"
        );
    }

    let saved = harness
        .session_manager
        .get_session(&harness.session_id, true)
        .await
        .unwrap()
        .conversation
        .unwrap();
    assert_eq!(
        saved_tool_image_data(saved.messages()),
        vec![big],
        "saved conversation must be preserved"
    );
}

#[tokio::test]
async fn unconvertible_oversized_image_in_history_is_replaced_with_text_and_turn_succeeds() {
    let garbage = "!".repeat(MAX_ENCODED_IMAGE_BYTES + 1);
    let mock = MockProvider::start().await;
    let harness = harness(&mock).await;
    let base_ts = chrono::Utc::now().timestamp() - 100;
    harness
        .add_history_message(
            Message::user()
                .with_text("look at this")
                .with_image(garbage.clone(), "image/png"),
            base_ts,
        )
        .await;

    let reply = harness.reply("hello").await;
    assert!(
        assistant_texts(&reply)
            .iter()
            .any(|text| text.contains("seen")),
        "turn with unconvertible history image should succeed: {reply:?}"
    );

    let observed = mock.observed();
    assert_eq!(observed.len(), 1, "one provider request: {observed:?}");
    assert_eq!(observed[0].1, 0, "unconvertible image should not be sent");
    let requests = mock.server.received_requests().await.unwrap();
    let body_text = requests
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
        .map(|body| body.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        body_text.contains("Image omitted"),
        "request should explain the omitted image: {body_text}"
    );

    let saved = harness
        .session_manager
        .get_session(&harness.session_id, true)
        .await
        .unwrap()
        .conversation
        .unwrap();
    let saved_images: Vec<String> = saved
        .messages()
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|content| match content {
            MessageContent::Image(image) => Some(image.data.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        saved_images,
        vec![garbage],
        "saved conversation must be preserved"
    );
}
