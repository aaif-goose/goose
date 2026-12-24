//! Compacts the conversation when it outgrows the context window.
//!
//! In-band compaction asks for the summary through the normal inference step on
//! the live prefix and harvests the reply afterwards. Standalone compaction
//! summarizes with a separate request; it recovers from context-length errors,
//! where the live prefix no longer fits, and backs up the in-band shape when the
//! reply is unusable. The operation must run before anything that reacts to an
//! assistant reply, so the summary is harvested before tool execution sees it.
//!
//! With the compact tool enabled, the model is told once when the context nears
//! the threshold and can compact at a point it chooses.

mod layout;

use std::sync::Arc;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use oi_kit_context_management::{
    summarize, summary_message, CompactionModel, Templates, TokenEstimator, UnusableSummaryError,
};
use oi_kit_provider_types::conversation::message::{
    Message, MessageContent, MessageErrorKind, MessageMetadata, SystemNotificationType,
};
use oi_kit_provider_types::conversation::{unanswered_tool_requests, Conversation, EffectiveRole};
use oi_kit_provider_types::errors::ProviderError;
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Role, Tool, ToolAnnotations};

use crate::command::Command;
use crate::inference::InferenceEffect;
use crate::machine::MachineSession;
use crate::operation::{
    applied, last_effective_role, messages_since_kickoff, not_applicable, trailing_error,
    yielded_with, ConversationEffect, Emitter, Operation, OperationResult,
};
use crate::tool_call_state::pending_tool_requests;
use layout::{compacted_conversation, latest_prompt};
pub use layout::{
    CONVERSATION_CONTINUATION_TEXT, MANUAL_COMPACT_CONTINUATION_TEXT, TOOL_LOOP_CONTINUATION_TEXT,
};

const NAME: &str = "compaction";
const REQUEST_NOTE: &str = "request";
const MANUAL_NOTE: &str = "manual";
const PROMPT_NOTE: &str = "prompt";
const COMPACTION_THINKING_TEXT: &str = "Compacting the conversation...";
const COMPACTION_COMPLETE_TEXT: &str = "Compaction complete";
const TOOL_NOTE: &str = "tool";
/// Fraction of the compaction threshold at which the model is warned.
const WARNING_FRACTION: f64 = 0.9;

pub const COMPACT_TOOL_NAME: &str = "compact_context";
const COMPACT_TOOL_DESCRIPTION: &str =
    "Replace the conversation so far with a summary to free up context, then continue the task. \
     Call it when a unit of work is finished and its details are no longer needed, or when \
     `<compaction>` says the context is nearly full. Finish any edit in progress first.";
const COMPACT_TOOL_RESULT: &str = "The conversation will be compacted before your next reply.";
/// Constant and given once per turn, so the model does not watch a countdown.
const COMPACTION_WARNING: &str = "<compaction>The context is nearly full and will soon be \
    compacted automatically. There is room to finish the step you are on. Bring it to a clean \
    stopping point, call `compact_context`, and then carry on with the task.</compaction>";

pub const MAX_CONTEXT_ERROR_COMPACTIONS: usize = 2;

