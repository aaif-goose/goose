#![recursion_limit = "256"]
#[allow(dead_code)]
#[path = "acp_common_tests/mod.rs"]
mod common_tests;

use async_trait::async_trait;
use common_tests::fixtures::server::AcpServerConnection;
use common_tests::fixtures::{
    run_test, send_custom, Connection, OpenAiFixture, TestConnectionConfig,
};
use goose::acp::server::AcpProviderFactory;
use goose::config::paths::Paths;
use goose::conversation::message::Message;
use goose::providers::base::{stream_from_single_message, MessageStream, Provider};
use goose_test_support::IgnoreSessionId;
use oi_kit_providers::conversation::token_usage::{ProviderUsage, Usage};
use oi_kit_providers::errors::ProviderError;
use oi_kit_providers::model::ModelConfig;
use oi_kit_providers::thinking::ThinkingEffort;
use rmcp::model::Tool;
use serde_json::{json, Value};
use serial_test::serial;
use std::sync::{Arc, Mutex};

const METHOD: &str = "_goose/unstable/providers/question/ask";

struct Asked {
    model_config: ModelConfig,
    system: String,
    messages: Vec<Message>,
    tool_count: usize,
}

struct RecordingProvider {
    answer: &'static str,
    is_agent: bool,
    asked: Arc<Mutex<Vec<Asked>>>,
}

#[async_trait]
impl Provider for RecordingProvider {
    fn get_name(&self) -> &str {
        "recording"
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        self.asked.lock().unwrap().push(Asked {
            model_config: model_config.clone(),
            system: system.to_string(),
            messages: messages.to_vec(),
            tool_count: tools.len(),
        });
        Ok(stream_from_single_message(
            Message::assistant().with_text(self.answer),
            ProviderUsage::new(model_config.model_name.clone(), Usage::default()),
        ))
    }

    fn manages_own_context(&self) -> bool {
        self.is_agent
    }
}

#[derive(Default)]
struct Outcome {
    result: Option<Result<Value, agent_client_protocol::Error>>,
    created: Vec<String>,
    asked: Vec<Asked>,
}

fn ask(params: Value, answer: &'static str, is_agent: bool) -> Outcome {
    let created = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let result = Arc::new(Mutex::new(None));
    let factory: AcpProviderFactory = {
        let (created, asked) = (created.clone(), asked.clone());
        Arc::new(move |name| {
            created.lock().unwrap().push(name);
            let provider: Arc<dyn Provider> = Arc::new(RecordingProvider {
                answer,
                is_agent,
                asked: asked.clone(),
            });
            Box::pin(
                async move { Ok(goose::agents::provider_manager::Backend::Provider(provider)) },
            )
        })
    };
    let slot = result.clone();
    run_test(async move {
        let openai = OpenAiFixture::new(vec![], Arc::new(IgnoreSessionId)).await;
        let config = TestConnectionConfig {
            data_root: Paths::config_dir(),
            provider_factory: Some(factory),
            ..Default::default()
        };
        let conn = AcpServerConnection::new(config, openai).await;
        let response = send_custom(conn.cx(), METHOD, params).await;
        *slot.lock().unwrap() = Some(response);
    });
    let result = result.lock().unwrap().take();
    let created = std::mem::take(&mut *created.lock().unwrap());
    let asked = std::mem::take(&mut *asked.lock().unwrap());
    Outcome {
        result,
        created,
        asked,
    }
}

fn question(provider_id: &str) -> Value {
    json!({
        "providerId": provider_id,
        "modelId": "some-model",
        "instructions": "Find the passages.",
        "text": "The application."
    })
}

#[test]
#[serial]
fn sends_only_the_question_with_thinking_and_no_tools() {
    let outcome = ask(question("anthropic"), "[]", false);

    assert_eq!(
        outcome.result.unwrap().unwrap(),
        json!({ "answer": "[]", "modelId": "some-model" })
    );
    assert_eq!(outcome.created, ["anthropic"]);
    let [asked] = outcome.asked.as_slice() else {
        panic!("expected one call, got {}", outcome.asked.len());
    };
    assert_eq!(asked.system, "Find the passages.");
    assert_eq!(asked.messages.len(), 1);
    assert_eq!(asked.messages[0].as_concat_text(), "The application.");
    assert_eq!(asked.tool_count, 0);
    assert_eq!(
        asked.model_config.thinking_effort(),
        Some(ThinkingEffort::Medium)
    );
    assert!(asked.model_config.prompt_cache_disabled());
}

#[test]
#[serial]
fn refuses_known_agents_before_they_start() {
    for provider_id in ["claude-acp", "codex-acp", "cursor-agent", "codex"] {
        let outcome = ask(question(provider_id), "[]", false);
        let error = outcome.result.unwrap().unwrap_err();
        assert!(error
            .data
            .unwrap()
            .to_string()
            .contains("runs its own agent"));
        assert!(outcome.created.is_empty(), "{provider_id} was started");
    }
}

#[test]
#[serial]
fn refuses_a_provider_that_says_it_is_an_agent() {
    let outcome = ask(question("claude-code"), "[]", true);
    assert!(outcome.result.unwrap().is_err());
    assert!(outcome.asked.is_empty());
}

#[test]
#[serial]
fn an_answer_with_no_text_is_an_error() {
    let outcome = ask(question("anthropic"), " \n", false);
    assert!(outcome.result.unwrap().is_err());
}
