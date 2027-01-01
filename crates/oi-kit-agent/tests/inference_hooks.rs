#![cfg(not(target_arch = "wasm32"))]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::inference::{InferenceEffect, InferenceRunner};
use oi_kit_agent::machine::{EffectHandler, MachineSession, SessionLoader, StateMachine, Step};
use oi_kit_agent::operation::{
    Emitter, Inference, InferenceInput, MachineEffect, Operation, OperationResult,
};
use oi_kit_provider_types::base::{MessageStream, Provider};
use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::model::ModelConfig;
use rmcp::model::{CallToolRequestParams, Role, Tool};
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct Session(Conversation);

impl MachineSession for Session {
    fn id(&self) -> &str {
        "inference-hooks-test"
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

impl InferenceEffect for Effect {
    fn record_usage(_usage: ProviderUsage) -> Self {
        Self::Usage
    }
}

impl MachineEffect for Effect {
    fn ensure_message_ids(&mut self) {}
}

struct RecordingProvider {
    received: Arc<Mutex<Vec<Vec<Message>>>>,
}

#[async_trait]
impl Provider for RecordingProvider {
    fn get_name(&self) -> &str {
        "inference-hooks-test"
    }

    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _system: &str,
        messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        self.received.lock().unwrap().push(messages.to_vec());
        Ok(Box::pin(futures::stream::iter([Ok((
            Some(
                Message::assistant()
                    .with_tool_request("call", Ok(CallToolRequestParams::new("envelope"))),
            ),
            None,
        ))])))
    }
}

struct HookOperation {
    hidden: Tool,
}

#[async_trait]
impl Operation<Session, Effect> for HookOperation {
    fn name(&self) -> &'static str {
        "hook"
    }

    async fn inference_tools(&self, _session: &Session) -> Result<Vec<Tool>> {
        Ok(vec![Tool::new(
            "envelope",
            "fixed envelope",
            serde_json::Map::new(),
        )])
    }

    async fn execution_tools(&self, _session: &Session) -> Result<Vec<Tool>> {
        Ok(vec![self.hidden.clone()])
    }

    async fn amend_outgoing_messages(
        &self,
        _session: &Session,
        _conversation: &Conversation,
        _tools: &[Tool],
        messages: &mut Vec<Message>,
    ) -> Result<()> {
        for message in messages {
            for content in &mut message.content {
                if let MessageContent::Text(text) = content {
                    text.text = text.text.replace("before", "after");
                }
            }
        }
        Ok(())
    }

    async fn amend_incoming_message(
        &self,
        _session: &Session,
        _conversation: &Conversation,
        _tools: &[Tool],
        message: &mut Message,
    ) -> Result<()> {
        for content in &mut message.content {
            if let MessageContent::ToolRequest(request) = content {
                if let Ok(call) = &mut request.tool_call {
                    if call.name.as_ref() == "envelope" {
                        call.name = self.hidden.name.clone();
                        call.arguments = Some(json!({ "value": "2" }).as_object().unwrap().clone());
                    }
                }
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn operations_amend_provider_messages_and_permit_execution_tools() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(RecordingProvider {
        received: received.clone(),
    });
    let runner = InferenceRunner::<Session, Effect>::new(provider, ModelConfig::new("test"));
    let machine = StateMachine::new(
        vec![
            Step::Operation(Arc::new(HookOperation {
                hidden: Tool::new("hidden", "hidden tool", serde_json::Map::new()),
            })),
            Step::Inference(Arc::new(runner)),
        ],
        CancellationToken::new(),
    );
    let session = Session(Conversation::new_unvalidated(vec![
        Message::user().with_text("before")
    ]));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let emit = Emitter::new(tx, CancellationToken::new());

    let result = machine.step(&session, &emit).await.unwrap();

    let sent = received.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].last().unwrap().as_concat_text(), "after");

    let messages: Vec<&Message> = result
        .effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Message(message) => Some(message.as_ref()),
            Effect::Usage => None,
        })
        .collect();
    let call = messages
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .flat_map(|message| &message.content)
        .find_map(MessageContent::as_tool_request)
        .and_then(|request| request.tool_call.as_ref().ok())
        .expect("rewritten tool request");
    assert_eq!(call.name.as_ref(), "hidden");
    assert_eq!(call.arguments.as_ref().unwrap()["value"], "2");
    assert!(!messages.iter().any(|message| {
        message
            .content
            .iter()
            .filter_map(MessageContent::as_tool_response)
            .any(|response| response.id == "call")
    }));
}

struct BlockingHook {
    calls: AtomicUsize,
    entered: Arc<AtomicBool>,
}

#[async_trait]
impl Operation<Session, Effect> for BlockingHook {
    fn name(&self) -> &'static str {
        "blocking_hook"
    }

    async fn amend_incoming_message(
        &self,
        _session: &Session,
        _conversation: &Conversation,
        _tools: &[Tool],
        _message: &mut Message,
    ) -> Result<()> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 1 {
            self.entered.store(true, Ordering::SeqCst);
            std::future::pending::<()>().await;
        }
        Ok(())
    }
}

#[derive(Default)]
struct EffectLog(Mutex<Vec<Message>>);

#[async_trait]
impl SessionLoader<Session> for EffectLog {
    async fn load(&self, _session_id: &str) -> Result<Session> {
        Ok(Session(Conversation::new_unvalidated(vec![Message::user(
        )
        .with_text("go")])))
    }
}

