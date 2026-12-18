//! Gemini Live Duplex 1 over the v1beta Live Interactions API.
//!
//! WebSocket sessions send silence when microphone data is unavailable. Silence
//! is billed as active time; close the session when the conversation ends.

use crate::api_client::TlsConfig;
use crate::live::{
    LiveEvents, LivePcmFormat, LiveProtocol, LiveSession, LiveSessionEvent, LiveTransport,
    LiveWebSocketRequest,
};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{broadcast::error::RecvError, mpsc, watch},
    time::{interval, MissedTickBehavior},
};

pub const GEMINI_LIVE_DUPLEX_MODEL: &str = "gemini-live-duplex-1";
pub const DEFAULT_GEMINI_LIVE_WEBSOCKET_URL: &str =
    "wss://generativelanguage.googleapis.com/v1beta/interactions/live";
pub const GEMINI_LIVE_INPUT: LivePcmFormat = LivePcmFormat {
    sample_rate_hz: 16_000,
    channels: 1,
};
pub const GEMINI_LIVE_OUTPUT: LivePcmFormat = LivePcmFormat {
    sample_rate_hz: 24_000,
    channels: 1,
};
pub const GEMINI_FRAME_MS: u64 = 100;
pub const GEMINI_FRAME_BYTES: usize = GEMINI_LIVE_INPUT.sample_rate_hz as usize
    * GEMINI_LIVE_INPUT.channels as usize
    * size_of::<i16>()
    * GEMINI_FRAME_MS as usize
    / 1000;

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
            "generation_config": {"audio_config": {"input_stream": format!("audio/pcm;rate={}", GEMINI_LIVE_INPUT.sample_rate_hz)}},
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
    tls_config: Option<TlsConfig>,
}

