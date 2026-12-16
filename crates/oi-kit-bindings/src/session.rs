//! An agent session: the host application's store and the steps it chose,
//! run one turn at a time.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::{
    events::AgentEvent,
    machine::{EffectHandler, SessionLoader, StateMachine},
    operation::{messages_since_kickoff, ConversationEffect, Emitter},
    tool_approval::{confirmation_response_message, APPROVAL_OPERATION},
    tool_call_state::pending_tool_requests,
};
use oi_kit_context_management::TokenEstimator;
use oi_kit_providers::{
    base::{MessageStream, Provider as GooseProvider},
    conversation::{
        message::{ActionRequiredData, Message, MessageContent},
        Conversation as AgentConversation,
    },
    errors::ProviderError,
    model::ModelConfig,
};
use rmcp::model::{CallToolRequestParams, CallToolResult, Role, Tool};
use serde_json::Value;
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::{
    bindings::{runtime, OiKitError, Provider},
    conversation::{ConversationMessage, SessionStore},
    step::{
        tool_request_parts, Effect, FourCharsPerToken, State, Step, ToolPermission, SESSION_ID,
    },
};

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PendingToolApproval {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
    pub prompt: Option<String>,
}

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
    /// The turn paused because a tool call needs confirmation from the user.
    /// Answer it with `confirm_tool`.
    ToolApprovalRequired {
        id: String,
        name: String,
        arguments_json: String,
        prompt: Option<String>,
    },
    Error {
        message: String,
    },
    /// Progress the session reports on its own work, such as a compaction.
    Notice {
        message: String,
    },
}

struct HostStore {
    store: Arc<dyn SessionStore>,
    reported_context_tokens: Arc<Mutex<Option<i64>>>,
}

#[async_trait]
impl SessionLoader<State> for HostStore {
    async fn load(&self, _session_id: &str) -> Result<State> {
        Ok(State {
            conversation: self.store.load().await?.snapshot(),
            reported_context_tokens: *self.reported_context_tokens.lock().unwrap(),
        })
    }
}

#[async_trait]
impl EffectHandler<State, Effect> for HostStore {
    async fn apply_effects(
        &self,
        _session: &State,
        effects: &mut [Effect],
        emit: &Emitter,
    ) -> Result<()> {
        let mut changes = Vec::new();
        for effect in effects.iter() {
            match effect {
                Effect::Conversation(effect) => {
                    // The size the provider reported was for the conversation
                    // that has just been replaced.
                    if matches!(**effect, ConversationEffect::ReplaceConversation(_)) {
                        *self.reported_context_tokens.lock().unwrap() = None;
                    }
                    if let ConversationEffect::AppendMessage(message) = effect.as_ref() {
                        if has_tool_confirmation(message) {
                            emit.message(message.clone());
                        }
                    }
                    changes.push(effect.as_ref().into());
                }
                Effect::Usage(usage) => {
                    *self.reported_context_tokens.lock().unwrap() = usage.usage.total_tokens;
                }
            }
        }
        if !changes.is_empty() {
            self.store.apply(changes).await?;
        }
        Ok(())
    }
}

fn pending_approvals(conversation: &AgentConversation) -> Vec<PendingToolApproval> {
    let Ok(messages) = messages_since_kickoff(conversation) else {
        return Vec::new();
    };
    let seen: HashSet<_> = messages
        .iter()
        .filter(|message| !message.is_agent_visible() && !message.is_user_visible())
        .filter_map(|message| message.metadata.operation_note(APPROVAL_OPERATION, "seen"))
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut confirmations = HashMap::new();
    let mut answers = HashSet::new();
    for action in messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|content| match content {
            MessageContent::ActionRequired(action) => Some(&action.data),
            _ => None,
        })
    {
        match action {
            ActionRequiredData::ToolConfirmation {
                id,
                tool_name,
                arguments,
                prompt,
            } => {
                confirmations.insert(
                    id.as_str(),
                    PendingToolApproval {
                        id: id.clone(),
                        name: tool_name.clone(),
                        arguments_json: Value::Object(arguments.clone()).to_string(),
                        prompt: prompt.clone(),
                    },
                );
            }
            ActionRequiredData::ToolConfirmationResponse { id, .. } => {
                answers.insert(id.as_str());
            }
            _ => {}
        }
    }
    pending_tool_requests(messages)
        .filter_map(|request| {
            let id = request.id.as_str();
            if seen.contains(id) || answers.contains(id) {
                return None;
            }
            confirmations.remove(id)
        })
        .collect()
}

