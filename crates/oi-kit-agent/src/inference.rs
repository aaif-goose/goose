//! Provider inference operation for the unrolled agent loop.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use async_trait::async_trait;
use futures::StreamExt;
use oi_kit_provider_types::base::Provider;
use oi_kit_provider_types::conversation::message::{InferenceMetadata, Message, MessageContent};
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use oi_kit_provider_types::conversation::{
    effective_role, fix_conversation, merge_consecutive_messages_for_request, Conversation,
    EffectiveRole,
};
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::model::ModelConfig;
use tracing_futures::Instrument;

use crate::machine::MachineSession;
use crate::operation::{
    applied, messages_since_kickoff, not_applicable, trailing_error, Emitter, Inference,
    InferenceInput, Operation, OperationResult, CLIENT_LOG,
};
use crate::tool_call_state::add_error_response;
use oi_kit_provider_types::maybe_send::{MaybeSend, MaybeSync};
#[cfg(not(target_arch = "wasm32"))]
use oi_kit_provider_types::thinking::ThinkingEffort;

pub struct PreparedInferenceRequest {
    pub system_prompt: String,
    pub tools: Vec<rmcp::model::Tool>,
    pub additional_messages: Vec<Message>,
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait InferenceRequestPreparer<S>: MaybeSend + MaybeSync {
    async fn prepare_session(&self, _session: &S) -> Result<Option<S>> {
        Ok(None)
    }

    async fn prepare(
        &self,
        session: &S,
        conversation: &Conversation,
        input: InferenceInput,
    ) -> Result<PreparedInferenceRequest>;
}

pub struct IdentityInferenceRequestPreparer;

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<S: MaybeSync> InferenceRequestPreparer<S> for IdentityInferenceRequestPreparer {
    async fn prepare(
        &self,
        _session: &S,
        _conversation: &Conversation,
        input: InferenceInput,
    ) -> Result<PreparedInferenceRequest> {
        Ok(PreparedInferenceRequest {
            system_prompt: input
                .prompt_parts
                .into_iter()
                .map(|(_, part)| part)
                .collect::<Vec<_>>()
                .join("\n\n"),
            tools: input.tools,
            additional_messages: Vec::new(),
        })
    }
}

pub trait InferenceEffect: From<Message> + MaybeSend + 'static {
    fn record_usage(usage: ProviderUsage) -> Self;
}

fn is_thinking(content: &MessageContent) -> bool {
    matches!(
        content,
        MessageContent::Thinking(_) | MessageContent::RedactedThinking(_)
    )
}

fn drop_repeated_tool_call_thinking(accumulator: &Conversation, chunk: &mut Message) {
    if !chunk
        .content
        .iter()
        .any(|content| matches!(content, MessageContent::ToolRequest(_)))
    {
        return;
    }
    let prior: Vec<&MessageContent> = accumulator
        .iter()
        .filter(|message| message.role == chunk.role)
        .flat_map(|message| message.content.iter())
        .filter(|content| is_thinking(content))
        .collect();
    chunk
        .content
        .retain(|content| !(is_thinking(content) && prior.contains(&content)));
}

fn pending_operation_logs(messages: &[Message]) -> Vec<String> {
    let mut seen = messages
        .iter()
        .flat_map(|message| message.metadata.operation_logs.iter().cloned())
        .collect::<HashSet<_>>();
    let mut logs = Vec::new();

    for (operation, line) in messages
        .iter()
        .filter_map(|message| message.metadata.operations.as_deref())
        .flat_map(|operations| operations.iter())
        .filter_map(|(operation, notes)| {
            notes
                .get(CLIENT_LOG)
                .and_then(serde_json::Value::as_str)
                .map(|line| (operation, line))
        })
    {
        let log = format!("ops_{operation}: {line}");
        if seen.insert(log.clone()) {
            logs.push(log);
        }
    }

    logs
}

fn attach_operation_logs(message: &mut Message, logs: &mut Vec<String>) {
    if message.role == rmcp::model::Role::Assistant && !logs.is_empty() {
        message.metadata.operation_logs = std::mem::take(logs);
    }
}

