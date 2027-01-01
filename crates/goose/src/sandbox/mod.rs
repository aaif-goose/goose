//! External sandbox launcher (`GOOSE_SANDBOX_COMMAND`). goose ships no sandbox engine: it runs
//! the shell through the launcher the user names, checks it first (probe and status command)
//! and refuses instead of ever falling back to running unconfined. The contract is in
//! documentation/docs/guides/environment-variables.md.

mod confinement;
mod launcher;
mod paths;
mod probe;
mod settings;

use std::future::Future;
use std::path::Path;

pub use confinement::{Confinement, SandboxMode};
pub(crate) use launcher::Launcher;
pub use paths::file_write_refusal;
pub(crate) use settings::requested;

use launcher::{expand, launcher_env};
use paths::protected_paths;
use probe::readiness;
use settings::configured;

pub(crate) const SANDBOX_COMMAND_KEY: &str = "GOOSE_SANDBOX_COMMAND";
const SANDBOX_STATUS_COMMAND_KEY: &str = "GOOSE_SANDBOX_STATUS_COMMAND";
const SANDBOX_CWD_ENV: &str = "GOOSE_SANDBOX_CWD";
const SANDBOX_READONLY_ENV: &str = "GOOSE_SANDBOX_READONLY";
const CWD_PLACEHOLDER: &str = "{cwd}";
const READONLY_PLACEHOLDER: &str = "{readonly}";
const READONLY_FLAG_PLACEHOLDER: (&str, &str) = ("{readonly:", "}");

/// Delegates, scheduled recipes and extensions start programs outside the launcher, so with a
/// sandbox set the model can't start any of them. `what` names the tool or action.
pub(crate) fn start_refusal(what: &str) -> Option<String> {
    requested().then(|| {
        format!(
            "{what} isn't available while {SANDBOX_COMMAND_KEY} is set: it can start programs \
             outside the sandbox"
        )
    })
}

#[derive(Debug, Clone)]
pub(crate) enum Plan {
    Unconfined,
    Refuse(Confinement),
    Confined(Launcher, Confinement),
}

impl Plan {
    pub(crate) fn confinement(&self) -> Confinement {
        match self {
            Plan::Unconfined => Confinement::unconfigured(),
            Plan::Refuse(confinement) | Plan::Confined(_, confinement) => confinement.clone(),
        }
    }
}

/// `probe_command` builds the probe the way the caller builds a real confined program, so
/// both reach the launcher identically. `covers` names the execution paths it confines.
pub(crate) async fn plan<F, Fut>(cwd: &Path, covers: &[&'static str], probe_command: F) -> Plan
where
    F: FnOnce(Launcher) -> Fut,
    Fut: Future<Output = tokio::process::Command>,
{
    let config = match configured() {
        Ok(None) => return Plan::Unconfined,
        Err(reason) => return Plan::Refuse(Confinement::refused(reason)),
        Ok(Some(config)) => config,
    };
    if let Err(reason) = config.check_outside(cwd) {
        return Plan::Refuse(Confinement::refused(reason));
    }
    let readonly = protected_paths(cwd);
    let env = match launcher_env(cwd, &readonly) {
        Ok(env) => env,
        Err(reason) => return Plan::Refuse(Confinement::refused(reason)),
    };
    let launcher = Launcher {
        argv: expand(&config.command, cwd, &readonly),
        env,
    };
    let probe = probe_command(launcher.clone()).await;
    let confinement = readiness(&config, probe, cwd, &readonly, &launcher.env, covers).await;
    if confinement.active {
        Plan::Confined(launcher, confinement)
    } else {
        Plan::Refuse(confinement)
    }
}
