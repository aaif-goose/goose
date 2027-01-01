use std::io::Write;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use rmcp::model::{CallToolRequestParams, ElicitationAction, ErrorData};
use serde_json::{json, Value};
use test_case::test_case;

use super::calculator_extension::{
    delayed_value, value, ADD, ADD_WITH_AUDIENCE, APP_ONLY, DIVIDE, REQUEST_VALUE,
};
use super::dummy_api::DummyApi;
use super::pipeline::MessageKind::{Agent, Confirmation, Error, ToolCall, ToolResponse};
use super::pipeline::TestPipeline;
use super::pipeline::MAX_TURNS;
use super::test_pipeline;
use crate::agents::tool_execution::DECLINED_RESPONSE;
use crate::agents::AgentEvent;
use crate::config::permission::PermissionLevel;
use crate::config::GooseMode;
use crate::conversation::message::{Message, MessageContent};
use crate::permission::Permission;
use oi_kit_agent::max_turns::MAX_TURNS_MESSAGE;

async fn pipeline_with_gated_add() -> Result<(TestPipeline, Arc<DummyApi>)> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_goose_mode(GooseMode::Approve).await;
    pipeline.set_permission(ADD, PermissionLevel::AlwaysAllow);
    api.on("add four and two").calls([
        ("free", ADD, value(4)),
        ("gated", ADD_WITH_AUDIENCE, value(2)),
    ]);
    Ok((pipeline, api))
}

#[tokio::test]
async fn no_inference_while_a_tool_confirmation_is_open() -> Result<()> {
    let (pipeline, api) = pipeline_with_gated_add().await?;

    let awaiting_confirmation = pipeline.run(["add four and two"]).await?;
    assert_eq!(api.call_count(), 1);
    assert_eq!(pipeline.calculator_total(), 0);
    awaiting_confirmation.assert_message(-1, Confirmation, "");

    api.on("result: 6").reply("added");
    pipeline.confirm("gated", Permission::AllowOnce).await?;
    let result = pipeline.resume().await?;
    result.assert_message(-1, Agent, "added");
    assert_eq!(pipeline.calculator_total(), 6);
    assert_eq!(api.call_count(), 2);
    assert!(api.calls().last().unwrap().answers_every_tool_call_next());
    Ok(())
}

#[tokio::test]
async fn steer_waits_for_an_open_tool_confirmation() -> Result<()> {
    let (pipeline, api) = pipeline_with_gated_add().await?;
    pipeline
        .steer(Message::user().with_text("then say done"))
        .await;

    let awaiting_confirmation = pipeline.run(["add four and two"]).await?;
    assert_eq!(api.call_count(), 1);
    assert!(pipeline.has_pending_steers().await);
    assert!(!awaiting_confirmation
        .conversation()
        .messages()
        .iter()
        .any(|message| message.as_concat_text() == "then say done"));

    api.on("then say done").reply("done");
    pipeline.confirm("gated", Permission::AllowOnce).await?;
    let result = pipeline.resume().await?;
    result.assert_message(-1, Agent, "done");
    assert_eq!(pipeline.calculator_total(), 6);
    assert!(!pipeline.has_pending_steers().await);
    let messages = result.conversation().messages();
    let steer = messages
        .iter()
        .position(|message| message.as_concat_text() == "then say done")
        .expect("steer was persisted");
    let gated_answer = messages
        .iter()
        .position(|message| message.get_tool_response_ids().contains("gated"))
        .expect("gated call was answered");
    assert!(gated_answer < steer);
    assert!(api.calls().last().unwrap().answers_every_tool_call_next());
    Ok(())
}

#[tokio::test]
async fn max_turns_waits_for_an_open_tool_confirmation() -> Result<()> {
    let (pipeline, api) = pipeline_with_gated_add().await?;
    let pipeline = pipeline.with_max_turns(1);

    let awaiting_confirmation = pipeline.run(["add four and two"]).await?;
    assert_eq!(pipeline.calculator_total(), 0);
    awaiting_confirmation.assert_message(-1, Confirmation, "");

    pipeline.confirm("gated", Permission::AllowOnce).await?;
    let result = pipeline.resume().await?;
    result.assert_message(-1, Error, MAX_TURNS_MESSAGE);
    assert_eq!(pipeline.calculator_total(), 6);
    assert_eq!(api.call_count(), 1);
    Ok(())
}

#[tokio::test]
async fn steer_waits_for_calls_answered_by_different_operations() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let arguments = value(1).as_object().unwrap().clone();
    pipeline
        .seed([
            Message::user().with_text("do two things"),
            Message::assistant()
                .with_tool_request(
                    "valid",
                    Ok(CallToolRequestParams::new(ADD).with_arguments(arguments)),
                )
                .with_tool_request(
                    "malformed",
                    Err(ErrorData::invalid_params("bad json", None)),
                ),
        ])
        .await?;
    pipeline
        .steer(Message::user().with_text("then say done"))
        .await;
    api.on("then say done").reply("done");

    let result = pipeline.resume().await?;

    result.assert_message(-1, Agent, "done");
    let messages = result.conversation().messages();
    let answer = |id: &str| {
        messages
            .iter()
            .position(|message| message.get_tool_response_ids().contains(id))
            .unwrap_or_else(|| panic!("{id} was answered"))
    };
    let steer = messages
        .iter()
        .position(|message| message.as_concat_text() == "then say done")
        .expect("steer was persisted");
    assert!(answer("valid") < steer);
    assert!(answer("malformed") < steer);
    assert!(api.calls().last().unwrap().answers_every_tool_call_next());
    Ok(())
}

