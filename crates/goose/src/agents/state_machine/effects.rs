use crate::conversation::message::Message;
use crate::conversation::Conversation;
use crate::providers::base::ProviderUsage;
use crate::recipe::Recipe;
use crate::session::ExtensionState;
use anyhow::Result;
use oi_kit_agent::operation::{ConversationEffect, MachineEffect};

pub enum GooseEffect {
    Conversation(ConversationEffect),
    /// Replaces the conversation in place, keeping messages written concurrently.
    CompactConversation(Conversation),
    SetRecipe(Box<Option<Recipe>>),
    SetExtensionState {
        extension_name: &'static str,
        version: &'static str,
        value: serde_json::Value,
    },
    RecordUsage(Box<ProviderUsage>),
}

impl GooseEffect {
    pub fn extension_state<S: ExtensionState>(state: &S) -> Result<Self> {
        Ok(GooseEffect::SetExtensionState {
            extension_name: S::EXTENSION_NAME,
            version: S::VERSION,
            value: state.to_value()?,
        })
    }
}

impl MachineEffect for GooseEffect {
    fn ensure_message_ids(&mut self) {
        match self {
            GooseEffect::Conversation(effect) => effect.ensure_message_ids(),
            GooseEffect::CompactConversation(conversation) => {
                for message in conversation.messages_mut() {
                    if message.id.is_none() {
                        message.id = Some(format!("msg_{}", uuid::Uuid::new_v4()));
                    }
                }
            }
            _ => {}
        }
    }

    fn provider_usage_mut(&mut self) -> Option<&mut ProviderUsage> {
        match self {
            Self::RecordUsage(usage) => Some(usage),
            Self::Conversation(effect) => effect.provider_usage_mut(),
            _ => None,
        }
    }

    fn tool_results_mut(&mut self) -> Option<&mut Message> {
        match self {
            GooseEffect::Conversation(effect) => effect.tool_results_mut(),
            _ => None,
        }
    }
}

impl From<ConversationEffect> for GooseEffect {
    fn from(effect: ConversationEffect) -> Self {
        match effect {
            ConversationEffect::RecordUsage(usage) => GooseEffect::RecordUsage(usage),
            effect => GooseEffect::Conversation(effect),
        }
    }
}

impl From<Message> for GooseEffect {
    fn from(message: Message) -> Self {
        ConversationEffect::from(message).into()
    }
}

impl From<Conversation> for GooseEffect {
    fn from(conversation: Conversation) -> Self {
        ConversationEffect::from(conversation).into()
    }
}
