use crate::client::AgentProcess;
use anyhow::{Context, Result};
use oi_kit_agent::subprocess::configure_subprocess;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use std::process::Stdio;
use tokio::io::AsyncReadExt;
use tokio::process::{ChildStderr, Command};

pub(crate) fn spawn(process: &AgentProcess) -> Result<Box<dyn ChildWrapper>> {
    let mut cmd = Command::new(&process.command);
    cmd.args(&process.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(command_dir) = process.command.parent() {
        // npm adapters commonly use `/usr/bin/env node`, while desktop PATH may omit their bin dir.
        let path = std::env::join_paths(
            std::iter::once(command_dir.to_path_buf()).chain(
                std::env::var_os("PATH")
                    .as_ref()
                    .map(std::env::split_paths)
                    .into_iter()
                    .flatten(),
            ),
        )?;
        cmd.env("PATH", path);
    }

    for key in &process.env_remove {
        cmd.env_remove(key);
    }

    configure_subprocess(&mut cmd);
    let mut cmd = CommandWrap::from(cmd);
    cmd.wrap(KillOnDrop);
    // On Windows the agent usually starts through a `.cmd` shim, so killing the direct child
    // would leave node, the agent and its MCP servers running. A job object ends the whole tree.
    // JobObject sets its own creation flags, so the no-window flag is passed again.
    #[cfg(windows)]
    {
        use process_wrap::tokio::{CreationFlags, JobObject};
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.wrap(CreationFlags(CREATE_NO_WINDOW)).wrap(JobObject);
    }
    cmd.spawn().context("failed to spawn ACP process")
}

pub(crate) async fn forward_child_stderr(mut stderr: ChildStderr) {
    // A child that never writes a newline (progress bars, binary data) must not grow the buffer without bound.
    const MAX_LINE_LEN: usize = 8192;
    const READ_CHUNK: usize = 1024;

    let mut line: Vec<u8> = Vec::with_capacity(256);
    let mut chunk = [0u8; READ_CHUNK];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                for &b in &chunk[..n] {
                    if b == b'\n' {
                        emit_stderr_line(&mut line);
                    } else {
                        line.push(b);
                        if line.len() >= MAX_LINE_LEN {
                            emit_stderr_line(&mut line);
                        }
                    }
                }
            }
            Err(e) => {
                tracing::debug!(target: "goose::acp::child::stderr", error = %e, "stderr read error");
                break;
            }
        }
    }
    emit_stderr_line(&mut line);
}

fn emit_stderr_line(line: &mut Vec<u8>) {
    if line.is_empty() {
        return;
    }
    let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
    tracing::info!(target: "goose::acp::child::stderr", "{}", String::from_utf8_lossy(trimmed));
    line.clear();
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::process::ChildStdout;

    async fn spawn_cmd_running_ping() -> (Box<dyn ChildWrapper>, ChildStdout) {
        let mut child = spawn(&AgentProcess {
            command: std::env::var_os("ComSpec").unwrap().into(),
            args: ["/c", "ping", "-t", "127.0.0.1"].map(String::from).to_vec(),
            env_remove: vec![],
        })
        .unwrap();
        let mut stdout = child.stdout().take().unwrap();
        // Only ping writes to stdout, so the first byte means the grandchild is running.
        stdout.read_exact(&mut [0u8; 1]).await.unwrap();
        (child, stdout)
    }

    #[tokio::test]
    async fn killing_an_agent_ends_its_process_tree_only() {
        let (mut released, mut released_stdout) = spawn_cmd_running_ping().await;
        let (mut other, mut other_stdout) = spawn_cmd_running_ping().await;
        let mut output = Vec::new();

        Box::into_pin(released.kill()).await.unwrap();
        // ping inherits the stdout pipe from cmd, so the pipe closes only when ping is gone too.
        tokio::time::timeout(
            Duration::from_secs(10),
            released_stdout.read_to_end(&mut output),
        )
        .await
        .expect("ping kept running after its agent was killed")
        .unwrap();

        assert!(
            tokio::time::timeout(
                Duration::from_secs(2),
                other_stdout.read_to_end(&mut output)
            )
            .await
            .is_err(),
            "killing one agent ended another agent's processes"
        );
        Box::into_pin(other.kill()).await.unwrap();
    }
}
