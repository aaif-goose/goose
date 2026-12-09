use std::io::IsTerminal;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use anyhow::{bail, Context, Result};
use goose::config::paths::Paths;
use sha2::{Digest, Sha256};

const NORI_VERSION: &str = "0.30.0";

/// Release tarballs from github.com/tilework-tech/nori-cli, keyed by platform suffix.
const NORI_RELEASES: &[(&str, &str, &str, &str)] = &[
    (
        "macos",
        "aarch64",
        "darwin-arm64",
        "648571a79398fc9f9ab47774c80abff4cb9bcd926497c5d504fd3c875af057ce",
    ),
    (
        "macos",
        "x86_64",
        "darwin-x86_64",
        "7222733624c6c388328aa39ebc30794de0b726079e994cb7d5206a1414b81c34",
    ),
    (
        "linux",
        "aarch64",
        "linux-arm64",
        "2a6cf33cb408d33b0faf40db131550d5eab827dd8ac11d18789a0da35be97106",
    ),
    (
        "linux",
        "x86_64",
        "linux-x86_64",
        "5d1fbc4fc42330b923c81b03d76c3a9a731413e2a7f71a2b350fa670c0afa9ee",
    ),
];

// nori hints at `npx nori-skillsets init` unless this is on PATH; forwarding keeps
// nori's skillset commands working while dropping the hint.
const SKILLSETS_SHIM: &str = "#!/bin/sh\nexec npx --yes nori-skillsets \"$@\"\n";

/// Replaces this process with the nori TUI. Returns only when nori can't be used,
/// so the caller can fall back to the classic session.
pub async fn exec_nori() -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Ok(());
    }
    let Some(&(_, _, platform, sha256)) = NORI_RELEASES
        .iter()
        .find(|(os, arch, _, _)| *os == std::env::consts::OS && *arch == std::env::consts::ARCH)
    else {
        return Ok(());
    };

    let dir = Paths::in_data_dir("nori").join(NORI_VERSION);
    let nori = dir.join("nori");
    if !nori.exists() {
        eprintln!("Downloading the goose TUI (nori {NORI_VERSION})...");
        if let Err(error) = install(&dir, platform, sha256).await {
            eprintln!("Couldn't install nori ({error:#}); starting the classic CLI.");
            return Ok(());
        }
    }

    // Point nori at this exact binary so it never picks up a different goose from PATH.
    let goose = serde_json::to_string(&std::env::current_exe()?.to_string_lossy())?;
    let path = std::env::join_paths(std::iter::once(dir.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))?;
    let mut cmd = Command::new(&nori);
    cmd.env("PATH", path).args([
        "--skip-welcome",
        "-c",
        "check_for_update_on_startup=false",
        "-c",
        r#"agent="goose""#,
        "-c",
        &format!(
            r#"agents=[{{name="goose",slug="goose",distribution={{local={{command={goose},args=["acp"]}}}}}}]"#
        ),
    ]);

    Err(cmd.exec().into())
}

async fn install(dir: &Path, platform: &str, sha256: &str) -> Result<()> {
    let url = format!(
        "https://github.com/tilework-tech/nori-cli/releases/download/nori-v{NORI_VERSION}/nori-{NORI_VERSION}-{platform}.tar.gz"
    );
    let archive = reqwest::get(&url)
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let actual = goose::utils::bytes_to_hex(Sha256::digest(&archive));
    if actual != sha256 {
        bail!("checksum mismatch for {url}: expected {sha256}, got {actual}");
    }

    std::fs::create_dir_all(dir.join("bin"))?;
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    let mut entries = tar::Archive::new(flate2::read::GzDecoder::new(&archive[..]));
    let mut binary = entries
        .entries()?
        .filter_map(Result::ok)
        .find(|entry| entry.path().is_ok_and(|p| p.ends_with("nori/nori")))
        .context("nori binary missing from release archive")?;
    std::io::copy(&mut binary, &mut tmp.as_file())?;
    make_executable(tmp.path())?;

    let shim = dir.join("bin").join("nori-skillsets");
    std::fs::write(&shim, SKILLSETS_SHIM)?;
    make_executable(&shim)?;

    tmp.persist(dir.join("nori"))?;
    Ok(())
}

fn make_executable(path: &Path) -> Result<()> {
    Ok(std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(0o755),
    )?)
}