pub trait CompactionEffect: InferenceEffect + From<ConversationEffect> {
    /// Hosts that store messages individually can override this to update them in place.
    fn compact(conversation: Conversation) -> Self {
        Self::from(ConversationEffect::ReplaceConversation(conversation))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionMode {
    InBand,
    Standalone,
}

pub struct CompactionOperation {
    model: Arc<dyn CompactionModel>,
    estimator: Arc<dyn TokenEstimator>,
    templates: Templates,
    context_limit: usize,
    threshold: f64,
    mode: CompactionMode,
    compact_command: bool,
    compact_tool: bool,
}

fn is_compaction_request(message: &Message) -> bool {
    message
        .metadata
        .operation_note(NAME, REQUEST_NOTE)
        .is_some()
}

pub fn awaits_compaction_reply(conversation: &Conversation) -> bool {
    conversation
        .messages()
        .iter()
        .rev()
        .find(|message| message.is_agent_visible())
        .is_some_and(is_compaction_request)
}

async fn agent_visible_tokens(estimator: &dyn TokenEstimator, messages: &[Message]) -> i64 {
    let visible = Conversation::new_unvalidated(messages.to_vec()).agent_visible_messages();
    estimator.count_chat_tokens("", &visible).await as i64
}

/// Reported usage stops at the inference that requested the tools; their results
/// are not counted until the next request.
async fn unreported_tool_tokens(
    conversation: &Conversation,
    estimator: &dyn TokenEstimator,
) -> Result<i64> {
    let messages = conversation.messages();
    if last_effective_role(messages)? != EffectiveRole::Tool {
        return Ok(0);
    }
    let after_request = messages
        .iter()
        .rposition(Message::is_tool_call)
        .map_or(0, |index| index + 1);
    Ok(agent_visible_tokens(estimator, &messages[after_request..]).await)
}

async fn context_tokens<S: MachineSession + ?Sized>(
    session: &S,
    conversation: &Conversation,
    estimator: &dyn TokenEstimator,
) -> Result<i64> {
    Ok(match session.reported_context_tokens() {
        Some(reported) => {
            reported.saturating_add(unreported_tool_tokens(conversation, estimator).await?)
        }
        None => agent_visible_tokens(estimator, conversation.messages()).await,
    })
}

pub async fn proactive_compaction_tokens<S: MachineSession + ?Sized>(
    session: &S,
    conversation: &Conversation,
    estimator: &dyn TokenEstimator,
    context_limit: usize,
    threshold: f64,
) -> Result<Option<i64>> {
    if threshold <= 0.0 || threshold >= 1.0 {
        return Ok(None);
    }
    if last_effective_role(messages_since_kickoff(conversation)?)? == EffectiveRole::Assistant {
        return Ok(None);
    }
    let tokens = context_tokens(session, conversation, estimator).await?;
    Ok((tokens > 0 && tokens as f64 / context_limit as f64 > threshold).then_some(tokens))
}

/// Compacting again before the model replied would only summarize the summary.
fn replied_since_last_summary(conversation: &Conversation) -> bool {
    let messages = conversation.messages();
    let Some(summary) = messages
        .iter()
        .rposition(|message| message.is_compaction_summary() && message.is_agent_visible())
    else {
        return true;
    };
    messages[summary + 1..]
        .iter()
        .any(|message| message.role == Role::Assistant && message.metadata.inference.is_some())
}

/// Operations ahead of tool execution may answer part of a tool batch; archiving
/// the rest of the requests would orphan their results.
fn has_outstanding_tool_calls(messages: &[Message]) -> bool {
    unanswered_tool_requests(messages).next().is_some()
}

/// Other turn-context parts can change on every step, so a warning the model can
/// still see is not repeated with them.
fn already_warned(turn: &[Message]) -> bool {
    turn.iter().any(|message| {
        message.is_turn_context()
            && message.is_agent_visible()
            && message.as_concat_text().contains(COMPACTION_WARNING)
    })
}

/// Compaction hides the note from the agent, and a new prompt starts a new turn,
/// so a request is honored at most once.
fn compact_tool_requested(turn: &[Message]) -> Result<bool> {
    Ok(last_effective_role(turn)? == EffectiveRole::Tool
        && turn.iter().any(|message| {
            message.is_agent_visible() && message.metadata.operation_note(NAME, TOOL_NOTE).is_some()
        }))
}

fn compact_tool() -> Tool {
    let mut schema = JsonObject::new();
    schema.insert("type".to_string(), "object".into());
    schema.insert("properties".to_string(), JsonObject::new().into());
    Tool::new(COMPACT_TOOL_NAME, COMPACT_TOOL_DESCRIPTION, schema).annotate(
        ToolAnnotations::with_title("Compact Context".to_string())
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
    )
}

fn answer_compact_calls(turn: &[Message]) -> Option<Message> {
    let mut response = Message::user();
    for request in pending_tool_requests(turn).filter(|request| {
        request
            .tool_call
            .as_ref()
            .is_ok_and(|call| call.name == COMPACT_TOOL_NAME)
    }) {
        response.add_tool_response_with_metadata(
            request.id.clone(),
            Ok(CallToolResult::success(vec![ContentBlock::text(
                COMPACT_TOOL_RESULT,
            )])),
            request.metadata.as_ref(),
        );
    }
    if response.content.is_empty() {
        return None;
    }
    response
        .metadata
        .set_operation_note(NAME, TOOL_NOTE, serde_json::Value::Bool(true));
    Some(response)
}

fn has_history_beyond_prompt(messages: &[Message]) -> bool {
    let prompt = latest_prompt(messages);
    messages.iter().enumerate().any(|(index, message)| {
        Some(index) != prompt && message.is_agent_visible() && !message.is_turn_context()
    })
}

fn is_archived(message: &Message) -> bool {
    !message.is_turn_context() && message.error_kind().is_none()
}

fn message_id(message: &Message) -> Result<String> {
    message
        .id
        .clone()
        .ok_or_else(|| anyhow!("persisted message has no id"))
}

fn set_visibility(
    message: &Message,
    user_visible: bool,
    agent_visible: bool,
) -> Result<ConversationEffect> {
    Ok(ConversationEffect::SetMessageVisibility {
        message_id: message_id(message)?,
        user_visible,
        agent_visible,
    })
}

fn hidden_prompt(messages: &[Message], request_index: usize) -> Option<usize> {
    messages[..request_index]
        .iter()
        .rposition(|message| !message.is_turn_context())
        .filter(|&index| {
            let message = &messages[index];
            message.metadata.operation_note(NAME, PROMPT_NOTE).is_some()
                && !message.is_agent_visible()
        })
}

fn compaction_failure_message(error: &anyhow::Error) -> Message {
    let provider_error = error.downcast_ref::<ProviderError>();
    if let Some(err @ ProviderError::CreditsExhausted { .. }) = provider_error {
        return Message::from_provider_error(err);
    }
    Message::assistant().with_error(
        provider_error.map_or(MessageErrorKind::Other, MessageErrorKind::from),
        format!(
            "Ran into this error trying to compact: {error}.\n\n\
             Please try again or create a new session"
        ),
    )
}

fn complete_message() -> Message {
    Message::assistant()
        .with_text(COMPACTION_COMPLETE_TEXT)
        .with_visibility(true, false)
}

impl CompactionOperation {
    pub fn new(
        model: Arc<dyn CompactionModel>,
        estimator: Arc<dyn TokenEstimator>,
        context_limit: usize,
        threshold: f64,
    ) -> Self {
        Self {
            model,
            estimator,
            templates: Templates::default(),
            context_limit,
            threshold,
            mode: CompactionMode::InBand,
            compact_command: false,
            compact_tool: false,
        }
    }

    pub fn with_templates(mut self, templates: Templates) -> Self {
        self.templates = templates;
        self
    }

    pub fn with_mode(mut self, mode: CompactionMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn with_compact_command(mut self) -> Self {
        self.compact_command = true;
        self
    }

    /// Warn the model shortly before automatic compaction and let it compact earlier.
    pub fn with_compact_tool(mut self) -> Self {
        self.compact_tool = true;
        self
    }

    fn request_message(&self, manual: bool) -> Message {
        let mut request = Message::user()
            .with_text(&self.templates.request)
            .with_metadata(MessageMetadata::agent_only());
        request.metadata.hide_response = true;
        request
            .metadata
            .set_operation_note(NAME, REQUEST_NOTE, serde_json::Value::Bool(true));
        request
            .metadata
            .set_operation_note(NAME, MANUAL_NOTE, serde_json::Value::Bool(manual));
        request
    }

    fn request_effects<E: CompactionEffect>(
        &self,
        messages: &[Message],
        manual: bool,
    ) -> Result<Vec<E>> {
        let mut effects = Vec::new();
        if !manual && last_effective_role(messages)? == EffectiveRole::User {
            if let Some(prompt) = latest_prompt(messages).map(|index| &messages[index]) {
                effects.push(E::from(set_visibility(
                    prompt,
                    prompt.is_user_visible(),
                    false,
                )?));
                effects.push(E::from(ConversationEffect::SetMessageOperationNote {
                    message_id: message_id(prompt)?,
                    operation: NAME.to_string(),
                    key: PROMPT_NOTE.to_string(),
                    value: serde_json::Value::Bool(true),
                }));
            }
        }
        effects.push(E::from(self.request_message(manual)));
        Ok(effects)
    }

    fn abandon<E: CompactionEffect>(messages: &[Message], request_index: usize) -> Result<Vec<E>> {
        let tail = &messages[request_index..];
        let mut effects = tail
            .iter()
            .filter(|message| is_archived(message))
            .map(|message| set_visibility(message, false, false).map(E::from))
            .collect::<Result<Vec<_>>>()?;
        if let Some(prompt) = hidden_prompt(messages, request_index) {
            let prompt = &messages[prompt];
            effects.push(E::from(set_visibility(
                prompt,
                prompt.is_user_visible(),
                true,
            )?));
        }
        Ok(effects)
    }

    fn announce_automatic(&self, emit: &Emitter) {
        let threshold_k_tokens = (self.context_limit as f64 * self.threshold / 1000.0) as usize;
        emit.message(Message::assistant().with_system_notification(
            SystemNotificationType::InlineMessage,
            format!(
                "Exceeded auto-compact threshold of {threshold_k_tokens}k tokens. \
                 Performing auto-compaction..."
            ),
        ));
        Self::announce_progress(emit);
    }

    fn announce_progress(emit: &Emitter) {
        emit.message(Message::assistant().with_system_notification(
            SystemNotificationType::ThinkingMessage,
            COMPACTION_THINKING_TEXT,
        ));
    }

    #[allow(clippy::too_many_arguments)]
    async fn standalone<E: CompactionEffect>(
        &self,
        messages: &[Message],
        end: usize,
        request_index: Option<usize>,
        prompt: Option<usize>,
        manual: bool,
        before: Vec<E>,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let summarizable = Conversation::new_unvalidated(
            messages[..end]
                .iter()
                .filter(|message| !message.is_turn_context())
                .cloned(),
        )
        .agent_visible_messages();
        let mut effects = before;
        match summarize(
            self.model.as_ref(),
            Some(self.estimator.as_ref()),
            &self.templates,
            &summarizable,
        )
        .await
        {
            Ok(summary) => {
                effects.push(E::record_usage(summary.usage));
                self.complete(
                    messages,
                    end,
                    request_index,
                    summary.message,
                    prompt,
                    manual,
                    effects,
                    emit,
                )
            }
            Err(error) => {
                if let Some(unusable) = error.downcast_ref::<UnusableSummaryError>() {
                    effects.push(E::record_usage(unusable.usage.clone()));
                }
                if let Some(request_index) = request_index {
                    effects.extend(Self::abandon(messages, request_index)?);
                }
                effects.push(E::from(emit.message(compaction_failure_message(&error))));
                yielded_with(effects)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn complete<E: CompactionEffect>(
        &self,
        messages: &[Message],
        end: usize,
        request_index: Option<usize>,
        summary: Message,
        prompt: Option<usize>,
        manual: bool,
        mut effects: Vec<E>,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let mut compacted = compacted_conversation(messages, end, summary, prompt, manual);
        if let Some(request_index) = request_index {
            let tail = &messages[request_index..];
            for (offset, _) in tail
                .iter()
                .enumerate()
                .filter(|(_, message)| is_archived(message))
            {
                compacted.messages_mut()[request_index + offset]
                    .metadata
                    .user_visible = false;
            }
        }
        effects.push(E::compact(compacted));
        if manual {
            effects.push(E::from(emit.message(complete_message())));
            return yielded_with(effects);
        }
        emit.message(Message::assistant().with_system_notification(
            SystemNotificationType::InlineMessage,
            COMPACTION_COMPLETE_TEXT,
        ));
        applied(effects)
    }

    async fn harvest<E: CompactionEffect>(
        &self,
        conversation: &Conversation,
        request_index: usize,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let messages = conversation.messages();
        let request = &messages[request_index];
        let manual = request
            .metadata
            .operation_note(NAME, MANUAL_NOTE)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let replies: Vec<&Message> = messages[request_index + 1..]
            .iter()
            .filter(|message| message.role == Role::Assistant && message.error_kind().is_none())
            .collect();

        if let Some(kind) = trailing_error(conversation) {
            if kind != MessageErrorKind::ContextLengthExceeded {
                let mut effects = Self::abandon(messages, request_index)?;
                if let Some(error) = conversation.last() {
                    let mut shown = error.clone();
                    shown.id = None;
                    shown.metadata.user_visible = true;
                    effects.push(E::from(emit.message(shown)));
                }
                return applied(effects);
            }
        } else if replies.is_empty() {
            return not_applicable();
        }
        let prompt = if manual {
            None
        } else {
            hidden_prompt(messages, request_index)
                .or_else(|| latest_prompt(&messages[..request_index]))
        };

        let text = replies
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(MessageContent::as_text)
            .collect::<Vec<_>>()
            .join("\n");
        let unusable = trailing_error(conversation).is_some()
            || text.trim().is_empty()
            || replies.iter().any(|message| {
                message.is_tool_call() || message.metadata.output_token_limit_reached
            });
        if unusable {
            return self
                .standalone(
                    messages,
                    request_index,
                    Some(request_index),
                    prompt,
                    manual,
                    Vec::new(),
                    emit,
                )
                .await;
        }
        let summary = summary_message(&text, &self.templates.summary);
        self.complete(
            messages,
            request_index,
            Some(request_index),
            summary,
            prompt,
            manual,
            Vec::new(),
            emit,
        )
    }

    async fn compact<E: CompactionEffect>(
        &self,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let command_message = messages_since_kickoff(conversation)?
            .first()
            .ok_or_else(|| anyhow!("compact command conversation has no kickoff message"))?;
        let command_hidden = E::from(set_visibility(command_message, true, false)?);
        match self.mode {
            CompactionMode::InBand => {
                applied([command_hidden, E::from(self.request_message(true))])
            }
            CompactionMode::Standalone => {
                let messages = conversation.messages();
                self.standalone(
                    messages,
                    messages.len() - 1,
                    None,
                    None,
                    true,
                    vec![command_hidden],
                    emit,
                )
                .await
            }
        }
    }

    fn stale_request_effects<E: CompactionEffect>(
        conversation: &Conversation,
        request_index: usize,
    ) -> Result<Vec<E>> {
        let turn_start = conversation.len() - messages_since_kickoff(conversation)?.len();
        Self::abandon(&conversation.messages()[..turn_start], request_index)
    }
}

#[async_trait]
impl<S: MachineSession, E: CompactionEffect> Operation<S, E> for CompactionOperation {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn commands(&self, _session: &S) -> Result<Vec<Command<'_, S, E>>> {
        if !self.compact_command {
            return Ok(Vec::new());
        }
        let mut compact =
            Command::new("compact", "Compact the conversation history", move |call| {
                Box::pin(self.compact(call.conversation, call.emit))
            });
        compact.aliases.push("summarize".to_string());
        Ok(vec![compact])
    }

    async fn inference_tools(&self, _session: &S) -> Result<Vec<Tool>> {
        Ok(self.compact_tool.then(compact_tool).into_iter().collect())
    }

    async fn moim_parts(&self, session: &S, conversation: &Conversation) -> Result<Vec<String>> {
        if !self.compact_tool
            || self.threshold <= 0.0
            || self.threshold >= 1.0
            || !replied_since_last_summary(conversation)
            || awaits_compaction_reply(conversation)
            || already_warned(messages_since_kickoff(conversation)?)
        {
            return Ok(Vec::new());
        }
        let tokens = context_tokens(session, conversation, self.estimator.as_ref()).await?;
        let warn_at = self.context_limit as f64 * self.threshold * WARNING_FRACTION;
        Ok((tokens as f64 >= warn_at)
            .then(|| COMPACTION_WARNING.to_string())
            .into_iter()
            .collect())
    }

    async fn run(
        &self,
        session: &S,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let messages = conversation.messages();
        if let Some(request_index) = messages
            .iter()
            .rposition(|message| message.is_agent_visible() && is_compaction_request(message))
        {
            let turn_start = conversation.len() - messages_since_kickoff(conversation)?.len();
            if request_index < turn_start {
                return applied(Self::stale_request_effects(conversation, request_index)?);
            }
            return self.harvest(conversation, request_index, emit).await;
        }

        if trailing_error(conversation) == Some(MessageErrorKind::ContextLengthExceeded) {
            let context_errors = messages_since_kickoff(conversation)?
                .iter()
                .filter(|message| {
                    message.error_kind() == Some(MessageErrorKind::ContextLengthExceeded)
                })
                .count();
            if context_errors > MAX_CONTEXT_ERROR_COMPACTIONS {
                return not_applicable();
            }
            self.announce_automatic(emit);
            return self
                .standalone(
                    messages,
                    messages.len(),
                    None,
                    latest_prompt(messages),
                    false,
                    Vec::new(),
                    emit,
                )
                .await;
        }

        let turn = messages_since_kickoff(conversation)?;
        if self.compact_tool {
            if let Some(response) = answer_compact_calls(turn) {
                return applied([E::from(emit.message(response))]);
            }
        }
        if has_outstanding_tool_calls(turn) {
            return not_applicable();
        }
        if self.compact_tool && compact_tool_requested(turn)? {
            Self::announce_progress(emit);
        } else {
            if proactive_compaction_tokens(
                session,
                conversation,
                self.estimator.as_ref(),
                self.context_limit,
                self.threshold,
            )
            .await?
            .is_none()
                || !replied_since_last_summary(conversation)
                || !has_history_beyond_prompt(messages)
            {
                return not_applicable();
            }
            self.announce_automatic(emit);
        }
        match self.mode {
            CompactionMode::InBand => applied(self.request_effects(messages, false)?),
            CompactionMode::Standalone => {
                self.standalone(
                    messages,
                    messages.len(),
                    None,
                    latest_prompt(messages),
                    false,
                    Vec::new(),
                    emit,
                )
                .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::MachineSession;
    use crate::operation::{ConversationEffect, Emitter, Operation, OperationResult, RunStatus};
    use async_trait::async_trait;
    use oi_kit_provider_types::conversation::token_usage::{ProviderUsage, Usage};
    use std::sync::Arc;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    struct Session;

    impl MachineSession for Session {
        fn id(&self) -> &str {
            "session"
        }

        fn conversation(&self) -> Option<&Conversation> {
            None
        }
    }

    struct EmptyModel;

    #[async_trait]
    impl CompactionModel for EmptyModel {
        async fn complete(
            &self,
            _system: &str,
            _messages: &[Message],
        ) -> Result<(Message, ProviderUsage), ProviderError> {
            Ok((
                Message::assistant().with_text("  "),
                ProviderUsage::new("fake-model".to_string(), Usage::default()),
            ))
        }
    }

    struct FixedEstimator;

    #[async_trait]
    impl TokenEstimator for FixedEstimator {
        async fn count_chat_tokens(&self, _system: &str, _messages: &[Message]) -> usize {
            9
        }

        async fn count_text_tokens(&self, _text: &str) -> usize {
            4
        }
    }

    enum TestEffect {
        Usage(Box<ProviderUsage>),
        Message(Box<Message>),
        Conversation(Box<ConversationEffect>),
    }

    impl From<Message> for TestEffect {
        fn from(message: Message) -> Self {
            TestEffect::Message(Box::new(message))
        }
    }

    impl From<ConversationEffect> for TestEffect {
        fn from(effect: ConversationEffect) -> Self {
            TestEffect::Conversation(Box::new(effect))
        }
    }

    impl InferenceEffect for TestEffect {
        fn record_usage(usage: ProviderUsage) -> Self {
            TestEffect::Usage(Box::new(usage))
        }
    }

    impl CompactionEffect for TestEffect {}

    #[tokio::test]
    async fn standalone_empty_summary_records_usage_and_keeps_history() {
        let operation =
            CompactionOperation::new(Arc::new(EmptyModel), Arc::new(FixedEstimator), 100_000, 0.8);
        let conversation = Conversation::new_unvalidated([
            Message::user().with_text("please read the file"),
            Message::assistant().with_error(
                MessageErrorKind::ContextLengthExceeded,
                "context length exceeded",
            ),
        ]);
        let (tx, _rx) = mpsc::unbounded_channel();
        let emit = Emitter::new(tx, CancellationToken::new());

        let result = operation.run(&Session, &conversation, &emit).await.unwrap();
        let OperationResult::Applied(step) = result else {
            panic!("expected standalone compaction to run");
        };
        assert_eq!(step.status, RunStatus::Yielded);

        let usage = step
            .effects
            .iter()
            .find_map(|effect| match effect {
                TestEffect::Usage(usage) => Some(usage.as_ref()),
                _ => None,
            })
            .expect("empty summary should still record provider usage");
        assert_eq!(usage.usage.input_tokens, Some(9));
        assert_eq!(usage.usage.output_tokens, Some(4));
        assert_eq!(usage.usage.total_tokens, Some(13));

        assert!(step.effects.iter().any(|effect| match effect {
            TestEffect::Message(message) => message.content.iter().any(|content| {
                content
                    .as_error()
                    .is_some_and(|error| error.message.contains("empty summary"))
            }),
            _ => false,
        }));
        assert!(step.effects.iter().all(|effect| {
            !matches!(
                effect,
                TestEffect::Conversation(effect)
                    if matches!(effect.as_ref(), ConversationEffect::ReplaceConversation(_))
            )
        }));
    }
}