#[tokio::test]
async fn basic_tool_calling() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("add one").call(ADD, value(1));
    api.on("result: 1").reply("The total is 1");
    api.on("add a numeric string")
        .call(ADD, json!({ "value": "4" }));
    api.on("result: 5").reply("The total is 5");
    api.on("hello").reply("hi there!");

    let result = pipeline
        .run(["add one", "add a numeric string", "hello"])
        .await?;

    result.assert_message(2, ToolResponse, "");
    result.assert_message(3, Agent, "The total is 1");
    result.assert_message(6, ToolResponse, "result: 5");
    result.assert_message(7, Agent, "The total is 5");
    result.assert_message(-1, Agent, "hi there!");
    assert_eq!(api.call_count(), 5);
    Ok(())
}

#[tokio::test]
async fn configured_tools_remain_eager_with_deferral() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline
        .with_deferred_tools()
        .with_always_load_tools(vec![ADD.to_string(), APP_ONLY.to_string()]);
    api.on("add one").call(ADD, value(1));
    api.on("result: 1").reply("done");
    pipeline.run(["add one"]).await?;
    let calls = api.calls();
    assert!(calls[0].advertises_tool(ADD));
    assert!(!calls[0].advertises_tool(DIVIDE));
    assert!(!calls[0].advertises_tool(APP_ONLY));
    assert!(!calls[0].system_contains(&format!("{ADD},")));
    assert!(calls[0].system_contains(DIVIDE));
    Ok(())
}

#[tokio::test]
async fn wrapper_deferral_hides_tools_behind_call_tool() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    api.on("add one").call(
        "call_tool",
        json!({"tool": ADD, "arguments_json": r#"{"value":1}"#}),
    );
    api.on("result: 1").reply("one");

    let result = pipeline.run(["add one"]).await?;

    let calls = api.calls();
    assert!(calls[0].advertises_tool("call_tool"));
    assert!(calls[0].advertises_tool("enable_tools"));
    assert!(!calls[0].advertises_tool(ADD));
    assert!(!calls[0].advertises_tool(DIVIDE));
    assert!(calls[0].system_contains("MCP tools available through call_tool"));
    assert!(calls[0].system_contains(ADD));
    assert!(!calls[0].advertises_tool(APP_ONLY));
    assert_eq!(pipeline.calculator_total(), 1);
    result.assert_message(-2, ToolResponse, "result: 1");
    result.assert_message(-1, Agent, "one");
    let conversation = result.conversation();
    assert!(conversation.messages().iter().any(|message| {
        message.content.iter().any(|content| {
            content
                .as_tool_request()
                .and_then(|request| request.tool_call.as_ref().ok())
                .is_some_and(|call| call.name.as_ref() == ADD)
        })
    }));
    Ok(())
}

#[tokio::test]
async fn wrapper_keeps_always_load_tools_eager() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline
        .with_wrapper_deferral()
        .with_always_load_tools(vec![ADD.to_string()]);
    api.on("add one").call(ADD, value(1));
    api.on("result: 1").reply("done");

    pipeline.run(["add one"]).await?;

    let calls = api.calls();
    assert!(calls[0].advertises_tool(ADD));
    assert!(calls[0].advertises_tool("call_tool"));
    assert!(calls[0].advertises_tool("enable_tools"));
    assert!(!calls[0].advertises_tool(DIVIDE));
    assert!(!calls[0].system_contains(&format!("{ADD},")));
    assert!(calls[0].system_contains(DIVIDE));
    Ok(())
}

#[tokio::test]
async fn wrapper_call_is_approved_under_the_real_tool_name() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline
        .with_wrapper_deferral()
        .with_goose_mode(GooseMode::Approve)
        .await;
    api.on("add one").calls([(
        "wrapper",
        "call_tool",
        json!({"tool": ADD, "arguments_json": r#"{"value":1}"#}),
    )]);

    let awaiting_confirmation = pipeline.run(["add one"]).await?;

    assert_eq!(pipeline.calculator_total(), 0);
    awaiting_confirmation.assert_message(-1, Confirmation, ADD);
    api.on("result: 1").reply("approved");
    pipeline.confirm("wrapper", Permission::AllowOnce).await?;
    let result = pipeline.resume().await?;
    result.assert_message(-2, ToolResponse, "result: 1");
    result.assert_message(-1, Agent, "approved");
    assert_eq!(pipeline.calculator_total(), 1);
    Ok(())
}

#[tokio::test]
async fn wrapper_enable_tools_returns_definitions_in_tail() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    api.on("show the schema")
        .call("enable_tools", json!({"tool_names": [ADD]}));
    api.on("definitions only").reply("seen");

    let result = pipeline.run(["show the schema"]).await?;

    let calls = api.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].advertises_tool("enable_tools"));
    assert!(!calls[0].advertises_tool(ADD));
    assert!(calls[1].system_contains("MCP tools available through call_tool"));
    result.assert_message(-1, Agent, "seen");
    let definitions = result
        .conversation()
        .messages()
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|content| content.as_tool_response())
        .filter_map(|response| response.tool_result.as_ref().ok())
        .filter_map(|result| result.structured_content.as_ref())
        .find(|content| content["tools"].is_array())
        .expect("enable_tools returned definitions");
    assert_eq!(definitions["tools"][0]["name"], ADD);
    assert!(definitions["tools"][0]["parameters"].is_object());
    assert!(calls[1].input_contains("Add a value to the running total"));
    assert!(calls[1].input_contains("\"parameters\""));
    Ok(())
}

