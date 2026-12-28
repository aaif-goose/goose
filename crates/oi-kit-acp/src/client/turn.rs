use crate::client::{AcpAgent, TurnEvent};
use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::future::BoxFuture;
use futures::StreamExt;
use oi_kit_agent::inference::InferenceEffect;
use oi_kit_agent::machine::{interrupted_tool_responses, MachineSession};
use oi_kit_agent::operation::{
    applied, not_applicable, yielded_with, ConversationEffect, Emitter, Operation, OperationResult,
    COMPLETED, SUBMITTED, TURN,
};
use oi_kit_provider_types::conversation::message::{InferenceMetadata, Message, MessageContent};
use oi_kit_provider_types::conversation::token_usage::{ProviderStats, ProviderUsage};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::permission::Permission;
use rmcp::model::Role;
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const INTERRUPTED: &str =
    "The previous turn was interrupted before the agent finished. Its input was not sent again.";

/// Built once per run of the machine: input that another instance submitted and did not
/// complete was cut off when that run died, and is not sent again.
pub struct AcpTurn {
    agent: Arc<AcpAgent>,
    name: String,
    model: String,
    memo: Mutex<Option<String>>,
    auto_approve: Box<dyn Fn() -> bool + Send + Sync>,
    before_prompt: Box<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>,
    submitted: Mutex<HashSet<String>>,
    output: Mutex<Conversation>,
}

// A message the agent cannot see ends the input and is not skipped the way turn context
// is: an old message that was never answered would otherwise be sent with the new one,
// across the error the user was shown for it.
pub fn pending_input(messages: &[Message]) -> usize {
    let mut start = messages.len();
    for (index, message) in messages.iter().enumerate().rev() {
        if message.is_turn_context() {
            continue;
        }
        if message.role != Role::User || !message.is_agent_visible() || message.is_tool_response() {
            break;
        }
        start = index;
    }
    start
}

fn unanswered(messages: &[Message]) -> impl Iterator<Item = (&String, &Message)> {
    messages.iter().filter_map(|message| {
        let noted = |key| message.metadata.operation_note(TURN, key).is_some();
        (noted(SUBMITTED) && !noted(COMPLETED)).then_some((message.id.as_ref()?, message))
    })
}

fn note<E: From<ConversationEffect>>(id: &str, key: &str, value: serde_json::Value) -> E {
    E::from(ConversationEffect::SetMessageOperationNote {
        message_id: id.to_string(),
        operation: TURN.to_string(),
        key: key.to_string(),
        value,
    })
}

// Always the last effects of a batch: effects are saved one at a time, and input that
// is completed is not looked at again.
fn completed<E: From<ConversationEffect>>(ids: &[&String], reason: &str) -> Vec<E> {
    ids.iter()
        .map(|id| note(id, COMPLETED, json!(reason)))
        .collect()
}

impl AcpTurn {
    pub fn new(
        agent: Arc<AcpAgent>,
        name: String,
        model: String,
        memo: Option<String>,
        auto_approve: impl Fn() -> bool + Send + Sync + 'static,
        before_prompt: impl Fn() -> BoxFuture<'static, Result<()>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            agent,
            name,
            model,
            memo: Mutex::new(memo),
            auto_approve: Box::new(auto_approve),
            before_prompt: Box::new(before_prompt),
            submitted: Mutex::default(),
            output: Mutex::default(),
        }
    }

    fn take_output<E: From<Message>>(&self, emit: &Emitter) -> Vec<E> {
        let output = std::mem::take(&mut *self.output.lock().unwrap());
        // `pending_tool_requests` is of no use here: it leaves out requests that were
        // dispatched outside goose, which every request of the agent is.
        let mut closed: HashSet<&str> = output
            .iter()
            .flat_map(Message::get_tool_response_ids)
            .collect();
        let open = output
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(MessageContent::as_tool_request)
            .filter(|request| closed.insert(&request.id));
        let interrupted = interrupted_tool_responses(open).map(|responses| emit.message(responses));
        output.into_iter().chain(interrupted).map(E::from).collect()
    }

    fn failed<E>(&self, error: ProviderError, ids: &[&String], emit: &Emitter) -> Vec<E>
    where
        E: From<Message> + From<ConversationEffect>,
    {
        let mut effects = self.take_output(emit);
        effects.push(E::from(emit.message(Message::from_provider_error(&error))));
        effects.extend(completed(ids, "error"));
        effects
    }
}

