use crate::client::{convert, process, AgentProcess, ConfigOption, McpServer, Snapshot};
use agent_client_protocol::schema::v1::{
    CancelNotification, ClientCapabilities, CloseSessionRequest, ContentBlock, ContentChunk,
    InitializeRequest, LoadSessionRequest, NewSessionRequest, PermissionOption, PromptRequest,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SessionConfigOption, SessionConfigValueId, SessionId, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionModeRequest, StopReason, TextContent, ToolCallContent,
    ToolCallStatus, ToolKind, Usage, AGENT_METHOD_NAMES,
};
use agent_client_protocol::schema::{MaybeUndefined, ProtocolVersion};
use agent_client_protocol::{Agent, ByteStreams, Client, ConnectTo, ConnectionTo, Responder};
use anyhow::{Context, Result};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, watch, OwnedMutexGuard};
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

pub(crate) type Observer = Box<dyn Fn(&SessionNotification) + Send + Sync>;

pub(crate) enum ClientRequest {
    NewSession {
        work_dir: PathBuf,
        mcp_servers: Vec<McpServer>,
        response_tx: oneshot::Sender<Result<()>>,
    },
    LoadSession {
        session_id: SessionId,
        work_dir: PathBuf,
        mcp_servers: Vec<McpServer>,
        response_tx: oneshot::Sender<Result<()>>,
    },
    SetMode {
        session_id: SessionId,
        mode_id: String,
        response_tx: oneshot::Sender<Result<()>>,
    },
    SetConfigOption {
        session_id: SessionId,
        config_id: String,
        value: String,
        response_tx: oneshot::Sender<Result<()>>,
    },
    Prompt {
        session_id: SessionId,
        content: Vec<ContentBlock>,
        response_tx: mpsc::UnboundedSender<PromptUpdate>,
        turn: OwnedMutexGuard<()>,
    },
    Cancel,
}

#[derive(Debug)]
pub(crate) enum PromptUpdate {
    Text(TextContent),
    Thought(String),
    ToolCallStart {
        id: String,
        name: String,
        kind: ToolKind,
        raw_input: Option<serde_json::Value>,
    },
    ToolCallComplete {
        id: String,
        raw_output: Option<serde_json::Value>,
        content: Option<Vec<ToolCallContent>>,
        is_error: bool,
    },
    PermissionRequest {
        request: Box<RequestPermissionRequest>,
        approval_id: String,
    },
    Complete(StopReason, Option<Usage>),
    Error(agent_client_protocol::Error),
}

#[derive(Debug, Default)]
pub(crate) struct AccumulatedToolCall {
    raw_output: Option<serde_json::Value>,
    content: Vec<ToolCallContent>,
}

impl AccumulatedToolCall {
    fn into_update(self, id: String, status: ToolCallStatus) -> PromptUpdate {
        PromptUpdate::ToolCallComplete {
            id,
            raw_output: self.raw_output,
            content: (!self.content.is_empty()).then_some(self.content),
            is_error: status == ToolCallStatus::Failed,
        }
    }
}

pub(crate) struct PendingPermission {
    pub(crate) responder: Responder<RequestPermissionResponse>,
    pub(crate) options: Vec<PermissionOption>,
    /// Also on the card. An agent can use a tool call ID again in a later turn.
    pub(crate) approval_id: String,
}

// Owned by the loop and not by `Shared`, so a loop that dies drops the sender and the
// prompt stream that reads from it ends.
type PromptSender = Arc<Mutex<Option<mpsc::UnboundedSender<PromptUpdate>>>>;

#[derive(Default)]
pub(crate) struct Shared {
    pub(crate) snapshot: watch::Sender<Snapshot>,
    pub(crate) pending_tool_updates: Mutex<HashMap<String, AccumulatedToolCall>>,
    pub(crate) permissions: Mutex<HashMap<String, PendingPermission>>,
    pub(crate) rejected: Mutex<HashSet<String>>,
    // Held from the moment a prompt is queued until the agent has answered it, so the
    // updates of a prompt that was cancelled cannot land in the one that follows.
    pub(crate) prompt_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) prompts_started: AtomicU64,
}

