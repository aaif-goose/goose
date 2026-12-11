use std::borrow::Cow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use futures::StreamExt;
use oi_kit_agent::inference::{InferenceEffect, InferenceRunner};
use oi_kit_agent::machine::{MachineSession, StateMachine, Step};
use oi_kit_agent::operation::{Emitter, MachineEffect, RunStatus};
use oi_kit_agent::tool::ToolOperation;
use oi_kit_provider_types::base::{MessageStream, Provider};
use oi_kit_provider_types::conversation::message::{Message, MessageContent, MessageMetadata};
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::model::ModelConfig;
use rmcp::handler::server::router::tool::{SyncTool, ToolBase};
use rmcp::model::{CallToolRequestParams, ErrorData, Role};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

const INTRO: &str = "Here is the summary you asked for.\n\n";
const TOTAL_CHUNKS: usize = 4000;

#[derive(Clone)]
struct Session(Conversation);

impl MachineSession for Session {
    fn id(&self) -> &str {
        "repetition-guard-test"
    }

    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.0)
    }
}

enum Effect {
    Message(Box<Message>),
    Usage,
}

impl From<Message> for Effect {
    fn from(message: Message) -> Self {
        Self::Message(Box::new(message))
    }
}

impl MachineEffect for Effect {
    fn ensure_message_ids(&mut self) {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        if let Self::Message(message) = self {
            message.id.get_or_insert_with(|| {
                format!("test-message-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed))
            });
        }
    }
}

impl InferenceEffect for Effect {
    fn record_usage(_usage: ProviderUsage) -> Self {
        Self::Usage
    }
}

/// Counts how many times it runs, so a test can check that a tool was never dispatched.
static WRITES: AtomicUsize = AtomicUsize::new(0);

#[derive(Default, Deserialize, JsonSchema)]
struct WriteInput {}

#[derive(Serialize, JsonSchema)]
struct WriteOutput {}

struct WriteFile;

impl ToolBase for WriteFile {
    type Parameter = WriteInput;
    type Output = WriteOutput;
    type Error = ErrorData;

    fn name() -> Cow<'static, str> {
        "write_file".into()
    }
}

impl SyncTool<Session> for WriteFile {
    fn invoke(_session: &Session, _input: WriteInput) -> Result<WriteOutput, ErrorData> {
        WRITES.fetch_add(1, Ordering::SeqCst);
        Ok(WriteOutput {})
    }
}

/// Streams one chunk per index from `chunk_for`, counting requests and chunks pulled.
struct ScriptedProvider {
    chunk_for: fn(usize) -> Message,
    requests: Arc<AtomicUsize>,
    pulled: Arc<AtomicUsize>,
}

#[async_trait]
impl Provider for ScriptedProvider {
    fn get_name(&self) -> &str {
        "repetition-guard-test"
    }

    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _system: &str,
        _messages: &[Message],
        _tools: &[rmcp::model::Tool],
    ) -> Result<MessageStream, ProviderError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        let chunk_for = self.chunk_for;
        let pulled = self.pulled.clone();
        let chunks = futures::stream::iter(0..TOTAL_CHUNKS).map(move |i| {
            pulled.fetch_add(1, Ordering::SeqCst);
            Ok::<_, ProviderError>((Some(chunk_for(i).with_id("reply")), None))
        });
        Ok(Box::pin(chunks))
    }
}

struct Outcome {
    session: Session,
    status: RunStatus,
    requests: usize,
    pulled: usize,
}

async fn run(prompt: Message, chunk_for: fn(usize) -> Message) -> Result<Outcome> {
    run_turns(vec![prompt], chunk_for).await
}

/// Runs one turn per prompt and reports on the last one.
async fn run_turns(prompts: Vec<Message>, chunk_for: fn(usize) -> Message) -> Result<Outcome> {
    let requests = Arc::new(AtomicUsize::new(0));
    let pulled = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(ScriptedProvider {
        chunk_for,
        requests: requests.clone(),
        pulled: pulled.clone(),
    });
    let inference = Arc::new(InferenceRunner::new(provider, ModelConfig::new("test")));
    let tools = Arc::new(ToolOperation::new().with_sync_tool::<WriteFile>());
    let steps: Vec<Step<'_, Session, Effect>> =
        vec![Step::Operation(tools), Step::Inference(inference)];
    let machine: StateMachine<Session, Effect> = StateMachine::new(steps, CancellationToken::new());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let emit = Emitter::new(tx, CancellationToken::new());
    let mut session = Session(Conversation::new_unvalidated([]));
    let mut status = RunStatus::Continuing;

    for prompt in prompts {
        session.0.push(prompt);
        status = RunStatus::Continuing;
        for _ in 0..4 {
            let result = machine.step(&session, &emit).await?;
            for effect in result.effects {
                if let Effect::Message(message) = effect {
                    session.0.push(*message);
                }
            }
            status = result.status;
            if status != RunStatus::Continuing {
                break;
            }
        }
        assert_ne!(status, RunStatus::Continuing, "state machine did not yield");
    }
    Ok(Outcome {
        session,
        status,
        requests: requests.load(Ordering::SeqCst),
        pulled: pulled.load(Ordering::SeqCst),
    })
}

