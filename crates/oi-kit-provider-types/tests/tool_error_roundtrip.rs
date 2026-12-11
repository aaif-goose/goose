use oi_kit_provider_types::conversation::message::{ToolRequest, ToolResponse};
use rmcp::model::{ErrorCode, ErrorData};
use serde_json::{json, Value};
use test_case::test_case;

fn assert_error_round_trips(mut record: Value, expected: ErrorData) {
    for _ in 0..3 {
        let request: ToolRequest =
            serde_json::from_value(json!({"id": "call", "toolCall": record})).unwrap();
        let response: ToolResponse =
            serde_json::from_value(json!({"id": "call", "toolResult": record})).unwrap();

        assert_eq!(request.tool_call.as_ref().unwrap_err(), &expected);
        assert_eq!(response.tool_result.as_ref().unwrap_err(), &expected);

        let request = serde_json::to_value(request).unwrap();
        let response = serde_json::to_value(response).unwrap();
        assert_eq!(request["toolCall"], response["toolResult"]);
        record = request["toolCall"].clone();
        assert_eq!(
            record,
            json!({
                "status": "error",
                "error": expected.to_string(),
                "error_data": expected,
            }),
        );
    }
}

#[test_case(None; "without optional data")]
#[test_case(Some(json!({"retry": false, "details": ["tool unavailable"]})); "with nested data")]
#[test_case(Some(Value::Null); "with explicit null data")]
fn structured_tool_errors_take_precedence_and_round_trip(data: Option<Value>) {
    let error = ErrorData::new(ErrorCode(451), "Original error: tool unavailable", data);
    let record = json!({
        "status": "error",
        "error": "-32603: stale compatibility text",
        "error_data": error,
    });
    assert_error_round_trips(record, error);
}

#[test_case("-32002: Tool 'read_file' not found", -32002, "Tool 'read_file' not found"; "mcp error")]
#[test_case("451: tool unavailable", 451, "tool unavailable"; "nonstandard positive error code")]
#[test_case("-32603: -32002: Tool not found", -32603, "-32002: Tool not found"; "previously wrapped error")]
#[test_case("Malformed tool arguments: expected an object", -32603, "Malformed tool arguments: expected an object"; "unformatted error")]
#[test_case("-32602: Invalid arguments({\"retry\":false})", -32602, "Invalid arguments({\"retry\":false})"; "legacy display suffix")]
fn legacy_tool_errors_round_trip_without_new_wrappers(text: &str, code: i32, message: &str) {
    assert_error_round_trips(
        json!({"status": "error", "error": text}),
        ErrorData::new(ErrorCode(code), message.to_owned(), None),
    );
}
