use std::collections::HashMap;
#[cfg(unix)]
use std::future::Future;
use std::io;

#[cfg(unix)]
use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
#[cfg(unix)]
use rmcp::transport::TokioChildProcess;
use rmcp::transport::{ConfigureCommandExt, Transport};
use rmcp::RoleClient;
use tokio::io::AsyncReadExt;
use tokio::process::{ChildStderr, Command};

use super::ExtensionHost;
use crate::extension::{ExtensionError, ExtensionResult, ProcessExit};
use crate::mcp::client::{ConnectContext, McpClient};
use crate::mcp::container::Container;
use crate::mcp::malware_check;
use crate::subprocess::spawn_long_lived_mcp_subprocess;
#[cfg(unix)]
use crate::subprocess::spawn_mcp_subprocess;

pub(super) async fn connect<C: super::ExtensionSpec>(
    host: &dyn ExtensionHost<C>,
    cmd: &str,
    args: &[String],
    envs: HashMap<String, String>,
    container: Option<&Container>,
    probe: bool,
    mut ctx: ConnectContext,
) -> ExtensionResult<McpClient> {
    malware_check::deny_if_malicious_cmd_args(cmd, args).await?;

    let mut command = match container {
        Some(container) => {
            ctx.docker_container = Some(container.id().to_string());
            tracing::info!(
                container = %container.id(),
                cmd = %cmd,
                "Starting stdio extension inside Docker container"
            );
            docker_exec(container, envs, cmd, args)
        }
        None => Command::new(host.resolve_command(cmd)).configure(|command| {
            command.args(args).envs(envs);
        }),
    };
    if let Some(path) = host.search_path() {
        command.env("PATH", path);
    }
    spawn_command(command, ctx, probe).await
}

pub fn docker_exec(
    container: &Container,
    envs: HashMap<String, String>,
    program: &str,
    args: &[String],
) -> Command {
    Command::new("docker").configure(|command| {
        command.arg("exec").arg("-i");
        for (key, value) in envs {
            command.arg("-e").arg(format!("{}={}", key, value));
        }
        command.arg(container.id()).arg(program).args(args);
    })
}

pub async fn spawn(command: Command, ctx: ConnectContext) -> ExtensionResult<McpClient> {
    spawn_command(command, ctx, false).await
}

async fn spawn_command(
    mut command: Command,
    ctx: ConnectContext,
    probe: bool,
) -> ExtensionResult<McpClient> {
    if ctx.working_dir.is_dir() {
        tracing::info!(
            "Setting MCP process working directory: {:?}",
            ctx.working_dir
        );
        command.current_dir(&ctx.working_dir);
    } else {
        tracing::warn!(
            "Working directory doesn't exist or isn't a directory: {:?}",
            ctx.working_dir
        );
    }

    if probe {
        // The probe runtime can exit before rmcp's asynchronous reap runs.
        command.kill_on_drop(true);
    }
    #[cfg(unix)]
    if probe {
        // The probe owns its runtime thread, so spawn and attach cleanup there
        // before a timeout can drop the connection future.
        let (child, stderr) = spawn_mcp_subprocess(command)?;
        return connect_transport(ProbeTransport(child), stderr, ctx).await;
    }
    let (transport, stderr) = spawn_long_lived_mcp_subprocess(command).await?;
    connect_transport(transport, stderr, ctx).await
}

async fn connect_transport(
    transport: impl Transport<RoleClient, Error = io::Error> + 'static,
    stderr: Option<ChildStderr>,
    ctx: ConnectContext,
) -> ExtensionResult<McpClient> {
    let mut stderr = stderr.ok_or_else(|| {
        ExtensionError::SetupError("failed to attach child process stderr".to_owned())
    })?;

    let stderr_task = tokio::spawn(async move {
        let mut all_stderr = Vec::new();
        stderr.read_to_end(&mut all_stderr).await?;
        Ok::<String, std::io::Error>(String::from_utf8_lossy(&all_stderr).into())
    });

    match McpClient::connect(transport, ctx).await {
        Ok(client) => Ok(client),
        Err(error) => Err(match stderr_task.await? {
            Ok(stderr_content) => ProcessExit::new(stderr_content, error).into(),
            Err(e) => e.into(),
        }),
    }
}

#[cfg(unix)]
struct ProbeTransport(TokioChildProcess);

#[cfg(unix)]
impl ProbeTransport {
    fn terminate_group(&self) {
        if let Some(pid) = self.0.id() {
            // SAFETY: the unreaped child owns the group created by configure_subprocess.
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
    }
}

#[cfg(unix)]
impl Drop for ProbeTransport {
    fn drop(&mut self) {
        self.terminate_group();
    }
}

#[cfg(unix)]
impl Transport<RoleClient> for ProbeTransport {
    type Error = io::Error;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        self.0.send(item)
    }

    fn receive(&mut self) -> impl Future<Output = Option<RxJsonRpcMessage<RoleClient>>> + Send {
        self.0.receive()
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        // The probe's shutdown deadline leaves Drop to kill a stalled group
        // before rmcp falls back to terminating the launcher.
        self.0.close()
    }
}
