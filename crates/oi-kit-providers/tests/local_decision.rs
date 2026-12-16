#![cfg(feature = "local-inference")]

use oi_kit_provider_types::decision::{DecisionAnswer, DecisionProvider, DecisionRequest};
use oi_kit_providers::local_inference::LocalInferenceProvider;
use serde_json::json;

static GPU: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
#[ignore = "requires a local LiquidAI/d1-2B checkpoint and a supported GPU"]
async fn d1_answers_typed_questions() -> anyhow::Result<()> {
    let _guard = GPU.lock().await;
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

#[cfg(feature = "local-inference-hf-hub")]
#[tokio::test]
#[ignore = "requires a cached LiquidAI/d1-2B checkpoint and a supported GPU"]
async fn d1_stays_bound_across_provider_instances_until_evicted() -> anyhow::Result<()> {
    use oi_kit_providers::local_inference::{
        evict_model, hf_models::cached_local_model, is_model_loaded,
    };
    use std::{
        fs,
        time::{Duration, Instant},
    };

    let _guard = GPU.lock().await;
    let snapshot = cached_local_model("LiquidAI/d1-2B")
        .await?
        .expect("cached D1 model")
        .model_path;
    let fixture = tempfile::tempdir()?;
    for entry in fs::read_dir(snapshot)? {
        let entry = entry?;
        let source = entry.path().canonicalize()?;
        if source.is_file() {
            let target = fixture.path().join(entry.file_name());
            if fs::hard_link(&source, &target).is_err() {
                fs::copy(source, target)?;
            }
        }
    }
    let model = fixture.path().to_str().unwrap();
    let mut request: DecisionRequest = serde_json::from_value(json!({
        "model": model, "state": "The flag is red.",
        "questions": {"color":{"type":"choice","instructions":"What color is the flag?", "criteria":{"red":"red","blue":"blue"}}}
    }))?;
    let decide = |request: DecisionRequest| async move {
        let start = Instant::now();
        let response = LocalInferenceProvider::new()?
            .create_decision(&request)
            .await?;
        let DecisionAnswer::Choice { choice, .. } = &response.answers["color"] else {
            anyhow::bail!("expected a choice")
        };
        Ok::<_, anyhow::Error>((choice.clone(), start.elapsed()))
    };
    // A cold load must not block chat progress or the local model list.
    let cold_request = decide(request.clone());
    tokio::pin!(cold_request);
    let (color, cold) = tokio::select! {
        result = &mut cold_request => result?,
        _ = tokio::time::sleep(Duration::from_millis(100)) => {
            tokio::time::timeout(Duration::from_secs(1), is_model_loaded("unrelated-chat")).await??;
            cold_request.await?
        }
    };
    assert_eq!(color, "red");
    assert!(is_model_loaded(model).await?);

    // Every fresh D1 bind needs calibration. Hide only the temporary link to prove reuse.
    let calibration = fixture.path().join("calibration.json");
    let hidden = fixture.path().join("hidden-calibration");
    fs::rename(&calibration, &hidden)?;
    request.state = json!("The flag is blue.");
    let (color, warm) = decide(request.clone()).await?;
    assert_eq!(color, "blue");
    assert!(evict_model(model).await?);
    assert!(!is_model_loaded(model).await?);
    assert!(decide(request.clone()).await.is_err());
    assert!(!is_model_loaded(model).await?);
    fs::rename(hidden, calibration)?;
    let (color, rebound) = decide(request).await?;
    assert_eq!(color, "blue");
    assert!(evict_model(model).await?);
    eprintln!("D1 first request {cold:?}, resident request {warm:?}, after eviction {rebound:?}");
    Ok(())
}