fn cancelled() -> RequestPermissionResponse {
    RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
}

// A request that is merely dropped is never answered, and the agent waits for it.
pub(crate) fn cancel_permissions(shared: &Shared) {
    let pending = std::mem::take(&mut *shared.permissions.lock().unwrap());
    for request in pending.into_values() {
        let _ = request.responder.respond(cancelled());
    }
}

impl Shared {
    fn update(&self, change: impl FnOnce(&mut Snapshot)) {
        self.snapshot.send_if_modified(|snapshot| {
            let mut changed = snapshot.clone();
            change(&mut changed);
            let modified = *snapshot != changed;
            *snapshot = changed;
            modified
        });
    }

    fn forward(&self, tx: &mpsc::UnboundedSender<PromptUpdate>, update: SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(ContentChunk {
                content: ContentBlock::Text(text),
                ..
            }) => {
                let _ = tx.send(PromptUpdate::Text(text));
            }
            SessionUpdate::AgentThoughtChunk(ContentChunk {
                content: ContentBlock::Text(TextContent { text, .. }),
                ..
            }) => {
                let _ = tx.send(PromptUpdate::Thought(text));
            }
            SessionUpdate::ToolCall(tool_call) => {
                let id = tool_call.tool_call_id.0.to_string();
                let terminal = is_terminal(tool_call.status);
                let accumulated = {
                    let mut buffer = self.pending_tool_updates.lock().unwrap();
                    let entry = buffer.entry(id.clone()).or_default();
                    if tool_call.raw_output.is_some() {
                        entry.raw_output = tool_call.raw_output;
                    }
                    entry.content.extend(tool_call.content);
                    terminal.then(|| buffer.remove(&id)).flatten()
                };
                // ACP has no canonical tool name, only a display title and a kind. The title
                // goes out as the name and the kind in the tool metadata.
                let _ = tx.send(PromptUpdate::ToolCallStart {
                    id: id.clone(),
                    name: tool_call.title,
                    kind: tool_call.kind,
                    raw_input: tool_call.raw_input,
                });
                if let Some(accumulated) = accumulated {
                    let _ = tx.send(accumulated.into_update(id, tool_call.status));
                }
            }
            SessionUpdate::ToolCallUpdate(update) => {
                let id = update.tool_call_id.0.to_string();
                let terminal_status = update.fields.status.filter(|status| is_terminal(*status));
                let accumulated = {
                    let mut buffer = self.pending_tool_updates.lock().unwrap();
                    let entry = buffer.entry(id.clone()).or_default();
                    if update.fields.raw_output.is_some() {
                        entry.raw_output = update.fields.raw_output;
                    }
                    entry
                        .content
                        .extend(update.fields.content.into_iter().flatten());
                    terminal_status.and_then(|_| buffer.remove(&id))
                };
                if let (Some(accumulated), Some(status)) = (accumulated, terminal_status) {
                    let _ = tx.send(accumulated.into_update(id, status));
                }
            }
            _ => {}
        }
    }
}

fn is_terminal(status: ToolCallStatus) -> bool {
    matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed)
}

fn is_mode(option: &ConfigOption) -> bool {
    option.category.as_deref() == Some("mode")
}

// An agent may report its mode both as a mode and as a config option, and tell the client
// about a change through one of them only.
fn set_mode(snapshot: &mut Snapshot, mode_id: &str) {
    if let Some(modes) = &mut snapshot.modes {
        modes.current = mode_id.to_string();
    }
    if let Some(option) = snapshot.config_options.iter_mut().find(|o| is_mode(o)) {
        option.current = mode_id.to_string();
    }
}

fn set_config_options(snapshot: &mut Snapshot, options: &[SessionConfigOption]) {
    snapshot.config_options = convert::config_options(options);
    if let (Some(modes), Some(option)) = (
        &mut snapshot.modes,
        snapshot.config_options.iter().find(|o| is_mode(o)),
    ) {
        modes.current.clone_from(&option.current);
    }
}

