use oi_kit_provider_types::canonical::load_cached_catalog;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::formats::google::create_request;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_provider_types::thinking::ThinkingEffort;
use serde_json::{json, Value};

const CATALOG: &str = r#"{"google":{"models":{
    "gemini-helium":{"name":"Gemini Helium","reasoning":true,"tool_call":true,
        "reasoning_options":[{"type":"effort","values":["minimal","low","medium","high","xhigh"]}],
        "limit":{"context":1048576,"output":65536}},
    "gemini-2.5-pro":{"name":"Gemini 2.5 Pro","reasoning":true,"tool_call":true,
        "reasoning_options":[{"type":"budget_tokens","min":128,"max":32768}],
        "limit":{"context":1048576,"output":65536}}
}}}"#;

fn thinking_config(model: &str, effort: ThinkingEffort) -> Value {
    let config = ModelConfig::new(model).with_thinking_effort(effort);
    let request = create_request(
        &config,
        "system",
        &[Message::user().with_text("Hello")],
        &[],
    )
    .unwrap();
    request["generationConfig"]["thinkingConfig"].clone()
}

#[test]
fn catalog_levels_drive_thinking_for_unversioned_gemini_names() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("models_dev_api.json"), CATALOG).unwrap();
    assert!(load_cached_catalog(dir.path()).unwrap());

    for (effort, level, include_thoughts) in [
        (ThinkingEffort::Off, "minimal", false),
        (ThinkingEffort::Low, "low", true),
        (ThinkingEffort::Medium, "medium", true),
        (ThinkingEffort::High, "high", true),
        (ThinkingEffort::Max, "xhigh", true),
    ] {
        assert_eq!(
            thinking_config("gemini-helium", effort),
            json!({"thinkingLevel": level, "includeThoughts": include_thoughts}),
            "{effort:?}"
        );
    }

    assert_eq!(
        thinking_config("gemini-2.5-pro", ThinkingEffort::High),
        json!({"thinkingBudget": 8192, "includeThoughts": true})
    );
}