#[tokio::test]
async fn wrapper_enable_tools_rejects_unknown_and_app_only_tools() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    api.on("show unknown").call(
        "enable_tools",
        json!({"tool_names": ["calculator__missing"]}),
    );
    api.on("no such tool").reply("noted");
    let result = pipeline.run(["show unknown"]).await?;
    result.assert_message(-2, ToolResponse, "Unknown MCP tool: calculator__missing");

    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    api.on("show app only")
        .call("enable_tools", json!({"tool_names": [APP_ONLY]}));
    api.on("not model visible").reply("noted");
    let result = pipeline.run(["show app only"]).await?;
    result.assert_message(-2, ToolResponse, &format!("Unknown MCP tool: {APP_ONLY}"));
    Ok(())
}

#[tokio::test]
async fn wrapper_recovers_leaked_mistral_tool_call_text() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    api.on("add one")
        .reply(format!("[TOOL_CALLS]{ADD}[ARGS]{{\"value\":1}}"));
    api.on("result: 1").reply("one");

    let result = pipeline.run(["add one"]).await?;

    assert_eq!(pipeline.calculator_total(), 1);
    result.assert_message(-2, ToolResponse, "result: 1");
    result.assert_message(-1, Agent, "one");
    assert!(result
        .conversation()
        .messages()
        .iter()
        .all(|message| !message.as_concat_text().contains("[TOOL_CALLS]")));
    Ok(())
}

#[tokio::test]
async fn wrapper_recovers_leaked_tool_call_text_split_across_streamed_chunks() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    api.on("add one")
        .reply(format!("go [TOOL_CALLS]{ADD}[ARGS]{{\"value\" : 1}}"));
    api.on("result: 1").reply("one");

    let result = pipeline.run(["add one"]).await?;

    assert_eq!(pipeline.calculator_total(), 1);
    result.assert_message(-2, ToolResponse, "result: 1");
    result.assert_message(-1, Agent, "one");
    assert!(result
        .conversation()
        .messages()
        .iter()
        .all(|message| !message.as_concat_text().contains("[TOOL_CALLS]")));
    assert!(result.events.iter().any(|event| match event {
        AgentEvent::Message(message) => message.content.iter().any(|content| {
            content
                .as_tool_request()
                .and_then(|request| request.tool_call.as_ref().ok())
                .is_some_and(|call| call.name.as_ref() == ADD)
        }),
        _ => false,
    }));
    Ok(())
}

#[tokio::test]
async fn wrapper_coalesces_split_text_before_recovering_multiple_calls() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    api.on("add both").reply(format!(
        "[TOOL_CALLS]{ADD}[ARGS]{{  \"value\":1}}[TOOL_CALLS]{ADD}[ARGS]{{\"value\":2}}"
    ));
    api.on("result: 3").reply("three");

    let result = pipeline.run(["add both"]).await?;

    assert_eq!(pipeline.calculator_total(), 3);
    result.assert_message(-2, ToolResponse, "result: 3");
    result.assert_message(-1, Agent, "three");
    Ok(())
}

#[tokio::test]
async fn wrapper_quoted_tool_call_examples_stay_text() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    let quoted = format!(
        "Example:\n```\n[TOOL_CALLS]{ADD}[ARGS]{{\"value\":1}}\n```\ninline `[TOOL_CALLS]{ADD}[ARGS]{{\"value\":1}}` and\n> [TOOL_CALLS]{ADD}[ARGS]{{\"value\":1}}"
    );
    api.on("show an example").reply(quoted.clone());
    api.on("result: 1").reply("unexpected");

    let result = pipeline.run(["show an example"]).await?;

    assert_eq!(pipeline.calculator_total(), 0);
    assert_eq!(api.call_count(), 1);
    assert!(result.conversation().messages().iter().any(|message| {
        message.as_concat_text().contains("[TOOL_CALLS]")
            && message.as_concat_text().contains("```")
    }));
    Ok(())
}

#[tokio::test]
async fn wrapper_fenced_example_split_across_chunks_stays_text() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    // The double space after the opening fence splits the reply so the fence
    // opens in one chunk and the marker arrives in the next.
    let quoted = format!("Example:\n```bash  [TOOL_CALLS]{ADD}[ARGS]{{\"value\":1}}\n```");
    api.on("show a fenced example").reply(quoted);
    api.on("result: 1").reply("unexpected");

    let result = pipeline.run(["show a fenced example"]).await?;

    assert_eq!(pipeline.calculator_total(), 0);
    assert_eq!(api.call_count(), 1);
    assert!(result.conversation().messages().iter().any(|message| {
        message.as_concat_text().contains("[TOOL_CALLS]")
            && message.as_concat_text().contains("```")
    }));
    Ok(())
}