pub fn chat_span(
    provider: &dyn Provider,
    model_config: &ModelConfig,
    session_id: &str,
    purpose: &'static str,
) -> tracing::Span {
    let span = tracing::info_span!(
        target: "goose::state_machine",
        "chat",
        "gen_ai.operation.name" = "chat",
        "gen_ai.provider.name" = %provider.get_name(),
        "gen_ai.request.model" = %model_config.model_name,
        "gen_ai.request.temperature" = tracing::field::Empty,
        "gen_ai.request.max_tokens" = tracing::field::Empty,
        "gen_ai.response.model" = tracing::field::Empty,
        "gen_ai.response.finish_reasons" = tracing::field::Empty,
        "gen_ai.response.id" = tracing::field::Empty,
        "gen_ai.request.id" = tracing::field::Empty,
        "gen_ai.usage.input_tokens" = tracing::field::Empty,
        "gen_ai.usage.output_tokens" = tracing::field::Empty,
        "goose.chat.purpose" = purpose,
        "error.type" = tracing::field::Empty,
        session.id = %session_id,
    );
    record_request_params(&span, model_config);
    span
}

pub(crate) fn is_empty_response(message: &Message) -> bool {
    !message.metadata.output_token_limit_reached
        && message.content.iter().all(|content| match content {
            MessageContent::Text(text) => text.text.trim().is_empty(),
            MessageContent::Thinking(thinking) => {
                thinking.thinking.trim().is_empty() && thinking.signature.is_empty()
            }
            _ => false,
        })
}

pub fn ends_with_successful_tool_response(messages: &[Message]) -> bool {
    let Some(message) = messages.last() else {
        return false;
    };
    let mut tool_responses = message
        .content
        .iter()
        .filter_map(MessageContent::as_tool_response)
        .peekable();
    tool_responses.peek().is_some()
        && tool_responses.all(|tool_response| {
            tool_response
                .tool_result
                .as_ref()
                .is_ok_and(|result| !result.is_error.unwrap_or(false))
        })
}

fn record_request_params(span: &tracing::Span, model_config: &ModelConfig) {
    if let Some(temperature) = model_config.temperature {
        span.record("gen_ai.request.temperature", temperature as f64);
    }
    if let Some(max_tokens) = model_config.max_tokens {
        span.record("gen_ai.request.max_tokens", max_tokens as i64);
    }
}

pub fn record_chat_usage(span: &tracing::Span, usage: &ProviderUsage) {
    span.record("gen_ai.response.model", usage.model.as_str());
    if let Some(tokens) = usage.usage.input_tokens {
        span.record("gen_ai.usage.input_tokens", tokens);
    }
    if let Some(tokens) = usage.usage.output_tokens {
        span.record("gen_ai.usage.output_tokens", tokens);
    }
    if let Some(tokens) = usage.usage.cache_read_input_tokens {
        span.record("gen_ai.usage.cache_read.input_tokens", tokens);
    }
    if let Some(tokens) = usage.usage.cache_write_input_tokens {
        span.record("gen_ai.usage.cache_creation.input_tokens", tokens);
    }
    if let Some(reasons) = &usage.finish_reasons {
        let reasons_json = serde_json::to_string(reasons).unwrap_or_default();
        span.record("gen_ai.response.finish_reasons", reasons_json.as_str());
    }
    if let Some(id) = &usage.response_id {
        span.record("gen_ai.response.id", id.as_str());
    }
    if let Some(id) = &usage.request_id {
        span.record("gen_ai.request.id", id.as_str());
    }
}

fn unadvertised_tool_responses(
    reply: &Conversation,
    tools: &[rmcp::model::Tool],
) -> Option<Message> {
    let mut available_tools = tools
        .iter()
        .map(|tool| tool.name.as_ref())
        .collect::<Vec<_>>();
    available_tools.sort_unstable();
    available_tools.dedup();
    let available_tools = available_tools.join(", ");
    let mut tool_responses = Message::user();
    for request in reply
        .iter()
        .filter(|message| message.role == rmcp::model::Role::Assistant)
        .flat_map(|message| &message.content)
        .filter_map(MessageContent::as_tool_request)
        .filter(|request| !request.was_executed_externally())
    {
        let Ok(tool_call) = &request.tool_call else {
            continue;
        };
        if !tools.iter().any(|tool| tool.name == tool_call.name) {
            add_error_response(
                &mut tool_responses,
                request,
                &format!(
                    "Tool '{}' was not available in this request. Available tools: [{available_tools}].",
                    tool_call.name
                ),
            );
        }
    }
    (!tool_responses.content.is_empty()).then_some(tool_responses)
}

