//! An agent session: one provider, an in-memory conversation, and tools that
//! the host application implements.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::{
    events::AgentEvent,
    exit_on_error::ExitOnErrorOperation,
    inference::{
        InferenceEffect, InferenceRequestPreparer, InferenceRunner, PreparedInferenceRequest,
    },
    machine::{EffectHandler, MachineSession, SessionLoader, StateMachine, Step},
    operation::{ConversationEffect, Emitter, InferenceInput, MachineEffect},
    tool::{ToolOperation, ToolProvider},
    unhandled_tool_calls::UnhandledToolCallsOperation,
};
use oi_kit_providers::{
    base::{MessageStream, Provider as GooseProvider},
    conversation::{
        message::{Message, MessageContent},
        token_usage::ProviderUsage,
        Conversation,
    },
    errors::ProviderError,
    model::ModelConfig,
};
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ErrorData, Tool};
use serde_json::Value;
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::bindings::{runtime, OiKitError, Provider, ProviderModelConfig, ProviderTool};

const SESSION_ID: &str = "session";

#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum SessionEvent {
    /// A piece of the assistant's reply. Replies arrive in pieces as the model
    /// streams, and pieces with the same message id belong to one message.
    Text {
        message_id: Option<String>,
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        arguments_json: String,
    },
    ToolResult {
        id: String,
        text: String,
        is_error: bool,
    },
    Error {
        message: String,
    },
}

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

struct State(Conversation);

impl MachineSession for State {
    fn id(&self) -> &str {
        SESSION_ID
    }

    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.0)
    }
}

enum Effect {
    Conversation(Box<ConversationEffect>),
    Usage,
}

