use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::model::{
    CallToolResult, ErrorCode, ErrorData, GetPromptResult, InitializeResult, JsonObject,
    ListPromptsResult, ListResourcesResult, ListToolsResult, ReadResourceResult,
    ServerNotification,
};
use rmcp::transport::ConfigureCommandExt;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{mpsc, RwLock};
use tokio_util::sync::CancellationToken;

use super::ExtensionHost;
use crate::extension::{ExtensionError, ExtensionResult, ProcessExit};
use crate::mcp::client::{ConnectContext, Error, McpCallContext, McpClient, McpClientTrait};
use crate::mcp::container::Container;
use crate::mcp::malware_check;
use crate::subprocess::spawn_long_lived_mcp_subprocess;

/// A server that exits is restarted on its next request, at most this many
/// times per window, so one that dies on startup is not restarted in a loop.
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(60);

pub(super) async fn connect<C: super::ExtensionSpec>(
    host: &dyn ExtensionHost<C>,
    key: String,
    cmd: &str,
    args: &[String],
    envs: HashMap<String, String>,
    container: Option<&Container>,
    mut ctx: ConnectContext,
) -> ExtensionResult<RestartingClient> {
    malware_check::deny_if_malicious_cmd_args(cmd, args).await?;

    if let Some(container) = container {
        ctx.docker_container = Some(container.id().to_string());
        tracing::info!(
            container = %container.id(),
            cmd = %cmd,
            "Starting stdio extension inside Docker container"
        );
    }
    let program = host.resolve_command(cmd);
    let path = host.search_path();
    let container = container.cloned();
    let cmd = cmd.to_string();
    let args = args.to_vec();
    let command = move || {
        let mut command = match &container {
            Some(container) => docker_exec(container, envs.clone(), &cmd, &args),
            None => Command::new(&program).configure(|command| {
                command.args(&args).envs(&envs);
            }),
        };
        if let Some(path) = &path {
            command.env("PATH", path);
        }
        command
    };
    let client = spawn(command(), ctx.clone()).await?;
    Ok(RestartingClient {
        key,
        server_info: client.get_info().cloned(),
        command: Box::new(command),
        ctx,
        current: RwLock::new(Running {
            client: Arc::new(client),
            restarts: Vec::new(),
        }),
    })
}

/// Restarts the server on the next request after its process exits. The
/// request that was in flight is not replayed: it may already have run.
pub(super) struct RestartingClient {
    key: String,
    server_info: Option<InitializeResult>,
    command: Box<dyn Fn() -> Command + Send + Sync>,
    ctx: ConnectContext,
    current: RwLock<Running>,
}

struct Running {
    client: Arc<McpClient>,
    restarts: Vec<Instant>,
}

impl RestartingClient {
    async fn client(&self) -> Result<Arc<McpClient>, Error> {
        let client = Arc::clone(&self.current.read().await.client);
        if !client.is_closed().await {
            return Ok(client);
        }
        let mut current = self.current.write().await;
        if !current.client.is_closed().await {
            return Ok(Arc::clone(&current.client));
        }
        let now = Instant::now();
        current
            .restarts
            .retain(|restart| now.duration_since(*restart) < RESTART_WINDOW);
        if current.restarts.len() >= MAX_RESTARTS {
            return Err(self.not_restarted(format!(
                "it was already restarted {MAX_RESTARTS} times in the last minute"
            )));
        }
        current.restarts.push(now);
        let client = spawn((self.command)(), self.ctx.clone())
            .await
            .map_err(|error| self.not_restarted(error.to_string()))?;
        tracing::info!(extension = %self.key, "restarted stdio extension after it exited");
        self.ctx.tools_version.fetch_add(1, Ordering::SeqCst);
        current.client = Arc::new(client);
        Ok(Arc::clone(&current.client))
    }

    fn not_restarted(&self, reason: String) -> Error {
        Error::McpError(ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            format!(
                "extension '{}' exited and could not be restarted: {reason}",
                self.key
            ),
            None,
        ))
    }
}

#[async_trait::async_trait]
impl McpClientTrait for RestartingClient {
    async fn list_tools(
        &self,
        session_id: &str,
        next_cursor: Option<String>,
        cancel_token: CancellationToken,
    ) -> Result<ListToolsResult, Error> {
        self.client()
            .await?
            .list_tools(session_id, next_cursor, cancel_token)
            .await
    }

    async fn call_tool(
        &self,
        ctx: &McpCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        self.client()
            .await?
            .call_tool(ctx, name, arguments, cancel_token)
            .await
            .map_err(|error| match error {
                Error::TransportClosed => Error::McpError(ErrorData::new(
                    ErrorCode::INTERNAL_ERROR,
                    format!(
                        "extension '{}' exited; it will be restarted on the next call",
                        self.key
                    ),
                    None,
                )),
                error => error,
            })
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        self.server_info.as_ref()
    }

    async fn list_resources(
        &self,
        session_id: &str,
        next_cursor: Option<String>,
        cancel_token: CancellationToken,
    ) -> Result<ListResourcesResult, Error> {
        self.client()
            .await?
            .list_resources(session_id, next_cursor, cancel_token)
            .await
    }

    async fn read_resource(
        &self,
        session_id: &str,
        uri: &str,
        cancel_token: CancellationToken,
    ) -> Result<ReadResourceResult, Error> {
        self.client()
            .await?
            .read_resource(session_id, uri, cancel_token)
            .await
    }

    async fn list_prompts(
        &self,
        session_id: &str,
        next_cursor: Option<String>,
        cancel_token: CancellationToken,
    ) -> Result<ListPromptsResult, Error> {
        self.client()
            .await?
            .list_prompts(session_id, next_cursor, cancel_token)
            .await
    }

    async fn get_prompt(
        &self,
        session_id: &str,
        name: &str,
        arguments: Value,
        cancel_token: CancellationToken,
    ) -> Result<GetPromptResult, Error> {
        self.client()
            .await?
            .get_prompt(session_id, name, arguments, cancel_token)
            .await
    }

    async fn subscribe(&self) -> mpsc::Receiver<ServerNotification> {
        match self.client().await {
            Ok(client) => client.subscribe().await,
            Err(_) => mpsc::channel(1).1,
        }
    }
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

pub async fn spawn(mut command: Command, ctx: ConnectContext) -> ExtensionResult<McpClient> {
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

    let (transport, mut stderr) = spawn_long_lived_mcp_subprocess(command).await?;
    let mut stderr = stderr.take().ok_or_else(|| {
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
