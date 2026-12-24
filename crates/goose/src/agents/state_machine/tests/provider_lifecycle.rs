use anyhow::Result;
use futures::TryStreamExt;
use tokio_util::sync::CancellationToken;

use super::calculator_extension::{named_values, value, ADD, ADD_VALUES};
use super::dummy_api::ProviderFeatures;
use super::pipeline::MessageKind::{Agent, Error, Thinking, ToolCall, ToolResponse};
use super::pipeline::{test_pipeline, test_pipeline_with};
use crate::agents::state_machine::ops_thinking_recovery::{
    THINKING_ONLY_CONTINUATION_MESSAGE, THINKING_ONLY_TURN_MESSAGE,
};
use crate::agents::AgentEvent;
use crate::agents::{SessionConfig, StateMachineServices};
use crate::conversation::fix_conversation;
use crate::conversation::message::{Message, MessageContent, MessageErrorKind};
use crate::conversation::Conversation;
use rmcp::model::{Annotations, Role, TextContent};

#[tokio::test]
async fn retry_saved_prompt_rejects_duplicate_requests() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("hello").http_error(403);
    pipeline.run(["hello"]).await?;

    let session = pipeline.session().await?;
    let error_id =
        StateMachineServices::retryable_prompt_error(session.conversation.as_ref().unwrap())
            .unwrap();
    let config = SessionConfig {
        id: pipeline.session_id.clone(),
        schedule_id: None,
        max_turns: None,
    };
    api.on("hello").reply("Welcome");
    let services = pipeline.services().await;
    let retry = services
        .retry_prompt(config.clone(), error_id, CancellationToken::new())
        .await?
        .expect("first retry should start");
    assert!(services
        .retry_prompt(config.clone(), error_id, CancellationToken::new())
        .await
        .is_err());
    retry.try_collect::<Vec<_>>().await?;
    assert!(services
        .retry_prompt(config, error_id, CancellationToken::new())
        .await?
        .is_none());
    assert_eq!(api.call_count(), 2);

    let conversation = pipeline.session().await?.conversation.unwrap();
    assert_eq!(conversation.last().unwrap().as_concat_text(), "Welcome");
    assert_eq!(
        conversation
            .iter()
            .filter(|m| m.as_concat_text() == "hello")
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn retry_prompt_preserves_the_saved_prompt_and_completed_tool() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("add one and answer").call(ADD, value(1));
    api.on("result: 1").http_error(403);

    let result = pipeline.run(["add one and answer"]).await?;
    result.assert_message(-2, ToolResponse, "result: 1");
    let error_id = StateMachineServices::retryable_prompt_error(result.conversation()).unwrap();
    let config = SessionConfig {
        id: pipeline.session_id.clone(),
        schedule_id: None,
        max_turns: None,
    };
    let services = pipeline.services().await;
    assert!(services
        .retry_prompt(config.clone(), "stale-error", CancellationToken::new())
        .await?
        .is_none());

    api.on("result: 1").reply("The total is 1.");
    services
        .retry_prompt(config, error_id, CancellationToken::new())
        .await?
        .expect("retryable failed turn")
        .try_collect::<Vec<_>>()
        .await?;

    let session = pipeline.session().await?;
    let conversation = session.conversation.unwrap();
    assert_eq!(
        conversation.last().unwrap().as_concat_text(),
        "The total is 1."
    );
    assert_eq!(pipeline.calculator_total(), 1);
    assert_eq!(
        conversation
            .iter()
            .filter(|message| message.as_concat_text() == "add one and answer")
            .count(),
        1
    );
    assert!(!conversation
        .iter()
        .any(|message| message.id.as_deref() == Some(error_id)));
    Ok(())
}