#[tokio::test]
async fn wrapper_recovers_calls_split_across_chunks_with_trailing_fragment() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    // The double space inside the second call's arguments splits the reply so
    // the first call completes in one chunk and the second spans into the next.
    api.on("add both in chunks").reply(format!(
        "[TOOL_CALLS]{ADD}[ARGS]{{\"value\":1}}[TOOL_CALLS]{ADD}[ARGS]{{  \"value\":2}}"
    ));
    api.on("result: 3").reply("three");

    let result = pipeline.run(["add both in chunks"]).await?;

    assert_eq!(pipeline.calculator_total(), 3);
    assert_eq!(api.call_count(), 2);
    assert!(result
        .conversation()
        .messages()
        .iter()
        .all(|message| !message.as_concat_text().contains("[TOOL_CALLS]")));
    result.assert_message(-2, ToolResponse, "result: 3");
    result.assert_message(-1, Agent, "three");
    Ok(())
}

#[tokio::test]
async fn wrapper_recovers_calls_with_backticks_in_json_arguments() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_wrapper_deferral();
    // Each call's JSON arguments contain a triple-backtick run. Without masking
    // protocol frames before quote detection, the backticks pair across the two
    // frames and the second marker is misclassified as quoted Markdown.
    api.on("add with backticks in args").reply(format!(
        "[TOOL_CALLS]{ADD}[ARGS]{{\"value\":1,\"note\":\"```\"}}[TOOL_CALLS]{ADD}[ARGS]{{\"value\":2,\"note\":\"```\"}}"
    ));
    api.on("result: 3").reply("three");

    let result = pipeline.run(["add with backticks in args"]).await?;

    assert_eq!(pipeline.calculator_total(), 3);
    assert_eq!(api.call_count(), 2);
    assert!(result
        .conversation()
        .messages()
        .iter()
        .all(|message| !message.as_concat_text().contains("[TOOL_CALLS]")));
    result.assert_message(-2, ToolResponse, "result: 3");
    result.assert_message(-1, Agent, "three");
    Ok(())
}

#[tokio::test]
async fn deferred_tools_follow_the_conversation_lifecycle() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_deferred_tools();
    api.on("add one")
        .call("enable_tools", json!({"tool_names": [ADD]}))
        .times(1);
    api.on(r#""enabled":["calculator__add"]"#)
        .call(ADD, value(1));
    api.on("result: 1").reply("one");
    let result = pipeline.run(["add one"]).await?;
    assert!(!api.calls()[0].advertises_tool(ADD));
    assert!(api.calls()[0].system_contains(ADD));
    result.assert_message(-1, Agent, "one");

    let pipeline = pipeline.reconstruct().await?;
    api.on("Please summarize the conversation history")
        .reply("summary");
    pipeline.run(["/compact"]).await?;
    api.on("add two").call(ADD, value(2));
    api.on("result: 3").reply("three");
    pipeline
        .run(["add two"])
        .await?
        .assert_message(-1, Agent, "three");
    assert!(!api.calls().last().unwrap().input_contains(r#""enabled""#));

    pipeline.run(["/clear"]).await?;
    api.on("add again").unadvertised_call(ADD, value(1));
    api.on("not available").reply("enable it again");
    pipeline
        .run(["add again"])
        .await?
        .assert_message(-2, ToolResponse, "not available");
    Ok(())
}

#[tokio::test]
async fn provider_turn_executes_only_advertised_registered_tools() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("try the app-only tool")
        .unadvertised_call(APP_ONLY, value(10));
    api.on("not available").reply("app-only blocked");

    let result = pipeline.run(["try the app-only tool"]).await?;

    assert!(!api.calls()[0].advertises_tool(APP_ONLY));
    result.assert_message(-2, ToolResponse, "not available");
    result.assert_message(-1, Agent, "app-only blocked");
    assert_eq!(pipeline.calculator_total(), 0);

    api.on("use an advertised tool").call(ADD, value(1));
    api.on("result: 1").reply("advertised tool ran");

    let result = pipeline.run(["use an advertised tool"]).await?;

    result.assert_message(-2, ToolResponse, "result: 1");
    result.assert_message(-1, Agent, "advertised tool ran");
    assert_eq!(pipeline.calculator_total(), 1);

    Ok(())
}

#[tokio::test]
async fn provider_turn_canonicalizes_only_advertised_mangled_tool_names() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("use a mangled advertised tool")
        .unadvertised_call("calculator.add", value(1));
    api.on("result: 1").reply("mangled tool ran");

    let result = pipeline.run(["use a mangled advertised tool"]).await?;

    result.assert_message(-3, ToolCall, ADD);
    result.assert_message(-2, ToolResponse, "result: 1");
    result.assert_message(-1, Agent, "mangled tool ran");
    assert_eq!(pipeline.calculator_total(), 1);

    api.on("try a mangled app-only tool")
        .unadvertised_call("calculator.app_only", value(10));
    api.on("not available").reply("mangled app-only blocked");

    let result = pipeline.run(["try a mangled app-only tool"]).await?;

    result.assert_message(-2, ToolResponse, "not available");
    result.assert_message(-1, Agent, "mangled app-only blocked");
    assert_eq!(pipeline.calculator_total(), 1);

    Ok(())
}

