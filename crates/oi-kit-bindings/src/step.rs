//! The steps a session's state machine runs, in the order the host lists them.

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::{
    compaction::{CompactionEffect, CompactionMode, CompactionOperation},
    exit_on_error::ExitOnErrorOperation,
    inference::{
        InferenceEffect, InferenceRequestPreparer, InferenceRunner, PreparedInferenceRequest,
    },
    machine::{MachineSession, Step as MachineStep},
    max_turns::MaxTurnsOperation,
    operation::{ConversationEffect, Emitter, InferenceInput, MachineEffect},
    slash_command::SlashCommandOperation,
    tool::{ToolOperation, ToolProvider},
    tool_approval::{ApprovalDecision, ToolApproval, ToolApprovalOperation},
    unhandled_tool_calls::UnhandledToolCallsOperation,
};
use oi_kit_context_management::{ProviderModel, TokenEstimator};
use oi_kit_providers::{
    conversation::{
        message::{Message, ToolRequest},
        token_usage::ProviderUsage,
        Conversation,
    },
    permission::Permission,
};
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ErrorData, Tool};
use serde_json::Value;

use crate::{
    bindings::{OiKitError, Provider, ProviderModelConfig, ProviderTool},
    conversation::Conversation as BoundConversation,
};

pub(crate) const SESSION_ID: &str = "session";

pub(crate) struct State {
    pub(crate) conversation: Conversation,
    pub(crate) reported_context_tokens: Option<i64>,
}

impl MachineSession for State {
    fn id(&self) -> &str {
        SESSION_ID
    }

    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.conversation)
    }

    fn reported_context_tokens(&self) -> Option<i64> {
        self.reported_context_tokens
    }
}

pub(crate) enum Effect {
    Conversation(Box<ConversationEffect>),
    Usage(Box<ProviderUsage>),
}

impl From<Message> for Effect {
    fn from(message: Message) -> Self {
        Self::Conversation(Box::new(message.into()))
    }
}

impl From<ConversationEffect> for Effect {
    fn from(effect: ConversationEffect) -> Self {
        Self::Conversation(Box::new(effect))
    }
}

impl MachineEffect for Effect {
    fn ensure_message_ids(&mut self) {
        if let Self::Conversation(effect) = self {
            effect.ensure_message_ids();
        }
    }
}

impl InferenceEffect for Effect {
    fn record_usage(usage: ProviderUsage) -> Self {
        Self::Usage(Box::new(usage))
    }
}

impl CompactionEffect for Effect {}

/// The tools the host application offers to the model.
#[uniffi::export(with_foreign)]
#[async_trait]
pub trait ToolHost: Send + Sync {
    fn tools(&self) -> Vec<ProviderTool>;

    /// Returns the text the model sees as the tool's result. An error is shown
    /// to the model as a failed call; it does not end the turn.
    async fn call_tool(&self, name: String, arguments_json: String) -> Result<String, OiKitError>;
}

struct HostTools(Arc<dyn ToolHost>);

#[async_trait]
impl ToolProvider<State> for HostTools {
    async fn tools(&self, _session: &State) -> Result<Vec<Tool>> {
        Ok(self
            .0
            .tools()
            .iter()
            .map(ProviderTool::to_goose_tool)
            .collect::<Result<_, _>>()?)
    }

    async fn call(
        &self,
        _session: &State,
        _request_id: &str,
        call: CallToolRequestParams,
        _emit: &Emitter,
    ) -> Result<CallToolResult, ErrorData> {
        let arguments = Value::Object(call.arguments.unwrap_or_default()).to_string();
        Ok(
            match self.0.call_tool(call.name.to_string(), arguments).await {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
            },
        )
    }
}

struct SystemPrompt(String);

#[async_trait]
impl InferenceRequestPreparer<State> for SystemPrompt {
    async fn prepare(
        &self,
        _session: &State,
        _conversation: &Conversation,
        input: InferenceInput,
    ) -> Result<PreparedInferenceRequest> {
        Ok(PreparedInferenceRequest {
            system_prompt: self.0.clone(),
            tools: input.tools,
            additional_messages: Vec::new(),
        })
    }
}

/// Only used until the provider has reported the size of a request, and again
/// right after a compaction.
pub(crate) struct FourCharsPerToken;

