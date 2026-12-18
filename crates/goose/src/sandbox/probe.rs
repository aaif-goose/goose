//! The readiness probe and status command, and the cache of launchers that passed.

use std::collections::HashMap;
use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Mutex;

use super::launcher::expand;
use super::settings::SandboxConfig;
use super::{Confinement, SANDBOX_STATUS_COMMAND_KEY};
use crate::agents::platform_extensions::developer::shell_process::ShellProcess;

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const PROBE_OUTPUT_LIMIT: u64 = 64 * 1024;

/// Whether the launcher is ready in `cwd`. Checked once per key while it keeps working.
pub(super) async fn readiness(
    config: &SandboxConfig,
    probe: tokio::process::Command,
    cwd: &Path,
    readonly: &[PathBuf],
    env: &[(OsString, OsString)],
    covers: &[&'static str],
) -> Confinement {
    let key = cache_key(config, &probe, readonly, cwd);
    cached(key, async {
        match check(config, probe, cwd, readonly, env).await {
            Ok(Status { engine, notes }) => Confinement::active(
                engine.or_else(|| program_name(&config.command[0])),
                covers.to_vec(),
                notes,
            ),
            Err(reason) => Confinement::refused(reason),
        }
    })
    .await
}

/// What a probe depends on: the status command, the probe's argv (launcher, shell, flags),
/// the protected paths (which adapters read from the environment) and the directory.
type CacheKey = (Option<Vec<String>>, Vec<OsString>, Vec<PathBuf>, PathBuf);
type CacheSlot = Arc<Mutex<Option<Confinement>>>;

fn cache_key(
    config: &SandboxConfig,
    probe: &tokio::process::Command,
    readonly: &[PathBuf],
    cwd: &Path,
) -> CacheKey {
    let probe = probe.as_std();
    let argv = std::iter::once(probe.get_program())
        .chain(probe.get_args())
        .map(ToOwned::to_owned)
        .collect();
    (
        config.status_command.clone(),
        argv,
        readonly.to_vec(),
        cwd.to_path_buf(),
    )
}

fn cache() -> &'static std::sync::Mutex<HashMap<CacheKey, CacheSlot>> {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<CacheKey, CacheSlot>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Runs `check` once per key. Only a working sandbox is remembered, so a long-lived server
/// picks up a launcher that is fixed later, and a failing one leaves no entry behind.
/// Concurrent callers for the same key wait for one check; other keys are not blocked.
async fn cached(key: CacheKey, check: impl Future<Output = Confinement>) -> Confinement {
    let slot = cache_lock().entry(key.clone()).or_default().clone();
    let mut known = slot.lock().await;
    if let Some(confinement) = known.as_ref() {
        return confinement.clone();
    }
    let confinement = check.await;
    if confinement.active {
        *known = Some(confinement.clone());
    } else {
        let mut cache = cache_lock();
        if cache
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, &slot))
        {
            cache.remove(&key);
        }
    }
    confinement
}

fn cache_lock() -> std::sync::MutexGuard<'static, HashMap<CacheKey, CacheSlot>> {
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What a status command reported about a working sandbox.
#[derive(Debug, Default, PartialEq, Eq)]
struct Status {
    engine: Option<String>,
    notes: Vec<String>,
}

/// The probe has to exit 0, then the status command has to report active and every
/// protected path as held. Without a status command nothing says which paths the launcher
/// holds, so the launcher isn't used.
async fn check(
    config: &SandboxConfig,
    probe: tokio::process::Command,
    cwd: &Path,
    readonly: &[PathBuf],
    env: &[(OsString, OsString)],
) -> Result<Status, String> {
    let Some(status_command) = &config.status_command else {
        return Err(format!(
            "{SANDBOX_STATUS_COMMAND_KEY} is not set: goose can't check which protected paths \
             the launcher holds"
        ));
    };
    let output = run_quiet(probe, &config.command[0]).await?;
    if output.code != Some(0) {
        return Err(format!(
            "probe {}{}",
            exit_description(output.code),
            first_line(&output.stderr).map_or(String::new(), |line| format!(": {line}"))
        ));
    }
    status(status_command, cwd, readonly, env).await
}

