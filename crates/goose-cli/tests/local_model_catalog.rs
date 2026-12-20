use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

const CATALOG_PATH_KEY: &str = "GOOSE_MODEL_CATALOG_PATH";

fn goose(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_goose"));
    command
        .current_dir(root)
        .env("GOOSE_PATH_ROOT", root)
        .env("GOOSE_DISABLE_KEYRING", "1")
        .env_remove(CATALOG_PATH_KEY)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("http_proxy", "http://127.0.0.1:1")
        .env("https_proxy", "http://127.0.0.1:1")
        .kill_on_drop(true);
    command
}

async fn read_catalog_models(mut command: Command) -> Result<Value> {
    let mut child = command
        .arg("acp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().context("goose stdin")?;
    let mut lines = BufReader::new(child.stdout.take().context("goose stdout")?).lines();

    let requests = [
        ("initialize", json!({ "protocolVersion": 1 })),
        (
            "_goose/unstable/providers/catalog/template",
            json!({ "providerId": "zai" }),
        ),
    ];
    let mut result = Value::Null;
    for (id, (method, params)) in requests.into_iter().enumerate() {
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        input.write_all(format!("{request}\n").as_bytes()).await?;
        result = tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(line) = lines.next_line().await? {
                let response: Value = serde_json::from_str(&line)?;
                if response["id"] == id {
                    return Ok(response);
                }
            }
            anyhow::bail!("goose exited while handling {method}");
        })
        .await??;
        assert!(result["error"].is_null(), "{result}");
    }
    Ok(result["result"]["template"]["models"].clone())
}

#[tokio::test]
async fn local_catalog_is_used_from_environment_and_saved_config_on_each_start() -> Result<()> {
    let root = tempdir()?;
    let catalog = root.path().join("model catalog.json");
    std::fs::write(&catalog, r#"{"zai":{"models":{"local":{"name":"First"}}}}"#)?;
    let mut command = goose(root.path());
    command.env(CATALOG_PATH_KEY, &catalog);
    let models = read_catalog_models(command).await?;
    assert_eq!(models.as_array().map(Vec::len), Some(1));
    assert_eq!(models[0]["name"], "First");

    std::fs::write(
        &catalog,
        r#"{"zai":{"models":{"local":{"name":"Second"}}}}"#,
    )?;
    let config_dir = root.path().join("config");
    std::fs::create_dir_all(&config_dir)?;
    std::fs::write(
        config_dir.join("config.yaml"),
        format!("{CATALOG_PATH_KEY}: {}\n", serde_json::to_string(&catalog)?),
    )?;
    let models = read_catalog_models(goose(root.path())).await?;
    assert_eq!(models.as_array().map(Vec::len), Some(1));
    assert_eq!(models[0]["name"], "Second");

    assert!(!root.path().join("data/model_catalog").exists());
    Ok(())
}

#[tokio::test]
async fn reports_missing_and_invalid_catalog_files() -> Result<()> {
    let root = tempdir()?;
    let catalog = root.path().join("catalog.json");
    for (contents, expected) in [
        (None, "Could not read model catalog"),
        (Some("invalid JSON"), "Invalid models.dev catalog"),
        (Some("{}"), "Invalid models.dev catalog"),
    ] {
        if let Some(contents) = contents {
            std::fs::write(&catalog, contents)?;
        }
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            goose(root.path())
                .arg("info")
                .env(CATALOG_PATH_KEY, &catalog)
                .output(),
        )
        .await??;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!output.status.success());
        assert!(stderr.contains(CATALOG_PATH_KEY), "{stderr}");
        assert!(stderr.contains("catalog.json"), "{stderr}");
        assert!(stderr.contains(expected), "{stderr}");
    }
    Ok(())
}
