use futures::TryStreamExt;
use oi_kit_provider_types::conversation::message::MessageContentBlock;
use oi_kit_provider_types::formats::openai::response_to_streaming_message;
use oi_kit_provider_types::formats::openai_responses::{
    responses_api_to_message, responses_api_to_streaming_message, ResponsesApiResponse,
};
use rmcp::model::ErrorCode;
use serde_json::json;

#[tokio::test]
async fn streaming_tool_argument_error_uses_finish_reason() -> anyhow::Result<()> {
    let incomplete_arguments = r#"{"command": "echo hi""#;
    let tool_call = json!({
        "choices": [{
            "index": 0,
            "delta": {"tool_calls": [{
                "index": 0,
                "id": "call_1",
                "type": "function",
                "function": {"name": "shell", "arguments": incomplete_arguments}
            }]},
            "finish_reason": null
        }]
    });

    for (finish_reason, reached_limit) in [("tool_calls", false), ("length", true)] {
        let finish =
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": finish_reason}]});
        let lines = [
            format!("data: {tool_call}"),
            format!("data: {finish}"),
            "data: [DONE]".into(),
        ];
        let stream = futures::stream::iter(lines.into_iter().map(Ok));
        let results: Vec<_> = response_to_streaming_message(stream).try_collect().await?;
        let message = results
            .into_iter()
            .find_map(|(message, _)| message)
            .expect("expected a tool request message");

        let [MessageContentBlock::ToolRequest(request)] = message.content.as_slice() else {
            panic!("expected a single tool request");
        };
        let error = request.tool_call.as_ref().expect_err("invalid arguments");
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(message.metadata.output_token_limit_reached, reached_limit);
        assert_eq!(error.message.contains("output token limit"), reached_limit);
        assert_eq!(
            error.message.contains("malformed tool arguments"),
            !reached_limit
        );
    }

    Ok(())
}

#[test]
fn nonstreaming_responses_tool_argument_error_uses_incomplete_reason() -> anyhow::Result<()> {
    for (status, reason, reached_limit) in [
        ("incomplete", Some("max_output_tokens"), true),
        ("incomplete", Some("max_tokens"), true),
        ("incomplete", Some("content_filter"), false),
        ("incomplete", None, false),
        ("completed", Some("max_output_tokens"), false),
    ] {
        let response: ResponsesApiResponse = serde_json::from_value(json!({
            "id": "resp_1",
            "object": "response",
            "status": status,
            "model": "gpt-5",
            "incomplete_details": reason.map(|reason| json!({"reason": reason})),
            "output": [{
                "type": "function_call",
                "call_id": "call_1",
                "name": "shell",
                "arguments": r#"{"command": "echo hi""#,
            }],
        }))?;
        let message = responses_api_to_message(&response)?;
        let [MessageContentBlock::ToolRequest(request)] = message.content.as_slice() else {
            panic!("expected a single tool request");
        };
        assert_eq!(request.id, "call_1");
        let error = request.tool_call.as_ref().expect_err("invalid arguments");
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(error.message.contains("output token limit"), reached_limit);
        assert_eq!(error.message.contains("max_output_tokens"), reached_limit);
        assert_eq!(
            error.message.contains("malformed tool arguments"),
            !reached_limit
        );
        assert_eq!(message.metadata.output_token_limit_reached, reached_limit);
    }
    Ok(())
}

#[tokio::test]
async fn streaming_responses_uses_incomplete_reason_for_tool_argument_errors() -> anyhow::Result<()>
{
    for (reason, reached_limit) in [("max_output_tokens", true), ("content_filter", false)] {
        let event = json!({
            "type": "response.incomplete",
            "sequence_number": 1,
            "response": {
                "id": "resp_1",
                "object": "response",
                "status": "incomplete",
                "model": "gpt-5",
                "incomplete_details": {"reason": reason},
                "output": [
                    {"type": "function_call", "status": "completed", "call_id": "call_ok",
                     "name": "lookup", "arguments": r#"{"key":"value"}"#},
                    {"type": "function_call", "status": "completed", "call_id": "call_bad",
                     "name": "lookup", "arguments": r#"{"key":"value""#},
                    {"type": "function_call", "status": "in_progress", "call_id": "call_partial",
                     "name": "lookup", "arguments": r#"{"key":"val"#},
                ],
            },
        });
        let stream = futures::stream::iter([Ok(format!("data: {event}"))]);
        let results: Vec<_> = responses_api_to_streaming_message(stream)
            .try_collect()
            .await?;
        let message = results
            .into_iter()
            .find_map(|(message, _)| message)
            .expect("expected tool requests");
        let [MessageContentBlock::ToolRequest(valid), MessageContentBlock::ToolRequest(invalid)] =
            message.content.as_slice()
        else {
            panic!("expected the two finished tool requests");
        };
        assert_eq!(valid.id, "call_ok");
        assert!(valid.tool_call.is_ok());
        assert_eq!(invalid.id, "call_bad");
        let error = invalid.tool_call.as_ref().expect_err("invalid arguments");
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(error.message.contains("max_output_tokens"), reached_limit);
        assert_eq!(
            error.message.contains("malformed tool arguments"),
            !reached_limit
        );
        assert_eq!(message.metadata.output_token_limit_reached, reached_limit);
    }
    Ok(())
}