#[tokio::test]
async fn toolshim_provider_turn_executes_advertised_tools() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let model_config = oi_kit_providers::model::ModelConfig::new("gpt-6.1-sol")
        .with_canonical_limits("openai")
        .with_toolshim(true);
    let pipeline = pipeline.with_model_config(model_config).await;
    api.on("use an advertised tool through toolshim")
        .unadvertised_call(ADD, value(2));
    api.on("result: 2").reply("toolshim tool ran");

    let result = pipeline
        .run(["use an advertised tool through toolshim"])
        .await?;

    result.assert_message(-2, ToolResponse, "result: 2");
    result.assert_message(-1, Agent, "toolshim tool ran");
    assert_eq!(pipeline.calculator_total(), 2);

    Ok(())
}

#[tokio::test]
async fn recover_from_faulty_call() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("make a broken tool call")
        .malformed_tool_call(ADD, "");
    api.on("missing field").reply("The calculation failed");
    api.on("divide by zero").call(DIVIDE, value(0));
    api.on("calculator operation failed")
        .reply("The calculator failed");
    api.on("add after the failures").call(ADD, value(1));
    api.on("result: 1").reply("still here");

    let result = pipeline
        .run([
            "make a broken tool call",
            "divide by zero",
            "add after the failures",
        ])
        .await?;

    result.assert_message(2, ToolResponse, "missing field");
    result.assert_message(6, ToolResponse, "calculator operation failed");
    result.assert_message(10, ToolResponse, "result: 1");
    result.assert_message(-1, Agent, "still here");
    assert_eq!(pipeline.calculator_total(), 1);
    Ok(())
}

#[tokio::test]
async fn recover_from_missing_tool() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("try the missing tool")
        .unadvertised_call("missing__tool", json!({}));
    api.on("Available tools").call(ADD, value(2));
    api.on("result: 2").reply("recovered");

    let result = pipeline.run(["try the missing tool"]).await?;
    assert_eq!(api.call_count(), 3);

    result.assert_message(
        2,
        ToolResponse,
        "Tool 'missing__tool' was not available in this request",
    );
    assert!(api.calls()[1].input_contains(ADD));
    result.assert_message(3, ToolCall, ADD);
    result.assert_message(4, ToolResponse, "result: 2");
    result.assert_message(-1, Agent, "recovered");
    assert_eq!(pipeline.calculator_total(), 2);

    let (pipeline, api) = test_pipeline().await?;
    let model_config = oi_kit_providers::model::ModelConfig::new("gpt-6.1-sol")
        .with_canonical_limits("openai")
        .with_toolshim(true);
    let pipeline = pipeline.with_model_config(model_config).await;
    api.on("try the missing tool in toolshim")
        .unadvertised_call("missing__tool", json!({}));
    api.on("Available tools").reply("recovered with toolshim");

    let result = pipeline.run(["try the missing tool in toolshim"]).await?;
    assert!(api.calls()[1].input_contains(ADD));
    result.assert_message(-1, Agent, "recovered with toolshim");

    Ok(())
}

#[cfg(feature = "code-mode")]
#[tokio::test]
async fn code_mode_rejects_direct_calls_to_hidden_tools() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    pipeline.add_extension("code_execution").await?;
    api.on("add directly").unadvertised_call(ADD, value(1));
    api.on("not available").reply("understood");

    let result = pipeline.run(["add directly"]).await?;

    assert!(!api.calls()[0].advertises_tool(ADD));
    result.assert_message(
        -2,
        ToolResponse,
        &format!("Tool '{ADD}' was not available in this request."),
    );
    result.assert_message(-1, Agent, "understood");
    assert_eq!(pipeline.calculator_total(), 0);
    Ok(())
}