pub(crate) async fn spawn(
    process: AgentProcess,
    shared: Arc<Shared>,
    mut rx: mpsc::Receiver<ClientRequest>,
    init_tx: oneshot::Sender<Result<()>>,
) {
    let child = match process::spawn(&process) {
        Ok(child) => child,
        Err(e) => {
            tracing::error!("failed to spawn ACP process: {e}");
            let _ = init_tx.send(Err(e));
            return;
        }
    };

    match run_with_child(child, shared, &mut rx, init_tx).await {
        Ok(()) => tracing::debug!("ACP protocol loop exited cleanly"),
        Err(e) => tracing::error!(error = %e, "ACP protocol loop error"),
    }
}

async fn run_with_child(
    mut child: tokio::process::Child,
    shared: Arc<Shared>,
    rx: &mut mpsc::Receiver<ClientRequest>,
    init_tx: oneshot::Sender<Result<()>>,
) -> Result<()> {
    let stdin = child.stdin.take().context("no stdin")?;
    let stdout = child.stdout.take().context("no stdout")?;
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(process::forward_child_stderr(stderr));
    }
    let transport = ByteStreams::new(stdin.compat_write(), stdout.compat());
    let result = run(transport, shared, None, rx, init_tx).await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    result
}

pub(crate) async fn run(
    transport: impl ConnectTo<Client> + 'static,
    shared: Arc<Shared>,
    observer: Option<Observer>,
    rx: &mut mpsc::Receiver<ClientRequest>,
    init_tx: oneshot::Sender<Result<()>>,
) -> Result<()> {
    let prompt_tx = PromptSender::default();
    Client
        .builder()
        .on_receive_notification(
            {
                let shared = shared.clone();
                let prompt_tx = prompt_tx.clone();
                async move |notification: SessionNotification, _cx| {
                    let is_active_session = shared
                        .snapshot
                        .borrow()
                        .session_id
                        .as_deref()
                        .is_none_or(|id| id == notification.session_id.0.as_ref());
                    if !is_active_session {
                        return Ok(());
                    }
                    if let Some(observer) = &observer {
                        observer(&notification);
                    }
                    match &notification.update {
                        SessionUpdate::CurrentModeUpdate(update) => {
                            shared.update(|snapshot| set_mode(snapshot, &update.current_mode_id.0))
                        }
                        SessionUpdate::ConfigOptionUpdate(update) => shared.update(|snapshot| {
                            set_config_options(snapshot, &update.config_options)
                        }),
                        SessionUpdate::UsageUpdate(usage) => shared.update(|snapshot| {
                            snapshot.context_used = usage.used;
                            snapshot.context_size = usage.size;
                        }),
                        SessionUpdate::SessionInfoUpdate(info) => {
                            shared.update(|snapshot| match &info.title {
                                MaybeUndefined::Value(title) => {
                                    snapshot.title = Some(title.clone())
                                }
                                MaybeUndefined::Null => snapshot.title = None,
                                MaybeUndefined::Undefined => {}
                            })
                        }
                        SessionUpdate::AvailableCommandsUpdate(update) => {
                            shared.update(|snapshot| {
                                snapshot.commands = convert::commands(&update.available_commands);
                            })
                        }
                        _ => {}
                    }
                    let tx = prompt_tx.lock().unwrap().clone();
                    if let Some(tx) = tx {
                        shared.forward(&tx, notification.update);
                    }
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            {
                let shared = shared.clone();
                let prompt_tx = prompt_tx.clone();
                async move |request: RequestPermissionRequest, responder, _cx| {
                    let Some(tx) = prompt_tx.lock().unwrap().clone() else {
                        return responder.respond(cancelled());
                    };
                    let approval_id = uuid::Uuid::new_v4().to_string();
                    // `answer_permission` names the tool call and nothing else, so a request
                    // that took the place of an open one would get the answer to the first.
                    match shared
                        .permissions
                        .lock()
                        .unwrap()
                        .entry(request.tool_call.tool_call_id.0.to_string())
                    {
                        Entry::Occupied(_) => return responder.respond(cancelled()),
                        Entry::Vacant(open) => {
                            open.insert(PendingPermission {
                                responder,
                                options: request.options.clone(),
                                approval_id: approval_id.clone(),
                            });
                        }
                    }
                    if tx
                        .send(PromptUpdate::PermissionRequest {
                            request: Box::new(request),
                            approval_id,
                        })
                        .is_err()
                    {
                        cancel_permissions(&shared);
                    }
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(transport, async move |cx: ConnectionTo<Agent>| {
            handle_requests(cx, rx, shared, prompt_tx, init_tx).await
        })
        .await?;

    Ok(())
}

fn log_undelivered<E: std::fmt::Debug>(result: Result<(), E>, method: &str) {
    if let Err(e) = result {
        tracing::debug!(method, error = ?e, "response not delivered");
    }
}

fn method_error(method: &str, error: agent_client_protocol::Error) -> anyhow::Error {
    let message = format!("ACP {method} failed: {error}");
    anyhow::Error::new(convert::error(error)).context(message)
}

async fn handle_requests(
    cx: ConnectionTo<Agent>,
    rx: &mut mpsc::Receiver<ClientRequest>,
    shared: Arc<Shared>,
    prompt_tx: PromptSender,
    init_tx: oneshot::Sender<Result<()>>,
) -> Result<(), agent_client_protocol::Error> {
    let init_response = match cx
        .send_request(
            InitializeRequest::new(ProtocolVersion::V1)
                .client_capabilities(ClientCapabilities::new()),
        )
        .block_task()
        .await
    {
        Ok(response) => response,
        Err(err) => {
            let message = format!("ACP {} failed: {err}", AGENT_METHOD_NAMES.initialize);
            let _ = init_tx.send(Err(anyhow::anyhow!(message.clone())));
            return Err(agent_client_protocol::Error::internal_error().data(message));
        }
    };
    let capabilities = init_response.agent_capabilities;
    let supports_close = capabilities.session_capabilities.close.is_some();
    let supports_load = capabilities.load_session;
    log_undelivered(init_tx.send(Ok(())), AGENT_METHOD_NAMES.initialize);

    let mut session_ids: Vec<SessionId> = Vec::new();

    while let Some(request) = rx.recv().await {
        match request {
            ClientRequest::NewSession {
                work_dir,
                mcp_servers,
                response_tx,
            } => {
                // The new session's id is not known until the agent answers. Without a
                // session every update is accepted, so the ones it sends first are kept.
                let previous = shared.snapshot.borrow().clone();
                shared.update(|snapshot| *snapshot = Snapshot::default());
                let result = cx
                    .send_request(NewSessionRequest::new(work_dir).mcp_servers(
                        convert::mcp_servers(&mcp_servers, &capabilities.mcp_capabilities),
                    ))
                    .block_task()
                    .await
                    .map(|session| {
                        shared.update(|snapshot| {
                            snapshot.session_id = Some(session.session_id.0.to_string());
                            snapshot.modes = session.modes.as_ref().map(convert::modes);
                            if let Some(config_options) = &session.config_options {
                                snapshot.config_options = convert::config_options(config_options);
                            }
                        });
                        session_ids.push(session.session_id);
                    })
                    .map_err(|error| {
                        shared.snapshot.send_replace(previous);
                        method_error(AGENT_METHOD_NAMES.session_new, error)
                    });
                log_undelivered(response_tx.send(result), AGENT_METHOD_NAMES.session_new);
            }
            ClientRequest::LoadSession {
                session_id,
                work_dir,
                mcp_servers,
                response_tx,
            } => {
                let result = if supports_load {
                    // The agent replays the session while it loads, so its updates have to
                    // be accepted before the response arrives.
                    let previous = shared.snapshot.send_replace(Snapshot {
                        session_id: Some(session_id.0.to_string()),
                        ..Default::default()
                    });
                    match cx
                        .send_request(
                            LoadSessionRequest::new(session_id.clone(), work_dir).mcp_servers(
                                convert::mcp_servers(&mcp_servers, &capabilities.mcp_capabilities),
                            ),
                        )
                        .block_task()
                        .await
                    {
                        Ok(session) => {
                            shared.update(|snapshot| {
                                snapshot.modes = session.modes.as_ref().map(convert::modes);
                                if let Some(config_options) = &session.config_options {
                                    snapshot.config_options =
                                        convert::config_options(config_options);
                                }
                            });
                            session_ids.push(session_id);
                            Ok(())
                        }
                        Err(error) => {
                            shared.snapshot.send_replace(previous);
                            Err(convert::error(error).into())
                        }
                    }
                } else {
                    Err(anyhow::anyhow!("ACP agent does not support session/load"))
                };
                log_undelivered(response_tx.send(result), AGENT_METHOD_NAMES.session_load);
            }
            ClientRequest::SetMode {
                session_id,
                mode_id,
                response_tx,
            } => {
                let request =
                    cx.send_request(SetSessionModeRequest::new(session_id, mode_id.clone()));
                let shared = shared.clone();
                cx.spawn(async move {
                    let result = request
                        .block_task()
                        .await
                        .map(|_| shared.update(|snapshot| set_mode(snapshot, &mode_id)))
                        .map_err(|error| convert::error(error).into());
                    log_undelivered(
                        response_tx.send(result),
                        AGENT_METHOD_NAMES.session_set_mode,
                    );
                    Ok(())
                })?;
            }
            ClientRequest::SetConfigOption {
                session_id,
                config_id,
                value,
                response_tx,
            } => {
                let request = cx.send_request(SetSessionConfigOptionRequest::new(
                    session_id,
                    config_id,
                    SessionConfigValueId::new(value),
                ));
                let shared = shared.clone();
                cx.spawn(async move {
                    // The agent rebuilds the options that depend on the one that changed,
                    // such as the effort levels of a model, so the response replaces the
                    // whole list.
                    let result = request
                        .block_task()
                        .await
                        .map(|response| {
                            shared.update(|snapshot| {
                                set_config_options(snapshot, &response.config_options)
                            })
                        })
                        .map_err(|error| convert::error(error).into());
                    log_undelivered(
                        response_tx.send(result),
                        AGENT_METHOD_NAMES.session_set_config_option,
                    );
                    Ok(())
                })?;
            }
            ClientRequest::Prompt {
                session_id,
                content,
                response_tx,
                turn,
            } => {
                *prompt_tx.lock().unwrap() = Some(response_tx.clone());
                // Sent from the loop, so a cancel that is next in the queue reaches the
                // agent after the prompt it is meant for.
                let request = cx.send_request(PromptRequest::new(session_id, content));
                let prompt_tx = prompt_tx.clone();
                let shared = shared.clone();
                cx.spawn(async move {
                    let update = match request.block_task().await {
                        Ok(response) => {
                            PromptUpdate::Complete(response.stop_reason, response.usage)
                        }
                        Err(error) => PromptUpdate::Error(error),
                    };
                    log_undelivered(response_tx.send(update), AGENT_METHOD_NAMES.session_prompt);
                    *prompt_tx.lock().unwrap() = None;
                    cancel_permissions(&shared);
                    drop(turn);
                    Ok(())
                })?;
            }
            ClientRequest::Cancel => {
                let session_id = shared.snapshot.borrow().session_id.clone();
                if let Some(session_id) = session_id {
                    cx.send_notification(CancelNotification::new(session_id))?;
                }
                cancel_permissions(&shared);
            }
        }
    }

    // A session the agent can load is left open so a later run can resume it.
    if supports_close && !supports_load {
        for session_id in session_ids {
            if let Err(e) = cx
                .send_request(CloseSessionRequest::new(session_id.clone()))
                .block_task()
                .await
            {
                tracing::debug!(method = AGENT_METHOD_NAMES.session_close, session_id = %session_id, error = %e, "failed on shutdown");
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_new_error_preserves_auth_required_code() {
        let error = method_error(
            AGENT_METHOD_NAMES.session_new,
            agent_client_protocol::Error::auth_required(),
        );

        assert_eq!(
            error.to_string(),
            "ACP session/new failed: Authentication required"
        );
        assert!(error
            .downcast_ref::<crate::client::Error>()
            .unwrap()
            .is_auth_required());
    }

    #[test]
    fn session_new_error_preserves_non_authentication_code() {
        let error = method_error(
            AGENT_METHOD_NAMES.session_new,
            agent_client_protocol::Error::internal_error(),
        );

        assert_eq!(
            error.downcast_ref::<crate::client::Error>().unwrap().code,
            -32603
        );
    }
}