#[derive(Default)]
struct InferenceOutput {
    accumulator: Conversation,
    additional_messages: Vec<Message>,
    usage: Vec<ProviderUsage>,
}

pub struct InferenceRunner<'a, S, E> {
    provider: Arc<dyn Provider>,
    model_config: ModelConfig,
    request_preparer: Arc<dyn InferenceRequestPreparer<S> + 'a>,
    output: Mutex<InferenceOutput>,
    effect: std::marker::PhantomData<fn() -> E>,
}

/// The agent-visible conversation as the provider sees it: tool requests left
/// with no response from an earlier turn are dropped, since nothing will respond to them now.
fn messages_for_provider(
    conversation: &Conversation,
    turn: &[Message],
    keep_empty_messages: bool,
) -> Vec<Message> {
    let tool_response_ids: HashSet<&str> = conversation
        .messages()
        .iter()
        .flat_map(|message| message.get_tool_response_ids())
        .collect();
    let start = conversation.len() - turn.len();
    conversation
        .messages()
        .iter()
        .enumerate()
        .filter(|(_, message)| message.is_agent_visible())
        .map(|(index, message)| {
            let mut message = message.agent_visible_content();
            if index < start {
                message.content.retain(|content| match content {
                    MessageContent::ToolRequest(request) => {
                        tool_response_ids.contains(request.id.as_str())
                    }
                    _ => true,
                });
            }
            message
        })
        .filter(|message| keep_empty_messages || !message.content.is_empty())
        .collect()
}

/// A gateway provider can serve several models, so the provider name alone does
/// not identify who produced a reply.
fn produced_by(inference: &InferenceMetadata, provider: &str, model: &str) -> bool {
    inference.provider == provider && inference.requested_model == model
}

/// Signed reasoning only verifies with the provider account and model that produced it.
fn drop_foreign_signed_thinking(messages: &mut [Message], provider: &str, model: &str) {
    for message in messages {
        if message
            .metadata
            .inference
            .as_ref()
            .is_some_and(|inference| !produced_by(inference, provider, model))
        {
            message.content.retain(|content| match content {
                MessageContent::Thinking(thinking) => thinking.signature.is_empty(),
                MessageContent::RedactedThinking(_) => false,
                _ => true,
            });
        }
    }
}

fn latest_provider_session_id<'a>(
    conversation: &'a Conversation,
    provider: &str,
    model: &str,
) -> Option<&'a str> {
    conversation
        .messages()
        .iter()
        .rev()
        .find_map(|message| message.metadata.inference.as_ref())
        .filter(|inference| produced_by(inference, provider, model))
        .and_then(|inference| inference.provider_session_id.as_deref())
}

fn ends_with_provider_turn(messages: &[Message]) -> bool {
    messages.last().is_some_and(|message| {
        matches!(
            effective_role(message),
            EffectiveRole::User | EffectiveRole::Tool
        )
    })
}

fn should_infer(conversation: &Conversation, turn: &[Message]) -> bool {
    let projected = messages_for_provider(conversation, turn, true);
    if projected
        .last()
        .is_some_and(|message| message.content.is_empty())
    {
        return false;
    }
    ends_with_provider_turn(&messages_for_provider(conversation, turn, false))
}

/// The output cap applied to an in-band compaction summary. Without it a
/// reasoning model spends thousands of thinking tokens and minutes of latency
/// on an internal summarization step (#13912). Unused on wasm32, where the
/// compaction module is not compiled.
#[cfg(not(target_arch = "wasm32"))]
const INBAND_COMPACTION_MAX_TOKENS: i32 = 2048;

/// Request params that carry a native reasoning override. On
/// Responses-formatted requests these take precedence over the internal
/// `thinking_effort` key, so the compaction copy must drop them for its
/// chosen effort to reach the wire.
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_REASONING_PARAM_KEYS: [&str; 2] = ["reasoning", "reasoning_effort"];

