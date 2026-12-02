use oi_kit_local_inference::LocalInferenceProvider;
use oi_kit_provider_types::decision::{DecisionAnswer, DecisionProvider, DecisionRequest};
use serde_json::json;

#[tokio::test]
#[ignore = "requires a local LiquidAI/d1-2B checkpoint and a supported GPU"]
async fn d1_answers_typed_questions() -> anyhow::Result<()> {
    let model =
        std::env::var("GOOSE_LOCAL_DECISION_MODEL").unwrap_or_else(|_| "LiquidAI/d1-2B".into());
    let request: DecisionRequest = serde_json::from_value(json!({
        "model": model,
        "state": {"order": "One red apple, please."},
        "questions": {
            "fruit": {"type":"noul", "instructions":"Did the customer order fruit?"},
            "color": {"type":"choice", "instructions":"Which color did the customer specify?", "criteria":{"red":"red","blue":"blue"}},
            "quantity": {"type":"score", "instructions":"How many apples did the customer order?", "criteria":["None","One","Two"]}
        }
    }))?;
    let response = LocalInferenceProvider::new()?
        .create_decision(&request)
        .await?;
    assert_eq!(response.provider.as_deref(), Some("local"));
    assert_eq!(response.model, model);
    assert!(response.usage.input_tokens.unwrap() > 0);
    assert_eq!(response.usage.output_tokens, Some(0));
    assert!(matches!(response.answers["fruit"], DecisionAnswer::Noul { noul } if noul > 0.5));
    assert!(
        matches!(&response.answers["color"], DecisionAnswer::Choice {choice, probabilities, confidence} if choice == "red" && probabilities[choice] == *confidence)
    );
    assert!(
        matches!(&response.answers["quantity"], DecisionAnswer::Score { score, legend, probabilities, .. } if *score == 1.0 && legend["1"] == "One" && probabilities.len() == 3)
    );
    Ok(())
}
