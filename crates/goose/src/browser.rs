//! Open http(s) URLs in the user's default browser.

//!

//! On Windows the agent is often started by Electron with `windowsHide: true`.

//! The `webbrowser` crate can fail to surface a window in that context; PowerShell

//! `Start-Process` is more reliable. Desktop can also open URLs via Electron.



use tracing::{info, warn};



/// Best-effort open of `url` in the default browser.

///

/// Returns `Ok(())` when a launcher was started successfully. Callers that need

/// the user to complete a flow should still show the URL as a fallback.

pub fn open_url(url: &str) -> Result<(), String> {

    if url.is_empty() {

        return Err("empty url".to_string());

    }



    #[cfg(windows)]

    {

        if open_url_windows(url).is_ok() {

            return Ok(());

        }

    }



    match webbrowser::open(url) {

        Ok(()) => Ok(()),

        Err(err) => {

            warn!(%url, error = %err, "failed to open browser");

            Err(err.to_string())

        }

    }

}



/// Open `url`, logging a manual-open hint when launching fails.

pub fn open_url_or_log(url: &str) {

    if let Err(err) = open_url(url) {

        info!(%url, error = %err, "Please open this URL in your browser");

    }

}



#[cfg(windows)]

fn open_url_windows(url: &str) -> Result<(), String> {

    use std::os::windows::process::CommandExt;

    use std::process::{Command, Stdio};



    // CREATE_NO_WINDOW: avoid flashing a console; works when parent is also hidden.

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;



    // Pass the target via env so shell metacharacters cannot break -Command parsing.

    let status = Command::new("powershell.exe")

        .args([

            "-NoProfile",

            "-NonInteractive",

            "-ExecutionPolicy",

            "Bypass",

            "-Command",

            "if ($env:GOOSE_OPEN_URL) { Start-Process -FilePath $env:GOOSE_OPEN_URL }",

        ])

        .env("GOOSE_OPEN_URL", url)

        .stdin(Stdio::null())

        .stdout(Stdio::null())

        .stderr(Stdio::null())

        .creation_flags(CREATE_NO_WINDOW)

        .status()

        .map_err(|e| e.to_string())?;



    if status.success() {

        Ok(())

    } else {

        Err(format!("powershell Start-Process exited with {status}"))

    }

}



#[cfg(test)]

mod tests {

    use super::*;



    #[test]

    fn empty_url_errors() {

        assert!(open_url("").is_err());

    }

}