impl From<Message> for Effect {
    fn from(message: Message) -> Self {
        Self::Conversation(Box::new(message.into()))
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
    fn record_usage(_usage: ProviderUsage) -> Self {
        Self::Usage
    }
}

struct Store(Arc<Mutex<Conversation>>);

#[async_trait]
impl SessionLoader<State> for Store {
    async fn load(&self, _session_id: &str) -> Result<State> {
        Ok(State(self.0.lock().unwrap().clone()))
    }
}

#[async_trait]
impl EffectHandler<State, Effect> for Store {
    async fn apply_effects(
        &self,
        _session: &State,
        effects: &mut [Effect],
        _emit: &Emitter,
    ) -> Result<()> {
        let mut conversation = self.0.lock().unwrap();
        for effect in effects {
            if let Effect::Conversation(effect) = effect {
                effect.apply(&mut conversation)?;
            }
        }
        Ok(())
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

fn tool_result_text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|content| content.as_text().map(|text| text.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn session_events(message: &Message) -> Vec<SessionEvent> {
    message
        .content
        .iter()
        .filter_map(|content| match content {
            MessageContent::Text(text) => Some(SessionEvent::Text {
                message_id: message.id.clone(),
                text: text.text.clone(),
            }),
            MessageContent::ToolRequest(request) => {
                let call = request.tool_call.as_ref().ok()?;
                Some(SessionEvent::ToolCall {
                    id: request.id.clone(),
                    name: call.name.to_string(),
                    arguments_json: Value::Object(call.arguments.clone().unwrap_or_default())
                        .to_string(),
                })
            }
            MessageContent::ToolResponse(response) => Some(match &response.tool_result {
                Ok(result) => SessionEvent::ToolResult {
                    id: response.id.clone(),
                    text: tool_result_text(result),
                    is_error: result.is_error == Some(true),
                },
                Err(error) => SessionEvent::ToolResult {
                    id: response.id.clone(),
                    text: error.message.to_string(),
                    is_error: true,
                },
            }),
            MessageContent::Error(error) => Some(SessionEvent::Error {
                message: error.message.clone(),
            }),
            MessageContent::SystemNotification(notification) => Some(SessionEvent::Error {
                message: notification.msg.clone(),
            }),
            _ => None,
        })
        .collect()
}

struct Turn {
    events: mpsc::UnboundedReceiver<AgentEvent>,
    pending: VecDeque<SessionEvent>,
    task: JoinHandle<Result<()>>,
}

#[derive(uniffi::Object)]
pub struct Session {
    provider: Arc<dyn GooseProvider>,
    model_config: ModelConfig,
    system_prompt: String,
    tool_host: Option<Arc<dyn ToolHost>>,
    conversation: Arc<Mutex<Conversation>>,
    cancel: Mutex<CancellationToken>,
    turn: tokio::sync::Mutex<Option<Turn>>,
}

#[uniffi::export]
impl Session {
    #[uniffi::constructor(default(tool_host = None))]
    pub fn new(
        provider: Arc<Provider>,
        model: ProviderModelConfig,
        system_prompt: String,
        tool_host: Option<Arc<dyn ToolHost>>,
    ) -> Result<Arc<Self>, OiKitError> {
        Ok(Arc::new(Self {
            provider: provider.handle.provider.clone(),
            model_config: provider.handle.model_config(&model)?,
            system_prompt,
            tool_host,
            conversation: Arc::new(Mutex::new(Conversation::new_unvalidated([]))),
            cancel: Mutex::new(CancellationToken::new()),
            turn: tokio::sync::Mutex::new(None),
        }))
    }

    /// Starts a turn. Read it with `next_event` until that returns nothing.
    pub fn submit(&self, prompt: String) -> Result<(), OiKitError> {
        let turn_in_progress = || OiKitError::generic("a turn is already in progress");
        let mut turn = self.turn.try_lock().map_err(|_| turn_in_progress())?;
        if turn.as_ref().is_some_and(|turn| !turn.task.is_finished()) {
            return Err(turn_in_progress());
        }

        self.conversation
            .lock()
            .unwrap()
            .push(Message::user().with_text(prompt));

        let cancel = CancellationToken::new();
        *self.cancel.lock().unwrap() = cancel.clone();
        let (tx, events) = mpsc::unbounded_channel();

        let mut steps: Vec<Step<'static, State, Effect>> = Vec::new();
        if let Some(tool_host) = &self.tool_host {
            steps.push(Step::Operation(Arc::new(
                ToolOperation::new().with_provider(Arc::new(HostTools(tool_host.clone()))),
            )));
        }
        steps.push(Step::Operation(
            Arc::new(UnhandledToolCallsOperation::new()),
        ));
        steps.push(Step::Operation(Arc::new(ExitOnErrorOperation)));
        steps.push(Step::Inference(Arc::new(
            InferenceRunner::new(self.provider.clone(), self.model_config.clone())
                .with_request_preparer(Arc::new(SystemPrompt(self.system_prompt.clone()))),
        )));
        let store = Store(self.conversation.clone());

        let task = runtime()?.spawn(async move {
            let machine = StateMachine::new(steps, cancel.clone());
            let emit = Emitter::new(tx, cancel);
            machine.run(&store, SESSION_ID, &emit).await?;
            Ok(())
        });
        *turn = Some(Turn {
            events,
            pending: VecDeque::new(),
            task,
        });
        Ok(())
    }

    /// The next event of the running turn, or nothing once the turn has ended.
    pub async fn next_event(&self) -> Result<Option<SessionEvent>, OiKitError> {
        let mut slot = self.turn.lock().await;
        let Some(mut turn) = slot.take() else {
            return Ok(None);
        };
        loop {
            if let Some(event) = turn.pending.pop_front() {
                *slot = Some(turn);
                return Ok(Some(event));
            }
            match turn.events.recv().await {
                Some(AgentEvent::Message(message)) => turn.pending.extend(session_events(&message)),
                Some(_) => {}
                None => {
                    turn.task.await.map_err(OiKitError::generic)??;
                    return Ok(None);
                }
            }
        }
    }

    /// Stops the running turn. `next_event` still returns what was produced
    /// before the turn stopped.
    pub fn cancel(&self) {
        self.cancel.lock().unwrap().cancel();
    }
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum ScriptedReply {
    Text {
        text: String,
    },
    ToolCall {
        name: String,
        arguments_json: String,
    },
    /// Replies with the text of the tool results the provider was just sent.
    EchoToolResults,
}

struct ScriptedProvider(Mutex<VecDeque<ScriptedReply>>);

#[async_trait]
impl GooseProvider for ScriptedProvider {
    fn get_name(&self) -> &str {
        "scripted"
    }

    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _system: &str,
        messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let mut replies = self.0.lock().unwrap();
        let call_number = replies.len();
        let reply = replies.pop_front().ok_or_else(|| {
            ProviderError::ExecutionError("the script has no replies left".into())
        })?;
        let message = match reply {
            ScriptedReply::Text { text } => return Ok(streamed_text(call_number, &text)),
            ScriptedReply::ToolCall {
                name,
                arguments_json,
            } => {
                let arguments = serde_json::from_str(&arguments_json)
                    .map_err(|error| ProviderError::ExecutionError(error.to_string()))?;
                Message::assistant().with_tool_request(
                    format!("call-{call_number}"),
                    Ok(CallToolRequestParams::new(name).with_arguments(arguments)),
                )
            }
            ScriptedReply::EchoToolResults => {
                let results = messages
                    .last()
                    .into_iter()
                    .flat_map(|message| &message.content)
                    .filter_map(|content| match content {
                        MessageContent::ToolResponse(response) => {
                            response.tool_result.as_ref().ok().map(tool_result_text)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                return Ok(streamed_text(call_number, &results.join("\n")));
            }
        };
        Ok(Box::pin(futures::stream::iter([Ok((Some(message), None))])))
    }
}

/// Text arrives in two pieces of one message, the way a model streams it.
fn streamed_text(call_number: usize, text: &str) -> MessageStream {
    let (start, end) = text.split_at(text.floor_char_boundary(text.len() / 2));
    let pieces = [start, end].map(|piece| {
        let message = Message::assistant()
            .with_id(format!("reply-{call_number}"))
            .with_text(piece);
        Ok((Some(message), None))
    });
    Box::pin(futures::stream::iter(pieces))
}

/// A provider that plays back fixed replies, for testing a session and its
/// tools without a model.
#[uniffi::export]
pub fn scripted_provider(replies: Vec<ScriptedReply>) -> Arc<Provider> {
    Provider::new(Box::new(ScriptedProvider(Mutex::new(replies.into()))))
}
