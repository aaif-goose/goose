use anyhow::{anyhow, Result};
use async_trait::async_trait;
use futures::Stream;
use std::future::Future;
use std::pin::Pin;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::command::Command;
use crate::events::AgentEvent;
use oi_kit_provider_types::conversation::message::{Message, MessageContent, MessageErrorKind};
use oi_kit_provider_types::conversation::{effective_role, Conversation, EffectiveRole};
use oi_kit_provider_types::maybe_send::{MaybeSend, MaybeSync};
use rmcp::model::Tool;

#[cfg(not(target_arch = "wasm32"))]
pub type OperationFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[cfg(target_arch = "wasm32")]
pub type OperationFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

#[cfg(not(target_arch = "wasm32"))]
pub type OperationStream<'a, T> = Pin<Box<dyn Stream<Item = T> + Send + 'a>>;

#[cfg(target_arch = "wasm32")]
pub type OperationStream<'a, T> = Pin<Box<dyn Stream<Item = T> + 'a>>;

pub const CLIENT_LOG: &str = "client_log";

pub fn messages_since_kickoff(conversation: &Conversation) -> Result<&[Message]> {
    let messages = conversation.messages();
    let is_kickoff = |msg: &Message| msg.role == rmcp::model::Role::User && !msg.is_tool_response();
    let start = messages
        .iter()
        .rposition(|msg| is_kickoff(msg) && msg.is_user_visible())
        .or_else(|| {
            messages
                .iter()
                .rposition(|msg| is_kickoff(msg) && msg.is_agent_visible())
        })
        .ok_or_else(|| anyhow!("state machine conversation has no kickoff message"))?;
    Ok(&messages[start..])
}

pub fn trailing_error(conversation: &Conversation) -> Option<MessageErrorKind> {
    conversation.last().and_then(Message::error_kind)
}

pub fn last_effective_role(messages: &[Message]) -> Result<EffectiveRole> {
    messages
        .last()
        .map(effective_role)
        .ok_or_else(|| anyhow!("cannot determine the role of an empty conversation"))
}

/// Messages hidden from both audiences (an archived in-band compaction
/// exchange) have left the conversation and are not actions the agent took.
pub fn assistant_turn_count(messages: &[Message]) -> u32 {
    let mut turns = 0;
    let mut in_assistant_block = false;
    for message in messages
        .iter()
        .rev()
        .filter(|message| message.is_user_visible() || message.is_agent_visible())
    {
        if message.role == rmcp::model::Role::Assistant {
            if !in_assistant_block {
                turns += 1;
                in_assistant_block = true;
            }
        } else {
            in_assistant_block = false;
        }
    }
    turns
}

pub fn ends_turn(messages: &[Message]) -> bool {
    messages.last().is_some_and(|last| {
        last.role == rmcp::model::Role::Assistant
            && last.error_kind().is_none()
            && !last.content.iter().any(|content| {
                matches!(
                    content,
                    MessageContent::ToolRequest(_) | MessageContent::ActionRequired(_)
                )
            })
    })
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait Operation<S, E: MaybeSend + 'static = ConversationEffect>: MaybeSend + MaybeSync {
    fn name(&self) -> &'static str;

    /// Note on a message something this operation did, so that a pipeline rebuilt
    /// from the persisted conversation reaches the same conclusion. Notes record
    /// past actions only — anything an operation would have to compute again does
    /// not belong here.
    fn set_message_meta(&self, message: &mut Message, key: &str, value: serde_json::Value) {
        message.metadata.set_operation_note(self.name(), key, value);
    }

    fn message_meta<'a>(&self, message: &'a Message, key: &str) -> Option<&'a serde_json::Value> {
        message.metadata.operation_note(self.name(), key)
    }

    async fn finalize_cancellation(
        &self,
        _session: &S,
        _conversation: &Conversation,
        _emit: &Emitter,
    ) -> Vec<E> {
        Vec::new()
    }

    async fn commands(&self, _session: &S) -> Result<Vec<Command<'_, S, E>>> {
        Ok(Vec::new())
    }

    async fn inference_tools(&self, _session: &S) -> Result<Vec<Tool>> {
        Ok(Vec::new())
    }

    async fn prompt_parts(
        &self,
        _session: &S,
        _conversation: &Conversation,
    ) -> Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }

    async fn amend_tool_results(
        &self,
        _session: &S,
        _conversation: &Conversation,
        _results: &mut Message,
    ) -> Result<()> {
        Ok(())
    }

    async fn moim_parts(&self, _session: &S, _conversation: &Conversation) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn run(
        &self,
        _session: &S,
        _conversation: &Conversation,
        _emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        not_applicable()
    }
}

#[derive(Default)]
pub struct InferenceInput {
    pub tools: Vec<Tool>,
    pub prompt_parts: Vec<(String, String)>,
    pub moim_parts: Vec<String>,
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait Inference<S, E: MaybeSend + 'static = ConversationEffect>: Operation<S, E> {
    /// Whether the next step would reach the provider. When it would not, the
    /// machine skips inference and moves on to the next step.
    fn applies(&self, conversation: &Conversation) -> bool;

    async fn prepare_session(&self, _session: &S) -> Result<Option<S>> {
        Ok(None)
    }

    async fn infer(
        &self,
        session: &S,
        conversation: &Conversation,
        input: InferenceInput,
        emit: &Emitter,
    ) -> Result<OperationResult<E>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Continuing,
    Yielded,
    Cancelled,
}

pub struct StepResult<E = ConversationEffect> {
    pub effects: Vec<E>,
    pub applied_step: Option<&'static str>,
    pub status: RunStatus,
}

