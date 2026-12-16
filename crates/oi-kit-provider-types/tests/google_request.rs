use oi_kit_provider_types::formats::google::create_request;
use oi_kit_provider_types::model::ModelConfig;
use rmcp::{model::Tool, object};
use serde_json::json;

#[test]
fn google_request_groups_function_declarations_in_a_tools_array() -> anyhow::Result<()> {
    let config = ModelConfig::new("gemini-2.5-flash");
    let tools = [
        Tool::new("lookup", "Look up a value", object!({"type": "object"})),
        Tool::new("list", "List values", object!({"type": "object"})),
    ];

    let request = create_request(&config, "system", &[], &tools)?;
    assert_eq!(
        request["tools"],
        json!([{
            "functionDeclarations": [
                {"name": "lookup", "description": "Look up a value"},
                {"name": "list", "description": "List values"}
            ]
        }])
    );

    Ok(())
}

#[test]
fn google_request_omits_tools_when_empty() -> anyhow::Result<()> {
    let config = ModelConfig::new("gemini-2.5-flash");
    let request = create_request(&config, "system", &[], &[])?;

    assert!(request.get("tools").is_none());
    Ok(())
}