#[async_trait]
impl TokenEstimator for FourCharsPerToken {
    async fn count_chat_tokens(&self, system: &str, messages: &[Message]) -> usize {
        let chars: usize = messages
            .iter()
            .map(|message| message.as_concat_text().len())
            .sum();
        (system.len() + chars) / 4
    }

    async fn count_text_tokens(&self, text: &str) -> usize {
        text.len() / 4
    }
}

#[derive(uniffi::Object)]
pub struct Step(MachineStep<'static, State, Effect>);

impl Step {
    pub(crate) fn machine_step(&self) -> MachineStep<'static, State, Effect> {
        match &self.0 {
            MachineStep::Operation(operation) => MachineStep::Operation(operation.clone()),
            MachineStep::Inference(inference) => MachineStep::Inference(inference.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ToolApprovalRequest {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
}

#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum ToolApprovalDecision {
    Allow,
    Deny { reason: String },
    Ask { prompt: Option<String> },
}

#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum ToolPermission {
    AlwaysAllow,
    AllowOnce,
    Cancel,
    DenyOnce,
    AlwaysDeny,
}

impl From<ToolPermission> for Permission {
    fn from(permission: ToolPermission) -> Self {
        match permission {
            ToolPermission::AlwaysAllow => Self::AlwaysAllow,
            ToolPermission::AllowOnce => Self::AllowOnce,
            ToolPermission::Cancel => Self::Cancel,
            ToolPermission::DenyOnce => Self::DenyOnce,
            ToolPermission::AlwaysDeny => Self::AlwaysDeny,
        }
    }
}

impl From<&Permission> for ToolPermission {
    fn from(permission: &Permission) -> Self {
        match permission {
            Permission::AlwaysAllow => Self::AlwaysAllow,
            Permission::AllowOnce => Self::AllowOnce,
            Permission::Cancel => Self::Cancel,
            Permission::DenyOnce => Self::DenyOnce,
            Permission::AlwaysDeny => Self::AlwaysDeny,
        }
    }
}

fn bound_tool_request(request: &ToolRequest) -> ToolApprovalRequest {
    let (name, arguments_json) = match &request.tool_call {
        Ok(call) => (
            call.name.to_string(),
            Value::Object(call.arguments.clone().unwrap_or_default()).to_string(),
        ),
        Err(_) => (String::new(), "{}".to_string()),
    };
    ToolApprovalRequest {
        id: request.id.clone(),
        name,
        arguments_json,
    }
}

/// Decides which tool calls may run automatically, which are denied, and which
/// pause the turn for confirmation.
#[uniffi::export(with_foreign)]
#[async_trait]
pub trait ToolApprovalHost: Send + Sync {
    async fn check(
        &self,
        conversation: Arc<BoundConversation>,
        requests: Vec<ToolApprovalRequest>,
    ) -> Result<Vec<ToolApprovalDecision>, OiKitError>;

    async fn on_confirmation(
        &self,
        request: ToolApprovalRequest,
        permission: ToolPermission,
    ) -> Result<(), OiKitError>;
}

struct HostToolApproval(Arc<dyn ToolApprovalHost>);

#[async_trait]
impl ToolApproval<State> for HostToolApproval {
    async fn check(
        &self,
        _session: &State,
        conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<ApprovalDecision>> {
        let bound_requests = requests
            .iter()
            .map(|request| bound_tool_request(request))
            .collect();
        let decisions = self
            .0
            .check(
                BoundConversation::from_agent(conversation.clone()),
                bound_requests,
            )
            .await?;
        Ok(decisions
            .into_iter()
            .map(|decision| match decision {
                ToolApprovalDecision::Allow => ApprovalDecision::Allow,
                ToolApprovalDecision::Deny { reason } => ApprovalDecision::Deny { reason },
                ToolApprovalDecision::Ask { prompt } => ApprovalDecision::Ask { prompt },
            })
            .collect())
    }

    async fn on_confirmation(
        &self,
        _session: &State,
        request: &ToolRequest,
        permission: &Permission,
    ) -> Result<()> {
        self.0
            .on_confirmation(bound_tool_request(request), permission.into())
            .await?;
        Ok(())
    }
}

#[uniffi::export]
impl Step {
    /// Checks pending tool calls with the host before they run. List it before
    /// `tools`; it yields the turn while any call waits for confirmation.
    #[uniffi::constructor]
    pub fn tool_approval(host: Arc<dyn ToolApprovalHost>) -> Arc<Self> {
        Arc::new(Self(MachineStep::Operation(Arc::new(
            ToolApprovalOperation::new(Arc::new(HostToolApproval(host))),
        ))))
    }

    /// Runs the tool calls the model made against the host's tools.
    #[uniffi::constructor]
    pub fn tools(host: Arc<dyn ToolHost>) -> Arc<Self> {
        Arc::new(Self(MachineStep::Operation(Arc::new(
            ToolOperation::new().with_provider(Arc::new(HostTools(host))),
        ))))
    }

    /// Answers tool calls no earlier step ran, so the model learns the tool
    /// does not exist.
    #[uniffi::constructor]
    pub fn unhandled_tool_calls() -> Arc<Self> {
        Arc::new(Self(MachineStep::Operation(Arc::new(
            UnhandledToolCallsOperation::new(),
        ))))
    }

    /// Ends the turn when the conversation ends in an error.
    #[uniffi::constructor]
    pub fn exit_on_error() -> Arc<Self> {
        Arc::new(Self(MachineStep::Operation(Arc::new(ExitOnErrorOperation))))
    }

    /// Ends the turn once the model has called tools this many times in a row.
    #[uniffi::constructor]
    pub fn max_turns(max_turns: u32) -> Arc<Self> {
        Arc::new(Self(MachineStep::Operation(Arc::new(
            MaxTurnsOperation::new(max_turns),
        ))))
    }

    /// Summarizes the conversation once it fills `threshold` (between 0 and 1)
    /// of the `context_limit` tokens. List it before the steps that react to a
    /// reply from the model, such as `tools`.
    #[uniffi::constructor]
    pub fn compaction(
        provider: Arc<Provider>,
        model: ProviderModelConfig,
        context_limit: u64,
        threshold: f64,
    ) -> Result<Arc<Self>, OiKitError> {
        let model = ProviderModel::new(
            provider.handle.provider.clone(),
            provider.handle.model_config(&model)?,
        );
        Ok(Arc::new(Self(MachineStep::Operation(Arc::new(
            CompactionOperation::new(
                Arc::new(model),
                Arc::new(FourCharsPerToken),
                context_limit as usize,
                threshold,
            ),
        )))))
    }

    /// Summarizes the conversation when the prompt is `/compact`. List it first.
    #[uniffi::constructor]
    pub fn compact_command(
        provider: Arc<Provider>,
        model: ProviderModelConfig,
        context_limit: u64,
    ) -> Result<Arc<Self>, OiKitError> {
        let model = ProviderModel::new(
            provider.handle.provider.clone(),
            provider.handle.model_config(&model)?,
        );
        let compaction = CompactionOperation::new(
            Arc::new(model),
            Arc::new(FourCharsPerToken),
            context_limit as usize,
            0.0,
        )
        .with_mode(CompactionMode::Standalone)
        .with_compact_command();
        Ok(Arc::new(Self(MachineStep::Operation(Arc::new(
            SlashCommandOperation::new(vec![Arc::new(compaction)]),
        )))))
    }

    /// Asks the model for the next reply. List it last.
    #[uniffi::constructor]
    pub fn inference(
        provider: Arc<Provider>,
        model: ProviderModelConfig,
        system_prompt: String,
    ) -> Result<Arc<Self>, OiKitError> {
        Ok(Arc::new(Self(MachineStep::Inference(Arc::new(
            InferenceRunner::new(
                provider.handle.provider.clone(),
                provider.handle.model_config(&model)?,
            )
            .with_request_preparer(Arc::new(SystemPrompt(system_prompt))),
        )))))
    }
}

/// The steps of a plain tool-calling agent, to use as they are or as a
/// starting point.
#[uniffi::export(default(tool_host = None))]
pub fn default_steps(
    provider: Arc<Provider>,
    model: ProviderModelConfig,
    system_prompt: String,
    tool_host: Option<Arc<dyn ToolHost>>,
) -> Result<Vec<Arc<Step>>, OiKitError> {
    let mut steps: Vec<Arc<Step>> = tool_host.map(Step::tools).into_iter().collect();
    steps.push(Step::unhandled_tool_calls());
    steps.push(Step::exit_on_error());
    steps.push(Step::inference(provider, model, system_prompt)?);
    Ok(steps)
}