#[tokio::test]
async fn provider_lifecycle() -> Result<()> {
    let (pipeline, api) = test_pipeline_with(ProviderFeatures {
        reports_usage: false,
        preserves_thinking: true,
        resolved_model: Some("resolved-test-model"),
        ..ProviderFeatures::default()
    })
    .await?;
    pipeline
        .set_system_prompt_override(Some("CUSTOM_SYSTEM_PROMPT"))
        .await;
    let mut pipeline = pipeline.reconstruct().await?;

    api.on("inspect this image and add one")
        .reasoning("I should inspect the image before calculating.")
        .reply("The image is suitable. I will add one.")
        .call(ADD, value(1));
    api.on("result: 1").reply("The total is 1.");

    let image_data = "aW1hZ2UtZGF0YQ==";
    let result = pipeline
        .run_message(
            Message::user()
                .with_text("inspect this image and add one")
                .with_image(image_data, "image/png"),
        )
        .await?;
    result.assert_message(
        2,
        Thinking,
        "I should inspect the image before calculating.",
    );
    result.assert_message(3, Agent, "The image is suitable. I will add one.");
    result.assert_message(4, ToolCall, ADD);
    result.assert_message(5, ToolResponse, "result: 1");
    result.assert_message(-1, Agent, "The total is 1.");
    let tool_turn = result
        .conversation()
        .messages()
        .iter()
        .find(|message| {
            message
                .content
                .iter()
                .any(|content| matches!(content, MessageContent::ToolRequest(_)))
        })
        .expect("tool-call assistant message");
    assert!(
        matches!(
            tool_turn.content.as_slice(),
            [
                MessageContent::Thinking(_),
                MessageContent::Text(_),
                MessageContent::ToolRequest(_)
            ]
        ),
        "thinking, text, and the tool call must stay one message in model order: {:#?}",
        tool_turn.content
    );
    assert!(result
        .conversation()
        .messages()
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .all(|message| {
            message
                .metadata
                .inference
                .as_ref()
                .and_then(|inference| inference.resolved_model.as_deref())
                == Some("resolved-test-model")
        }));

    let calls = api.calls();
    assert!(calls[0].input_has_image("image/png", image_data));
    assert!(calls[..2]
        .iter()
        .all(|call| call.system_contains("CUSTOM_SYSTEM_PROMPT")));
    assert_eq!(
        calls[1].input_occurrences("I should inspect the image before calculating."),
        1
    );
    assert_eq!(
        calls[1].input_occurrences("The image is suitable. I will add one."),
        1
    );
    assert_eq!(calls[1].input_occurrences(ADD), 1);
    let schema = calls[0].tool_schema(ADD_VALUES).expect("add_values schema");
    assert!(schema.get("additionalProperties").is_some());
    assert!(schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .is_none_or(serde_json::Map::is_empty));

    api.on("make a malformed mixed call")
        .reasoning("I should preserve this reasoning.")
        .reply("I will try the tool.")
        .malformed_call(ADD, r#"{"value":"#);
    api.on("could not be parsed")
        .reply("I recovered from the malformed call.");
    let result = pipeline.run(["make a malformed mixed call"]).await?;
    result.assert_message(-2, ToolResponse, "could not be parsed");
    result.assert_message(-1, Agent, "I recovered from the malformed call.");

    let mixed_response = result
        .conversation()
        .messages()
        .iter()
        .find(|message| {
            message.content.iter().any(
                |content| matches!(content, MessageContent::ToolRequest(request) if request.tool_call.is_err()),
            )
        })
        .expect("mixed response with malformed tool call");
    assert!(
        mixed_response
            .id
            .as_deref()
            .is_some_and(|id| id.starts_with("chatcmpl-test-")),
        "provider response id was not preserved: {:?}",
        mixed_response.id
    );
    let emitted_mixed_response = result
        .events
        .iter()
        .find_map(|event| match event {
            AgentEvent::Message(message)
                if message.content.iter().any(
                    |content| matches!(content, MessageContent::ToolRequest(request) if request.tool_call.is_err()),
                ) =>
            {
                Some(message)
            }
            _ => None,
        })
        .expect("emitted mixed response with malformed tool call");
    assert_eq!(emitted_mixed_response.id, mixed_response.id);
    assert!(result.events.iter().any(|event| {
        matches!(
            event,
            AgentEvent::MessageUsage { message_id, .. }
                if message_id == &mixed_response.id
        )
    }));
    assert_eq!(
        mixed_response
            .content
            .iter()
            .filter_map(|content| match content {
                MessageContent::Thinking(thinking) => Some(thinking.thinking.as_str()),
                _ => None,
            })
            .collect::<String>(),
        "I should preserve this reasoning."
    );
    assert_eq!(
        mixed_response
            .content
            .iter()
            .filter_map(|content| match content {
                MessageContent::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<String>(),
        "I will try the tool."
    );
    let calls = api.calls();
    let recovery_call = calls.last().expect("malformed-call recovery request");
    assert_eq!(
        recovery_call.input_occurrences("I should preserve this reasoning."),
        1
    );
    assert_eq!(recovery_call.input_occurrences("I will try the tool."), 1);
    let messages = result.conversation().messages();
    let provider_input = Conversation::new_unvalidated(messages[..messages.len() - 1].to_vec());
    let (_, repairs) = fix_conversation(provider_input);
    assert!(
        repairs.is_empty(),
        "state-machine conversation needed repairs: {repairs:?}"
    );

    api.on("add named values")
        .call(ADD_VALUES, named_values([("left", 2), ("right", 3)]));
    api.on("result: 6").reply("The total is 6.");
    let result = pipeline.run(["add named values"]).await?;
    result.assert_message(-2, ToolResponse, "result: 6");
    result.assert_message(-1, Agent, "The total is 6.");

    api.on("add one and two at once")
        .reasoning("Both additions are independent.")
        .reply("Adding both.")
        .call(ADD, value(1))
        .call(ADD, value(2));
    api.on("Adding both.").reply("Both added.");
    let result = pipeline.run(["add one and two at once"]).await?;
    result.assert_message(-1, Agent, "Both added.");
    let tool_turns: Vec<&Message> = result
        .conversation()
        .messages()
        .iter()
        .filter(|message| {
            message
                .content
                .iter()
                .any(|content| matches!(content, MessageContent::ToolRequest(_)))
        })
        .collect();
    let tool_turn = *tool_turns.last().unwrap();
    assert!(
        matches!(
            tool_turn.content.as_slice(),
            [
                MessageContent::Thinking(_),
                MessageContent::Text(_),
                MessageContent::ToolRequest(_),
                MessageContent::ToolRequest(_)
            ]
        ),
        "parallel tool calls must share the reasoning's message: {:#?}",
        tool_turn.content
    );
    let emitted_tool_turn = result
        .events
        .iter()
        .find_map(|event| match event {
            AgentEvent::Message(message)
                if message
                    .content
                    .iter()
                    .any(|content| matches!(content, MessageContent::ToolRequest(_))) =>
            {
                Some(message)
            }
            _ => None,
        })
        .expect("emitted parallel tool calls");
    assert_eq!(emitted_tool_turn.id, tool_turn.id);
    assert!(result.events.iter().any(|event| matches!(
        event,
        AgentEvent::MessageUsage { message_id, .. } if message_id == &tool_turn.id
    )));

    let follow_up = api.calls().pop().unwrap();
    let assistant_tool_calls: Vec<&serde_json::Value> = follow_up
        .messages()
        .iter()
        .filter(|message| {
            message["tool_calls"]
                .as_array()
                .is_some_and(|c| c.len() == 2)
        })
        .collect();
    assert_eq!(assistant_tool_calls.len(), 1, "{:#?}", follow_up.messages());
    assert_eq!(
        assistant_tool_calls[0]["reasoning_content"],
        "Both additions are independent."
    );

    assert!(result.session.usage.total_tokens.is_none());
    assert!(result
        .session
        .conversation
        .as_ref()
        .and_then(Conversation::last)
        .and_then(|message| message.metadata.usage.as_ref())
        .and_then(|usage| usage.total_tokens)
        .is_none());

    api.on("return no choices").no_choices();
    let result = pipeline.run(["return no choices"]).await?;
    result.assert_message(-1, Agent, "model returned an empty response");

    api.on("after no choices")
        .reply("recovered from no choices");
    let result = pipeline.run(["after no choices"]).await?;
    result.assert_message(-1, Agent, "recovered from no choices");

    api.on("return an empty reply").reply("");
    let calls_before = api.call_count();
    let result = pipeline.run(["return an empty reply"]).await?;
    assert_eq!(api.call_count() - calls_before, 4);
    result.assert_message(-1, Agent, "model returned an empty response");

    api.on("empty twice").reply("recovered after empty replies");
    api.on("empty twice").reply("").times(2);
    let calls_before = api.call_count();
    let result = pipeline.run(["empty twice"]).await?;
    assert_eq!(api.call_count() - calls_before, 3);
    result.assert_message(-1, Agent, "recovered after empty replies");

    let calls_before = api.call_count();
    let user_only = Message::user().with_content(MessageContent::Text(
        TextContent::new("only for the user")
            .with_annotations(Annotations::default().with_audience(vec![Role::User])),
    ));
    let result = pipeline.run_message(user_only).await?;
    assert_eq!(api.call_count(), calls_before);
    assert_eq!(
        result.conversation().last().unwrap().as_concat_text(),
        "only for the user"
    );

    api.on("after empty reply")
        .reply("recovered from empty reply");
    let result = pipeline.run(["after empty reply"]).await?;
    result.assert_message(-1, Agent, "recovered from empty reply");

    api.on("hit the output limit").output_limit();
    let result = pipeline.run(["hit the output limit"]).await?;
    let marker = result.conversation().last().expect("output-limit marker");
    assert!(marker.metadata.output_token_limit_reached);
    assert!(marker.content.is_empty());
    assert!(result.events.iter().any(|event| {
        matches!(event, AgentEvent::Message(message) if message.metadata.output_token_limit_reached)
    }));

    api.on("hit the reasoning output limit")
        .reasoning_output_limit("I will reason until the budget runs out.");
    let calls_before = api.call_count();
    let result = pipeline.run(["hit the reasoning output limit"]).await?;
    assert_eq!(
        api.call_count() - calls_before,
        1,
        "a reasoning-only length stop must not be retried"
    );
    assert!(result.conversation().messages().iter().all(|message| {
        let text = message.as_concat_text();
        !text.contains(THINKING_ONLY_CONTINUATION_MESSAGE)
            && !text.contains(THINKING_ONLY_TURN_MESSAGE)
    }));
    assert!(result.conversation().last().is_some_and(|message| {
        message.role == Role::Assistant && message.metadata.output_token_limit_reached
    }));
    assert!(result.events.iter().any(|event| {
        matches!(
            event,
            AgentEvent::Message(message) if message.has_thinking_content()
        )
    }));
    assert!(result.events.iter().any(|event| {
        matches!(
            event,
            AgentEvent::Message(message) if message.metadata.output_token_limit_reached
        )
    }));
    assert!(result.events.iter().all(|event| {
        !matches!(
            event,
            AgentEvent::Message(message)
                if message.as_concat_text().contains("model returned an empty response")
        )
    }));
    let thinking_limited = result
        .conversation()
        .messages()
        .iter()
        .find(|message| message.reasoning_consumed_output_budget())
        .expect("thinking-only output-limit response should be persisted");
    assert!(thinking_limited.has_thinking_content());
    assert!(!thinking_limited.has_visible_output());

    api.on("return an empty server error").empty_server_error();
    let result = pipeline.run(["return an empty server error"]).await?;
    result.assert_message(-1, Error, "500");

    api.on("after server error")
        .reply("recovered from server error");
    let result = pipeline.run(["after server error"]).await?;
    result.assert_message(-1, Agent, "recovered from server error");
    assert!(result.session.usage.total_tokens.is_none());
    assert!(api
        .calls()
        .iter()
        .all(|call| call.system_contains("CUSTOM_SYSTEM_PROMPT")));

    pipeline.set_system_prompt_override(None).await;
    pipeline = pipeline.with_model("gpt-4.1").await;
    api.on("use the standard prompt")
        .reply("The standard prompt is active.");
    let result = pipeline.run(["use the standard prompt"]).await?;
    result.assert_message(-1, Agent, "The standard prompt is active.");
    let call = api.calls().last().cloned().expect("provider request");
    assert!(call.uses_model("gpt-4.1"));
    assert!(call.system_contains("general-purpose AI agent called goose"));

    Ok(())
}

#[tokio::test]
async fn thinking_only_response_is_prompted_to_continue() -> Result<()> {
    let (pipeline, api) = test_pipeline_with(ProviderFeatures {
        preserves_thinking: true,
        ..ProviderFeatures::default()
    })
    .await?;

    api.on("think without answering")
        .reasoning("deep thoughts with no answer");
    api.on("did not produce an answer")
        .reply("recovered after thinking");

    let result = pipeline.run(["think without answering"]).await?;
    result.assert_message(-1, Agent, "recovered after thinking");

    let thinking = result
        .conversation()
        .messages()
        .iter()
        .find(|message| {
            message.content.iter().any(|content| {
                matches!(content, MessageContent::Thinking(thinking) if thinking.thinking == "deep thoughts with no answer")
            })
        })
        .expect("the thinking-only response should be kept");
    assert!(thinking.is_agent_visible());
    let continuation = result
        .conversation()
        .messages()
        .iter()
        .find(|message| {
            message
                .as_concat_text()
                .contains("did not produce an answer")
        })
        .expect("a continuation prompt should be persisted");
    assert_eq!(continuation.role, rmcp::model::Role::User);
    assert!(continuation.is_agent_visible());
    assert!(!continuation.is_user_visible());

    let recovery_call = api.calls().last().cloned().expect("continuation request");
    assert!(recovery_call.input_contains("did not produce an answer"));

    Ok(())
}

#[tokio::test]
async fn thinking_only_response_with_whitespace_is_prompted_to_continue() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("think with blank text")
        .reasoning("still thinking")
        .reply(" \n\t ");
    api.on("did not produce an answer")
        .reply("recovered after thinking");

    let result = pipeline.run(["think with blank text"]).await?;
    assert_eq!(api.call_count(), 2);
    result.assert_message(-1, Agent, "recovered after thinking");
    Ok(())
}

#[tokio::test]
async fn persistent_thinking_only_responses_surface_a_message() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;

    api.on("keep thinking forever").reasoning("just thinking");

    let result = pipeline.run(["keep thinking forever"]).await?;
    assert_eq!(
        api.call_count(),
        4,
        "thinking-only continuation retries should be bounded"
    );
    result.assert_message(
        -1,
        Agent,
        "The model finished thinking but did not produce an answer",
    );
    let fallback = result.conversation().last().expect("fallback message");
    assert!(fallback.is_user_visible());
    assert!(!fallback.is_agent_visible());

    api.on("after thinking forever").reply("answering again");
    let result = pipeline.run(["after thinking forever"]).await?;
    result.assert_message(-1, Agent, "answering again");

    Ok(())
}

#[tokio::test]
async fn mixed_empty_and_thinking_only_responses_share_retry_budget() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;

    for _ in 0..2 {
        api.on("alternate empty and thinking").reply("").times(1);
        api.on("alternate empty and thinking")
            .reasoning("just thinking")
            .times(1);
    }

    let result = pipeline.run(["alternate empty and thinking"]).await?;
    assert_eq!(api.call_count(), 4);
    result.assert_message(-1, Agent, "The model returned an empty response");

    Ok(())
}