/// The model config an in-band compaction turn infers with: a bounded output
/// cap and the least thinking effort the provider accepts, so the summary
/// cannot balloon into unbounded reasoning while the live prefix keeps its
/// cache (#13912). Unused on wasm32, where the compaction module is not
/// compiled.
///
/// The effort is provider-aware rather than a blanket `Off`:
/// - codex models reject `none` outright, so they get `Low` — the minimum
///   their CLI accepts;
/// - Anthropic disables thinking-block replay under `Off`, which would drop
///   the cached message prefix right when the request carries nearly the
///   whole context — so the session's own effort is kept and only the output
///   cap applies;
/// - everything else gets `Off`.
#[cfg(not(target_arch = "wasm32"))]
fn compaction_model_config(model_config: &ModelConfig, provider_name: &str) -> ModelConfig {
    let mut config = model_config.clone();

    // Native reasoning overrides would out-rank the internal thinking_effort
    // key on Responses-formatted requests; drop them so the effort below is
    // the effective one.
    if let Some(params) = config.request_params.as_mut() {
        for key in NATIVE_REASONING_PARAM_KEYS {
            params.remove(key);
        }
    }

    let effort = if provider_name == "codex" {
        Some(ThinkingEffort::Low)
    } else if provider_name == oi_kit_provider_types::formats::anthropic::ANTHROPIC_PROVIDER_NAME {
        None
    } else if matches!(
        provider_name,
        "google" | "gemini_oauth" | "gcp_vertex_ai" | "gemini-cli"
    ) {
        Some(oi_kit_provider_types::formats::google::min_thinking_effort(
            &config.model_name,
        ))
    } else {
        Some(ThinkingEffort::Off)
    };
    if let Some(effort) = effort {
        config = config.with_thinking_effort(effort);
    }

    let max_tokens = model_config
        .max_tokens
        .map_or(INBAND_COMPACTION_MAX_TOKENS, |limit| {
            limit.min(INBAND_COMPACTION_MAX_TOKENS)
        });
    config.with_max_tokens(Some(max_tokens))
}

fn inference_span(provider: &dyn Provider, model_config: &ModelConfig) -> tracing::Span {
    let span = tracing::info_span!(
        target: "goose::state_machine",
        "chat",
        "gen_ai.operation.name" = "chat",
        "gen_ai.provider.name" = %provider.get_name(),
        "gen_ai.request.model" = %model_config.model_name,
        "gen_ai.request.temperature" = tracing::field::Empty,
        "gen_ai.request.max_tokens" = tracing::field::Empty,
        "gen_ai.response.model" = tracing::field::Empty,
        "gen_ai.response.finish_reasons" = tracing::field::Empty,
        "gen_ai.response.id" = tracing::field::Empty,
        "gen_ai.request.id" = tracing::field::Empty,
        "gen_ai.usage.input_tokens" = tracing::field::Empty,
        "gen_ai.usage.output_tokens" = tracing::field::Empty,
        "error.type" = tracing::field::Empty,
    );
    record_request_params(&span, model_config);
    span
}

impl<'a, S: MaybeSync, E: InferenceEffect> InferenceRunner<'a, S, E> {
    pub fn new(provider: Arc<dyn Provider>, model_config: ModelConfig) -> Self {
        Self {
            provider,
            model_config,
            request_preparer: Arc::new(IdentityInferenceRequestPreparer),
            output: Mutex::new(InferenceOutput::default()),
            effect: std::marker::PhantomData,
        }
    }

    pub fn with_request_preparer(
        mut self,
        request_preparer: Arc<dyn InferenceRequestPreparer<S> + 'a>,
    ) -> Self {
        self.request_preparer = request_preparer;
        self
    }