#[tokio::test]
async fn malformed_tool_calls_recover_and_remain_bounded() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("do it").malformed_tool_call(ADD, r#"{"value":"#);
    api.on("could not be parsed").reply("let me fix that");

    let result = pipeline.run(["do it"]).await?;
    result.assert_message(2, ToolResponse, "could not be parsed");
    assert_eq!(api.call_count(), 2);
    result.assert_message(-1, Agent, "let me fix that");

    api.on("repeat malformed forever")
        .malformed_tool_call(ADD, r#"{"value":"#);
    let calls_before = api.call_count();
    let result = pipeline.run(["repeat malformed forever"]).await?;

    assert_eq!(api.call_count() - calls_before, MAX_TURNS as usize);
    result.assert_message(-1, Error, MAX_TURNS_MESSAGE);

    Ok(())
}

#[tokio::test]
async fn multiple_tool_calls_are_paired_and_executed_once() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    pipeline.synchronize_calculator(2);
    api.on("run several calculations").calls([
        ("first", ADD, delayed_value(1, 50)),
        ("duplicate", ADD, value(2)),
        ("duplicate", ADD, value(100)),
    ]);
    api.on("result: 3").reply("done");

    let result = pipeline.run(["run several calculations"]).await?;

    result.assert_message(1, ToolCall, ADD);
    result.assert_message(2, ToolCall, ADD);
    result.assert_message(3, ToolResponse, "result: 2");
    result.assert_message(4, ToolResponse, "result: 3");
    result.assert_message(-1, Agent, "done");
    assert_eq!(pipeline.calculator_total(), 3);

    let conversation = result.session.conversation.unwrap_or_default();
    let mut request_ids = conversation
        .messages()
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|content| match content {
            MessageContent::ToolRequest(request) => Some(request.id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut response_ids = conversation
        .messages()
        .iter()
        .flat_map(Message::get_tool_response_ids)
        .collect::<Vec<_>>();
    request_ids.sort();
    response_ids.sort();
    assert_eq!(request_ids, ["duplicate", "first"]);
    assert_eq!(response_ids, request_ids);

    Ok(())
}

#[tokio::test]
async fn approvals_and_per_tool_permissions() -> Result<()> {
    let (capture, _guard) = TraceCapture::start();
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_goose_mode(GooseMode::Approve).await;

    pipeline.synchronize_calculator(2);
    api.on("add one and two")
        .calls([("first", ADD, value(1)), ("second", ADD, value(2))]);
    api.on("result: 3").reply("both approved");

    let awaiting_confirmation = pipeline.run(["add one and two"]).await?;
    assert_eq!(pipeline.calculator_total(), 0);
    awaiting_confirmation.assert_message(1, ToolCall, ADD);
    awaiting_confirmation.assert_message(2, ToolCall, ADD);

    pipeline.confirm("second", Permission::AllowOnce).await?;
    pipeline.confirm("first", Permission::AllowOnce).await?;
    let result = pipeline.resume().await?;
    result.assert_message(-1, Agent, "both approved");
    assert_eq!(pipeline.calculator_total(), 3);

    api.on("deny this addition")
        .calls([("denied", ADD, value(10))]);
    api.on(DECLINED_RESPONSE).reply("I will not retry it");
    pipeline.run(["deny this addition"]).await?;
    pipeline.confirm("denied", Permission::DenyOnce).await?;
    let result = pipeline.resume().await?;
    result.assert_message(-2, ToolResponse, "DO NOT attempt to call this tool again");
    result.assert_message(-1, Agent, "I will not retry it");
    assert_eq!(pipeline.calculator_total(), 3);

    api.on("always deny division")
        .calls([("always-denied", DIVIDE, value(2))]);
    pipeline.run(["always deny division"]).await?;
    pipeline
        .confirm("always-denied", Permission::AlwaysDeny)
        .await?;
    api.on(DECLINED_RESPONSE).reply("division denied forever");
    let result = pipeline.resume().await?;
    result.assert_message(-1, Agent, "division denied forever");

    pipeline.set_permission(ADD, PermissionLevel::AlwaysAllow);
    api.on("apply the saved permissions")
        .calls([("allowed", ADD, value(1)), ("blocked", DIVIDE, value(2))]);
    api.on("result: 4").reply("permissions applied");
    let result = pipeline.run(["apply the saved permissions"]).await?;
    result.assert_message(-3, ToolResponse, DECLINED_RESPONSE);
    result.assert_message(-2, ToolResponse, "result: 4");
    result.assert_message(-1, Agent, "permissions applied");
    assert_eq!(pipeline.calculator_total(), 4);
    assert!(capture.events().is_empty());

    Ok(())
}

#[derive(Clone, Default)]
struct TraceCapture(Arc<Mutex<Vec<u8>>>);

impl Write for TraceCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl TraceCapture {
    fn start() -> (Self, tracing::subscriber::DefaultGuard) {
        let capture = Self::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        (capture, tracing::subscriber::set_default(subscriber))
    }

    fn events(&self) -> Vec<Value> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["fields"].clone())
            .filter(|fields| {
                matches!(
                    fields["security.event_type"].as_str(),
                    Some("approval_request" | "user_decision")
                )
            })
            .collect()
    }
}

#[test_case(Permission::AllowOnce, "ALLOW"; "allow_once")]
#[test_case(Permission::AlwaysAllow, "ALLOW"; "always_allow")]
#[test_case(Permission::DenyOnce, "BLOCK"; "deny_once")]
#[test_case(Permission::AlwaysDeny, "BLOCK"; "always_deny")]
#[test_case(Permission::Cancel, "BLOCK"; "cancel")]
#[tokio::test]
async fn security_inspection_requires_approval_in_auto_mode(
    permission: Permission,
    action: &str,
) -> Result<()> {
    let _env = env_lock::lock_env([("SECURITY_PROMPT_ENABLED_OVERRIDE", Some("true"))]);
    let (capture, _guard) = TraceCapture::start();
    let mut pending = Vec::new();
    // Reuse a tool call ID across sessions, then answer in reverse order.
    for _ in 0..2 {
        let (pipeline, api) = test_pipeline().await?;
        let pipeline = pipeline.with_goose_mode(GooseMode::Auto).await;
        pipeline.add_extension("developer").await?;
        api.on("print a flagged pattern").calls([(
            "flagged",
            "shell",
            json!({ "command": "echo format /dev/sda" }),
        )]);

        let result = pipeline.run(["print a flagged pattern"]).await?;
        result.assert_message(-1, Confirmation, "Security Alert");
        pending.push((pipeline, api));
    }

    let requests = capture.events();
    assert_eq!(requests.len(), 2);
    assert_ne!(
        requests[0]["security.finding_id"],
        requests[1]["security.finding_id"]
    );
    for (index, (pipeline, api)) in pending.into_iter().enumerate().rev() {
        let pipeline = if index == 0 {
            pipeline.reconstruct().await?
        } else {
            pipeline
        };
        let response = if action == "ALLOW" {
            "format /dev/sda"
        } else {
            DECLINED_RESPONSE
        };
        api.on(response).reply("done");
        pipeline.confirm("flagged", permission.clone()).await?;
        let result = pipeline.resume().await?;
        result.assert_message(-2, ToolResponse, response);
        result.assert_message(-1, Agent, "done");

        let expected = match permission {
            Permission::AlwaysAllow => Some(PermissionLevel::AlwaysAllow),
            Permission::AlwaysDeny => Some(PermissionLevel::NeverAllow),
            _ => None,
        };
        assert_eq!(
            pipeline
                .services()
                .await
                .permission_manager
                .get_user_permission("shell"),
            expected
        );
    }

    let events = capture.events();
    assert_eq!(events.len(), 4);
    for (request, decision) in requests.iter().rev().zip(&events[2..]) {
        assert_eq!(request["security.event_type"], "approval_request");
        assert_eq!(request["tool.request_id"], "flagged");
        assert!(request["security.finding_id"].is_string());
        assert_eq!(decision["security.event_type"], "user_decision");
        assert_eq!(
            decision["security.finding_id"],
            request["security.finding_id"]
        );
        assert_eq!(decision["tool.request_id"], "flagged");
        assert_eq!(decision["security.action"], action);
        assert_eq!(decision["user.decision"], format!("{permission:?}"));
        assert_eq!(
            decision["monotonic_counter.goose.prompt_injection_user_decisions"],
            1
        );
    }
    Ok(())
}

