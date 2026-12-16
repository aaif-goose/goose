//! Gemini Live Duplex 1 over the v1beta Live Interactions API.
//!
//! WebSocket sessions send silence when microphone data is unavailable. Silence
//! is billed as active time; close the session when the conversation ends.

use crate::live::{
    LiveProtocol, LiveSession, LiveSessionEvent, LiveTransport, LiveWebSocketRequest,
};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{broadcast, mpsc},
    time::{interval, timeout, MissedTickBehavior},
};

pub const GEMINI_LIVE_DUPLEX_MODEL: &str = "gemini-live-duplex-1";
pub const DEFAULT_GEMINI_LIVE_WEBSOCKET_URL: &str =
    "wss://generativelanguage.googleapis.com/v1beta/interactions/live";
const FRAME_MS: u64 = 100;
const FRAME_BYTES: usize = 16 * 2 * FRAME_MS as usize;

#[derive(Debug, Clone, Default)]
pub struct GeminiLiveSessionConfig {
    pub instructions: String,
    pub voice: Option<String>,
    /// Live Interactions function declarations or Google Search.
    pub tools: Vec<Value>,
    /// Prior conversation, seeded silently. Duplex has no mid-session text turns.
    pub input: Vec<Value>,
}

impl GeminiLiveSessionConfig {
    fn create(self) -> Value {
        let mut event = json!({
            "event_type": "interaction.create", "model": GEMINI_LIVE_DUPLEX_MODEL, "store": false,
            "generation_config": {"audio_config": {"input_stream": "audio/pcm;rate=16000"}},
        });
        if !self.instructions.is_empty() {
            event["system_instruction"] = self.instructions.into();
        }
        if let Some(voice) = self.voice {
            event["generation_config"]["speech_config"] = json!([{"voice": voice}]);
        }
        if !self.tools.is_empty() {
            event["tools"] = self.tools.into();
        }
        if !self.input.is_empty() {
            event["input"] = self.input.into();
            event["input_mode"] = "silent".into();
        }
        event
    }
}

#[derive(Clone)]
pub struct GeminiLiveClient {
    api_key: String,
    endpoint: String,
}

impl GeminiLiveClient {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            endpoint: DEFAULT_GEMINI_LIVE_WEBSOCKET_URL.into(),
        }
    }

    pub fn from_env() -> Result<Self> {
        let key = std::env::var("GEMINI_API_KEY")
            .or_else(|_| std::env::var("GOOGLE_API_KEY"))
            .context("set GEMINI_API_KEY or GOOGLE_API_KEY")?;
        ensure!(!key.trim().is_empty(), "Gemini API key is empty");
        Ok(Self::new(key))
    }

    pub fn with_websocket_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    pub fn websocket(&self, config: GeminiLiveSessionConfig) -> GeminiLiveWebSocketConnector {
        GeminiLiveWebSocketConnector {
            client: self.clone(),
            start: Start::Create(config),
        }
    }

    /// Attach after a server-requested reconnect, without starting a new conversation.
    pub fn existing_session(&self, id: impl Into<String>) -> GeminiLiveWebSocketConnector {
        GeminiLiveWebSocketConnector {
            client: self.clone(),
            start: Start::Connect(id.into()),
        }
    }
}

enum Start {
    Create(GeminiLiveSessionConfig),
    Connect(String),
}

pub struct GeminiLiveWebSocketConnector {
    client: GeminiLiveClient,
    start: Start,
}

impl GeminiLiveWebSocketConnector {
    pub fn request(self) -> Result<LiveWebSocketRequest> {
        ensure!(
            !self.client.api_key.trim().is_empty(),
            "Gemini API key is empty"
        );
        let message = match self.start {
            Start::Create(config) => config.create(),
            Start::Connect(id) => {
                ensure!(!id.trim().is_empty(), "Gemini interaction ID is empty");
                json!({"event_type":"interaction.connect", "id":id})
            }
        };
        Ok(LiveWebSocketRequest {
            endpoint: self.client.endpoint,
            headers: vec![("x-goog-api-key".into(), self.client.api_key)],
            initial_messages: vec![message],
        })
    }

