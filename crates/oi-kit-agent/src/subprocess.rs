use rmcp::service::RunningServiceCancellationToken;
use rmcp::transport::TokioChildProcess;
use std::io;
#[cfg(target_os = "linux")]
use std::sync::{mpsc, OnceLock};
#[cfg(unix)]
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::process::ChildStderr;
use tokio::process::Command;
#[cfg(windows)]
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

#[cfg(all(unix, feature = "mcp-connection-test"))]
mod probe_group;

#[cfg(target_os = "linux")]
fn configure_parent_death_signal(command: &mut Command) {
    let parent_pid = unsafe { libc::getpid() };

    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }

            if libc::getppid() != parent_pid {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }

            Ok(())
        });
    }
}

pub trait SubprocessExt {
    fn set_no_window(&mut self) -> &mut Self;
}

/// Creates a Git command that rejects implicit bare repositories and cannot run a
/// repository-configured fsmonitor hook.
pub fn git_command() -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command.args([
        "-c",
        "safe.bareRepository=explicit",
        "-c",
        "core.fsmonitor=false",
    ]);
    command
}

impl SubprocessExt for Command {
    fn set_no_window(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            self.creation_flags(CREATE_NO_WINDOW.0);
        }
        self
    }
}

impl SubprocessExt for std::process::Command {
    fn set_no_window(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            self.creation_flags(CREATE_NO_WINDOW.0);
        }
        self
    }
}

fn configure_common_subprocess(command: &mut Command) {
    // Isolate subprocess into its own process group so it does not receive
    // SIGINT when the user presses Ctrl+C in the terminal.
    #[cfg(unix)]
    command.process_group(0);
    command.set_no_window();
}

#[allow(unused_variables)]
pub fn configure_subprocess(command: &mut Command) {
    configure_common_subprocess(command);
    #[cfg(target_os = "linux")]
    configure_parent_death_signal(command);
}

#[cfg(feature = "mcp-connection-test")]
pub(crate) fn spawn_probe(
    mut command: Command,
) -> io::Result<(TokioChildProcess, Option<ChildStderr>)> {
    configure_subprocess(&mut command);
    // The probe runtime can exit before rmcp's asynchronous reap runs.
    #[cfg(not(windows))]
    command.kill_on_drop(true);
    #[cfg(unix)]
    let command = {
        let mut command = process_wrap::tokio::CommandWrap::from(command);
        command.wrap(probe_group::KillProbeGroup);
        command
    };
    #[cfg(windows)]
    let command = {
        use process_wrap::tokio::{CommandWrap, CreationFlags, JobObject, KillOnDrop};

        let mut command = CommandWrap::from(command);
        command
            .wrap(CreationFlags(CREATE_NO_WINDOW))
            .wrap(KillOnDrop)
            .wrap(JobObject);
        command
    };
    TokioChildProcess::builder(command)
        .stderr(std::process::Stdio::piped())
        .spawn()
}

#[cfg(target_os = "linux")]
struct LongLivedSpawnRequest {
    command: Command,
    runtime: tokio::runtime::Handle,
    response: tokio::sync::oneshot::Sender<io::Result<(TokioChildProcess, Option<ChildStderr>)>>,
}

#[cfg(target_os = "linux")]
fn long_lived_spawn_sender() -> io::Result<mpsc::Sender<LongLivedSpawnRequest>> {
    static SENDER: OnceLock<io::Result<mpsc::Sender<LongLivedSpawnRequest>>> = OnceLock::new();

    match SENDER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<LongLivedSpawnRequest>();
        std::thread::Builder::new()
            .name("goose-extension-spawner".to_owned())
            .spawn(move || {
                while let Ok(mut request) = receiver.recv() {
                    let _runtime_guard = request.runtime.enter();
                    configure_subprocess(&mut request.command);
                    let result = TokioChildProcess::builder(request.command)
                        .stderr(std::process::Stdio::piped())
                        .spawn();
                    let _ = request.response.send(result);
                }
            })
            .map(|_| sender)
    }) {
        Ok(sender) => Ok(sender.clone()),
        Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
    }
}

/// Spawn a long-lived MCP subprocess without tying Linux parent-death cleanup
/// to the Tokio worker that happened to request it.
pub async fn spawn_long_lived_mcp_subprocess(
    command: Command,
) -> io::Result<(TokioChildProcess, Option<ChildStderr>)> {
    #[cfg(target_os = "linux")]
    {
        let runtime = tokio::runtime::Handle::try_current().map_err(io::Error::other)?;
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        long_lived_spawn_sender()?
            .send(LongLivedSpawnRequest {
                command,
                runtime,
                response: response_tx,
            })
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "extension spawner exited"))?;
        response_rx
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "extension spawner exited"))?
    }

    #[cfg(not(target_os = "linux"))]
    {
        let mut command = command;
        configure_subprocess(&mut command);
        TokioChildProcess::builder(command)
            .stderr(std::process::Stdio::piped())
            .spawn()
    }
}

