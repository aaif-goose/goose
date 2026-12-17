#![cfg(unix)]

use anyhow::Result;
use goose::config::ExtensionConfig;
use goose::conversation::message::Message;
use goose::providers::get_from_registry;
use oi_kit_providers::model::ModelConfig;
use std::fs;
use std::os::unix::fs::PermissionsExt;

#[tokio::test]
async fn cursor_uses_the_project_extensions_and_resumes_without_replaying_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let command = dir.path().join("custom-cursor");
    fs::write(&command, AGENT)?;
    fs::set_permissions(&command, fs::Permissions::from_mode(0o700))?;
    let _env = env_lock::lock_env([
        ("GOOSE_PATH_ROOT", dir.path().to_str()),
        ("GOOSE_DISABLE_KEYRING", Some("1")),
        ("CURSOR_AGENT_COMMAND", command.to_str()),
    ]);

    let entry = get_from_registry("cursor-agent").await?;
    assert!(entry.inventory_configured());
    assert!(entry.session_bound() && entry.runs_own_tool_loop());
    let discovery = entry.create_with_default_model(vec![]).await?;
    assert_eq!(
        discovery.provider_session_id().as_deref(),
        Some("discovery")
    );
    assert_eq!(
        discovery.fetch_supported_models().await?,
        ["default[]", "composer-2.5[fast=true]"]
    );
    drop(discovery);

    let project = entry
        .create_with_working_dir(vec![], dir.path().into())
        .await?;
    assert_eq!(project.provider_session_id().as_deref(), Some("project"));
    drop(project);

    let extension =
        ExtensionConfig::streamable_http("fixture", "http://localhost:9000/mcp", "", 30_u64);
    let provider = entry
        .create_with_working_dir(vec![extension], dir.path().into())
        .await?;
    let mut messages = vec![];
    for (model, prompt, expected) in [
        ("current", "first", "new:composer-2.5[fast=true]:first"),
        ("auto", "next", "saved:default[]:next"),
        (
            "composer-2.5-fast",
            "last",
            "saved:composer-2.5[fast=true]:last",
        ),
    ] {
        messages.push(Message::user().with_text(prompt));
        let (reply, _) = provider
            .complete(&ModelConfig::new(model), "", &messages, &[])
            .await?;
        assert_eq!(reply.as_concat_text(), expected);
        messages.push(reply);
        if model == "current" {
            provider.resume("saved").await?;
        }
    }
    Ok(())
}

const AGENT: &str = r#"#!/usr/bin/env python3
import json, os, sys

models = ["default[]", "composer-2.5[fast=true]"]
model = models[1]

def options():
    return {"configOptions": [{"id": "model", "category": "model", "type": "select",
        "name": "Model", "currentValue": model,
        "options": [{"value": m, "name": m} for m in models]}]}

def send(**fields):
    print(json.dumps({"jsonrpc": "2.0", **fields}), flush=True)

for line in sys.stdin:
    request = json.loads(line)
    method, params = request["method"], request["params"]
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {
            "loadSession": True, "mcpCapabilities": {"http": True}}}
    elif method in ("session/new", "session/load"):
        cwd = params["cwd"]
        if os.path.samefile(cwd, os.path.dirname(__file__)):
            assert sys.argv[1:] == ["acp"]
            urls = [s["url"] for s in params["mcpServers"]]
            assert urls in ([], ["http://localhost:9000/mcp"])
            session = params.get("sessionId", "new" if urls else "project")
        else:
            assert sys.argv[1:] == ["--workspace", cwd, "--trust", "acp"]
            assert not os.path.samefile(cwd, os.getcwd())
            assert not os.listdir(cwd)
            assert not params["mcpServers"]
            session = "discovery"
        result = options()
        if method == "session/new":
            result["sessionId"] = session
    elif method == "session/set_config_option":
        assert params["sessionId"] == session and params["configId"] == "model"
        model = params["value"]
        assert model in models
        result = options()
    elif method == "session/prompt":
        assert params["sessionId"] == session
        prompt, = params["prompt"]
        for text in [session + ":" + model + ":", prompt["text"]]:
            send(method="session/update", params={"sessionId": session, "update": {
                "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}})
        result = {"stopReason": "end_turn"}
    else:
        raise AssertionError(method)
    send(id=request["id"], result=result)
"#;