#[async_trait]
impl<S, E> Operation<S, E> for AcpTurn
where
    S: MachineSession,
    E: InferenceEffect + From<ConversationEffect>,
{
    fn name(&self) -> &'static str {
        TURN
    }

    async fn finalize_cancellation(
        &self,
        _session: &S,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Vec<E> {
        let submitted = self.submitted.lock().unwrap().clone();
        let pending: Vec<_> = unanswered(conversation.messages())
            .map(|(id, _)| id)
            .filter(|id| submitted.contains(*id))
            .collect();
        if pending.is_empty() {
            return Vec::new();
        }
        self.agent.cancel().await;
        let mut effects = self.take_output(emit);
        effects.extend(completed(&pending, "cancelled"));
        effects
    }

    async fn run(
        &self,
        _session: &S,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let messages = conversation.messages();
        let submitted = self.submitted.lock().unwrap().clone();
        let (pending, stale): (Vec<_>, Vec<_>) =
            unanswered(messages).partition(|(id, _)| submitted.contains(*id));

        let unsubmitted = messages[pending_input(messages)..]
            .iter()
            .filter(|message| {
                !message.is_turn_context()
                    && message.metadata.operation_note(TURN, SUBMITTED).is_none()
            })
            .map(|message| message.id.as_ref().context("input message has no id"))
            .collect::<Result<Vec<_>>>()?;
        // Saved before anything is sent, so input the agent may have seen can be told
        // from input it never got when a run dies. Ahead of the notice as well: the
        // notice ends the input, and from then on only these notes find it again.
        let mut effects: Vec<E> = unsubmitted
            .iter()
            .map(|id| note(id, SUBMITTED, json!(true)))
            .collect();
        if !stale.is_empty() {
            let notice = Message::assistant().with_text(INTERRUPTED).user_only();
            effects.push(E::from(emit.message(notice)));
            let (ids, _): (Vec<_>, Vec<_>) = stale.into_iter().unzip();
            effects.extend(completed(&ids, "interrupted"));
        }
        if !unsubmitted.is_empty() {
            self.submitted
                .lock()
                .unwrap()
                .extend(unsubmitted.into_iter().cloned());
            return applied(effects);
        }
        if !effects.is_empty() {
            return yielded_with(effects);
        }
        if pending.is_empty() {
            return not_applicable();
        }

        let (ids, to_send): (Vec<_>, Vec<_>) = pending.into_iter().unzip();
        let mut input = Message::user();
        for message in to_send {
            let content = message.agent_visible_content().content.into_iter();
            input.content.extend(content.filter(|content| {
                matches!(content, MessageContent::Text(_) | MessageContent::Image(_))
            }));
        }
        if input.content.is_empty() {
            return applied(completed(&ids, "empty"));
        }

        if let Err(error) = (self.before_prompt)().await {
            let error = ProviderError::RequestFailed(error.to_string());
            return applied(self.failed(error, &ids, emit));
        }

        let stamp = InferenceMetadata {
            provider: self.name.clone(),
            requested_model: self.model.clone(),
            resolved_model: None,
            provider_session_id: self.agent.snapshot().session_id,
        };
        let memo = self.memo.lock().unwrap().take();
        let mut without_memo = memo.is_some().then(|| input.clone());
        let mut attempt = input;
        if let Some(memo) = memo {
            // Not `with_text`, which would normalise what the earlier messages said.
            attempt.content.insert(0, MessageContent::text(memo));
        }

        let started = Instant::now();
        let mut first_message = None;
        'attempt: loop {
            let mut events = match self.agent.prompt(&attempt).await {
                Ok(events) => events,
                Err(error) => {
                    let error =
                        ProviderError::RequestFailed(format!("Failed to send ACP prompt: {error}"));
                    return applied(self.failed(error, &ids, emit));
                }
            };
            let mut first = true;
            while let Some(event) = events.next().await {
                match event {
                    TurnEvent::Message(message) => {
                        first_message.get_or_insert_with(|| started.elapsed());
                        let message =
                            emit.message(message.with_inference_if_assistant(stamp.clone()));
                        self.output.lock().unwrap().push(message);
                    }
                    TurnEvent::Permission { id, card } => {
                        if (self.auto_approve)() {
                            self.agent
                                .answer_permission(&id, Permission::AllowOnce)
                                .await;
                        } else {
                            // Not saved: a card in the conversation is published again
                            // when it is saved.
                            emit.message(card);
                        }
                    }
                    TurnEvent::End { stop_reason, usage } => {
                        let mut effects = self.take_output(emit);
                        let stats = ProviderStats {
                            elapsed_ms: Some(started.elapsed().as_millis() as u64),
                            time_to_first_token_ms: first_message
                                .map(|waited| waited.as_millis() as u64),
                            ..Default::default()
                        };
                        effects.extend(usage.map(|usage| {
                            let usage = ProviderUsage::new(self.model.clone(), usage);
                            E::record_request_usage(
                                usage.with_stats(stats),
                                &self.name,
                                &self.model,
                            )
                        }));
                        effects.extend(completed(&ids, &stop_reason));
                        return applied(effects);
                    }
                    TurnEvent::Failed(error) => {
                        // The memo is the one part of the prompt the user did not write,
                        // so a prompt the agent turns down outright is tried without it.
                        let retry = first && !error.is_auth_required();
                        if let Some(input) = without_memo.take().filter(|_| retry) {
                            attempt = input;
                            continue 'attempt;
                        }
                        let error = if error.is_auth_required() {
                            ProviderError::Authentication(error.to_string())
                        } else {
                            ProviderError::RequestFailed(error.to_string())
                        };
                        return applied(self.failed(error, &ids, emit));
                    }
                }
                first = false;
            }
            let error = ProviderError::RequestFailed("The agent closed the connection".to_string());
            return applied(self.failed(error, &ids, emit));
        }
    }
}