#[tokio::test]
async fn thinking_only_recovery_is_bounded_for_agent_only_kickoffs() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("hidden kickoff").reply("unexpected extra inference");

    for turn in 1..=2 {
        api.on("hidden kickoff").reasoning("just thinking").times(4);
        let result = pipeline
            .run_message(Message::user().with_text("hidden kickoff").agent_only())
            .await?;
        assert_eq!(api.call_count(), 4 * turn);
        result.assert_message(
            -1,
            Agent,
            "The model finished thinking but did not produce an answer",
        );
    }
    Ok(())
}

#[tokio::test]
async fn usage_and_provider_errors_survive_persistence() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("hello").reply("hi there");

    let result = pipeline.run(["hello"]).await?;
    let input_tokens = api.calls()[0].input_tokens();
    let output_tokens = "hi there".chars().count() as i64;
    let total_tokens = input_tokens + output_tokens;

    assert_eq!(result.session.usage.total_tokens, Some(total_tokens));
    assert_eq!(result.session.usage.input_tokens, Some(input_tokens));
    assert_eq!(result.session.usage.output_tokens, Some(output_tokens));
    assert!(result.events.iter().any(
        |event| matches!(event, AgentEvent::Usage(usage) if usage.usage.total_tokens == Some(total_tokens))
    ));
    assert!(result
        .events
        .iter()
        .any(|event| matches!(event, AgentEvent::MessageUsage { .. })));
    let assistant = result
        .conversation()
        .messages()
        .iter()
        .find(|message| message.role == Role::Assistant)
        .expect("assistant response");
    assert_eq!(
        assistant
            .metadata
            .usage
            .as_ref()
            .and_then(|usage| usage.total_tokens),
        Some(total_tokens)
    );

    api.on("stream then fail")
        .reply("partial response")
        .server_error("boom");
    let result = pipeline.run(["stream then fail"]).await?;
    let stream_total =
        api.calls().last().unwrap().input_tokens() + "partial response".chars().count() as i64;
    assert_eq!(result.session.usage.total_tokens, Some(stream_total));
    assert!(result.events.iter().any(
        |event| matches!(event, AgentEvent::Usage(usage) if usage.usage.total_tokens == Some(stream_total))
    ));
    assert!(result
        .events
        .iter()
        .any(|event| matches!(event, AgentEvent::MessageUsage { .. })));
    result.assert_message(-2, Agent, "partial response");
    assert!(StateMachineServices::retryable_prompt_error(result.conversation()).is_none());
    let error = result
        .conversation()
        .messages()
        .iter()
        .find(|message| message.error_kind().is_some())
        .expect("persisted stream error");
    assert!(error.metadata.usage.is_none());

    api.on("fail immediately").server_error("immediate boom");
    let result = pipeline.run(["fail immediately"]).await?;
    result.assert_message(-1, Error, "immediate boom");
    let error = result
        .conversation()
        .messages()
        .iter()
        .find(|message| message.error_kind() == Some(MessageErrorKind::Other))
        .expect("persisted provider error");
    assert!(error.is_user_visible());
    assert!(!error.is_agent_visible());

    Ok(())
}

#[tokio::test]
async fn requested_model_is_recorded_without_resolved_model() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("hello").reply("hi there");

    let result = pipeline.run(["hello"]).await?;
    let requested_model = &result.session.model_config.as_ref().unwrap().model_name;
    let inference = result
        .conversation()
        .messages()
        .iter()
        .find(|message| message.role == Role::Assistant)
        .and_then(|message| message.metadata.inference.as_ref())
        .expect("assistant inference metadata");

    assert_eq!(&inference.requested_model, requested_model);
    assert_eq!(inference.resolved_model, None);
    Ok(())
}