impl GeminiLiveClient {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            endpoint: DEFAULT_GEMINI_LIVE_WEBSOCKET_URL.into(),
            tls_config: None,
        }
    }

    pub fn from_env() -> Result<Self> {
        let key = std::env::var("GEMINI_API_KEY")
            .or_else(|_| std::env::var("GOOGLE_API_KEY"))
            .context("set GEMINI_API_KEY or GOOGLE_API_KEY")?;
        ensure!(!key.trim().is_empty(), "Gemini API key is empty");
        Ok(Self::new(key))
    }

    pub fn with_tls_config(mut self, config: TlsConfig) -> Self {
        self.tls_config = Some(config);
        self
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
    pub async fn connect(mut self) -> Result<ConnectedGeminiLiveSession> {
        let id = match &self.start {
            Start::Connect(id) => Some(id.clone()),
            Start::Create(_) => None,
        };
        let tls = self.client.tls_config.take();
        let transport =
            crate::live_transport_websocket::WebSocketLiveTransport::connect_with_tls_config(
                self.request()?,
                tls.as_ref(),
            )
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

    fn terminal_error(&self, event: &Self::Event) -> Option<anyhow::Error> {
        match event {
            GeminiLiveEvent::Error { error } => Some(anyhow::anyhow!("Gemini Live error: {error}")),
            GeminiLiveEvent::Status { status, .. }
                if matches!(status.as_str(), "failed" | "incomplete" | "budget_exceeded") =>
            {
                Some(anyhow::anyhow!("Gemini Live status: {status}"))
            }
            _ => None,
        }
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
    pub events: LiveEvents<GeminiLiveEvent>,
    pub sender: GeminiLiveSender,
}

impl ConnectedGeminiLiveSession {
    /// The transport must already have sent the connector's initial message.
    /// Pass the original interaction ID only when reattaching.
    pub async fn start(
        transport: Arc<dyn LiveTransport>,
        existing_id: Option<String>,
    ) -> Result<Self> {
        let (session, incoming) = LiveSession::connect(Arc::new(GeminiLiveProtocol), transport);
        let mut events = LiveEvents::new(incoming);
        let interaction_id = events
            .ready("Gemini Live", |event| {
                if let Some(error) = GeminiLiveProtocol.terminal_error(event) {
                    return Err(error);
                }
                match event {
                    GeminiLiveEvent::Created { interaction_id } => {
                        ensure!(
                            existing_id.is_none() && !interaction_id.trim().is_empty(),
                            "unexpected Gemini interaction ID"
                        );
                        Ok(Some(interaction_id.clone()))
                    }
                    GeminiLiveEvent::Connected => Ok(Some(
                        existing_id
                            .clone()
                            .context("missing Gemini interaction ID")?,
                    )),
                    GeminiLiveEvent::Completed { .. } | GeminiLiveEvent::Cancelled { .. } => {
                        bail!("Gemini interaction ended during startup")
                    }
                    _ => Ok(None),
                }
            })
            .await?;
        let (audio, frames) = mpsc::channel(2);
        let (closing, shutdown) = watch::channel(false);
        tokio::spawn(write_audio(session.clone(), frames, shutdown));
        Ok(Self {
            interaction_id,
            events,
            sender: GeminiLiveSender {
                session,
                audio,
                closing,
            },
        })
    }

    pub async fn recv(&mut self) -> Result<GeminiLiveSessionEvent, RecvError> {
        self.events.recv().await
    }

    pub async fn send(&self, command: GeminiLiveCommand) -> Result<()> {
        self.sender.send(command).await
    }

    pub async fn close(&self) -> Result<()> {
        self.sender.close().await
    }
}

// Only the writer may complete the interaction. Closing the receiver rejects
// new frames but preserves accepted frames, including outstanding permits.
async fn write_audio(
    session: LiveSession<GeminiLiveProtocol>,
    mut frames: mpsc::Receiver<Vec<u8>>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut clock = interval(Duration::from_millis(GEMINI_FRAME_MS));
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() { return; }
                break;
            }
            _ = clock.tick() => {
                let data = match frames.try_recv() {
                    Ok(frame) => frame,
                    Err(mpsc::error::TryRecvError::Empty) => vec![0; GEMINI_FRAME_BYTES],
                    Err(mpsc::error::TryRecvError::Disconnected) => return,
                };
                if session.send(GeminiLiveCommand::AppendAudio(data)).await.is_err() { return; }
            }
        }
    }
    frames.close();
    while let Some(frame) = frames.recv().await {
        clock.tick().await;
        if session
            .send(GeminiLiveCommand::AppendAudio(frame))
            .await
            .is_err()
        {
            return;
        }
    }
    // All close callers observe the same actor outcome via wait_for_end.
    let _ = session.close().await;
}

#[derive(Clone)]
pub struct GeminiLiveSender {
    session: LiveSession<GeminiLiveProtocol>,
    audio: mpsc::Sender<Vec<u8>>,
    closing: watch::Sender<bool>,
}

impl GeminiLiveSender {
    /// Queue 100 ms (3200 bytes) of microphone PCM per append. Missing frames
    /// are replaced with silence, including while waiting for tool results.
    pub async fn send(&self, command: GeminiLiveCommand) -> Result<()> {
        if matches!(command, GeminiLiveCommand::Complete) {
            return self.close().await;
        }
        ensure!(!*self.closing.borrow(), "Gemini Live session is closing");
        if let GeminiLiveCommand::AppendAudio(data) = command {
            ensure!(
                data.len() == GEMINI_FRAME_BYTES,
                "expected {GEMINI_FRAME_BYTES} bytes of PCM16"
            );
            let permit = self
                .audio
                .reserve()
                .await
                .context("Gemini audio stream closed")?;
            let closing = self.closing.borrow();
            ensure!(
                !*closing && self.session.end_reason().is_none(),
                "Gemini audio stream closed"
            );
            permit.send(data);
            Ok(())
        } else {
            self.session.send(command).await
        }
    }

    /// Drain accepted microphone frames before requesting completion. Safe to
    /// call concurrently or cancel while another caller waits for the result.
    pub async fn close(&self) -> Result<()> {
        self.closing.send_replace(true);
        self.session.wait_for_end().await
    }
}
