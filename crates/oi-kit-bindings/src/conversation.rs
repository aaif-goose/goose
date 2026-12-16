//! The conversation a session works on, and the store the host application
//! keeps it in.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use oi_kit_agent::operation::ConversationEffect as AgentEffect;
use oi_kit_providers::conversation::{
    effective_role, message::Message, Conversation as AgentConversation, EffectiveRole,
};

use crate::bindings::{MessageContent, MessageRole, OiKitError};

/// A message with everything the agent recorded on it. Store it as JSON: the
/// typed accessors leave out what an application does not show.
#[derive(uniffi::Object)]
pub struct ConversationMessage(pub(crate) Message);

#[uniffi::export]
impl ConversationMessage {
    #[uniffi::constructor(default(user_visible = true, agent_visible = true))]
    pub fn new(
        role: MessageRole,
        content: Vec<MessageContent>,
        user_visible: bool,
        agent_visible: bool,
    ) -> Result<Arc<Self>, OiKitError> {
        let base = match role {
            MessageRole::User | MessageRole::Tool => Message::user(),
            MessageRole::Assistant => Message::assistant(),
        };
        let message = content
            .iter()
            .try_fold(base, |message, item| {
                Ok::<_, OiKitError>(message.with_content(item.to_goose_content()?))
            })?
            .with_visibility(user_visible, agent_visible)
            .with_generated_id_if_missing();
        Ok(Arc::new(Self(message)))
    }

    #[uniffi::constructor]
    pub fn from_json(json: String) -> Result<Arc<Self>, OiKitError> {
        Ok(Arc::new(Self(serde_json::from_str(&json)?)))
    }

    pub fn to_json(&self) -> Result<String, OiKitError> {
        Ok(serde_json::to_string(&self.0)?)
    }

    pub fn id(&self) -> Option<String> {
        self.0.id.clone()
    }

    pub fn role(&self) -> MessageRole {
        match effective_role(&self.0) {
            EffectiveRole::User => MessageRole::User,
            EffectiveRole::Assistant => MessageRole::Assistant,
            EffectiveRole::Tool => MessageRole::Tool,
        }
    }

    pub fn content(&self) -> Vec<MessageContent> {
        self.0
            .content
            .iter()
            .filter_map(MessageContent::from_goose_content)
            .collect()
    }

    /// The error this message reports, such as a failed request to the model.
    pub fn error(&self) -> Option<String> {
        self.0.error().map(|error| error.message.clone())
    }

    /// Seconds since the Unix epoch.
    pub fn created(&self) -> i64 {
        self.0.created
    }

    pub fn is_user_visible(&self) -> bool {
        self.0.is_user_visible()
    }

    pub fn is_agent_visible(&self) -> bool {
        self.0.is_agent_visible()
    }

    pub fn operation_note(&self, operation: String, key: String) -> Option<String> {
        self.0
            .metadata
            .operation_note(&operation, &key)
            .map(|value| value.to_string())
    }

    pub fn with_operation_note(
        &self,
        operation: String,
        key: String,
        value_json: String,
    ) -> Result<Arc<Self>, OiKitError> {
        let mut message = self.0.clone();
        message
            .metadata
            .set_operation_note(&operation, &key, serde_json::from_str(&value_json)?);
        Ok(Arc::new(Self(message)))
    }
}

fn shared(message: &Message) -> Arc<ConversationMessage> {
    Arc::new(ConversationMessage(message.clone()))
}

/// A change a session makes to its conversation.
#[derive(uniffi::Enum)]
pub enum ConversationEffect {
    AppendMessage {
        message: Arc<ConversationMessage>,
    },
    ReplaceConversation {
        messages: Vec<Arc<ConversationMessage>>,
    },
    PatchToolRequestMeta {
        tool_call_id: String,
        patch_json: String,
    },
    SetMessageOperationNote {
        message_id: String,
        operation: String,
        key: String,
        value_json: String,
    },
    SetMessageVisibility {
        message_id: String,
        user_visible: bool,
        agent_visible: bool,
    },
}

