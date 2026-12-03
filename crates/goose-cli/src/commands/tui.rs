use std::io::IsTerminal;
use std::process::Command;

use anyhow::Result;

const NORI_PACKAGE: &str = "nori-ai-cli";

/// Replaces this process with the nori TUI. Returns only when nori can't be used,
/// so the caller can fall back to the classic session.
pub fn exec_nori() -> Result<()> {
    if !cfg!(unix) || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Ok(());
    }

    let mut cmd = if which::which("nori").is_ok() {
        Command::new("nori")
    } else if which::which("npx").is_ok() {
        let mut cmd = Command::new("npx");
        cmd.args(["--yes", NORI_PACKAGE]);
        cmd
    } else {
        eprintln!(
            "Install Node.js (npx) or `npm i -g {NORI_PACKAGE}` to use the goose TUI; starting the classic CLI."
        );
        return Ok(());
    };

    // Point nori at this exact binary so it never picks up a different goose from PATH.
    let goose = serde_json::to_string(&std::env::current_exe()?.to_string_lossy())?;
    cmd.args([
        "--skip-welcome",
        "-c",
        r#"agent="goose""#,
        "-c",
        &format!(
            r#"agents=[{{name="goose",slug="goose",distribution={{local={{command={goose},args=["acp"]}}}}}}]"#
        ),
    ]);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec().into())
    }
    #[cfg(not(unix))]
    Ok(())
}