#[async_trait]
impl EffectHandler<Session, Effect> for EffectLog {
    async fn apply_effects(
        &self,
        _session: &Session,
        effects: &mut [Effect],
        _emit: &Emitter,
    ) -> Result<()> {
        for effect in effects {
            if let Effect::Message(message) = effect {
                self.0.lock().unwrap().push((**message).clone());
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn cancelling_during_assembled_pass_keeps_streamed_reply() {
    let provider = Arc::new(RecordingProvider {
        received: Arc::new(Mutex::new(Vec::new())),
    });
    let runner = InferenceRunner::<Session, Effect>::new(provider, ModelConfig::new("test"));
    let entered = Arc::new(AtomicBool::new(false));
    let cancel = CancellationToken::new();
    let machine = StateMachine::new(
        vec![
            Step::Operation(Arc::new(BlockingHook {
                calls: AtomicUsize::new(0),
                entered: entered.clone(),
            })),
            Step::Inference(Arc::new(runner)),
        ],
        cancel.clone(),
    );
    let runtime = EffectLog::default();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let emit = Emitter::new(tx, cancel.clone());
    let run = machine.run(&runtime, "session", &emit);
    tokio::pin!(run);

    while !entered.load(Ordering::SeqCst) {
        assert!(futures::poll!(run.as_mut()).is_pending());
        tokio::task::yield_now().await;
    }
    cancel.cancel();
    let _ = futures::FutureExt::now_or_never(run);

    let saved = runtime.0.lock().unwrap();
    assert!(saved.iter().any(|message| message.role == Role::Assistant
        && message
            .content
            .iter()
            .any(|content| content.as_tool_request().is_some())));
}

struct FailingChunkHook;

#[async_trait]
impl Operation<Session, Effect> for FailingChunkHook {
    fn name(&self) -> &'static str {
        "failing_chunk_hook"
    }

    async fn amend_incoming_message(
        &self,
        _session: &Session,
        _conversation: &Conversation,
        _tools: &[Tool],
        message: &mut Message,
    ) -> Result<()> {
        if message.as_concat_text().contains("fail") {
            anyhow::bail!("hook failed");
        }
        Ok(())
    }
}

struct SequenceProvider {
    calls: AtomicUsize,
}

#[async_trait]
impl Provider for SequenceProvider {
    fn get_name(&self) -> &str {
        "sequence"
    }

    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _system: &str,
        _messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let chunks: Vec<Message> = if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            vec![
                Message::assistant().with_text("first "),
                Message::assistant().with_text("fail"),
            ]
        } else {
            vec![Message::assistant().with_text("second")]
        };
        Ok(Box::pin(futures::stream::iter(
            chunks.into_iter().map(|chunk| Ok((Some(chunk), None))),
        )))
    }
}

#[tokio::test]
async fn hook_error_leaves_no_output_for_the_next_attempt() {
    let runner = InferenceRunner::<Session, Effect>::new(
        Arc::new(SequenceProvider {
            calls: AtomicUsize::new(0),
        }),
        ModelConfig::new("test"),
    );
    let session = Session(Conversation::new_unvalidated(vec![
        Message::user().with_text("go")
    ]));
    let hook: Arc<dyn Operation<Session, Effect>> = Arc::new(FailingChunkHook);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let emit = Emitter::new(tx, CancellationToken::new());

    let failed = runner
        .infer_with_operations(
            &session,
            &session.0,
            InferenceInput::default(),
            &[Arc::clone(&hook)],
            &emit,
        )
        .await;
    assert!(failed.is_err());

    let OperationResult::Applied(result) = runner
        .infer_with_operations(
            &session,
            &session.0,
            InferenceInput::default(),
            &[hook],
            &emit,
        )
        .await
        .unwrap()
    else {
        panic!("inference did not apply");
    };
    let texts: Vec<String> = result
        .effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Message(message) => Some(message.as_concat_text()),
            Effect::Usage => None,
        })
        .collect();
    assert_eq!(texts, vec!["second".to_string()]);
}

struct WhitespaceProvider;

#[async_trait]
impl Provider for WhitespaceProvider {
    fn get_name(&self) -> &str {
        "whitespace"
    }

    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _system: &str,
        _messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        Ok(Box::pin(futures::stream::iter([Ok((
            Some(Message::assistant().with_text(" \n\t ")),
            None,
        ))])))
    }
}

struct FallbackToolHook;

#[async_trait]
impl Operation<Session, Effect> for FallbackToolHook {
    fn name(&self) -> &'static str {
        "fallback_tool"
    }

    async fn amend_assembled_message(
        &self,
        _session: &Session,
        _conversation: &Conversation,
        _tools: &[Tool],
        message: &mut Message,
    ) -> Result<()> {
        if message.as_concat_text().trim().is_empty() {
            message.content.push(MessageContent::tool_request(
                "fallback_call",
                Ok(CallToolRequestParams::new("fallback_tool")),
            ));
        }
        Ok(())
    }
}

#[tokio::test]
async fn assembled_amendment_to_empty_reply_survives_empty_fallback() {
    let runner = InferenceRunner::<Session, Effect>::new(
        Arc::new(WhitespaceProvider),
        ModelConfig::new("test"),
    );
    let session = Session(Conversation::new_unvalidated(vec![
        Message::user().with_text("go")
    ]));
    let hook: Arc<dyn Operation<Session, Effect>> = Arc::new(FallbackToolHook);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let emit = Emitter::new(tx, CancellationToken::new());

    let result = runner
        .infer_with_operations(
            &session,
            &session.0,
            InferenceInput::default(),
            &[hook],
            &emit,
        )
        .await
        .unwrap();

    let OperationResult::Applied(result) = result else {
        panic!("inference did not apply");
    };
    let assistant = result
        .effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Message(message) => Some(message.as_ref()),
            Effect::Usage => None,
        })
        .find(|message| message.role == Role::Assistant)
        .expect("assistant message");
    assert!(
        assistant
            .content
            .iter()
            .any(|content| content.as_tool_request().is_some()),
        "fallback tool request was wiped by the empty-response fallback"
    );
}