    #[cfg(feature = "live-websocket")]
    pub async fn connect(self) -> Result<ConnectedGeminiLiveSession> {
        let id = match &self.start {
            Start::Connect(id) => Some(id.clone()),
            Start::Create(_) => None,
        };
        let transport =
            crate::live_transport_websocket::WebSocketLiveTransport::connect(self.request()?)
                .await?;
        ConnectedGeminiLiveSession::start(Arc::new(transport), id).await
    }
}

pub enum GeminiLiveCommand {
    /// Signed little-endian 16 kHz mono PCM.
    AppendAudio(Vec<u8>),
    /// Send at most one JPEG per second.
    AppendVideo(Vec<u8>),
    FunctionResult {
        call_id: String,
        name: String,
        result: Value,
        is_error: bool,
    },
    Complete,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "event_type")]
pub enum GeminiLiveEvent {
    #[serde(rename = "interaction.created")]
    Created { interaction_id: String },
    #[serde(rename = "interaction.connected")]
    Connected,
    #[serde(rename = "interaction.requires_reconnection")]
    RequiresReconnection,
    #[serde(rename = "interaction.status_update")]
    Status {
        status: String,
        usage: Option<Value>,
    },
    #[serde(rename = "interaction.completed")]
    Completed { usage: Option<Value> },
    #[serde(rename = "interaction.cancelled")]
    Cancelled { usage: Option<Value> },
    #[serde(rename = "output.audio.start")]
    AudioStart {
        stream_id: Option<String>,
        mime_type: Option<String>,
    },
    /// Signed little-endian 24 kHz mono PCM.
    #[serde(rename = "output.audio.append")]
    Audio {
        stream_id: Option<String>,
        #[serde(deserialize_with = "decode_audio")]
        data: Vec<u8>,
    },
    #[serde(rename = "output.audio.stop")]
    AudioStop { stream_id: Option<String> },
    #[serde(rename = "output.transcript.start")]
    TranscriptStart {
        transcript_id: String,
        source: String,
    },
    #[serde(rename = "output.transcript.delta")]
    TranscriptDelta {
        transcript_id: String,
        text: String,
        transcription_type: Option<String>,
    },
    #[serde(rename = "output.transcript.stop")]
    TranscriptStop { transcript_id: String },
    #[serde(rename = "function_call")]
    FunctionCall {
        call_id: String,
        name: String,
        #[serde(default)]
        arguments: Value,
    },
    #[serde(rename = "error")]
    Error { error: Value },
    #[serde(other)]
    Other,
}

fn decode_audio<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    BASE64
        .decode(String::deserialize(d)?)
        .map_err(serde::de::Error::custom)
}

pub struct GeminiLiveProtocol;

impl LiveProtocol for GeminiLiveProtocol {
    type Command = GeminiLiveCommand;
    type Event = GeminiLiveEvent;

    fn encode(&self, command: Self::Command) -> Result<Value> {
        Ok(match command {
            GeminiLiveCommand::AppendAudio(data) => {
                ensure!(
                    !data.is_empty() && data.len().is_multiple_of(2),
                    "expected PCM16 samples"
                );
                json!({"event_type":"input.audio.append", "data": BASE64.encode(data)})
            }
            GeminiLiveCommand::AppendVideo(data) => {
                ensure!(!data.is_empty(), "empty JPEG frame");
                json!({"event_type":"input.video.append", "mime_type":"image/jpeg", "data":BASE64.encode(data)})
            }
            GeminiLiveCommand::FunctionResult {
                call_id,
                name,
                result,
                is_error,
            } => json!({
                "event_type":"function_result", "call_id":call_id, "name":name, "result":result, "is_error":is_error
            }),
            GeminiLiveCommand::Complete => json!({"event_type":"interaction.complete"}),
        })
    }

