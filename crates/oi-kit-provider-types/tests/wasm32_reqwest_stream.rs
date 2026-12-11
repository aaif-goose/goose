//! `reqwest`'s `stream` feature pulls `wasm-streams` 0.5 on wasm32, which
//! duplicates JS classes exported by workers-rs. Native builds still need it.

#![cfg(not(target_arch = "wasm32"))]

use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

#[test]
fn wasm32_does_not_enable_reqwest_stream_and_native_does() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest_dir
        .parent()
        .and_then(|crates| crates.parent())
        .expect("workspace root");
    let output = Command::new("cargo")
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(workspace.join("Cargo.toml"))
        .env("RUSTUP_AUTO_INSTALL", "0")
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let metadata: Value = serde_json::from_slice(&output.stdout).expect("metadata json");
    let package = metadata["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|package| package["name"] == "oi-kit-provider-types")
        .expect("oi-kit-provider-types package");
    let reqwest_deps: Vec<&Value> = package["dependencies"]
        .as_array()
        .expect("dependencies")
        .iter()
        .filter(|dependency| dependency["name"] == "reqwest")
        .collect();
    assert!(
        !reqwest_deps.is_empty(),
        "oi-kit-provider-types must depend on reqwest"
    );

    let wasm32_stream = reqwest_deps
        .iter()
        .any(|dependency| applies_on_wasm32(dependency) && enables_stream(dependency));
    assert!(
        !wasm32_stream,
        "wasm32 must not enable reqwest stream: {reqwest_deps:?}"
    );
    let native_stream = reqwest_deps
        .iter()
        .any(|dependency| !applies_on_wasm32(dependency) && enables_stream(dependency));
    assert!(
        native_stream,
        "native builds must keep reqwest stream: {reqwest_deps:?}"
    );
}

fn enables_stream(dependency: &Value) -> bool {
    dependency["features"]
        .as_array()
        .is_some_and(|features| features.iter().any(|feature| feature == "stream"))
}

fn applies_on_wasm32(dependency: &Value) -> bool {
    match dependency.get("target") {
        None | Some(Value::Null) => true,
        Some(Value::String(target)) => cfg_selects_wasm32(target),
        Some(target) => panic!("unexpected reqwest target: {target}"),
    }
}

fn cfg_selects_wasm32(target: &str) -> bool {
    let negated = target.contains("not(target_arch = \"wasm32\")")
        || target.contains("not(target_arch=\"wasm32\")");
    if negated {
        return false;
    }
    target.contains("target_arch = \"wasm32\"") || target.contains("target_arch=\"wasm32\"")
}
