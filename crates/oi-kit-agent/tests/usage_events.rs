use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::compaction::{CompactionMode, CompactionOperation};
use oi_kit_agent::events::AgentEvent;
use oi_kit_agent::inference::InferenceRunner;
use oi_kit_agent::machine::{EffectHandler, MachineSession, SessionLoader, StateMachine, Step};
use oi_kit_agent::operation::{ConversationEffect, Emitter, Operation, OperationResult};
use oi_kit_context_management::{CompactionModel, TokenEstimator};
use oi_kit_provider_types::base::{MessageStream, Provider};
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::token_usage::{CostSource, ProviderUsage, Usage};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::model::ModelConfig;
use rmcp::model::Tool;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Session(Conversation);

impl MachineSession for Session {
    fn id(&self) -> &str {
        "usage-test"
    }
    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.0)
    }
}

struct EventHost(Mutex<Session>);

#[async_trait]
impl SessionLoader<Session> for EventHost {
    async fn load(&self, _session_id: &str) -> Result<Session> {
        Ok(self.0.lock().unwrap().clone())
    }
}

#[async_trait]
impl EffectHandler<Session, ConversationEffect> for EventHost {
    async fn apply_effects(
        &self,
        _session: &Session,
        effects: &mut [ConversationEffect],
        _emit: &Emitter,
    ) -> Result<()> {
        for effect in effects {
            if let ConversationEffect::AppendMessage(message) = effect {
                self.0.lock().unwrap().0.push(message.clone());
            }
        }
        Ok(())
    }
}

fn report(input: i64, output: i64) -> ProviderUsage {
    ProviderUsage::new(
        "test-model".into(),
        Usage::new(Some(input), Some(output), Some(input + output)),
    )
    .with_cost(0.02, CostSource::ProviderReported)
}

struct StreamProvider(bool);

#[async_trait]
impl Provider for StreamProvider {
    fn get_name(&self) -> &str {
        "usage-test"
    }
    async fn stream(
        &self,
        _model: &ModelConfig,
        _system: &str,
        _messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let chunks = vec![
            Ok((
                Some(Message::assistant().with_text("answer")),
                self.0.then(|| report(7, 0)),
            )),
            Ok((None, self.0.then(|| report(7, 5)))),
        ];
        Ok(Box::pin(futures::stream::iter(chunks)))
    }
}

fn usage_events(rx: &mut mpsc::UnboundedReceiver<AgentEvent>) -> Vec<ProviderUsage> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|event| match event {
            AgentEvent::Usage(usage) => Some(usage),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn event_only_host_receives_final_stream_usage_once() -> Result<()> {
    for reports_usage in [true, false] {
        let host = EventHost(Mutex::new(Session(Conversation::new_unvalidated([
            Message::user().with_text("hello"),
        ]))));
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel.clone());
        let machine = StateMachine::new(
            vec![Step::Inference(Arc::new(InferenceRunner::new(
                Arc::new(StreamProvider(reports_usage)),
                ModelConfig::new("test-model"),
            )))],
            cancel,
        );
        machine.run(&host, "usage-test", &emit).await?;
        let usages = usage_events(&mut rx);
        assert_eq!(usages.len(), reports_usage as usize);
        if let Some(usage) = usages.first() {
            assert_eq!(usage.usage.total_tokens, Some(12));
            assert_eq!(usage.cost, Some(0.02));
        }
    }
    Ok(())
}

struct SummaryModel {
    reports_usage: bool,
    text: &'static str,
}

#[async_trait]
impl CompactionModel for SummaryModel {
    async fn complete(
        &self,
        _system: &str,
        _messages: &[Message],
    ) -> Result<(Message, ProviderUsage), ProviderError> {
        let usage = if self.reports_usage {
            report(7, 5)
        } else {
            ProviderUsage::new("unknown".into(), Usage::default())
        };
        Ok((Message::assistant().with_text(self.text), usage))
    }
}

struct Estimator;

#[async_trait]
impl TokenEstimator for Estimator {
    async fn count_chat_tokens(&self, _system: &str, _messages: &[Message]) -> usize {
        7
    }
    async fn count_text_tokens(&self, _text: &str) -> usize {
        5
    }
}

#[tokio::test]
async fn standalone_compaction_reports_usage_after_effects_are_applied() -> Result<()> {
    for (text, reports_usage) in [
        ("summary", true),
        ("summary", false),
        ("", true),
        ("", false),
    ] {
        let session = Session(Conversation::new_unvalidated(
            [
                Message::user().with_text("earlier"),
                Message::assistant().with_text("answer"),
                Message::user().with_text("/compact"),
            ]
            .into_iter()
            .map(Message::with_generated_id_if_missing),
        ));
        let host = EventHost(Mutex::new(session.clone()));
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel.clone());
        let operation = CompactionOperation::new(
            Arc::new(SummaryModel {
                reports_usage,
                text,
            }),
            Arc::new(Estimator),
            100,
            0.8,
        )
        .with_mode(CompactionMode::Standalone)
        .with_compact_command();
        let commands = <CompactionOperation as Operation<Session, ConversationEffect>>::commands(
            &operation, &session,
        )
        .await?;
        let OperationResult::Applied(mut result) =
            commands[0].run("", &session, &session.0, &emit).await?
        else {
            panic!("expected compaction");
        };
        assert!(usage_events(&mut rx).is_empty());
        assert_eq!(
            result
                .effects
                .iter()
                .filter(|effect| matches!(effect, ConversationEffect::RecordUsage(_)))
                .count(),
            1
        );
        let machine = StateMachine::new(Vec::new(), cancel);
        machine
            .apply(&host, &session, &mut result.effects, &emit)
            .await?;
        let usages = usage_events(&mut rx);
        assert_eq!(usages.len(), reports_usage as usize);
        if let Some(usage) = usages.first() {
            assert_eq!(usage.usage.total_tokens, Some(12));
            assert_eq!(usage.cost, Some(0.02));
        }
    }
    Ok(())
}