    fn decode(&self, message: Value) -> Result<Self::Event> {
        Ok(serde_json::from_value(message)?)
    }

    fn close_command(&self) -> Option<Self::Command> {
        Some(GeminiLiveCommand::Complete)
    }

    fn is_close_acknowledgement(&self, event: &Self::Event) -> bool {
        matches!(
            event,
            GeminiLiveEvent::Completed { .. } | GeminiLiveEvent::Cancelled { .. }
        )
    }
}

pub type GeminiLiveSessionEvent = LiveSessionEvent<GeminiLiveEvent>;

pub struct ConnectedGeminiLiveSession {
    pub interaction_id: String,
    pub events: broadcast::Receiver<GeminiLiveSessionEvent>,
    pub sender: GeminiLiveSender,
}

impl ConnectedGeminiLiveSession {
    /// The transport must already have sent the connector's initial message.
    /// Pass the original interaction ID only when reattaching.
    pub async fn start(
        transport: Arc<dyn LiveTransport>,
        existing_id: Option<String>,
    ) -> Result<Self> {
        let (session, mut events) = LiveSession::connect(Arc::new(GeminiLiveProtocol), transport);
        let first = timeout(Duration::from_secs(10), events.recv())
            .await
            .context("Gemini Live startup timed out")??;
        let interaction_id = match first {
            LiveSessionEvent::Message(GeminiLiveEvent::Created { interaction_id })
                if existing_id.is_none() && !interaction_id.is_empty() =>
            {
                interaction_id
            }
            LiveSessionEvent::Message(GeminiLiveEvent::Connected) => {
                existing_id.context("missing Gemini interaction ID")?
            }
            LiveSessionEvent::Message(GeminiLiveEvent::Error { error }) => {
                bail!("Gemini Live startup failed: {error}")
            }
            LiveSessionEvent::Ended { reason, error } => {
                bail!("Gemini Live ended during startup: {reason:?} {error:?}")
            }
            _ => bail!("expected Gemini Live startup acknowledgement"),
        };
        let (audio, mut frames) = mpsc::channel(2);
        let writer = session.clone();
        tokio::spawn(async move {
            let mut clock = interval(Duration::from_millis(FRAME_MS));
            clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                clock.tick().await;
                let data = match frames.try_recv() {
                    Ok(frame) => frame,
                    Err(mpsc::error::TryRecvError::Empty) => vec![0; FRAME_BYTES],
                    Err(mpsc::error::TryRecvError::Disconnected) => break,
                };
                if writer
                    .send(GeminiLiveCommand::AppendAudio(data))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            interaction_id,
            events,
            sender: GeminiLiveSender { session, audio },
        })
    }
}

#[derive(Clone)]
pub struct GeminiLiveSender {
    session: LiveSession<GeminiLiveProtocol>,
    audio: mpsc::Sender<Vec<u8>>,
}

impl GeminiLiveSender {
    /// Queue 100 ms (3200 bytes) of microphone PCM per append. Missing frames
    /// are replaced with silence, including while waiting for tool results.
    pub async fn send(&self, command: GeminiLiveCommand) -> Result<()> {
        match command {
            GeminiLiveCommand::AppendAudio(data) => {
                ensure!(
                    data.len() == FRAME_BYTES,
                    "expected {FRAME_BYTES} bytes of PCM16"
                );
                ensure!(
                    self.session.end_reason().is_none(),
                    "Gemini Live session ended"
                );
                self.audio
                    .send(data)
                    .await
                    .context("Gemini audio stream closed")
            }
            GeminiLiveCommand::Complete => self.close().await,
            other => self.session.send(other).await,
        }
    }

    pub async fn close(&self) -> Result<()> {
        self.session.close().await
    }
}
