#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::compaction::{
    CompactionEffect, CompactionOperation, CONVERSATION_CONTINUATION_TEXT,
};
use oi_kit_agent::inference::{InferenceEffect, InferenceRunner};
use oi_kit_agent::machine::{EffectHandler, MachineSession, SessionLoader, StateMachine, Step};
use oi_kit_agent::operation::{ConversationEffect, Emitter, MachineEffect};
use oi_kit_context_management::{ProviderModel, TokenEstimator};
use oi_kit_provider_types::base::{MessageStream, Provider};
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::token_usage::{ProviderUsage, Usage};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::model::ModelConfig;
use rmcp::model::Tool;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

enum Effect {
    Conversation(Box<ConversationEffect>),
    Usage,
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
    fn record_usage(_usage: ProviderUsage) -> Self {
        Self::Usage
    }
}

impl CompactionEffect for Effect {}

#[derive(Clone)]
struct Session(Conversation);

impl MachineSession for Session {
    fn id(&self) -> &str {
        "session"
    }

    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.0)
    }
}

struct Store(Mutex<Conversation>);

#[async_trait]
impl SessionLoader<Session> for Store {
    async fn load(&self, _session_id: &str) -> Result<Session> {
        Ok(Session(self.0.lock().unwrap().clone()))
    }
}

#[async_trait]
impl EffectHandler<Session, Effect> for Store {
    async fn apply_effects(
        &self,
        _session: &Session,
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

struct WordCount;

#[async_trait]
impl TokenEstimator for WordCount {
    async fn count_chat_tokens(&self, _system: &str, messages: &[Message]) -> usize {
        messages
            .iter()
            .map(|message| message.as_concat_text().split_whitespace().count())
            .sum()
    }

    async fn count_text_tokens(&self, text: &str) -> usize {
        text.split_whitespace().count()
    }
}

/// Replies with the scripted texts in order and records what each request held.
struct ScriptedProvider {
    replies: Mutex<Vec<&'static str>>,
    requests: Mutex<Vec<Vec<String>>>,
}

#[async_trait]
impl Provider for ScriptedProvider {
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
        self.requests
            .lock()
            .unwrap()
            .push(messages.iter().map(Message::as_concat_text).collect());
        let reply = Message::assistant().with_text(self.replies.lock().unwrap().remove(0));
        let usage = ProviderUsage::new("scripted".to_string(), Usage::default());
        Ok(Box::pin(futures::stream::once(async move {
            Ok((Some(reply), Some(usage)))
        })))
    }
}

fn texts(messages: Vec<Message>) -> Vec<String> {
    messages.iter().map(Message::as_concat_text).collect()
}

#[tokio::test]
async fn a_store_that_applies_effects_survives_compaction() -> Result<()> {
    let provider = Arc::new(ScriptedProvider {
        replies: Mutex::new(vec!["they asked about ducks", "geese honk"]),
        requests: Mutex::default(),
    });
    let model = ModelConfig::new("scripted");
    let compaction = CompactionOperation::new(
        Arc::new(ProviderModel::new(provider.clone(), model.clone())),
        Arc::new(WordCount),
        10,
        0.5,
    );
    let cancel = CancellationToken::new();
    let machine = StateMachine::<Session, Effect>::new(
        vec![
            Step::Operation(Arc::new(compaction)),
            Step::Inference(Arc::new(InferenceRunner::new(provider.clone(), model))),
        ],
        cancel.clone(),
    );
    let store = Store(Mutex::new(Conversation::new_unvalidated([
        Message::user().with_id("1").with_text("what do ducks say"),
        Message::assistant().with_id("2").with_text("ducks quack"),
        Message::user().with_id("3").with_text("and geese"),
    ])));
    let (tx, _rx) = mpsc::unbounded_channel();

    let session = machine
        .run(&store, "session", &Emitter::new(tx, cancel))
        .await?;

    assert_eq!(
        texts(session.0.user_visible_messages()),
        [
            "what do ducks say",
            "ducks quack",
            "and geese",
            "geese honk"
        ]
    );
    assert_eq!(
        texts(session.0.agent_visible_messages()),
        [
            "they asked about ducks",
            CONVERSATION_CONTINUATION_TEXT,
            "and geese",
            "geese honk"
        ]
    );

    let requests = provider.requests.lock().unwrap();
    let answering_request = requests.last().unwrap().join("\n");
    assert!(answering_request.contains("they asked about ducks"));
    assert!(answering_request.contains("and geese"));
    assert!(!answering_request.contains("ducks quack"));
    Ok(())
}
