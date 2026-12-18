use rmcp::model::Tool;

use crate::local_inference::model::ModelSettings;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::request_log::RequestLogHandle;

use super::StreamSender;

#[cfg_attr(
    not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            any(target_os = "linux", target_os = "windows"),
            target_arch = "x86_64",
            feature = "cuda"
        )
    )),
    allow(dead_code)
)]
pub(super) struct LocalGenerationRequest<'a> {
    pub model_name: String,
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [Tool],
    pub settings: &'a ModelSettings,
    pub temperature: Option<f32>,
    pub max_tokens: Option<i32>,
    pub context_limit: usize,
    pub model_load_ms: Option<u64>,
    pub message_id: &'a str,
    pub tx: &'a StreamSender,
    pub log: &'a mut Option<Box<dyn RequestLogHandle>>,
}