#[tokio::test]
async fn execution_recovers_from_timeout_cancellation_and_filtered_output() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;

    api.on("time out").call(ADD, delayed_value(10, 150));
    api.on("calculator operation timed out")
        .reply("recovered from timeout");
    let result = pipeline.run(["time out"]).await?;
    result.assert_message(-2, ToolResponse, "calculator operation timed out");
    result.assert_message(-1, Agent, "recovered from timeout");
    assert_eq!(pipeline.calculator_total(), 0);

    api.on("cancel this").calls([
        ("completed", ADD, value(1)),
        ("cancelled", ADD, delayed_value(10, 500)),
    ]);
    let cancel = tokio_util::sync::CancellationToken::new();
    let run = pipeline.run_with_cancel("cancel this", cancel.clone());
    let cancel_after_result = async {
        pipeline.wait_for_calculator_result().await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(run, cancel_after_result);
    let result = result?;
    result.assert_message(-2, ToolResponse, "result: 1");
    result.assert_message(-1, ToolResponse, "calculator call cancelled");
    assert_eq!(pipeline.calculator_total(), 1);

    api.on("continue after cancellation").call(ADD, value(1));
    api.on("result: 2").reply("continued");
    let result = pipeline.run(["continue after cancellation"]).await?;
    result.assert_message(-2, ToolResponse, "result: 2");
    result.assert_message(-1, Agent, "continued");

    api.on("show the result once")
        .call(ADD_WITH_AUDIENCE, value(1));
    api.on("result: 3").reply("shown once");
    let result = pipeline.run(["show the result once"]).await?;
    result.assert_message(-1, Agent, "shown once");
    let emitted_result_count = result
        .events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Message(message) => Some(message),
            _ => None,
        })
        .flat_map(|message| &message.content)
        .filter_map(MessageContent::as_tool_response)
        .filter_map(|response| response.tool_result.as_ref().ok())
        .flat_map(|result| &result.content)
        .filter_map(|content| content.as_text())
        .filter(|text| text.text == "result: 3")
        .count();
    assert_eq!(emitted_result_count, 1);
    assert_eq!(
        api.calls().last().unwrap().input_occurrences("result: 3"),
        1
    );

    pipeline
        .seed([
            Message::user().with_text("persisted unfinished call"),
            Message::assistant().with_tool_request(
                "unfinished",
                Ok(rmcp::model::CallToolRequestParams::new(ADD)
                    .with_arguments(value(1).as_object().unwrap().clone())),
            ),
        ])
        .await?;
    let pipeline = pipeline.reconstruct().await?;
    let result = pipeline.resume_cancelled().await?;
    result.assert_message(-1, ToolResponse, "interrupted before completing");
    assert_eq!(pipeline.calculator_total(), 0);
    let request_ids = result
        .conversation()
        .messages()
        .iter()
        .flat_map(Message::get_tool_request_ids)
        .collect::<std::collections::BTreeSet<_>>();
    let response_ids = result
        .conversation()
        .messages()
        .iter()
        .flat_map(Message::get_tool_response_ids)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(response_ids, request_ids);

    Ok(())
}

#[tokio::test]
async fn elicitation_accept_decline_and_cancel() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;

    api.on("accept a value").call(REQUEST_VALUE, json!({}));
    api.on("result: 7").reply("accepted");
    let result = pipeline
        .run_with_elicitation("accept a value", ElicitationAction::Accept, value(7))
        .await?;
    result.assert_message(-2, ToolResponse, "result: 7");
    result.assert_message(-1, Agent, "accepted");
    assert_eq!(pipeline.calculator_total(), 7);

    api.on("decline a value").call(REQUEST_VALUE, json!({}));
    api.on("elicitation declined").reply("declined");
    let result = pipeline
        .run_with_elicitation("decline a value", ElicitationAction::Decline, json!({}))
        .await?;
    result.assert_message(-2, ToolResponse, "elicitation declined");
    result.assert_message(-1, Agent, "declined");

    api.on("cancel a value").call(REQUEST_VALUE, json!({}));
    api.on("elicitation cancelled").reply("cancelled");
    let result = pipeline
        .run_with_elicitation("cancel a value", ElicitationAction::Cancel, json!({}))
        .await?;
    result.assert_message(-2, ToolResponse, "elicitation cancelled");
    result.assert_message(-1, Agent, "cancelled");
    assert_eq!(pipeline.calculator_total(), 7);

    Ok(())
}