/// The process group of a stdio extension. The extension leads its own group
/// (see `configure_common_subprocess`), so the group also holds the processes
/// it started. Dropping this stops the group on the current runtime.
pub(crate) struct ExtensionProcessGroup {
    #[cfg(unix)]
    id: u64,
}

#[cfg(unix)]
enum GroupState {
    Running {
        pgid: libc::pid_t,
        close: Option<RunningServiceCancellationToken>,
    },
    Stopping {
        pgid: libc::pid_t,
        stop: tokio::task::JoinHandle<()>,
    },
}

// Keyed by a unique id: a pid can be reused by a new extension while an old
// group is still being stopped.
#[cfg(unix)]
static GROUPS: Mutex<BTreeMap<u64, GroupState>> = Mutex::new(BTreeMap::new());

#[cfg(unix)]
static NEXT_GROUP_ID: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

#[cfg(unix)]
fn registry() -> MutexGuard<'static, BTreeMap<u64, GroupState>> {
    GROUPS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ExtensionProcessGroup {
    pub(crate) fn new(leader_pid: u32) -> Self {
        #[cfg(unix)]
        {
            let id = NEXT_GROUP_ID.fetch_add(1, Ordering::Relaxed);
            let pgid = leader_pid as libc::pid_t;
            let mut groups = registry();
            // The kernel never hands out a pid that still leads a group, so an
            // entry for this pgid is a group that already exited.
            groups.retain(|_, group| match group {
                GroupState::Running { pgid: stale, .. } => *stale != pgid,
                GroupState::Stopping { pgid: stale, stop } => {
                    if *stale == pgid {
                        stop.abort();
                    }
                    *stale != pgid
                }
            });
            groups.insert(id, GroupState::Running { pgid, close: None });
            Self { id }
        }
        #[cfg(not(unix))]
        {
            let _ = leader_pid;
            Self {}
        }
    }

    /// Lets [`stop_extension_processes`] close the server's stdin when its
    /// client is still alive.
    pub(crate) fn close_with(&self, token: RunningServiceCancellationToken) {
        #[cfg(unix)]
        if let Some(GroupState::Running { close, .. }) = registry().get_mut(&self.id) {
            *close = Some(token);
        }
        #[cfg(not(unix))]
        let _ = token;
    }
}

impl Drop for ExtensionProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                return;
            };
            let id = self.id;
            let mut groups = registry();
            let Some(GroupState::Running { pgid, close }) = groups.remove(&id) else {
                return;
            };
            // A call still in flight can keep the service, and the server's stdin, open.
            if let Some(close) = close {
                close.cancel();
            }
            let stop = runtime.spawn(async move {
                stop_process_group(pgid).await;
                registry().remove(&id);
            });
            groups.insert(id, GroupState::Stopping { pgid, stop });
        }
    }
}

/// Stops every stdio extension process group that is still running and waits
/// for stops already in progress. Embedders should await this before the Tokio
/// runtime shuts down: a dropped client only schedules its stop on the runtime,
/// so without this call an extension that ignores stdin EOF, and any process
/// it started, outlives the host. A no-op on Windows.
pub async fn stop_extension_processes() {
    #[cfg(unix)]
    {
        let groups = std::mem::take(&mut *registry());
        futures::future::join_all(groups.into_values().map(|group| async move {
            match group {
                GroupState::Running { pgid, close } => {
                    if let Some(close) = close {
                        close.cancel();
                    }
                    stop_process_group(pgid).await;
                }
                GroupState::Stopping { stop, .. } => {
                    let _ = stop.await;
                }
            }
        }))
        .await;
    }
}

/// Signals the group rather than the leader, so processes the server started
/// stop with it.
#[cfg(unix)]
async fn stop_process_group(pgid: libc::pid_t) {
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        if process_group_exits_within(pgid, SHUTDOWN_GRACE).await {
            return;
        }
        unsafe {
            libc::kill(-pgid, signal);
        }
    }
}

#[cfg(unix)]
async fn process_group_exits_within(pgid: libc::pid_t, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if unsafe { libc::kill(-pgid, 0) } != 0 {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