pub enum OperationResult<E = ConversationEffect> {
    NotApplicable,
    Applied(StepResult<E>),
}

pub fn not_applicable<E>() -> Result<OperationResult<E>> {
    Ok(OperationResult::NotApplicable)
}

pub fn applied<E>(effects: impl IntoIterator<Item = E>) -> Result<OperationResult<E>> {
    Ok(OperationResult::Applied(StepResult {
        effects: effects.into_iter().collect(),
        applied_step: None,
        status: RunStatus::Continuing,
    }))
}

pub fn yielded<E>() -> Result<OperationResult<E>> {
    Ok(OperationResult::Applied(StepResult {
        effects: Vec::new(),
        applied_step: None,
        status: RunStatus::Yielded,
    }))
}

pub fn yielded_with<E>(effects: impl IntoIterator<Item = E>) -> Result<OperationResult<E>> {
    Ok(OperationResult::Applied(StepResult {
        effects: effects.into_iter().collect(),
        applied_step: None,
        status: RunStatus::Yielded,
    }))
}

pub trait MachineEffect {
    fn ensure_message_ids(&mut self);

    fn tool_results_mut(&mut self) -> Option<&mut Message> {
        None
    }
}

pub enum ConversationEffect {
    AppendMessage(Message),
    ReplaceConversation(Conversation),
    PatchToolRequestMeta {
        tool_call_id: String,
        patch: serde_json::Value,
    },
    SetMessageOperationNote {
        message_id: String,
        operation: String,
        key: String,
        value: serde_json::Value,
    },
    SetMessageVisibility {
        message_id: String,
        user_visible: bool,
        agent_visible: bool,
    },
}

impl MachineEffect for ConversationEffect {
    fn ensure_message_ids(&mut self) {
        let messages = match self {
            ConversationEffect::AppendMessage(message) => std::slice::from_mut(message),
            ConversationEffect::ReplaceConversation(conversation) => {
                conversation.messages_mut().as_mut_slice()
            }
            _ => return,
        };
        for message in messages {
            if message.id.is_none() {
                message.id = Some(format!("msg_{}", uuid::Uuid::new_v4()));
            }
        }
    }

    fn tool_results_mut(&mut self) -> Option<&mut Message> {
        ConversationEffect::tool_results_mut(self)
    }
}

fn message_mut<'a>(conversation: &'a mut Conversation, id: &str) -> Result<&'a mut Message> {
    conversation
        .messages_mut()
        .iter_mut()
        .find(|message| message.id.as_deref() == Some(id))
        .ok_or_else(|| anyhow!("conversation has no message {id}"))
}

impl ConversationEffect {
    pub fn apply(&self, conversation: &mut Conversation) -> Result<()> {
        match self {
            ConversationEffect::AppendMessage(message) => conversation.push(message.clone()),
            ConversationEffect::ReplaceConversation(replacement) => {
                *conversation = replacement.clone()
            }
            ConversationEffect::PatchToolRequestMeta {
                tool_call_id,
                patch,
            } => {
                let request = conversation
                    .messages_mut()
                    .iter_mut()
                    .rev()
                    .flat_map(|message| message.content.iter_mut())
                    .find_map(|content| match content {
                        MessageContent::ToolRequest(request) if request.id == *tool_call_id => {
                            Some(request)
                        }
                        _ => None,
                    })
                    .ok_or_else(|| anyhow!("conversation has no tool request {tool_call_id}"))?;
                let patch = patch
                    .as_object()
                    .ok_or_else(|| anyhow!("tool request meta patch is not an object"))?;
                let mut meta = match request.tool_meta.take() {
                    Some(serde_json::Value::Object(meta)) => meta,
                    _ => serde_json::Map::new(),
                };
                meta.extend(patch.clone());
                request.tool_meta = Some(serde_json::Value::Object(meta));
            }
            ConversationEffect::SetMessageOperationNote {
                message_id,
                operation,
                key,
                value,
            } => message_mut(conversation, message_id)?
                .metadata
                .set_operation_note(operation, key, value.clone()),
            ConversationEffect::SetMessageVisibility {
                message_id,
                user_visible,
                agent_visible,
            } => {
                let metadata = &mut message_mut(conversation, message_id)?.metadata;
                metadata.user_visible = *user_visible;
                metadata.agent_visible = *agent_visible;
            }
        }
        Ok(())
    }

    pub fn tool_results_mut(&mut self) -> Option<&mut Message> {
        match self {
            ConversationEffect::AppendMessage(message)
                if effective_role(message) == EffectiveRole::Tool =>
            {
                Some(message)
            }
            _ => None,
        }
    }
}

impl From<Message> for ConversationEffect {
    fn from(message: Message) -> Self {
        ConversationEffect::AppendMessage(message)
    }
}

impl From<Conversation> for ConversationEffect {
    fn from(conversation: Conversation) -> Self {
        ConversationEffect::ReplaceConversation(conversation)
    }
}

pub struct Emitter {
    tx: mpsc::UnboundedSender<AgentEvent>,
    cancel: CancellationToken,
}

impl Emitter {
    pub fn new(tx: mpsc::UnboundedSender<AgentEvent>, cancel: CancellationToken) -> Self {
        Self { tx, cancel }
    }

    pub fn emit(&self, event: AgentEvent) {
        let _ = self.tx.send(event);
    }

    pub fn message(&self, message: Message) -> Message {
        let message = message.with_generated_id_if_missing();
        self.emit(AgentEvent::Message(message.clone()));
        message
    }

    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel
    }

    pub async fn cancelled(&self) {
        self.cancel.cancelled().await
    }
}
