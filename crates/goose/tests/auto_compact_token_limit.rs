use anyhow::Result;
use async_trait::async_trait;
use futures::StreamExt;
use goose::agents::{SessionConfig, StateMachineServices, StateMachineServicesConfig};
use goose::config::{Config, GooseMode};
use goose::context_mgmt::auto_compact_threshold;
use goose::conversation::message::Message;
use goose::conversation::Conversation;
use goose::providers::base::{stream_from_single_message, MessageStream, Provider};
use goose::session::SessionType;
use goose::token_counter::create_token_counter;
use oi_kit_providers::conversation::token_usage::{ProviderUsage, Usage};
use oi_kit_providers::errors::ProviderError;
use oi_kit_providers::model::ModelConfig;
use rmcp::model::Tool;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Default)]
struct CompactionProvider {
    compacted: AtomicBool,
}

#[async_trait]
impl Provider for CompactionProvider {
    fn get_name(&self) -> &str {
        "compaction-test"
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        override_limit.unwrap_or_else(|| model.parse().unwrap())
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        _system: &str,
        messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let is_compaction = messages.iter().any(|message| {
            message
                .as_concat_text()
                .to_lowercase()
                .contains("summarize")
        });
        if is_compaction {
            self.compacted.store(true, Ordering::SeqCst);
        }
        Ok(stream_from_single_message(
            Message::assistant().with_text(if is_compaction {
                "summary"
            } else {
                "continued"
            }),
            ProviderUsage::new(
                model_config.model_name.clone(),
                Usage::new(Some(100), Some(10), Some(110)),
            ),
        ))
    }
}

#[tokio::test]
async fn effective_trigger_and_agent_execution_follow_the_current_model() -> Result<()> {
    let temp_dir = tempfile::tempdir()?;
    let root = temp_dir.path().to_str().unwrap();
    let _env = env_lock::lock_env([
        ("GOOSE_PATH_ROOT", Some(root)),
        ("GOOSE_DISABLE_KEYRING", Some("1")),
        ("GOOSE_AUTO_COMPACT_THRESHOLD", None),
        ("GOOSE_AUTO_COMPACT_TOKEN_LIMIT", None),
        ("GOOSE_CONTEXT_LIMIT", None),
        ("GOOSE_MODEL_OVERRIDES", None),
        ("GOOSE_TOOL_PAIR_SUMMARIZATION", Some("false")),
        ("GOOSE_DISABLE_SESSION_NAMING", Some("true")),
    ]);
    let config = Config::global();
    assert_eq!(auto_compact_threshold(1_000_000), 0.225);
    assert_eq!(auto_compact_threshold(200_000), 0.8);
    assert_eq!(auto_compact_threshold(0), 0.8);

    let services = StateMachineServices::with_config(StateMachineServicesConfig::cli());
    let session = services
        .session_manager
        .create_session(
            temp_dir.path().to_path_buf(),
            "compaction threshold".to_string(),
            SessionType::Hidden,
            GooseMode::default(),
        )
        .await?;

    config.set_param("GOOSE_CONTEXT_LIMIT", 1_000_000)?;
    config.set_param(
        "GOOSE_MODEL_OVERRIDES",
        serde_json::json!({ "compaction-test": { "1000000": { "context_limit": 200_000 } } }),
    )?;
    verify_reply(&services, &session.id, 1_000_000, 160_001, true).await?;
    config.delete("GOOSE_MODEL_OVERRIDES")?;
    verify_reply(&services, &session.id, 1_000_000, 160_001, false).await?;
    config.delete("GOOSE_CONTEXT_LIMIT")?;

    for (percentage, cap, context, trigger) in [
        (0.8_f64, 225_000, 1_000_000, 225_000),
        (0.8, 225_000, 200_000, 160_000),
        (0.8, 225_000, 1_000_000, 225_000),
        (0.2, 225_000, 1_000_000, 200_000),
        (0.8, 900_000, 1_000_000, 800_000),
    ] {
        config.set_param("GOOSE_AUTO_COMPACT_THRESHOLD", percentage)?;
        config.set_param("GOOSE_AUTO_COMPACT_TOKEN_LIMIT", cap)?;
        assert_eq!(
            auto_compact_threshold(context),
            percentage.min(cap as f64 / context as f64)
        );
        for (tokens, expected) in [(trigger - 1, false), (trigger, false), (trigger + 1, true)] {
            verify_reply(&services, &session.id, context, tokens, expected).await?;
        }
    }

    for disabled in [0.0, -0.1, 1.0] {
        config.set_param("GOOSE_AUTO_COMPACT_THRESHOLD", disabled)?;
        config.set_param("GOOSE_AUTO_COMPACT_TOKEN_LIMIT", 225_000)?;
        for context in [1_000_000, 200_000] {
            assert_eq!(auto_compact_threshold(context), disabled);
            verify_reply(&services, &session.id, context, 900_000, false).await?;
        }
    }
    Ok(())
}

async fn verify_reply(
    services: &Arc<StateMachineServices>,
    session_id: &str,
    context: usize,
    tokens: i64,
    expected_compaction: bool,
) -> Result<()> {
    let provider = Arc::new(CompactionProvider::default());
    services
        .update_provider(
            provider.clone(),
            ModelConfig::new(context.to_string()),
            session_id,
        )
        .await?;
    services
        .session_manager
        .replace_conversation(
            session_id,
            &Conversation::new_unvalidated([
                Message::user().with_text("previous work"),
                Message::assistant().with_text("previous response"),
            ]),
        )
        .await?;
    services
        .session_manager
        .update(session_id)
        .usage(Usage::new(Some(tokens), Some(0), Some(tokens)))
        .apply()
        .await?;
    let token_counter = create_token_counter().await.map_err(anyhow::Error::msg)?;
    let report = services
        .build_context_report(session_id, &token_counter)
        .await?;
    assert_eq!(
        report.auto_compaction_pending, expected_compaction,
        "context report: context={context}, tokens={tokens}"
    );
    let stream = services
        .reply(
            Message::user().with_text("continue"),
            SessionConfig {
                id: session_id.to_string(),
                schedule_id: None,
                max_turns: Some(2),
            },
            None,
        )
        .await?;
    tokio::pin!(stream);
    while let Some(event) = stream.next().await {
        event?;
    }
    assert_eq!(
        provider.compacted.load(Ordering::SeqCst),
        expected_compaction,
        "context={context}, tokens={tokens}"
    );
    Ok(())
}
