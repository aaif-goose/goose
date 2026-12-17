//! Every test points GOOSE_PATH_ROOT at an empty folder, so prompt overrides in the
//! developer's own goose config cannot change what the tests see.

use goose::agents::PromptManager;
use goose::prompt_template::render_template;
use serde_json::json;
use test_case::test_case;

const ACME_IDENTITY: &str = "You are Acme Assistant, created by Acme Corp.";

#[test_case("system.md"; "main agent")]
#[test_case("subagent_system.md"; "subagent")]
#[test_case("tiny_model_system.md"; "small local model")]
fn distribution_identity_replaces_goose_in_prompt(template: &str) {
    let root = tempfile::tempdir().unwrap();
    let _env = env_lock::lock_env([("GOOSE_PATH_ROOT", root.path().to_str())]);
    let context = json!({ "self_identify_text": ACME_IDENTITY });

    let prompt = render_template(template, &context).unwrap();

    assert!(prompt.starts_with(ACME_IDENTITY), "{prompt}");
    assert!(!prompt.to_lowercase().contains("goose"), "{prompt}");
}

#[test]
fn identity_setting_reaches_main_agent_prompt() {
    let root = tempfile::tempdir().unwrap();
    let _env = env_lock::lock_env([
        ("GOOSE_PATH_ROOT", root.path().to_str()),
        ("GOOSE_SELF_IDENTIFY_TEXT", Some(ACME_IDENTITY)),
    ]);

    let prompt = PromptManager::new().builder().build().unwrap();

    assert!(prompt.starts_with(ACME_IDENTITY), "{prompt}");
}

#[test_case("system.md", "You are a general-purpose AI agent called goose, created by AAIF (Agentic AI Foundation)."; "main agent")]
#[test_case("subagent_system.md", "You are a specialized subagent within the goose AI framework, created by AAIF (Agentic AI Foundation)."; "subagent")]
#[test_case("tiny_model_system.md", "You are goose, an autonomous AI agent created by AAIF (Agentic AI Foundation)."; "small local model")]
fn prompt_introduces_goose_by_default(template: &str, introduction: &str) {
    let root = tempfile::tempdir().unwrap();
    let _env = env_lock::lock_env([("GOOSE_PATH_ROOT", root.path().to_str())]);

    let prompt = render_template(template, &json!({})).unwrap();

    assert!(prompt.starts_with(introduction), "{prompt}");
}
