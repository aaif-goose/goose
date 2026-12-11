use std::collections::HashMap;
use std::future::Future;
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
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use super::ExtensionHost;
use crate::extension::{ExtensionError, ExtensionResult, ProcessExit};
use crate::mcp::client::{
    fan_out_notification, ConnectContext, Error, McpCallContext, McpClient, McpClientTrait,
};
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
    let notification_subscribers = Arc::new(Mutex::new(Vec::new()));
    forward_notifications(&client, Arc::clone(&notification_subscribers)).await;
    Ok(RestartingClient {
        key,
        server_info: client.get_info().cloned(),
        command: Box::new(command),
        ctx,
        notification_subscribers,
        current: RwLock::new(Arc::new(client)),
        restarts: std::sync::Mutex::new(Vec::new()),
    })
}

/// Subscribers outlive the process, so a restarted server's notifications
/// reach those who subscribed before it exited.
async fn forward_notifications(client: &McpClient, subscribers: Subscribers) {
    let mut receiver = client.subscribe().await;
    tokio::spawn(async move {
        while let Some(notification) = receiver.recv().await {
            fan_out_notification(&mut *subscribers.lock().await, notification);
        }
    });
}

type Subscribers = Arc<Mutex<Vec<mpsc::Sender<ServerNotification>>>>;

/// Restarts the server on the next request after its process exits. The
/// request that was in flight is not replayed: it may already have run.
/// The server info, and so the instructions, stay those of the first process.
pub(super) struct RestartingClient {
    key: String,
    server_info: Option<InitializeResult>,
    command: Box<dyn Fn() -> Command + Send + Sync>,
    ctx: ConnectContext,
    notification_subscribers: Subscribers,
    current: RwLock<Arc<McpClient>>,
    /// Kept apart from `current`, which a restart holds while the new process
    /// starts, so a failed request can report the budget without waiting.
    restarts: std::sync::Mutex<Vec<Instant>>,
}

fn restarts_spent(restarts: &mut Vec<Instant>) -> bool {
    let now = Instant::now();
    restarts.retain(|restart| now.duration_since(*restart) < RESTART_WINDOW);
    restarts.len() >= MAX_RESTARTS
}

impl RestartingClient {
    async fn request<T, F, Fut>(&self, cancel_token: CancellationToken, op: F) -> Result<T, Error>
    where
        T: Send,
        F: FnOnce(Arc<McpClient>, CancellationToken) -> Fut + Send,
        Fut: Future<Output = Result<T, Error>> + Send,
    {
        let client = self.client(&cancel_token).await?;
        match op(client, cancel_token).await {
            // A request written just as the process dies fails on the broken pipe.
            Err(Error::TransportClosed | Error::TransportSend(_)) => Err(self.exited()),
            result => result,
        }
    }

    /// Cancelling the request also stops waiting for a restart another request started.
    async fn client(&self, cancel_token: &CancellationToken) -> Result<Arc<McpClient>, Error> {
        tokio::select! {
            client = self.running_client() => client,
            _ = cancel_token.cancelled() => Err(Error::Cancelled { reason: None }),
        }
    }

    async fn running_client(&self) -> Result<Arc<McpClient>, Error> {
        let client = Arc::clone(&*self.current.read().await);
        if !client.is_closed().await {
            return Ok(client);
        }
        let mut current = self.current.write().await;
        if !current.is_closed().await {
            return Ok(Arc::clone(&current));
        }
        {
            let mut restarts = self.restarts.lock().expect("restarts mutex poisoned");
            if restarts_spent(&mut restarts) {
                return Err(self.out_of_restarts());
            }
            restarts.push(Instant::now());
        }
        let client =
            match tokio::time::timeout(self.ctx.timeout, spawn((self.command)(), self.ctx.clone()))
                .await
            {
                Ok(Ok(client)) => client,
                Ok(Err(error)) => return Err(self.not_restarted(error.to_string())),
                Err(_) => {
                    return Err(self.not_restarted(format!(
                        "it did not start within {}s",
                        self.ctx.timeout.as_secs()
                    )))
                }
            };
        tracing::warn!(extension = %self.key, "restarted stdio extension after it exited");
        forward_notifications(&client, Arc::clone(&self.notification_subscribers)).await;
        self.ctx.tools_version.fetch_add(1, Ordering::SeqCst);
        *current = Arc::new(client);
        Ok(Arc::clone(&current))
    }

    fn exited(&self) -> Error {
        if restarts_spent(&mut self.restarts.lock().expect("restarts mutex poisoned")) {
            return self.out_of_restarts();
        }
        Error::McpError(ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            format!(
                "extension '{}' exited; it will be restarted on the next call",
                self.key
            ),
            None,
        ))
    }

    fn out_of_restarts(&self) -> Error {
        self.not_restarted(format!(
            "it was already restarted {MAX_RESTARTS} times in the last {}s",
            RESTART_WINDOW.as_secs()
        ))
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
        self.request(cancel_token, |client, cancel_token| async move {
            client
                .list_tools(session_id, next_cursor, cancel_token)
                .await
        })
        .await
    }

    async fn call_tool(
        &self,
        ctx: &McpCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        self.request(cancel_token, |client, cancel_token| async move {
            client.call_tool(ctx, name, arguments, cancel_token).await
        })
        .await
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
        self.request(cancel_token, |client, cancel_token| async move {
            client
                .list_resources(session_id, next_cursor, cancel_token)
                .await
        })
        .await
    }

    async fn read_resource(
        &self,
        session_id: &str,
        uri: &str,
        cancel_token: CancellationToken,
    ) -> Result<ReadResourceResult, Error> {
        self.request(cancel_token, |client, cancel_token| async move {
            client.read_resource(session_id, uri, cancel_token).await
        })
        .await
    }

    async fn list_prompts(
        &self,
        session_id: &str,
        next_cursor: Option<String>,
        cancel_token: CancellationToken,
    ) -> Result<ListPromptsResult, Error> {
        self.request(cancel_token, |client, cancel_token| async move {
            client
                .list_prompts(session_id, next_cursor, cancel_token)
                .await
        })
        .await
    }

    async fn get_prompt(
        &self,
        session_id: &str,
        name: &str,
        arguments: Value,
        cancel_token: CancellationToken,
    ) -> Result<GetPromptResult, Error> {
        self.request(cancel_token, |client, cancel_token| async move {
            client
                .get_prompt(session_id, name, arguments, cancel_token)
                .await
        })
        .await
    }

    async fn subscribe(&self) -> mpsc::Receiver<ServerNotification> {
        let (sender, receiver) = mpsc::channel(16);
        self.notification_subscribers.lock().await.push(sender);
        receiver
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