    fn output(&self) -> MutexGuard<'_, InferenceOutput> {
        self.output.lock().unwrap()
    }

    fn take_output(&self) -> Vec<E> {
        let output = std::mem::take(&mut *self.output());
        let mut effects: Vec<E> = output
            .additional_messages
            .into_iter()
            .map(E::from)
            .collect();
        effects.extend(output.usage.into_iter().map(E::record_usage));
        effects.extend(output.accumulator.into_iter().map(E::from));
        effects
    }

    fn emit_message(&self, message: Message, emit: &Emitter) {
        let message = message.with_generated_id_if_missing();
        self.output().accumulator.push(message.clone());
        emit.message(message);
    }

    fn answer_unadvertised_tool_calls(&self, tools: &[rmcp::model::Tool], emit: &Emitter) {
        let unadvertised = unadvertised_tool_responses(&self.output().accumulator, tools);
        if let Some(tool_responses) = unadvertised {
            self.emit_message(tool_responses, emit);
        }
    }

    fn error_outcome(
        &self,
        err: &ProviderError,
        tools: &[rmcp::model::Tool],
        operation_logs: &mut Vec<String>,
        hide_response: bool,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        if !hide_response {
            self.answer_unadvertised_tool_calls(tools, emit);
        }
        tracing::Span::current().record("error.type", err.telemetry_type());
        tracing::error!("LLM provider error: {err}");
        let mut message = Message::from_provider_error(err);
        attach_operation_logs(&mut message, operation_logs);
        if hide_response {
            message.metadata.user_visible = false;
            self.output()
                .accumulator
                .push(message.with_generated_id_if_missing());
        } else {
            self.emit_message(message, emit);
        }
        applied(self.take_output())
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<S: MaybeSync, E: InferenceEffect> Operation<S, E> for InferenceRunner<'_, S, E> {
    fn name(&self) -> &'static str {
        "llm"
    }

    async fn finalize_cancellation(
        &self,
        _session: &S,
        _conversation: &Conversation,
        _emit: &Emitter,
    ) -> Vec<E> {
        self.take_output()
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<S: MachineSession, E: InferenceEffect> Inference<S, E> for InferenceRunner<'_, S, E> {
    fn applies(&self, conversation: &Conversation) -> bool {
        let Ok(turn) = messages_since_kickoff(conversation) else {
            return false;
        };
        trailing_error(conversation).is_none() && should_infer(conversation, turn)
    }

    async fn prepare_session(&self, session: &S) -> Result<Option<S>> {
        self.request_preparer.prepare_session(session).await
    }

    async fn infer(
        &self,
        session: &S,
        conversation: &Conversation,
        input: InferenceInput,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let messages = messages_since_kickoff(conversation)?;
        if trailing_error(conversation).is_some() {
            return not_applicable();
        }

        if !should_infer(conversation, messages) {
            return not_applicable();
        }
        let mut operation_logs = pending_operation_logs(messages);
        let mut messages_for_provider = messages_for_provider(conversation, messages, false);
        let hide_response = conversation
            .messages()
            .iter()
            .rev()
            .find(|message| message.is_agent_visible())
            .is_some_and(|message| message.metadata.hide_response);

        let session_config = session
            .thinking_effort()
            .map(|effort| self.model_config.clone().with_thinking_effort(effort))
            .unwrap_or_else(|| self.model_config.clone());

        // In-band compaction only exists on non-wasm targets (the compaction
        // module is not compiled for wasm32); there the turn keeps the
        // session's model config unchanged.
        #[cfg(not(target_arch = "wasm32"))]
        let model_config = if crate::compaction::awaits_compaction_reply(conversation) {
            compaction_model_config(&session_config, self.provider.get_name())
        } else {
            session_config
        };
        #[cfg(target_arch = "wasm32")]
        let model_config = session_config;
        let span = inference_span(self.provider.as_ref(), &model_config);

        async {
            let PreparedInferenceRequest {
                system_prompt,
                tools,
                additional_messages,
            } = self
                .request_preparer
                .prepare(session, conversation, input)
                .await?;

            for message in &additional_messages {
                messages_for_provider.push(message.clone());
            }
            self.output().additional_messages = additional_messages;

            let provider_name = self.provider.get_name();
            let model_name = model_config.model_name.as_str();
            drop_foreign_signed_thinking(&mut messages_for_provider, provider_name, model_name);
            if let Some(session_id) =
                latest_provider_session_id(conversation, provider_name, model_name)
            {
                if let Err(error) = self.provider.resume(session_id).await {
                    tracing::warn!(
                        provider = provider_name,
                        %error,
                        "Could not resume provider session; continuing with a handoff"
                    );
                }
            }

            let projected =
                Conversation::new_unvalidated(messages_for_provider).agent_visible_messages();
            let (fixed, _) = fix_conversation(Conversation::new_unvalidated(projected));
            let conversation_for_provider = Conversation::new_unvalidated(
                merge_consecutive_messages_for_request(fixed.messages().clone()),
            );
            let attempt_start = self.output().usage.len();
            let stream = self
                .provider
                .stream(
                    &model_config,
                    &system_prompt,
                    conversation_for_provider.messages(),
                    &tools,
                )
                .await;

            let mut stream = match stream {
                Ok(stream) => stream,
                Err(err) => {
                    return self.error_outcome(
                        &err,
                        &tools,
                        &mut operation_logs,
                        hide_response,
                        emit,
                    )
                }
            };

            let requested_model = model_config.model_name.clone();
            let resolved_model = self
                .provider
                .fetch_model_info(&requested_model)
                .await
                .ok()
                .and_then(|model_info| model_info.resolved_model);
            let provider_session_id = self.provider.provider_session_id();
            let inference = Some(InferenceMetadata {
                provider: self.provider.get_name().to_string(),
                requested_model,
                resolved_model,
                provider_session_id,
            });

            let mut tool_request_ids = HashSet::new();
            while let Some(result) = stream.next().await {
                let (msg_opt, usage_opt) = match result {
                    Ok(chunk) => chunk,
                    Err(err) => {
                        return self.error_outcome(
                            &err,
                            &tools,
                            &mut operation_logs,
                            hide_response,
                            emit,
                        )
                    }
                };
                if let Some(usage) = usage_opt {
                    record_chat_usage(&tracing::Span::current(), &usage);
                    let mut output = self.output();
                    output.usage.truncate(attempt_start);
                    output.usage.push(usage);
                }
                if let Some(mut chunk) = msg_opt {
                    if let Some(inference) = &inference {
                        chunk = chunk.with_inference_if_assistant(inference.clone());
                    }
                    chunk.content.retain(|content| match content {
                        MessageContent::ToolRequest(request) => {
                            tool_request_ids.insert(request.id.clone())
                        }
                        _ => true,
                    });
                    drop_repeated_tool_call_thinking(&self.output().accumulator, &mut chunk);
                    if chunk.content.is_empty() && !chunk.metadata.output_token_limit_reached {
                        self.output().accumulator.push(chunk);
                    } else if hide_response {
                        chunk.metadata.user_visible = false;
                        self.output()
                            .accumulator
                            .push(chunk.with_generated_id_if_missing());
                    } else {
                        attach_operation_logs(&mut chunk, &mut operation_logs);
                        self.emit_message(chunk, emit);
                    }
                }
            }

            let empty_output = self.output().accumulator.iter().all(is_empty_response);
            if empty_output && !emit.cancel_token().is_cancelled() {
                let mut message = Message::assistant();
                attach_operation_logs(&mut message, &mut operation_logs);
                self.output().accumulator = Conversation::new_unvalidated([message]);
            }
            if !hide_response {
                self.answer_unadvertised_tool_calls(&tools, emit);
            }
            applied(self.take_output())
        }
        .instrument(span)
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_session_id_comes_only_from_latest_inference() {
        let conversation = Conversation::new_unvalidated([
            Message::assistant().with_inference(InferenceMetadata {
                provider: "provider-a".to_string(),
                requested_model: "model".to_string(),
                resolved_model: None,
                provider_session_id: Some("session-a".to_string()),
            }),
            Message::assistant().with_inference(InferenceMetadata {
                provider: "provider-b".to_string(),
                requested_model: "model".to_string(),
                resolved_model: None,
                provider_session_id: Some("session-b".to_string()),
            }),
        ]);

        assert_eq!(
            latest_provider_session_id(&conversation, "provider-b", "model"),
            Some("session-b")
        );
        assert_eq!(
            latest_provider_session_id(&conversation, "provider-a", "model"),
            None
        );
    }

    fn inference(provider: &str, model: &str, session_id: &str) -> InferenceMetadata {
        InferenceMetadata {
            provider: provider.to_string(),
            requested_model: model.to_string(),
            resolved_model: None,
            provider_session_id: Some(session_id.to_string()),
        }
    }

    #[test]
    fn provider_session_id_is_not_resumed_for_another_model_on_the_same_provider() {
        let conversation = Conversation::new_unvalidated([Message::assistant()
            .with_inference(inference("databricks_v2", "claude-opus", "opus-session"))]);

        assert_eq!(
            latest_provider_session_id(&conversation, "databricks_v2", "claude-opus"),
            Some("opus-session")
        );
        assert_eq!(
            latest_provider_session_id(&conversation, "databricks_v2", "kimi-k3"),
            None
        );
    }

    fn thinking_reply(model: &str) -> Message {
        Message::assistant()
            .with_content(MessageContent::thinking("opus reasoning", "opus-signature"))
            .with_content(MessageContent::redacted_thinking("opus-redacted"))
            .with_content(MessageContent::thinking("unsigned reasoning", ""))
            .with_text("answer")
            .with_inference(inference("databricks_v2", model, "session"))
    }

    #[test]
    fn signed_thinking_is_dropped_when_switching_models_on_the_same_provider() {
        let mut messages = vec![thinking_reply("claude-opus")];

        drop_foreign_signed_thinking(&mut messages, "databricks_v2", "kimi-k3");

        assert_eq!(
            messages[0].content,
            vec![
                MessageContent::thinking("unsigned reasoning", ""),
                MessageContent::text("answer"),
            ]
        );
    }

    #[test]
    fn signed_thinking_is_kept_for_the_model_that_produced_it() {
        let mut messages = vec![thinking_reply("claude-opus")];
        let original = messages[0].content.clone();

        drop_foreign_signed_thinking(&mut messages, "databricks_v2", "claude-opus");

        assert_eq!(messages[0].content, original);
    }

    #[test]
    fn signed_thinking_without_text_is_not_an_empty_response() {
        assert!(is_empty_response(
            &Message::assistant().with_content(MessageContent::thinking("", ""))
        ));
        assert!(!is_empty_response(
            &Message::assistant().with_content(MessageContent::thinking("", "sig-omitted"))
        ));
    }

    #[test]
    fn whitespace_only_text_is_an_empty_response() {
        assert!(is_empty_response(&Message::assistant().with_text(" \n\t ")));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn compaction_turn_disables_thinking_and_caps_output_tokens() {
        let session_config = ModelConfig::new("qwen3.8-distill");
        let compaction_config = compaction_model_config(&session_config, "ollama");

        assert_eq!(
            compaction_config.thinking_effort(),
            Some(ThinkingEffort::Off)
        );
        assert_eq!(
            compaction_config.max_tokens,
            Some(INBAND_COMPACTION_MAX_TOKENS)
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn compaction_turn_keeps_a_lower_user_cap_but_shrinks_a_higher_one() {
        let lower =
            compaction_model_config(&ModelConfig::new("m").with_max_tokens(Some(256)), "openai");
        assert_eq!(lower.max_tokens, Some(256));

        let higher =
            compaction_model_config(&ModelConfig::new("m").with_max_tokens(Some(6000)), "openai");
        assert_eq!(higher.max_tokens, Some(INBAND_COMPACTION_MAX_TOKENS));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn compaction_turn_drops_native_reasoning_overrides() {
        use std::collections::HashMap;

        let params = HashMap::from([
            (
                "reasoning".to_string(),
                serde_json::json!({"effort": "high"}),
            ),
            ("reasoning_effort".to_string(), serde_json::json!("high")),
        ]);
        let session_config = ModelConfig::new("gpt-5.2").with_merged_request_params(params);
        let compaction_config = compaction_model_config(&session_config, "openai");

        assert_eq!(
            compaction_config.request_param::<serde_json::Value>("reasoning"),
            None
        );
        assert_eq!(
            compaction_config.request_param::<String>("reasoning_effort"),
            None
        );
        assert_eq!(
            compaction_config.thinking_effort(),
            Some(ThinkingEffort::Off)
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn compaction_turn_uses_low_effort_for_codex_models() {
        // Codex models reject `none`; `Low` is the minimum their CLI accepts.
        let session_config = ModelConfig::new("gpt-5.2-codex");
        let compaction_config = compaction_model_config(&session_config, "codex");

        assert_eq!(
            compaction_config.thinking_effort(),
            Some(ThinkingEffort::Low)
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn compaction_turn_keeps_the_session_effort_for_anthropic() {
        // Disabling thinking on Anthropic drops replayed thinking blocks and
        // busts the cached prefix; keep the session's effort and only cap output.
        let session_config =
            ModelConfig::new("claude-opus-5-5").with_thinking_effort(ThinkingEffort::High);
        let compaction_config = compaction_model_config(
            &session_config,
            oi_kit_provider_types::formats::anthropic::ANTHROPIC_PROVIDER_NAME,
        );

        assert_eq!(
            compaction_config.thinking_effort(),
            Some(ThinkingEffort::High)
        );
        assert_eq!(
            compaction_config.max_tokens,
            Some(INBAND_COMPACTION_MAX_TOKENS)
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn compaction_turn_uses_low_effort_for_gemini_pro_models() {
        let pro_config = ModelConfig::new("gemini-3.1-pro-preview");
        assert_eq!(
            compaction_model_config(&pro_config, "google").thinking_effort(),
            Some(ThinkingEffort::Low)
        );

        let flash_config = ModelConfig::new("gemini-3.5-flash-lite");
        assert_eq!(
            compaction_model_config(&flash_config, "google").thinking_effort(),
            Some(ThinkingEffort::Off)
        );
    }
}
