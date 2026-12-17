//! Every test points GOOSE_PATH_ROOT at a folder that does not exist, so prompt
//! overrides in the developer's own goose config cannot change what the tests see.

use oi_kit_local_inference::prompt_template::render_template;
use serde_json::json;

const ACME_IDENTITY: &str = "You are Acme Assistant, created by Acme Corp.";

fn missing_goose_root() -> String {
    std::env::temp_dir()
        .join("goose-self-identify-text-no-config")
        .display()
        .to_string()
}

#[test]
fn distribution_identity_replaces_goose_in_small_model_prompt() {
    let root = missing_goose_root();
    let _env = env_lock::lock_env([("GOOSE_PATH_ROOT", Some(root.as_str()))]);
    let context = json!({ "self_identify_text": ACME_IDENTITY });

    let prompt = render_template("tiny_model_system.md", &context).unwrap();

    assert!(prompt.starts_with(ACME_IDENTITY), "{prompt}");
    assert!(!prompt.to_lowercase().contains("goose"), "{prompt}");
}

#[test]
fn small_model_prompt_introduces_goose_by_default() {
    let root = missing_goose_root();
    let _env = env_lock::lock_env([("GOOSE_PATH_ROOT", Some(root.as_str()))]);

    let prompt = render_template("tiny_model_system.md", &json!({})).unwrap();

    assert!(
        prompt.starts_with(
            "You are goose, an autonomous AI agent created by AAIF (Agentic AI Foundation)."
        ),
        "{prompt}"
    );
}