impl From<&AgentEffect> for ConversationEffect {
    fn from(effect: &AgentEffect) -> Self {
        match effect {
            AgentEffect::AppendMessage(message) => Self::AppendMessage {
                message: shared(message),
            },
            AgentEffect::ReplaceConversation(conversation) => Self::ReplaceConversation {
                messages: conversation.iter().map(shared).collect(),
            },
            AgentEffect::PatchToolRequestMeta {
                tool_call_id,
                patch,
            } => Self::PatchToolRequestMeta {
                tool_call_id: tool_call_id.clone(),
                patch_json: patch.to_string(),
            },
            AgentEffect::SetMessageOperationNote {
                message_id,
                operation,
                key,
                value,
            } => Self::SetMessageOperationNote {
                message_id: message_id.clone(),
                operation: operation.clone(),
                key: key.clone(),
                value_json: value.to_string(),
            },
            AgentEffect::SetMessageVisibility {
                message_id,
                user_visible,
                agent_visible,
            } => Self::SetMessageVisibility {
                message_id: message_id.clone(),
                user_visible: *user_visible,
                agent_visible: *agent_visible,
            },
        }
    }
}

impl TryFrom<ConversationEffect> for AgentEffect {
    type Error = OiKitError;

    fn try_from(effect: ConversationEffect) -> Result<Self, OiKitError> {
        Ok(match effect {
            ConversationEffect::AppendMessage { message } => Self::AppendMessage(message.0.clone()),
            ConversationEffect::ReplaceConversation { messages } => {
                Self::ReplaceConversation(AgentConversation::new_unvalidated(
                    messages.iter().map(|message| message.0.clone()),
                ))
            }
            ConversationEffect::PatchToolRequestMeta {
                tool_call_id,
                patch_json,
            } => Self::PatchToolRequestMeta {
                tool_call_id,
                patch: serde_json::from_str(&patch_json)?,
            },
            ConversationEffect::SetMessageOperationNote {
                message_id,
                operation,
                key,
                value_json,
            } => Self::SetMessageOperationNote {
                message_id,
                operation,
                key,
                value: serde_json::from_str(&value_json)?,
            },
            ConversationEffect::SetMessageVisibility {
                message_id,
                user_visible,
                agent_visible,
            } => Self::SetMessageVisibility {
                message_id,
                user_visible,
                agent_visible,
            },
        })
    }
}

#[derive(uniffi::Object)]
pub struct Conversation(Mutex<AgentConversation>);

impl Conversation {
    pub(crate) fn from_agent(conversation: AgentConversation) -> Arc<Self> {
        Arc::new(Self(Mutex::new(conversation)))
    }

    pub(crate) fn snapshot(&self) -> AgentConversation {
        self.0.lock().unwrap().clone()
    }
}

#[uniffi::export]
impl Conversation {
    #[uniffi::constructor]
    pub fn new(messages: Vec<Arc<ConversationMessage>>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(AgentConversation::new_unvalidated(
            messages.iter().map(|message| message.0.clone()),
        ))))
    }

    pub fn messages(&self) -> Vec<Arc<ConversationMessage>> {
        self.0.lock().unwrap().iter().map(shared).collect()
    }

    pub fn apply(&self, effect: ConversationEffect) -> Result<(), OiKitError> {
        Ok(AgentEffect::try_from(effect)?.apply(&mut self.0.lock().unwrap())?)
    }
}

/// Where the host application keeps a session's conversation. The session
/// loads it before every step and hands back the changes the step made.
#[uniffi::export(with_foreign)]
#[async_trait]
pub trait SessionStore: Send + Sync {
    async fn load(&self) -> Result<Arc<Conversation>, OiKitError>;

    async fn apply(&self, effects: Vec<ConversationEffect>) -> Result<(), OiKitError>;
}