fn looping(i: usize) -> Message {
    Message::assistant().with_text(if i == 0 { INTRO } else { "重复内容" })
}

fn assistant_text(session: &Session) -> String {
    session
        .0
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .flat_map(|message| message.content.iter())
        .filter_map(|content| match content {
            MessageContent::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect()
}

fn notice(message: &Message) -> Option<&str> {
    message.content.iter().find_map(|content| match content {
        MessageContent::SystemNotification(notification) => Some(notification.msg.as_str()),
        _ => None,
    })
}

#[tokio::test]
async fn looping_response_is_cut_and_explained() -> Result<()> {
    let outcome = run(Message::user().with_text("hello"), looping).await?;

    // One request, abandoned long before the provider would have finished it.
    assert_eq!(outcome.requests, 1);
    assert!(outcome.pulled < 300, "pulled {} chunks", outcome.pulled);

    // The useful output before the loop is kept.
    let text = assistant_text(&outcome.session);
    assert!(text.starts_with(INTRO));
    assert!(text.chars().count() < 1200);

    // The turn yields with a notice that only the user sees, so nothing resumes it.
    assert_eq!(outcome.status, RunStatus::Yielded);
    let last = outcome.session.0.last().unwrap();
    assert_eq!(last.role, Role::Assistant);
    assert!(notice(last).is_some_and(|text| text.contains("kept repeating")));
    assert!(last.is_user_visible());
    assert!(!last.is_agent_visible());
    Ok(())
}

#[tokio::test]
async fn tool_request_before_the_loop_is_never_dispatched() -> Result<()> {
    // The model asks for a valid tool, then falls into a loop in the same response.
    // A second turn checks that the leftover request is not picked up later either.
    let outcome = run_turns(
        vec![
            Message::user().with_text("hello"),
            Message::user().with_text("try again"),
        ],
        |i| {
            if i == 0 {
                Message::assistant()
                    .with_text(INTRO)
                    .with_tool_request("call-1", Ok(CallToolRequestParams::new("write_file")))
            } else {
                looping(i)
            }
        },
    )
    .await?;

    assert_eq!(outcome.requests, 2);
    assert_eq!(outcome.status, RunStatus::Yielded);
    let last = outcome.session.0.last().unwrap();
    assert!(notice(last).is_some_and(|text| text.contains("kept repeating")));

    // The request was streamed and kept, but never run or answered.
    let session = &outcome.session.0;
    assert!(session
        .iter()
        .flat_map(|message| message.content.iter())
        .any(|content| content.as_tool_request().is_some()));
    assert!(session
        .iter()
        .flat_map(|message| message.content.iter())
        .all(|content| content.as_tool_response().is_none()));
    assert_eq!(WRITES.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn hidden_requests_are_not_checked() -> Result<()> {
    // Hidden requests are in-band compaction, which has its own fallback.
    let mut prompt = Message::user()
        .with_text("summarize")
        .with_metadata(MessageMetadata::agent_only());
    prompt.metadata.hide_response = true;
    let outcome = run(prompt, looping).await?;

    assert_eq!(outcome.pulled, TOTAL_CHUNKS);
    assert!(outcome
        .session
        .0
        .iter()
        .all(|message| message.error_kind().is_none()));
    assert!(outcome
        .session
        .0
        .iter()
        .all(|message| notice(message).is_none()));
    Ok(())
}

#[tokio::test]
async fn normal_response_streams_to_the_end() -> Result<()> {
    let outcome = run(Message::user().with_text("hello"), |i| {
        Message::assistant().with_text(format!("line {i}\n"))
    })
    .await?;

    assert_eq!(outcome.pulled, TOTAL_CHUNKS);
    assert!(outcome
        .session
        .0
        .iter()
        .all(|message| notice(message).is_none()));
    Ok(())
}
