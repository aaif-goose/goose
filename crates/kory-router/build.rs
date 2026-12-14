//! Records the commit time of the source this binary is built from, so a downloaded model
//! catalog from an older commit never replaces the catalog compiled in (`src/model_catalog.rs`).

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|text| !text.is_empty())
}

fn main() {
    println!("cargo:rerun-if-env-changed=KORY_ROUTER_SOURCE_COMMIT_TIME");
    for path in ["HEAD", "packed-refs"] {
        if let Some(path) = git(&["rev-parse", "--git-path", path]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"])
        && let Some(path) = git(&["rev-parse", "--git-path", &branch])
    {
        println!("cargo:rerun-if-changed={path}");
    }
    let time = std::env::var("KORY_ROUTER_SOURCE_COMMIT_TIME")
        .ok()
        .or_else(|| git(&["log", "-1", "--format=%ct", "HEAD"]))
        .unwrap_or_default();
    println!("cargo:rustc-env=KORY_ROUTER_SOURCE_COMMIT_TIME={time}");
}
