use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{ensure, Result};
use async_trait::async_trait;
use oi_kit_provider_types::conversation::message::{
    ActionRequiredData, Message, MessageContent, ToolRequest,
};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::maybe_send::{MaybeSend, MaybeSync};
use oi_kit_provider_types::permission::Permission;
use rmcp::model::{CallToolRequestParams, JsonObject};

use crate::operation::{
    applied, messages_since_kickoff, not_applicable, yielded, Emitter, Operation, OperationResult,
};
use crate::tool_call_state::{add_error_response, pending_tool_requests, request_executable};

pub const APPROVAL_OPERATION: &str = "tool_approval";
const SEEN: &str = "seen";
const CONFIRMATION_METADATA: &str = "confirmation_metadata";
/// Marks a confirmation request a gate raised, so its answer allows that call
/// alone even after the session is reloaded.
const CONFIRM_ONCE: &str = "confirm_once";

pub const DEFAULT_DECLINED_MESSAGE: &str = "The user declined to run this tool.";

#[derive(Debug)]
pub enum ApprovalDecision {
    Allow,
    Deny {
        reason: String,
    },
    Ask {
        prompt: Option<String>,
        /// Saved with the confirmation request and returned to `on_confirmation`.
        metadata: Option<serde_json::Value>,
    },
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait ToolApproval<S>: MaybeSend + MaybeSync {
    async fn check(
        &self,
        session: &S,
        conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<ApprovalDecision>>;

    /// The arguments shown to the user. Execution uses the original tool call.
    fn confirmation_arguments(
        &self,
        _session: &S,
        _request_id: &str,
        call: &CallToolRequestParams,
    ) -> JsonObject {
        call.arguments.clone().unwrap_or_default()
    }

    /// Called when a gate asks about a call `check` allowed, so a host that
    /// sets something up before its own confirmations does it for this one
    /// too. Returns the reason to deny the call when that fails.
    async fn prepare_confirmation(
        &self,
        _session: &S,
        _request: &ToolRequest,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    async fn on_confirmation(
        &self,
        _session: &S,
        _request: &ToolRequest,
        _permission: &Permission,
        _metadata: Option<&serde_json::Value>,
    ) -> Result<()> {
        Ok(())
    }
}

/// A check that runs beside the host's `ToolApproval` and can only add
/// confirmations. A gated call asks the user even when the host would allow it,
/// as under a standing allow, and an "always allow" answer allows that call
/// once: the host is told `AllowOnce`, so nothing standing is recorded.
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait ApprovalGate<S>: MaybeSend + MaybeSync {
    /// One entry per request: the confirmation prompt for a gated call, or
    /// `None` to leave the call to the host.
    async fn gate(
        &self,
        session: &S,
        conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<Option<String>>>;
}

pub fn confirmation_response_message(tool_call_id: &str, permission: Permission) -> Message {
    Message::user()
        .with_visibility(false, false)
        .with_content(MessageContent::action_required_tool_confirmation_response(
            tool_call_id.to_string(),
            permission,
        ))
        .with_generated_id_if_missing()
}

fn seen_message(ids: &[&str]) -> Message {
    let mut message = Message::user().with_visibility(false, false);
    message
        .metadata
        .set_operation_note(APPROVAL_OPERATION, SEEN, serde_json::json!(ids));
    message
}

/// Optional policy step. Place it before tool handlers; it yields the turn while
/// any of its confirmation requests are unanswered.
pub struct ToolApprovalOperation<'a, S> {
    approval: Arc<dyn ToolApproval<S> + 'a>,
    gates: Vec<Arc<dyn ApprovalGate<S> + 'a>>,
    declined_message: String,
}

impl<'a, S> ToolApprovalOperation<'a, S> {
    pub fn new(approval: Arc<dyn ToolApproval<S> + 'a>) -> Self {
        Self {
            approval,
            gates: Vec::new(),
            declined_message: DEFAULT_DECLINED_MESSAGE.to_string(),
        }
    }

    pub fn with_declined_message(mut self, message: impl Into<String>) -> Self {
        self.declined_message = message.into();
        self
    }

    pub fn with_gate(mut self, gate: Arc<dyn ApprovalGate<S> + 'a>) -> Self {
        self.gates.push(gate);
        self
    }

    async fn gate_prompts(
        &self,
        session: &S,
        conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<Option<String>>> {
        let mut prompts = vec![None::<String>; requests.len()];
        for gate in &self.gates {
            let gated = gate.gate(session, conversation, requests).await?;
            ensure!(
                gated.len() == requests.len(),
                "approval gate returned {} decisions for {} tool calls",
                gated.len(),
                requests.len()
            );
            for (prompt, gated) in prompts.iter_mut().zip(gated) {
                if let Some(gated) = gated {
                    *prompt = Some(match prompt.take() {
                        Some(earlier) => format!("{earlier}\n\n{gated}"),
                        None => gated,
                    });
                }
            }
        }
        Ok(prompts)
    }

    async fn apply_user_answer<E: From<Message>>(
        &self,
        session: &S,
        request: &ToolRequest,
        permission: &Permission,
        metadata: Option<&serde_json::Value>,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        self.approval
            .on_confirmation(session, request, permission, metadata)
            .await?;
        if matches!(permission, Permission::AllowOnce | Permission::AlwaysAllow) {
            return applied([E::from(seen_message(&[&request.id]))]);
        }
        let mut tool_responses = Message::user();
        add_error_response(&mut tool_responses, request, &self.declined_message);
        applied([E::from(emit.message(tool_responses))])
    }

    async fn check_new_calls<E: From<Message>>(
        &self,
        session: &S,
        conversation: &Conversation,
        unchecked: Vec<(&ToolRequest, &CallToolRequestParams)>,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let requests: Vec<_> = unchecked.iter().map(|(request, _)| *request).collect();
        let decisions = self
            .approval
            .check(session, conversation, &requests)
            .await?;
        ensure!(
            decisions.len() == unchecked.len(),
            "tool approval returned {} decisions for {} tool calls",
            decisions.len(),
            unchecked.len()
        );
        let gated = self.gate_prompts(session, conversation, &requests).await?;

        let mut effects = Vec::new();
        let mut tool_responses = Message::user();
        let mut seen = Vec::new();
        for (((request, call), decision), gated) in unchecked.into_iter().zip(decisions).zip(gated)
        {
            let (prompt, metadata) = match (decision, &gated) {
                (ApprovalDecision::Deny { reason }, _) => {
                    add_error_response(&mut tool_responses, request, &reason);
                    continue;
                }
                (ApprovalDecision::Allow, None) => {
                    seen.push(request.id.as_str());
                    continue;
                }
                (ApprovalDecision::Allow, Some(gated)) => {
                    if let Some(reason) =
                        self.approval.prepare_confirmation(session, request).await?
                    {
                        add_error_response(&mut tool_responses, request, &reason);
                        continue;
                    }
                    (Some(gated.clone()), None)
                }
                (ApprovalDecision::Ask { prompt, metadata }, None) => (prompt, metadata),
                (ApprovalDecision::Ask { prompt, metadata }, Some(gated)) => (
                    Some(match prompt {
                        Some(prompt) => format!("{gated}\n\n{prompt}"),
                        None => gated.clone(),
                    }),
                    metadata,
                ),
            };
            let arguments = self
                .approval
                .confirmation_arguments(session, &request.id, call);
            let mut confirmation = confirmation_request(request, call, arguments, prompt);
            if let Some(metadata) = metadata {
                confirmation.metadata.set_operation_note(
                    APPROVAL_OPERATION,
                    CONFIRMATION_METADATA,
                    metadata,
                );
            }
            if gated.is_some() {
                confirmation.metadata.set_operation_note(
                    APPROVAL_OPERATION,
                    CONFIRM_ONCE,
                    serde_json::Value::Bool(true),
                );
            }
            effects.push(confirmation);
        }
        if !seen.is_empty() {
            effects.push(seen_message(&seen));
        }
        if !tool_responses.content.is_empty() {
            effects.push(emit.message(tool_responses));
        }
        applied(effects.into_iter().map(E::from))
    }
}

fn confirmation_request(
    request: &ToolRequest,
    call: &CallToolRequestParams,
    arguments: JsonObject,
    prompt: Option<String>,
) -> Message {
    Message::assistant()
        .with_action_required(request.id.clone(), call.name.to_string(), arguments, prompt)
        .user_only()
        .with_generated_id_if_missing()
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<S, E> Operation<S, E> for ToolApprovalOperation<'_, S>
where
    S: MaybeSend + MaybeSync + 'static,
    E: From<Message> + MaybeSend + 'static,
{
    fn name(&self) -> &'static str {
        APPROVAL_OPERATION
    }

    async fn run(
        &self,
        session: &S,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let messages = messages_since_kickoff(conversation)?;
        let seen: HashSet<_> = messages
            .iter()
            .filter(|message| !message.is_agent_visible() && !message.is_user_visible())
            .filter_map(|message| message.metadata.operation_note(APPROVAL_OPERATION, SEEN))
            .filter_map(serde_json::Value::as_array)
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect();
        let mut confirmations = HashMap::new();
        let mut confirm_once = HashSet::new();
        let mut answers = HashMap::new();
        for message in messages {
            for content in &message.content {
                let MessageContent::ActionRequired(action) = content else {
                    continue;
                };
                match &action.data {
                    ActionRequiredData::ToolConfirmation { id, .. } => {
                        let note = |key| message.metadata.operation_note(APPROVAL_OPERATION, key);
                        confirmations.insert(id.as_str(), note(CONFIRMATION_METADATA));
                        if note(CONFIRM_ONCE).is_some() {
                            confirm_once.insert(id.as_str());
                        }
                    }
                    ActionRequiredData::ToolConfirmationResponse { id, permission } => {
                        answers.insert(id.as_str(), permission);
                    }
                    _ => {}
                }
            }
        }

        let mut unchecked = Vec::new();
        let mut waiting = false;
        let mut legacy_denials = Message::user();
        for request in pending_tool_requests(messages) {
            let id = request.id.as_str();
            let Ok(call) = &request.tool_call else {
                continue;
            };
            let legacy = request_executable(request);
            if seen.contains(id) {
                continue;
            }
            if let Some(&metadata) = confirmations.get(id) {
                if let Some(&permission) = answers.get(id) {
                    let permission = match permission {
                        Permission::AlwaysAllow if confirm_once.contains(id) => {
                            &Permission::AllowOnce
                        }
                        permission => permission,
                    };
                    if legacy == Some(true)
                        && matches!(permission, Permission::AllowOnce | Permission::AlwaysAllow)
                    {
                        continue;
                    }
                    return self
                        .apply_user_answer(session, request, permission, metadata, emit)
                        .await;
                }
                waiting = true;
            } else if legacy == Some(false) {
                add_error_response(&mut legacy_denials, request, &self.declined_message);
            } else {
                unchecked.push((request, call));
            }
        }
        if !legacy_denials.content.is_empty() {
            return applied([E::from(emit.message(legacy_denials))]);
        }
        if !unchecked.is_empty() {
            return self
                .check_new_calls(session, conversation, unchecked, emit)
                .await;
        }
        if waiting {
            return yielded();
        }
        not_applicable()
    }
}