#[tokio::test]
async fn tool_availability_tracks_extension_removal() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;

    #[cfg(feature = "tree-sitter")]
    {
        api.on("install the extra extension").call(
            crate::agents::platform_extensions::MANAGE_EXTENSIONS_TOOL_NAME_COMPLETE,
            json!({
                "action": "enable",
                "extension_name": "analyze"
            }),
        );
        api.on("installed successfully").reply("extension ready");
        let result = pipeline.run(["install the extra extension"]).await?;
        result.assert_message(-1, Agent, "extension ready");
        assert!(api.calls().last().unwrap().advertises_tool("analyze"));
    }

    api.on("before removing the calculator")
        .reply("calculator present");
    pipeline.run(["before removing the calculator"]).await?;
    assert!(api.calls().last().unwrap().advertises_tool(ADD));

    pipeline.remove_extension("calculator").await?;
    api.on("continue without the calculator")
        .reply("calculator removed");
    let result = pipeline.run(["continue without the calculator"]).await?;
    result.assert_message(-1, Agent, "calculator removed");
    assert!(!api.calls().last().unwrap().advertises_tool(ADD));

    Ok(())
}

#[tokio::test]
async fn stale_orphaned_tool_request_is_not_executed() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("are you there?").reply("fresh start");
    let session_manager = pipeline.session_manager.clone();
    session_manager
        .add_message(
            &pipeline.session_id,
            &Message::user().with_text("old prompt"),
        )
        .await?;
    session_manager
        .add_message(
            &pipeline.session_id,
            &Message::assistant().with_tool_request(
                "orphan_1",
                Ok(rmcp::model::CallToolRequestParams::new("shell")
                    .with_arguments(serde_json::Map::new())),
            ),
        )
        .await?;

    let result = pipeline.run(["are you there?"]).await?;

    assert_eq!(api.call_count(), 1);
    assert!(!api.calls()[0].input_contains("orphan_1"));

    result.assert_message(-1, Agent, "fresh start");
    let conversation = result.session.conversation.unwrap_or_default();
    assert!(conversation.messages().iter().any(|m| {
        m.content
            .iter()
            .any(|c| matches!(c, MessageContent::ToolRequest(request) if request.id == "orphan_1"))
    }));
    assert!(!conversation.messages().iter().any(|m| m.is_tool_response()));

    Ok(())
}

#[tokio::test]
async fn a_pinned_provider_running_its_own_tool_loop_keeps_mcp_servers_out_of_goose() -> Result<()>
{
    let (pipeline, _api) =
        super::pipeline::test_pipeline_with(super::dummy_api::ProviderFeatures {
            manages_own_context: true,
            ..Default::default()
        })
        .await?;
    pipeline
        .session_manager
        .update_enabled_extensions(&pipeline.session_id, |selected| {
            selected.push(crate::agents::extension::ExtensionConfig::stdio(
                "remote",
                "missing-binary",
                "",
                5_u64,
            ))
        })
        .await?;

    let leased = pipeline.leased_extensions().await?;

    assert!(leased.contains(&"calculator".to_string()));
    assert!(!leased.contains(&"remote".to_string()));
    Ok(())
}

#[tokio::test]
async fn platform_and_mcp_operations_answer_the_same_model_batch() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    pipeline.add_extension("todo").await?;
    api.on("use both tool families").calls([
        ("mcp", ADD, value(3)),
        (
            "platform",
            "todo__todo_write",
            json!({"content": "keep the platform boundary"}),
        ),
    ]);
    api.on("keep the platform boundary").reply("both completed");
    let result = pipeline.run(["use both tool families"]).await?;
    result.assert_message(-1, Agent, "both completed");
    assert_eq!(pipeline.calculator_total(), 3);
    assert!(api.calls().last().unwrap().answers_every_tool_call_next());
    let services = pipeline.services().await;
    let lease = services.current_tools(&pipeline.session_id).await?;
    assert!(lease
        .mcp
        .configs()
        .iter()
        .all(|registration| registration.key() != "todo"));
    Ok(())
}

#[tokio::test]
async fn platform_call_keeps_its_advertised_instance_across_approval() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    pipeline.add_extension("todo").await?;
    let pipeline = pipeline.with_goose_mode(GooseMode::Approve).await;
    api.on("remember this").call(
        "todo__todo_write",
        json!({"content": "approved platform task"}),
    );
    pipeline.run(["remember this"]).await?;
    let services = pipeline.services().await;
    services
        .extension_manager
        .disable(&pipeline.session_id, "todo")
        .await?;
    let pipeline = pipeline.reconstruct().await?;
    api.on("approved platform task").reply("remembered");
    let request_id = pipeline
        .session()
        .await?
        .conversation
        .unwrap()
        .messages()
        .iter()
        .flat_map(|message| message.content.iter())
        .find_map(|content| content.as_tool_request().map(|request| request.id.clone()))
        .unwrap();
    pipeline.confirm(&request_id, Permission::AllowOnce).await?;
    let result = pipeline.resume().await?;
    result.assert_message(-1, Agent, "remembered");
    Ok(())
}