async fn status(
    status_command: &[String],
    cwd: &Path,
    readonly: &[PathBuf],
    env: &[(OsString, OsString)],
) -> Result<Status, String> {
    let argv = expand(status_command, cwd, readonly);
    let mut command = tokio::process::Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(cwd)
        .envs(env.iter().cloned());
    let output = run_quiet(command, &status_command[0]).await?;
    if output.code != Some(0) {
        return Err(format!("status command {}", exit_description(output.code)));
    }
    // Past the cap only a prefix was kept, and a prefix can still parse.
    if output.stdout.len() as u64 > PROBE_OUTPUT_LIMIT {
        return Err(format!(
            "status command printed more than {PROBE_OUTPUT_LIMIT} bytes"
        ));
    }
    let json = serde_json::from_slice::<Value>(&output.stdout)
        .map_err(|error| format!("status command did not print JSON: {error}"))?;
    parse_status(&json, readonly)
}

/// A configured status command has to say `"active": true` (a JSON boolean). Anything else,
/// including a missing field or the string `"true"`, refuses.
///
/// It also has to list each protected path under `readonly` with `"held": true`. Landlock,
/// for one, can't take a subpath back from a writable parent, so a launcher may run and
/// still leave `.git/hooks` writable; only the launcher knows. A path it leaves out, or
/// reports as not held, refuses like an inactive sandbox. A held path can carry a `note`
/// on what holding it costs (for example, no new files in its parent), shown with the
/// status.
fn parse_status(json: &Value, readonly: &[PathBuf]) -> Result<Status, String> {
    let object = json.get("confinement").unwrap_or(json);
    if object.get("active") != Some(&Value::Bool(true)) {
        return Err(format!(
            "status command did not report \"active\": true (got {})",
            object.get("active").unwrap_or(&Value::Null)
        ));
    }
    let reported = object
        .get("readonly")
        .or_else(|| json.get("readonly"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let entry = |path: &Path| {
        reported
            .iter()
            .find(|entry| entry.get("path").and_then(Value::as_str).map(Path::new) == Some(path))
    };
    let mut notes = Vec::new();
    let mut unheld = Vec::new();
    for path in readonly {
        match entry(path) {
            Some(entry) if entry.get("held") == Some(&Value::Bool(true)) => {
                if let Some(note) = entry.get("note").and_then(Value::as_str) {
                    notes.push(format!("{}: {note}", path.display()));
                }
            }
            _ => unheld.push(path.display().to_string()),
        }
    }
    if !unheld.is_empty() {
        let more = match unheld.len() {
            0..=3 => String::new(),
            count => format!(" and {} more", count - 3),
        };
        unheld.truncate(3);
        return Err(format!(
            "status command did not report \"held\": true for {}{more}",
            unheld.join(", ")
        ));
    }
    Ok(Status {
        engine: object
            .get("engine")
            .and_then(Value::as_str)
            .map(str::to_string),
        notes,
    })
}

fn program_name(program: &str) -> Option<String> {
    Path::new(program)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

fn exit_description(code: Option<i32>) -> String {
    code.map_or("was killed by a signal".to_string(), |code| {
        format!("exited with code {code}")
    })
}

struct QuietOutput {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Runs a probe or status command as its own process tree, so a timeout (or a dropped
/// future) also stops whatever the launcher started.
async fn run_quiet(
    mut command: tokio::process::Command,
    program: &str,
) -> Result<QuietOutput, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = ShellProcess::spawn(&mut command)
        .map_err(|error| format!("{program} could not start: {error}"))?;
    let stdout = process.child.stdout.take();
    let stderr = process.child.stderr.take();
    // Output first, then the exit: until the leader is reaped its process group stays
    // reserved, so a timeout still stops a descendant that kept the pipes open.
    let finished = tokio::time::timeout(PROBE_TIMEOUT, async {
        let (stdout, stderr) = tokio::join!(read_capped(stdout), read_capped(stderr));
        process.wait().await.map(|status| QuietOutput {
            code: status.code(),
            stdout,
            stderr,
        })
    })
    .await;
    match finished {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(format!("{program} failed: {error}")),
        Err(_) => {
            let _ = process.kill().await;
            Err(format!("{program} did not answer in {PROBE_TIMEOUT:?}"))
        }
    }
}

/// Keeps the first `PROBE_OUTPUT_LIMIT` bytes, plus one to tell a full answer from a cut one,
/// and drains the rest, so a chatty launcher neither blocks on a full pipe nor grows goose's
/// memory.
async fn read_capped(stream: Option<impl AsyncRead + Unpin>) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(mut stream) = stream {
        let _ = (&mut stream)
            .take(PROBE_OUTPUT_LIMIT + 1)
            .read_to_end(&mut bytes)
            .await;
        let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
    }
    bytes
}

fn first_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_must_report_active_true() {
        assert_eq!(
            parse_status(
                &json!({"confinement": {"active": true, "engine": "landlock"}}),
                &[]
            ),
            Ok(Status {
                engine: Some("landlock".into()),
                notes: vec![]
            })
        );
        assert_eq!(
            parse_status(&json!({"active": true}), &[]),
            Ok(Status::default())
        );
        for active in [json!(false), json!("false"), json!("true")] {
            assert!(parse_status(&json!({ "active": active }), &[]).is_err());
        }
        assert!(parse_status(&json!({}), &[]).is_err());
    }

    #[test]
    fn status_must_report_every_protected_path_held() {
        let hooks = PathBuf::from("/w/.git/hooks");
        let config = PathBuf::from("/c/config.yaml");
        let readonly = [hooks.clone(), config.clone()];
        let held = |path: &Path| json!({"path": path, "held": true});

        let all_held = json!({"active": true, "readonly": [held(&hooks), held(&config)]});
        assert_eq!(parse_status(&all_held, &readonly), Ok(Status::default()));
        let under_confinement =
            json!({"confinement": {"active": true, "readonly": [held(&hooks), held(&config)]}});
        assert!(parse_status(&under_confinement, &readonly).is_ok());

        let reason = parse_status(&json!({"active": true}), &readonly).unwrap_err();
        assert!(
            reason.ends_with("for /w/.git/hooks, /c/config.yaml"),
            "{reason}"
        );
        let many: Vec<PathBuf> = (1..=5).map(|n| PathBuf::from(format!("/p{n}"))).collect();
        let reason = parse_status(&json!({"active": true}), &many).unwrap_err();
        assert!(reason.ends_with("for /p1, /p2, /p3 and 2 more"), "{reason}");

        let refusals = [
            json!({"active": true, "readonly": [held(&hooks)]}),
            json!({"active": true, "readonly": [held(&hooks), {"path": config, "held": false}]}),
            json!({"active": true, "readonly": [held(&hooks), {"path": config, "held": "true"}]}),
            json!({"active": true, "readonly": [held(&hooks), {"path": config}]}),
        ];
        for status in refusals {
            let reason = parse_status(&status, &readonly).unwrap_err();
            assert!(reason.ends_with("for /c/config.yaml"), "{status}: {reason}");
        }

        let with_cost = json!({"active": true, "readonly": [
            {"path": hooks, "held": true, "note": "no new entries in /w/.git"},
            held(&config),
        ]});
        assert_eq!(
            parse_status(&with_cost, &readonly).unwrap().notes,
            vec!["/w/.git/hooks: no new entries in /w/.git".to_string()]
        );
    }

    #[tokio::test]
    async fn only_a_working_sandbox_is_remembered() {
        let runs = std::sync::atomic::AtomicUsize::new(0);
        let check = |active: bool| {
            let runs = &runs;
            async move {
                runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if active {
                    Confinement::active(None, vec!["shell"], vec![])
                } else {
                    Confinement::refused("probe exited with code 1")
                }
            }
        };
        let key = |dir: &str| {
            (
                None,
                vec![OsString::from("box")],
                vec![],
                PathBuf::from(dir),
            )
        };
        let count = || runs.load(std::sync::atomic::Ordering::SeqCst);

        assert!(!cached(key("/cache-refused"), check(false)).await.active);
        assert!(cached(key("/cache-refused"), check(true)).await.active);
        assert_eq!(count(), 2, "a refusal was remembered");

        assert!(cached(key("/cache-active"), check(true)).await.active);
        assert!(cached(key("/cache-active"), check(false)).await.active);
        assert_eq!(count(), 3, "a working sandbox was probed again");
    }

    #[tokio::test]
    async fn output_at_the_cap_is_whole_and_past_it_is_cut() {
        let limit = PROBE_OUTPUT_LIMIT as usize;
        let at_cap = vec![b' '; limit];
        assert_eq!(read_capped(Some(&at_cap[..])).await.len(), limit);
        let past_cap = vec![b' '; limit + 10];
        assert_eq!(read_capped(Some(&past_cap[..])).await.len(), limit + 1);
    }
}