fn has_tool_confirmation(message: &Message) -> bool {
    message.content.iter().any(|content| {
        matches!(
            content,
            MessageContent::ActionRequired(action)
                if matches!(action.data, ActionRequiredData::ToolConfirmation { .. })
        )
    })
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
                let (name, arguments_json) = tool_request_parts(request)?;
                Some(SessionEvent::ToolCall {
                    id: request.id.clone(),
                    name,
                    arguments_json,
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
            MessageContent::ActionRequired(action) => match &action.data {
                ActionRequiredData::ToolConfirmation {
                    id,
                    tool_name,
                    arguments,
                    prompt,
                } => Some(SessionEvent::ToolApprovalRequired {
                    id: id.clone(),
                    name: tool_name.clone(),
                    arguments_json: Value::Object(arguments.clone()).to_string(),
                    prompt: prompt.clone(),
                }),
                _ => None,
            },
            MessageContent::SystemNotification(notification) => Some(SessionEvent::Notice {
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
    store: Arc<dyn SessionStore>,
    steps: Vec<Arc<Step>>,
    reported_context_tokens: Arc<Mutex<Option<i64>>>,
    cancel: Mutex<CancellationToken>,
    turn: tokio::sync::Mutex<Option<Turn>>,
}

impl Session {
    fn acquire_turn(&self) -> Result<tokio::sync::MutexGuard<'_, Option<Turn>>, OiKitError> {
        let turn_in_progress = || OiKitError::generic("a turn is already in progress");
        let turn = self.turn.try_lock().map_err(|_| turn_in_progress())?;
        if turn.as_ref().is_some_and(|turn| !turn.task.is_finished()) {
            return Err(turn_in_progress());
        }
        Ok(turn)
    }

    fn spawn_turn(
        &self,
        slot: &mut Option<Turn>,
        initial_message: Message,
    ) -> Result<(), OiKitError> {
        let cancel = CancellationToken::new();
        *self.cancel.lock().unwrap() = cancel.clone();
        let (tx, events) = mpsc::unbounded_channel();

        let steps = self.steps.iter().map(|step| step.machine_step()).collect();
        let store = HostStore {
            store: self.store.clone(),
            reported_context_tokens: self.reported_context_tokens.clone(),
        };

        let task = runtime()?.spawn(async move {
            let append = ConversationEffect::AppendMessage(initial_message);
            store.store.apply(vec![(&append).into()]).await?;
            let machine = StateMachine::new(steps, cancel.clone());
            let emit = Emitter::new(tx, cancel);
            machine.run(&store, SESSION_ID, &emit).await?;
            Ok(())
        });
        *slot = Some(Turn {
            events,
            pending: VecDeque::new(),
            task,
        });
        Ok(())
    }

    fn start_turn(&self, initial_message: Message) -> Result<(), OiKitError> {
        let mut turn = self.acquire_turn()?;
        self.spawn_turn(&mut turn, initial_message)
    }
}

#[uniffi::export]
impl Session {
    /// Every turn runs `steps` in order, over and over, until one of them ends
    /// the turn.
    #[uniffi::constructor]
    pub fn new(store: Arc<dyn SessionStore>, steps: Vec<Arc<Step>>) -> Arc<Self> {
        Arc::new(Self {
            store,
            steps,
            reported_context_tokens: Arc::default(),
            cancel: Mutex::new(CancellationToken::new()),
            turn: tokio::sync::Mutex::new(None),
        })
    }

    /// Starts a turn. Read it with `next_event` until that returns nothing.
    pub fn submit(&self, prompt: Vec<crate::bindings::MessageContent>) -> Result<(), OiKitError> {
        let prompt = prompt
            .iter()
            .try_fold(Message::user(), |message, content| {
                Ok::<_, OiKitError>(message.with_content(content.to_goose_content()?))
            })?
            .with_generated_id_if_missing();
        self.start_turn(prompt)
    }

    /// Starts a turn with a user message, preserving its operation notes.
    pub fn submit_message(&self, message: Arc<ConversationMessage>) -> Result<(), OiKitError> {
        let message = &message.0;
        if message.role != Role::User
            || message.is_tool_response()
            || !message.is_user_visible()
            || !message.is_agent_visible()
        {
            return Err(OiKitError::generic(
                "submit_message requires a visible user prompt message",
            ));
        }
        self.start_turn(message.clone().with_generated_id_if_missing())
    }

    /// Tool calls from the latest turn that are waiting for `confirm_tool`.
    pub async fn pending_tool_approvals(&self) -> Result<Vec<PendingToolApproval>, OiKitError> {
        Ok(pending_approvals(&self.store.load().await?.snapshot()))
    }

    /// Records the user's answer to a pending tool approval and resumes the
    /// turn. Read the rest of the turn with `next_event`.
    pub async fn confirm_tool(
        &self,
        tool_call_id: String,
        permission: ToolPermission,
    ) -> Result<(), OiKitError> {
        let mut turn = self.acquire_turn()?;
        let conversation = self.store.load().await?.snapshot();
        if !pending_approvals(&conversation)
            .iter()
            .any(|approval| approval.id == tool_call_id)
        {
            return Err(OiKitError::generic(format!(
                "tool call '{tool_call_id}' is not waiting for approval"
            )));
        }
        self.spawn_turn(
            &mut turn,
            confirmation_response_message(&tool_call_id, permission.into()),
        )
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

    /// How many tokens the conversation takes: what the provider last
    /// reported, or an estimate before the first reply and right after a
    /// compaction.
    pub async fn context_tokens(&self) -> Result<i64, OiKitError> {
        let reported = *self.reported_context_tokens.lock().unwrap();
        if let Some(reported) = reported {
            return Ok(reported);
        }
        let visible = self.store.load().await?.snapshot().agent_visible_messages();
        Ok(FourCharsPerToken.count_chat_tokens("", &visible).await as i64)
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
