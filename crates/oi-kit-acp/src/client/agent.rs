use crate::client::connection::{self, ClientRequest, Observer, PromptUpdate, Shared};
use crate::client::convert;
use agent_client_protocol::schema::v1::{ErrorCode, SessionId};
use agent_client_protocol::ByteStreams;
use anyhow::{Context, Result};
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use oi_kit_provider_types::conversation::message::{Message, TOOL_META_EXTERNAL_DISPATCH_KEY};
use oi_kit_provider_types::conversation::token_usage::Usage;
use oi_kit_provider_types::permission::Permission;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock as RmcpContent, Role};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::JoinHandle;
use tokio::sync::{mpsc, oneshot, watch};

pub struct AgentProcess {
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env_remove: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum McpServer {
    Stdio {
        name: String,
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
    Http {
        name: String,
        url: String,
        headers: Vec<(String, String)>,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub session_id: Option<String>,
    pub title: Option<String>,
    pub commands: Vec<AgentCommand>,
    pub modes: Option<Modes>,
    pub config_options: Vec<ConfigOption>,
    pub context_used: u64,
    pub context_size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentCommand {
    pub name: String,
    pub description: String,
    pub input_hint: Option<String>,
}

/// `available` holds `(id, name)` pairs.
#[derive(Clone, Debug, PartialEq)]
pub struct Modes {
    pub current: String,
    pub available: Vec<(String, String)>,
}

/// A select option; the agent's other kinds of option are left out. `category` is the
/// protocol's name for it, such as `mode`, `model` or `thought_level`. `values` holds
/// `(value, label)` pairs.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub category: Option<String>,
    pub current: String,
    pub values: Vec<(String, String)>,
}

#[derive(Debug)]
pub enum TurnEvent {
    Message(Message),
    Permission {
        id: String,
        card: Message,
    },
    /// `stop_reason` is the protocol's name for it, such as `end_turn` or `cancelled`.
    End {
        stop_reason: String,
        usage: Option<Usage>,
    },
    Failed(Error),
}

#[derive(Clone, Debug)]
pub struct Error {
    pub code: i32,
    pub message: String,
    pub data: Option<serde_json::Value>,
}

impl Error {
    pub fn is_auth_required(&self) -> bool {
        self.code == i32::from(ErrorCode::AuthRequired)
    }

    pub fn is_invalid_params(&self) -> bool {
        self.code == i32::from(ErrorCode::InvalidParams)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_empty() {
            write!(f, "{}", self.code)?;
        } else {
            write!(f, "{}", self.message)?;
        }
        if let Some(data) = &self.data {
            let pretty = serde_json::to_string_pretty(data).unwrap_or_else(|_| data.to_string());
            write!(f, ": {pretty}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

// tokio I/O handles can't move between runtimes, so the child process must be
// spawned inside the OS thread. This closure lets start() share all other logic.
type ClientLoopFn = Box<
    dyn FnOnce(
            Arc<Shared>,
            mpsc::Receiver<ClientRequest>,
            oneshot::Sender<Result<()>>,
            oneshot::Receiver<()>,
        ) -> BoxFuture<'static, ()>
        + Send,
>;

fn fresh_text_run() -> (String, i64) {
    (
        uuid::Uuid::new_v4().to_string(),
        chrono::Utc::now().timestamp(),
    )
}

struct OpenPrompt {
    updates: mpsc::UnboundedReceiver<PromptUpdate>,
    shared: Arc<Shared>,
    number: u64,
}

impl Drop for OpenPrompt {
    fn drop(&mut self) {
        // Closed first: a request that is stored after the others were withdrawn then
        // fails to reach this stream, and the client withdraws it.
        self.updates.close();
        // A stream can outlive its turn, and the requests that are open by then belong
        // to a later prompt.
        if self.shared.prompts_started.load(Ordering::Acquire) == self.number {
            connection::cancel_permissions(&self.shared);
        }
    }
}

pub struct AcpAgent {
    tx: Option<mpsc::Sender<ClientRequest>>,
    cancel_tx: Option<oneshot::Sender<()>>,
    loop_thread: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
}

impl AcpAgent {
    pub async fn connect(process: AgentProcess) -> Result<Self> {
        Self::start(Box::new(|shared, rx, init_tx, mut cancel_rx| {
            Box::pin(async move {
                tokio::select! {
                    biased;
                    _ = &mut cancel_rx => {}
                    _ = connection::spawn(process, shared, rx, init_tx) => {}
                }
            })
        }))
        .await
    }

    pub async fn connect_with_streams(
        outgoing: impl futures::AsyncWrite + Send + 'static,
        incoming: impl futures::AsyncRead + Send + 'static,
    ) -> Result<Self> {
        Self::connect_observed(outgoing, incoming, None).await
    }

    pub(crate) async fn connect_observed(
        outgoing: impl futures::AsyncWrite + Send + 'static,
        incoming: impl futures::AsyncRead + Send + 'static,
        observer: Option<Observer>,
    ) -> Result<Self> {
        Self::start(Box::new(move |shared, mut rx, init_tx, mut cancel_rx| {
            Box::pin(async move {
                let transport = ByteStreams::new(outgoing, incoming);
                tokio::select! {
                    biased;
                    _ = &mut cancel_rx => {}
                    result = connection::run(transport, shared, observer, &mut rx, init_tx) => {
                        if let Err(e) = result {
                            tracing::error!("ACP protocol error: {e}");
                        }
                    }
                }
            })
        }))
        .await
    }

    async fn start(run: ClientLoopFn) -> Result<Self> {
        let (tx, rx) = mpsc::channel(32);
        let (init_tx, init_rx) = oneshot::channel();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let shared = Arc::new(Shared::default());
        let client_loop = run(shared.clone(), rx, init_tx, cancel_rx);
        let loop_thread = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to build ACP client runtime")
                .block_on(client_loop)
        });
        let agent = Self {
            tx: Some(tx),
            cancel_tx: Some(cancel_tx),
            loop_thread: Some(loop_thread),
            shared,
        };

        init_rx
            .await
            .context("ACP client initialization cancelled")??;

        Ok(agent)
    }

    async fn send(&self, request: ClientRequest) -> Result<()> {
        self.tx
            .as_ref()
            .unwrap()
            .send(request)
            .await
            .ok()
            .context("ACP client is unavailable")
    }

    fn session_id(&self) -> Result<SessionId> {
        self.shared
            .snapshot
            .borrow()
            .session_id
            .clone()
            .map(SessionId::new)
            .context("no ACP session is open")
    }

    pub async fn open_new(&self, work_dir: &Path, mcp_servers: &[McpServer]) -> Result<()> {
        let (response_tx, response_rx) = oneshot::channel();
        self.send(ClientRequest::NewSession {
            work_dir: work_dir.to_path_buf(),
            mcp_servers: mcp_servers.to_vec(),
            response_tx,
        })
        .await?;
        response_rx
            .await
            .context("ACP session creation cancelled")?
    }

    pub async fn open_load(
        &self,
        session_id: &str,
        work_dir: &Path,
        mcp_servers: &[McpServer],
    ) -> Result<()> {
        let (response_tx, response_rx) = oneshot::channel();
        self.send(ClientRequest::LoadSession {
            session_id: SessionId::new(session_id),
            work_dir: work_dir.to_path_buf(),
            mcp_servers: mcp_servers.to_vec(),
            response_tx,
        })
        .await?;
        response_rx.await.context("ACP session load cancelled")?
    }

    pub async fn set_mode(&self, mode_id: &str) -> Result<()> {
        let (response_tx, response_rx) = oneshot::channel();
        self.send(ClientRequest::SetMode {
            session_id: self.session_id()?,
            mode_id: mode_id.to_string(),
            response_tx,
        })
        .await?;
        response_rx.await.context("ACP request cancelled")?
    }

    pub async fn set_config_option(&self, id: &str, value: &str) -> Result<()> {
        let (response_tx, response_rx) = oneshot::channel();
        self.send(ClientRequest::SetConfigOption {
            session_id: self.session_id()?,
            config_id: id.to_string(),
            value: value.to_string(),
            response_tx,
        })
        .await?;
        response_rx.await.context("ACP request cancelled")?
    }

    /// Text and image content of `input` is sent; other content is ignored. Waits until
    /// the agent has answered the prompt before this one, also when that was cancelled.
    pub async fn prompt(&self, input: &Message) -> Result<BoxStream<'static, TurnEvent>> {
        let shared = self.shared.clone();
        let turn = shared.prompt_lock.clone().lock_owned().await;
        shared.pending_tool_updates.lock().unwrap().clear();
        shared.rejected.lock().unwrap().clear();

        let number = shared.prompts_started.fetch_add(1, Ordering::AcqRel) + 1;

        let (response_tx, updates) = mpsc::unbounded_channel();
        let mut open = OpenPrompt {
            updates,
            shared,
            number,
        };
        self.send(ClientRequest::Prompt {
            session_id: self.session_id()?,
            content: convert::prompt_content(input),
            response_tx,
            turn,
        })
        .await?;

        Ok(Box::pin(async_stream::stream! {
            // One id and timestamp per contiguous run, so a client can join the chunks into one message.
            let mut text_run: Option<(String, i64)> = None;
            let mut thought_run: Option<(String, i64)> = None;

            while let Some(update) = open.updates.recv().await {
                match update {
                    PromptUpdate::Text(text) => {
                        let (id, created) = text_run.get_or_insert_with(fresh_text_run).clone();
                        yield TurnEvent::Message(convert::text_message(text, id, created));
                    }
                    PromptUpdate::Thought(text) => {
                        let (id, created) = thought_run.get_or_insert_with(fresh_text_run).clone();
                        yield TurnEvent::Message(
                            Message::new(Role::Assistant, created, vec![])
                                .with_thinking(text, "")
                                .with_visibility(true, false)
                                .with_id(id),
                        );
                    }
                    PromptUpdate::ToolCallStart { id, name, kind, raw_input } => {
                        text_run = None;
                        thought_run = None;
                        let mut params = CallToolRequestParams::new(name);
                        if let Some(serde_json::Value::Object(arguments)) = raw_input {
                            params = params.with_arguments(arguments);
                        }
                        let tool_meta = serde_json::json!({
                            TOOL_META_EXTERNAL_DISPATCH_KEY: true,
                            "goose.acp.kind": kind,
                        });
                        yield TurnEvent::Message(Message::assistant().with_tool_request_with_metadata(
                            id,
                            Ok(params),
                            None,
                            Some(tool_meta),
                        ));
                    }
                    PromptUpdate::ToolCallComplete { id, raw_output, content, is_error } => {
                        text_run = None;
                        thought_run = None;
                        let denied = open.shared.rejected.lock().unwrap().remove(&id);
                        let result = if denied {
                            CallToolResult::error(vec![RmcpContent::text("Tool call was denied.")])
                        } else if is_error {
                            CallToolResult::error(convert::tool_call_content(content, raw_output))
                        } else {
                            CallToolResult::success(convert::tool_call_content(content, raw_output))
                        };
                        yield TurnEvent::Message(Message::user().with_tool_response(id, Ok(result)));
                    }
                    PromptUpdate::PermissionRequest { request, approval_id } => {
                        text_run = None;
                        thought_run = None;
                        yield TurnEvent::Permission {
                            id: request.tool_call.tool_call_id.0.to_string(),
                            card: convert::permission_card(&request, approval_id),
                        };
                    }
                    PromptUpdate::Complete(stop_reason, usage) => {
                        yield TurnEvent::End {
                            stop_reason: convert::stop_reason(stop_reason),
                            usage: usage.map(|usage| {
                                Usage::new(
                                    Some(usage.input_tokens as i64),
                                    Some(usage.output_tokens as i64),
                                    Some(usage.total_tokens as i64),
                                )
                            }),
                        };
                        break;
                    }
                    PromptUpdate::Error(error) => {
                        yield TurnEvent::Failed(convert::error(error));
                        break;
                    }
                }
            }
        }))
    }

    /// False when no request with this id is waiting for an answer.
    pub async fn answer_permission(&self, id: &str, permission: Permission) -> bool {
        self.answer_if(id, permission, |_| true)
    }

    /// Like `answer_permission`, for the request whose card has this approval ID and no other.
    pub async fn answer_permission_request(
        &self,
        id: &str,
        approval_id: &str,
        permission: Permission,
    ) -> bool {
        self.answer_if(id, permission, |request| request.approval_id == approval_id)
    }

    fn answer_if(
        &self,
        id: &str,
        permission: Permission,
        matches: impl FnOnce(&connection::PendingPermission) -> bool,
    ) -> bool {
        let request = {
            let mut open = self.shared.permissions.lock().unwrap();
            if !open.get(id).is_some_and(matches) {
                return false;
            }
            open.remove(id)
        };
        let Some(request) = request else {
            return false;
        };
        if matches!(
            permission,
            Permission::DenyOnce | Permission::AlwaysDeny | Permission::Cancel
        ) {
            self.shared.rejected.lock().unwrap().insert(id.to_string());
        }
        let _ = request
            .responder
            .respond(convert::permission_response(&request.options, permission));
        true
    }

    pub async fn cancel(&self) {
        if self.shared.prompt_lock.try_lock().is_err() {
            let _ = self.send(ClientRequest::Cancel).await;
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.shared.snapshot.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Snapshot> {
        self.shared.snapshot.subscribe()
    }

    /// Stops the client without waiting for the agent, which may never answer. Nothing
    /// more is sent to it, so its sessions are not closed.
    pub fn abandon(mut self) {
        self.stop_without_waiting();
    }

    fn stop_without_waiting(&mut self) {
        if let Some(cancel_tx) = self.cancel_tx.take() {
            let _ = cancel_tx.send(());
        }
        if let Some(thread) = self.loop_thread.take() {
            std::thread::spawn(move || join(thread));
        }
    }
}

fn join(thread: JoinHandle<()>) {
    if let Err(error) = thread.join() {
        tracing::debug!("ACP client thread panicked: {error:?}");
    }
}

impl Drop for AcpAgent {
    fn drop(&mut self) {
        self.tx.take();
        if self.shared.snapshot.borrow().session_id.is_none() {
            // An agent that is given up on while it connects may never answer, and has no
            // session to close.
            self.stop_without_waiting();
        } else if let Some(thread) = self.loop_thread.take() {
            // Not cancelled, so the loop gets to close its sessions.
            join(thread);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn startup_cleanup_does_not_block_while_the_client_loop_stops() {
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let client_thread = std::thread::spawn(move || release_rx.recv().unwrap());
        let agent = AcpAgent {
            tx: None,
            cancel_tx: None,
            loop_thread: Some(client_thread),
            shared: Arc::default(),
        };
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
        let drop_thread = std::thread::spawn(move || {
            drop(agent);
            dropped_tx.send(()).unwrap();
        });

        let returned_without_joining = dropped_rx
            .recv_timeout(std::time::Duration::from_millis(100))
            .is_ok();
        release_tx.send(()).unwrap();
        drop_thread.join().unwrap();

        assert!(returned_without_joining);
    }

    #[tokio::test]
    async fn cancelling_start_stops_client_loop() {
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_in_loop = stopped.clone();
        let start = AcpAgent::start(Box::new(move |_, _, init_tx, cancel_rx| {
            Box::pin(async move {
                let _init_tx = init_tx;
                let _ = cancel_rx.await;
                stopped_in_loop.store(true, Ordering::SeqCst);
            })
        }));

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), start)
                .await
                .is_err()
        );
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !stopped.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}
