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

pub const DEFAULT_DECLINED_MESSAGE: &str = "The user declined to run this tool.";

#[derive(Debug)]
pub enum ApprovalDecision {
    Allow,
    Deny { reason: String },
    Ask { prompt: Option<String> },
}

pub struct ApprovalCheck {
    pub decision: ApprovalDecision,
    /// Metadata persisted with the confirmation request and passed back with the answer.
    pub confirmation_metadata: Option<serde_json::Value>,
}

impl From<ApprovalDecision> for ApprovalCheck {
    fn from(decision: ApprovalDecision) -> Self {
        Self {
            decision,
            confirmation_metadata: None,
        }
    }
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

    async fn check_with_metadata(
        &self,
        session: &S,
        conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<ApprovalCheck>>
    where
        S: MaybeSync,
    {
        Ok(self
            .check(session, conversation, requests)
            .await?
            .into_iter()
            .map(ApprovalCheck::from)
            .collect())
    }

    async fn on_confirmation(
        &self,
        _session: &S,
        _request: &ToolRequest,
        _permission: &Permission,
    ) -> Result<()> {
        Ok(())
    }

    async fn on_confirmation_with_metadata(
        &self,
        session: &S,
        request: &ToolRequest,
        permission: &Permission,
        _metadata: Option<&serde_json::Value>,
    ) -> Result<()>
    where
        S: MaybeSync,
    {
        self.on_confirmation(session, request, permission).await
    }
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
    declined_message: String,
}

impl<'a, S> ToolApprovalOperation<'a, S> {
    pub fn new(approval: Arc<dyn ToolApproval<S> + 'a>) -> Self {
        Self {
            approval,
            declined_message: DEFAULT_DECLINED_MESSAGE.to_string(),
        }
    }

    pub fn with_declined_message(mut self, message: impl Into<String>) -> Self {
        self.declined_message = message.into();
        self
    }

    async fn apply_user_answer<E: From<Message>>(
        &self,
        session: &S,
        request: &ToolRequest,
        permission: &Permission,
        metadata: Option<&serde_json::Value>,
        emit: &Emitter,
    ) -> Result<OperationResult<E>>
    where
        S: MaybeSync,
    {
        self.approval
            .on_confirmation_with_metadata(session, request, permission, metadata)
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
    ) -> Result<OperationResult<E>>
    where
        S: MaybeSync,
    {
        let requests: Vec<_> = unchecked.iter().map(|(request, _)| *request).collect();
        let decisions = self
            .approval
            .check_with_metadata(session, conversation, &requests)
            .await?;
        ensure!(
            decisions.len() == unchecked.len(),
            "tool approval returned {} decisions for {} tool calls",
            decisions.len(),
            unchecked.len()
        );

        let mut effects = Vec::new();
        let mut tool_responses = Message::user();
        let mut seen = Vec::new();
        for ((request, call), decision) in unchecked.into_iter().zip(decisions) {
            match decision.decision {
                ApprovalDecision::Allow => seen.push(request.id.as_str()),
                ApprovalDecision::Deny { reason } => {
                    add_error_response(&mut tool_responses, request, &reason)
                }
                ApprovalDecision::Ask { prompt } => {
                    let arguments =
                        self.approval
                            .confirmation_arguments(session, &request.id, call);
                    let mut confirmation = confirmation_request(request, call, arguments, prompt);
                    if let Some(metadata) = decision.confirmation_metadata {
                        confirmation.metadata.set_operation_note(
                            APPROVAL_OPERATION,
                            CONFIRMATION_METADATA,
                            metadata,
                        );
                    }
                    effects.push(confirmation);
                }
            }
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
        let mut answers = HashMap::new();
        for message in messages {
            for content in &message.content {
                let MessageContent::ActionRequired(action) = content else {
                    continue;
                };
                match &action.data {
                    ActionRequiredData::ToolConfirmation { id, .. } => {
                        let metadata = message
                            .metadata
                            .operation_note(APPROVAL_OPERATION, CONFIRMATION_METADATA);
                        confirmations.insert(id.as_str(), metadata);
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
