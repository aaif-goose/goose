//! Scripted ACP downstream agent for router-acp protocol tests.
//!
//! Behavior is controlled by environment variables:
//!
//! - `MOCK_NAME`: agent name (default `mock`)
//! - `MOCK_MODELS`: comma-separated model ids exposed as a `category: model`
//!   select config option (default `m1,m2`); the first is current
//! - `MOCK_AUTH_REQUIRED=1`: `session/new` returns `auth_required` until
//!   `authenticate` is called (any method id; advertised as `mock-login`)
//! - `MOCK_AUTH_HANG=1`: `authenticate` is logged and never answered, like
//!   an adapter waiting on an interactive sign-in
//! - `MOCK_FAIL_NEW_AFTER=<n>`: `session/new` fails after the first n
//!   successes (probe succeeds, pin-time creation fails)
//! - `MOCK_IGNORE_SET_CONFIG=1`: `set_config_option` silently keeps the old
//!   model (verification must catch this)
//! - `MOCK_EXIT_AFTER_INIT=1`: process exits shortly after initialize
//! - `MOCK_EXIT_ON_PROMPT=1`: process exits on receiving a prompt
//! - `MOCK_EXIT_AFTER_TOOLS=1`: exits after tool directives, without message text
//! - `MOCK_EXIT_AFTER_OUTPUT=1`: exits after tools and a partial message
//! - `MOCK_CAPS_IMAGE=1`: advertise the image prompt capability
//! - `MOCK_EFFORT_OPTION=<id>`: with `MOCK_NATIVE_EFFORTS`, name the native effort
//!   option `<id>` instead of `reasoning_effort` (Antigravity's is `thought_level`)
//! - `MOCK_LOG`: append JSONL events (initialize/authenticate/new/
//!   set_config/prompt/cancel) for test assertions
//! - `MOCK_MCP_HTTP=1`: advertise HTTP MCP support; `session_new` events log
//!   every HTTP server (`mcpHttp`) and the process's `CLAUDE_CONFIG_DIR`
//! - `MOCK_LIST_DELEGATE_TOOLS=1`: during `session/new`, call `tools/list` on
//!   the `router-delegate` MCP server and log the names. This is the Codex
//!   adapter's timing: list happens before the router commits `session.pin`.
//! - `MOCK_PRECLASS_JSON`: when a prompt contains `[kory pre-classifier]`,
//!   reply with this JSON body (pre-classifier evaluator tests)
//! - `MOCK_PRECLASS_TOOL=1`: pre-classifier prompts emit a tool call before
//!   replying (execution-safety regression tests)
//! - `MOCK_PRECLASS_CALLBACK=1`: pre-classifier prompts also request a
//!   permission callback (which the router must reject)
//! - `MOCK_PRECLASS_HANG=1`: pre-classifier prompts never respond and stream
//!   nothing, while the process stays alive and healthy. This is the wedge that
//!   used to hang a session forever: alive means no EOF, silent means no
//!   progress, so neither of the old interrupts could fire.
//!
//! Prompt text directives:
//! - `PERM` — request permission from the client, echo the outcome
//! - `PLAN:<a,b!,c#>` — emit a plan (todo list) snapshot; bare entries are
//!   pending, `!` marks in-progress, `#` marks completed
//! - `ELICIT:<question>` — ask the client a single-select question via
//!   `elicitation/create`, echo the outcome
//! - `XAI_ASK:<question>` — send Grok's raw `_x.ai/ask_user_question`
//!   extension request and echo the raw reply
//! - `READFILE:<path>` — fs/read_text_file via the client, echo contents
//! - `SLEEP:<ms>` — wait, honoring `session/cancel`
//! - `WAIT_FILE:<path>` — on its own line: wait until `<path>` exists (at
//!   most 60 s), honoring `session/cancel`; a test releases the turn by
//!   creating the file
//! - `TEXT:<message>` — stream text before the remaining directives
//! - `HANG_IGNORING_CANCEL` — go silent forever and ignore `session/cancel`
//! - `RUN_SILENT:<secs>` — open an execute tool call, run `/bin/sleep <secs>`
//!   as this process's child with no frames until it exits, then complete
//!   the call and reply `ran-silent` (Antigravity's `run_command`)
//! - `WAIT_FILE_IGNORING_CANCEL:<path>` — delay cancellation completion until released
//! - `DETACH_ON_CANCEL:<ms>` — go silent until `session/cancel`, answer the
//!   prompt `cancelled`, then stream `detached-after-cancel` `<ms>` later
//!   (claude-agent-acp finishing a cycle the cancel did not stop)
//! - `STALL_IGNORING_CANCEL:<ms>` — go silent for `<ms>`, then run the
//!   remaining directives as if no `session/cancel` had arrived (a turn the
//!   stall watchdog cancels that later comes back, e.g. to ask a question)
//! - `FOLDED_RESULT` — send a cost-bearing `usage_update` stamped with an
//!   autonomous `_claude/origin`, then never answer until cancelled (the
//!   claude-agent-acp lost turn end)
//! - `EXIT_NOW:<model>` — crash on this prompt if it reached `<model>` (a
//!   respawned process is healthy; a failover replay to another model is not
//!   killed)
//! - `DELEGATE_HINT:<agent/model>` — attach `hints.candidate` to every
//!   `DELEGATE:` call in the same prompt (exercises the hint resolution path).
//! - `DELEGATE_EFFORT:<level>` — attach `hints.effort` to every `DELEGATE:`
//!   call in the same prompt.
//! - `MCP_CALL:<server> <tool> <json args>` — call any tool on the named MCP
//!   server from `session/new` (in order, before other directives) and echo
//!   `mcp:<tool>:<text>`; works for `router-delegate` and `router-worker`.
//! - `MCP_LIST:<server>` — call `tools/list` on the named MCP server and echo
//!   the advertised tool names.
//! - `DELEGATE:<task>` — call the `delegate_task` tool on the MCP server
//!   named `router-delegate` passed in session/new (may repeat; all
//!   delegations run concurrently)
//! - `DELEGATE_WORK:<work_id>:<task>` — call the planner-assigned
//!   `delegate_task` path with the durable work identity.
//! - `DELEGATE_BG:<task>` — call `delegate_task` with `background: true`
//!   (returns the immediate `b-…` ack; may repeat)
//! - `AWAIT_DELEGATES` — call `delegate_await` (all pending jobs); an
//!   optional `:<secs>` suffix sets `timeout_seconds`
//! - `BACKGROUND_START:<shell>` — call the router-owned `background_start`
//!   tool with `/bin/sh -lc <shell>`
//! - `TERMINAL_GROK:<script>` — send ACP `terminal/create` the way Grok
//!   does: the entire `/bin/bash -lc '<script>'` string in `command`, no
//!   `args`. The router must split this before the client spawn()s it.
//! - otherwise — echo `echo:<model>:<text>`

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use agent_client_protocol::schema::v1::{
    AgentCapabilities, AuthMethod, AuthMethodAgent, AuthenticateRequest, AuthenticateResponse,
    CancelNotification, ContentBlock, ContentChunk, CreateElicitationRequest,
    CreateTerminalRequest, ElicitationAction, ElicitationFormMode, ElicitationSchema,
    ElicitationSessionScope, EnumOption, Error as AcpError, Implementation, InitializeRequest,
    InitializeResponse, McpServer, NewSessionRequest, NewSessionResponse, PermissionOption,
    PermissionOptionKind, Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus, PromptCapabilities,
    PromptRequest, PromptResponse, ReadTextFileRequest, RequestPermissionOutcome,
    RequestPermissionRequest, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigOptionValue, SessionConfigSelectOption, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StopReason,
    StringPropertySchema, ToolCall, ToolCallStatus, ToolCallUpdate, ToolKind,
};
use agent_client_protocol::{
    Agent as AgentRole, Client as ClientRole, ConnectionTo, Dispatch, Handled, Responder,
    UntypedMessage, on_receive_dispatch, on_receive_notification, on_receive_request,
};

struct SessionState {
    model: String,
    cancelled: bool,
    pending_edit: bool,
    mcp_servers: Vec<McpServer>,
}

struct MockState {
    authed: bool,
    new_successes: u32,
    prompt_failures: u32,
    prompt_successes: u32,
    sessions: HashMap<String, SessionState>,
    next_id: u32,
}

struct Mock {
    name: String,
    supports_lifecycle: bool,
    session_modes: Vec<String>,
    /// `MOCK_MODE_UPDATE=1`: `session/set_mode` streams a `current_mode_update`
    /// before it answers, as codex-acp does.
    mode_update: bool,
    models: Vec<String>,
    auth_required: bool,
    auth_hang: bool,
    fail_new_after: Option<u32>,
    ignore_set_config: bool,
    native_efforts: bool,
    /// `MOCK_EFFORT_OPTION`: the native effort option's id (default
    /// `reasoning_effort`; Antigravity's is `thought_level`).
    effort_option: String,
    exit_after_init: bool,
    exit_on_prompt: bool,
    /// When set, prompts fail with this error message (data field).
    /// `MOCK_FAIL_PROMPT_TIMES` bounds how many prompts fail (default: all).
    fail_prompt_msg: Option<String>,
    fail_prompt_times: Option<u32>,
    /// Only start failing prompts after this many successes.
    fail_prompt_after: u32,
    caps_image: bool,
    log_path: Option<String>,
    list_delegate_tools: bool,
    state: Mutex<MockState>,
    native_prompts: Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>,
}

impl Mock {
    fn from_env() -> Arc<Self> {
        let models: Vec<String> = std::env::var("MOCK_MODELS")
            .unwrap_or_else(|_| "m1,m2".into())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        Arc::new(Self {
            native_prompts: Mutex::new(HashMap::new()),
            name: std::env::var("MOCK_NAME").unwrap_or_else(|_| "mock".into()),
            supports_lifecycle: std::env::var("MOCK_SUPPORTS_LIFECYCLE").is_ok(),
            session_modes: std::env::var("MOCK_SESSION_MODES")
                .map(|v| {
                    v.split(',')
                        .map(|m| m.trim().to_string())
                        .filter(|m| !m.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            models,
            mode_update: std::env::var("MOCK_MODE_UPDATE").is_ok(),
            auth_required: std::env::var("MOCK_AUTH_REQUIRED").is_ok(),
            auth_hang: std::env::var("MOCK_AUTH_HANG").is_ok(),
            fail_new_after: std::env::var("MOCK_FAIL_NEW_AFTER")
                .ok()
                .and_then(|v| v.parse().ok()),
            ignore_set_config: std::env::var("MOCK_IGNORE_SET_CONFIG").is_ok(),
            native_efforts: std::env::var("MOCK_NATIVE_EFFORTS").is_ok(),
            effort_option: std::env::var("MOCK_EFFORT_OPTION")
                .unwrap_or_else(|_| "reasoning_effort".into()),
            exit_after_init: std::env::var("MOCK_EXIT_AFTER_INIT").is_ok(),
            exit_on_prompt: std::env::var("MOCK_EXIT_ON_PROMPT").is_ok(),
            fail_prompt_msg: std::env::var("MOCK_FAIL_PROMPT_MSG").ok(),
            fail_prompt_times: std::env::var("MOCK_FAIL_PROMPT_TIMES")
                .ok()
                .and_then(|v| v.parse().ok()),
            fail_prompt_after: std::env::var("MOCK_FAIL_PROMPT_AFTER")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            caps_image: std::env::var("MOCK_CAPS_IMAGE").is_ok(),
            log_path: std::env::var("MOCK_LOG").ok(),
            list_delegate_tools: std::env::var("MOCK_LIST_DELEGATE_TOOLS").is_ok(),
            state: Mutex::new(MockState {
                authed: false,
                new_successes: 0,
                prompt_failures: 0,
                prompt_successes: 0,
                sessions: HashMap::new(),
                next_id: 0,
            }),
        })
    }

    fn log(&self, event: Value) {
        let Some(path) = &self.log_path else { return };
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let mut line = event.to_string();
            line.push('\n');
            let _ = f.write_all(line.as_bytes());
        }
    }

    fn model_option(&self, current: &str) -> SessionConfigOption {
        SessionConfigOption::select(
            "model",
            "Model",
            current.to_string(),
            self.models
                .iter()
                .map(|m| SessionConfigSelectOption::new(m.clone(), m.clone()))
                .collect::<Vec<_>>(),
        )
        .category(SessionConfigOptionCategory::Model)
    }

    fn config_options(&self, model: &str, effort: &str) -> Vec<SessionConfigOption> {
        let mut options = vec![self.model_option(model)];
        if self.native_efforts {
            options.push(SessionConfigOption::select(
                self.effort_option.clone(),
                "Reasoning effort",
                effort.to_string(),
                ["low", "medium", "high", "xhigh", "max"]
                    .into_iter()
                    .map(|v| SessionConfigSelectOption::new(v, v))
                    .collect::<Vec<_>>(),
            ));
        }
        options
    }
}

fn prompt_text(prompt: &[ContentBlock]) -> String {
    let mut out = String::new();
    for block in prompt {
        if let ContentBlock::Text(t) = block {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&t.text);
        }
    }
    out
}

fn chunk(session_id: &str, text: String) -> SessionNotification {
    SessionNotification::new(
        session_id.to_string(),
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(text))),
    )
}

/// Minimal MCP-over-stdio client used to exercise the router's delegate
/// tool. Speaks newline-delimited JSON-RPC to a spawned server process.
struct McpClient {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    reader: tokio::io::BufReader<tokio::process::ChildStdout>,
    next_id: u64,
}

impl McpClient {
    async fn spawn(server: &McpServer) -> Result<Self, String> {
        let McpServer::Stdio(stdio) = server else {
            return Err("only stdio MCP servers supported".into());
        };
        let mut cmd = tokio::process::Command::new(&stdio.command);
        cmd.args(&stdio.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        for env in &stdio.env {
            cmd.env(&env.name, &env.value);
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn mcp server: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let mut client = Self {
            child,
            stdin,
            reader: tokio::io::BufReader::new(stdout),
            next_id: 1,
        };
        client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "mock-agent", "version": "0"}
                }),
            )
            .await?;
        client
            .notify("notifications/initialized", json!({}))
            .await?;
        Ok(client)
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        let msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        let line = format!("{msg}\n");
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        self.stdin.flush().await.map_err(|e| e.to_string())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let line = format!("{msg}\n");
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        self.stdin.flush().await.map_err(|e| e.to_string())?;
        loop {
            let mut line = String::new();
            let n = self
                .reader
                .read_line(&mut line)
                .await
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("mcp server closed".into());
            }
            let value: Value = match serde_json::from_str(line.trim()) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if value.get("id").and_then(|i| i.as_u64()) == Some(id) {
                if let Some(err) = value.get("error") {
                    return Err(err.to_string());
                }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    async fn shutdown(mut self) {
        let _ = self.child.kill().await;
    }
}

async fn list_router_delegate_tools(servers: &[McpServer]) -> Result<Vec<String>, String> {
    let server = servers
        .iter()
        .find(|s| matches!(s, McpServer::Stdio(stdio) if stdio.name == "router-delegate"))
        .ok_or_else(|| "no router-delegate MCP server".to_string())?;
    let mut client = McpClient::spawn(server).await?;
    let result = client.request("tools/list", json!({})).await;
    client.shutdown().await;
    let result = result?;
    Ok(result["tools"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect())
}

async fn run_native_prompt(
    mock: Arc<Mock>,
    req: PromptRequest,
    responder: Responder<PromptResponse>,
    cx: ConnectionTo<ClientRole>,
) -> Result<(), AcpError> {
    let sid = req.session_id.to_string();
    let text = prompt_text(&req.prompt);
    mock.log(json!({"event": "prompt", "sessionId": sid, "text": text, "blocks": req.prompt, "meta": req.meta}));
    if text.contains("REJECT_NATIVE_STEER") {
        return responder
            .respond_with_error(AcpError::invalid_request().data("native steering rejected"));
    }
    if let Some(session) = mock.state.lock().unwrap().sessions.get_mut(&sid) {
        session.cancelled = false;
    }
    let (replaced, replacement) = tokio::sync::oneshot::channel();
    if let Some(previous) = mock
        .native_prompts
        .lock()
        .unwrap()
        .insert(sid.clone(), replaced)
    {
        let _ = previous.send(());
    }
    let wait = async {
        if let Some(path) = text
            .lines()
            .find_map(|line| line.strip_prefix("WAIT_FILE:"))
        {
            while !std::path::Path::new(path).exists() {
                if mock
                    .state
                    .lock()
                    .unwrap()
                    .sessions
                    .get(&sid)
                    .is_some_and(|s| s.cancelled)
                {
                    return StopReason::Cancelled;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
        let _ = cx.send_notification(chunk(&sid, format!("native-complete:{text}")));
        StopReason::EndTurn
    };
    let reason = tokio::select! {
        reason = wait => reason,
        _ = replacement => {
            mock.log(json!({"event": "prompt_replaced", "sessionId": sid}));
            StopReason::EndTurn
        }
    };
    responder.respond(
        serde_json::from_value(json!({
            "stopReason": reason,
            "usage": {"totalTokens": 47, "inputTokens": 40, "outputTokens": 7}
        }))
        .unwrap(),
    )
}

async fn run_prompt(
    mock: Arc<Mock>,
    req: PromptRequest,
    responder: Responder<PromptResponse>,
    cx: ConnectionTo<ClientRole>,
) -> Result<(), AcpError> {
    let session_id = req.session_id.0.to_string();
    let text = prompt_text(&req.prompt);
    let (model, mcp_servers) = {
        let state = mock.state.lock().unwrap();
        match state.sessions.get(&session_id) {
            Some(s) => (s.model.clone(), s.mcp_servers.clone()),
            None => {
                return responder
                    .respond_with_error(AcpError::invalid_params().data("unknown session"));
            }
        }
    };
    let started_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    mock.log(json!({
        "event": "prompt",
        "agent": mock.name,
        "sessionId": session_id,
        "text": text,
        "content": req.prompt,
        "meta": req.meta,
        "model": model,
        "startedAtMs": started_at_ms,
        "blocks": serde_json::to_value(&req.prompt).unwrap_or_default(),
    }));

    if text.lines().any(|line| line == "HOOK_BLOCKED") {
        let frame = UntypedMessage::new(
            "session/update",
            json!({
                "sessionId": session_id, "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "UserPromptSubmit hook could not compile its adapter"},
                    "_meta": {"claudeCode": {"kind": "informational", "level": "warning"}}
                }
            }),
        )?;
        cx.send_notification(frame)?;
        return responder.respond(PromptResponse::new(StopReason::EndTurn));
    }

    if let Some(updates) = text
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("ACP_UPDATES:"))
    {
        let updates: Vec<serde_json::Value> = serde_json::from_str(updates)
            .map_err(|error| AcpError::invalid_params().data(error.to_string()))?;
        for update in updates {
            cx.send_notification(UntypedMessage::new(
                "session/update",
                json!({ "sessionId": session_id, "update": update }),
            )?)?;
        }
        return responder.respond(PromptResponse::new(StopReason::EndTurn));
    }

    if mock.exit_on_prompt {
        // Simulate a crash mid-turn.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        std::process::exit(1);
    }

    if text.contains(&format!("EXIT_NOW:{model}")) {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        std::process::exit(1);
    }

    // Scripted prompt failure (e.g. a token-limit error with a reset time).
    if let Some(msg) = &mock.fail_prompt_msg {
        let should_fail = {
            let mut state = mock.state.lock().unwrap();
            let allowed = mock.fail_prompt_times.unwrap_or(u32::MAX);
            if state.prompt_successes < mock.fail_prompt_after {
                state.prompt_successes += 1;
                false
            } else if state.prompt_failures < allowed {
                state.prompt_failures += 1;
                true
            } else {
                false
            }
        };
        if should_fail {
            if std::env::var("MOCK_FAIL_AS_TEXT").is_ok() {
                cx.send_notification(chunk(&session_id, msg.clone()))?;
                if std::env::var("MOCK_FAIL_WAIT_CANCEL").is_ok() {
                    while !mock
                        .state
                        .lock()
                        .unwrap()
                        .sessions
                        .get(&session_id)
                        .is_some_and(|s| s.cancelled)
                    {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    return responder.respond(PromptResponse::new(StopReason::Cancelled));
                }
                return responder.respond(PromptResponse::new(StopReason::EndTurn));
            }
            return responder.respond_with_error(AcpError::internal_error().data(msg.clone()));
        }
    }

    // Stream a chunk first, then crash, exercising hot continuation.
    if text.contains("CHUNK_THEN_EXIT") {
        let _ = cx.send_notification(chunk(&session_id, "partial output before crash".into()));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        std::process::exit(1);
    }

    // Pre-classifier evaluator: return scripted JSON (no echo: wrapper so the
    // router's parser can consume it directly).
    if text.contains("[kory pre-classifier]") || text.contains("[kory pre-classifier]") {
        if std::env::var("MOCK_PRECLASS_HANG").as_deref() == Ok("1") {
            // Never respond, never stream, never exit. The responder is dropped
            // only when the process is torn down at end of test.
            std::future::pending::<()>().await;
        }
        if std::env::var("MOCK_PRECLASS_TOOL").as_deref() == Ok("1") {
            let _ = cx.send_notification(SessionNotification::new(
                session_id.clone(),
                SessionUpdate::ToolCall(
                    ToolCall::new("preclass-tool", "Bash")
                        .kind(ToolKind::Execute)
                        .status(ToolCallStatus::Pending),
                ),
            ));
        }
        if std::env::var("MOCK_PRECLASS_CALLBACK").as_deref() == Ok("1") {
            let permission = RequestPermissionRequest::new(
                session_id.clone(),
                ToolCallUpdate::new("preclass-tool", Default::default()),
                vec![PermissionOption::new(
                    "allow",
                    "Allow",
                    PermissionOptionKind::AllowOnce,
                )],
            );
            let _ = cx.send_request(permission).block_task().await;
        }
        if let Ok(body) = std::env::var("MOCK_PRECLASS_JSON") {
            let _ = cx.send_notification(chunk(&session_id, body));
            return responder.respond(PromptResponse::new(StopReason::EndTurn));
        }
        // Default reply when tests forget the env: a minimal routing-only
        // classification, no dimensions.
        let default = r#"{"routing":{"task_class":"CodingGeneral","complexity":0.2,"confidence":0.9,"reason":"mock default"}}"#;
        let _ = cx.send_notification(chunk(&session_id, default.to_string()));
        return responder.respond(PromptResponse::new(StopReason::EndTurn));
    }

    // A `session/cancel` ends the turn it interrupted, not the session: like
    // a real adapter, a new prompt starts uncancelled.
    if let Some(s) = mock.state.lock().unwrap().sessions.get_mut(&session_id) {
        s.cancelled = false;
    }
    let mut reply = Vec::new();
    let mut tool_seq = 0u32;

    for line in text.lines() {
        let line = line.trim();
        if let Some(ms) = line.strip_prefix("STALL_IGNORING_CANCEL:") {
            let ms: u64 = ms.parse().unwrap_or(100);
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            if let Some(s) = mock.state.lock().unwrap().sessions.get_mut(&session_id) {
                s.cancelled = false;
            }
            continue;
        }
        // Cancel-aware between steps (so a mid-turn escalation's session/cancel
        // stops the investigation promptly, like a real adapter would).
        if mock
            .state
            .lock()
            .unwrap()
            .sessions
            .get(&session_id)
            .map(|s| s.cancelled)
            .unwrap_or(false)
        {
            return responder.respond(PromptResponse::new(StopReason::Cancelled));
        }
        if let Some(ms) = line.strip_prefix("DETACH_ON_CANCEL:") {
            let ms: u64 = ms.parse().unwrap_or(100);
            while !mock
                .state
                .lock()
                .unwrap()
                .sessions
                .get(&session_id)
                .map(|s| s.cancelled)
                .unwrap_or(false)
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            responder.respond(PromptResponse::new(StopReason::Cancelled))?;
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            mock.log(json!({"event": "detached_output", "sessionId": session_id}));
            let _ = cx.send_notification(chunk(&session_id, "detached-after-cancel".to_string()));
            return Ok(());
        }
        if let Some(value) = line.strip_prefix("CONTEXT:") {
            let (used, size) = value.split_once('/').expect("CONTEXT:used/size");
            let frame = UntypedMessage::new(
                "session/update",
                json!({"sessionId": session_id,
                "update": {"sessionUpdate":"usage_update", "used":used.parse::<u64>().unwrap(), "size":size.parse::<u64>().unwrap()}}),
            )?;
            cx.send_notification(frame)?;
        } else if let Some(secs) = line.strip_prefix("RUN_SILENT:") {
            // Antigravity's run_command: an open execute call whose shell
            // command runs as this adapter's child and streams nothing until
            // it exits. A cancel kills the command and ends the turn.
            tool_seq += 1;
            let id = format!("tc-{tool_seq}");
            let started = |status| {
                SessionNotification::new(
                    session_id.clone(),
                    SessionUpdate::ToolCall(
                        ToolCall::new(id.clone(), "run_command")
                            .kind(ToolKind::Execute)
                            .status(status),
                    ),
                )
            };
            let _ = cx.send_notification(started(ToolCallStatus::InProgress));
            let mut command = tokio::process::Command::new("/bin/sleep")
                .arg(secs)
                .kill_on_drop(true)
                .spawn()
                .expect("spawn the silent command");
            mock.log(json!({"event": "run_silent", "sessionId": session_id}));
            loop {
                if let Ok(Some(_)) = command.try_wait() {
                    break;
                }
                if mock
                    .state
                    .lock()
                    .unwrap()
                    .sessions
                    .get(&session_id)
                    .is_some_and(|s| s.cancelled)
                {
                    let _ = command.kill().await;
                    return responder.respond(PromptResponse::new(StopReason::Cancelled));
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let _ = cx.send_notification(started(ToolCallStatus::Completed));
            reply.push("ran-silent".to_string());
        } else if line == "HANG_IGNORING_CANCEL" {
            // A wedged adapter: alive, silent, never answers, ignores cancel.
            mock.log(json!({"event": "hang", "sessionId": session_id}));
            std::future::pending::<()>().await;
        } else if line == "FOLDED_RESULT" {
            // claude-agent-acp's lost turn end: the last cycle's result frame
            // carries an autonomous (task-notification) origin, and the
            // session/prompt is never answered until a cancel settles it.
            let frame = UntypedMessage::new(
                "session/update",
                json!({"sessionId": session_id, "update": {
                    "sessionUpdate": "usage_update", "used": 1, "size": 100,
                    "cost": {"amount": 0.01, "currency": "USD"},
                    "_meta": {"_claude/origin": {"kind": "task-notification", "producer": "session-task"}}
                }}),
            )?;
            let _ = cx.send_notification(frame);
            mock.log(json!({"event": "folded_result", "sessionId": session_id}));
            loop {
                if mock
                    .state
                    .lock()
                    .unwrap()
                    .sessions
                    .get(&session_id)
                    .map(|s| s.cancelled)
                    .unwrap_or(false)
                {
                    return responder.respond(PromptResponse::new(StopReason::Cancelled));
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        } else if let Some(message) = line.strip_prefix("TEXT:") {
            let _ = cx.send_notification(chunk(&session_id, message.to_string()));
        } else if let Some(spec) = line.strip_prefix("TOOL:") {
            // Emit a real `session/update` tool_call, the way claude-agent-acp
            // does. Forms: `read` | `exec:<cmd>` | `edit` | `fail` | `mcp:<name>`.
            tool_seq += 1;
            let id = format!("tc-{tool_seq}");
            let tc = if spec == "pending-edit" || spec == "finish-edit" {
                ToolCall::new("guarded-edit", "Edit")
                    .kind(ToolKind::Edit)
                    .status(if spec == "pending-edit" {
                        ToolCallStatus::InProgress
                    } else {
                        ToolCallStatus::Completed
                    })
            } else if spec == "read" {
                ToolCall::new(id, "Read")
                    .kind(ToolKind::Read)
                    .status(ToolCallStatus::Completed)
            } else if spec == "edit" {
                ToolCall::new(id, "Edit")
                    .kind(ToolKind::Edit)
                    .status(ToolCallStatus::Completed)
            } else if spec == "fail" {
                ToolCall::new(id, "Bash")
                    .kind(ToolKind::Execute)
                    .status(ToolCallStatus::Failed)
            } else if let Some(cmd) = spec.strip_prefix("exec:") {
                ToolCall::new(id, "Bash")
                    .kind(ToolKind::Execute)
                    .status(ToolCallStatus::Completed)
                    .raw_input(serde_json::json!({ "command": cmd }))
            } else if let Some(name) = spec.strip_prefix("mcp:") {
                ToolCall::new(id, name.to_string())
                    .kind(ToolKind::Other)
                    .status(ToolCallStatus::Completed)
            } else {
                ToolCall::new(id, "tool").kind(ToolKind::Other)
            };
            let _ = cx.send_notification(SessionNotification::new(
                session_id.clone(),
                SessionUpdate::ToolCall(tc),
            ));
            if spec == "pending-edit" || spec == "finish-edit" {
                if let Some(session) = mock.state.lock().unwrap().sessions.get_mut(&session_id) {
                    session.pending_edit = spec == "pending-edit";
                }
                mock.log(json!({"event": if spec == "pending-edit" { "pending_edit" } else { "completed_edit" }}));
            }
            reply.push(format!("tool:{spec}"));
        } else if line == "PERM" {
            let perm = RequestPermissionRequest::new(
                session_id.clone(),
                ToolCallUpdate::new("mock-tool-call", Default::default()),
                vec![
                    PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
                    PermissionOption::new("deny", "Deny", PermissionOptionKind::RejectOnce),
                ],
            );
            match cx.send_request(perm).block_task().await {
                Ok(resp) => {
                    let outcome = match resp.outcome {
                        RequestPermissionOutcome::Selected(sel) => {
                            format!("selected:{}", sel.option_id.0)
                        }
                        RequestPermissionOutcome::Cancelled => "cancelled".to_string(),
                        _ => "other".to_string(),
                    };
                    reply.push(format!("perm:{outcome}"));
                }
                Err(err) => reply.push(format!("perm-error:{err}")),
            }
        } else if let Some(entries) = line.strip_prefix("PLAN:") {
            // Emit a plan (todo list) snapshot like TodoWrite-backed adapters
            // do. `PLAN:a,b!,c#` — bare pending, `!` in progress, `#` done.
            let entries: Vec<PlanEntry> = entries
                .split(',')
                .filter(|e| !e.is_empty())
                .map(|entry| match entry.strip_suffix('!') {
                    Some(content) => PlanEntry::new(
                        content,
                        PlanEntryPriority::Medium,
                        PlanEntryStatus::InProgress,
                    ),
                    None => match entry.strip_suffix('#') {
                        Some(content) => PlanEntry::new(
                            content,
                            PlanEntryPriority::Medium,
                            PlanEntryStatus::Completed,
                        ),
                        None => PlanEntry::new(
                            entry,
                            PlanEntryPriority::Medium,
                            PlanEntryStatus::Pending,
                        ),
                    },
                })
                .collect();
            let count = entries.len();
            let _ = cx.send_notification(SessionNotification::new(
                session_id.clone(),
                SessionUpdate::Plan(Plan::new(entries)),
            ));
            reply.push(format!("plan:{count}"));
        } else if let Some(question) = line.strip_prefix("ELICIT:") {
            // Ask the client a single-select question, the shape adapters use
            // to bridge Claude's AskUserQuestion / Codex's equivalent.
            let request = CreateElicitationRequest::new(
                ElicitationFormMode::new(
                    ElicitationSessionScope::new(session_id.clone()),
                    ElicitationSchema::new().property(
                        "question_0",
                        StringPropertySchema::new().one_of(vec![
                            EnumOption::new("yes", "Yes"),
                            EnumOption::new("no", "No"),
                        ]),
                        false,
                    ),
                ),
                question.to_string(),
            );
            match cx.send_request(request).block_task().await {
                Ok(resp) => {
                    let outcome = match resp.action {
                        ElicitationAction::Accept(accept) => format!(
                            "accept:{}",
                            accept
                                .content
                                .unwrap_or_default()
                                .get("question_0")
                                .map(|v| serde_json::to_string(v).unwrap_or_default())
                                .unwrap_or_else(|| "null".to_string())
                        ),
                        ElicitationAction::Decline => "decline".to_string(),
                        ElicitationAction::Cancel => "cancel".to_string(),
                        _ => "other".to_string(),
                    };
                    reply.push(format!("elicit:{outcome}"));
                }
                Err(err) => reply.push(format!("elicit-error:{err}")),
            }
        } else if let Some(question) = line.strip_prefix("XAI_ASK:") {
            // Grok's vendor question method. The router should translate this
            // into elicitation/create when the client advertises form support.
            let request = UntypedMessage::new(
                "_x.ai/ask_user_question",
                json!({
                    "sessionId": session_id,
                    "toolCallId": "xai-ask-1",
                    "questions": [{
                        "question": question,
                        "options": [
                            {"label": "Yes", "description": "affirm"},
                            {"label": "No", "description": "deny"}
                        ],
                        "multiSelect": false
                    }],
                    "mode": "default"
                }),
            )?;
            match cx.send_request(request).block_task().await {
                Ok(resp) => reply.push(format!(
                    "xai-ask:{}",
                    serde_json::to_string(&resp).unwrap_or_else(|_| "null".to_string())
                )),
                Err(err) => reply.push(format!("xai-ask-error:{err}")),
            }
        } else if let Some(tool) = line.strip_prefix("ASK_PERMISSION:") {
            // An agent with no session modes asks before each tool (Grok does).
            let request = UntypedMessage::new(
                "session/request_permission",
                json!({
                    "sessionId": session_id,
                    "toolCall": {"toolCallId": "perm-1", "title": tool, "kind": "execute"},
                    "options": [
                        {"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "always", "name": "Always allow", "kind": "allow_always"},
                        {"optionId": "no", "name": "Reject", "kind": "reject_once"}
                    ]
                }),
            )?;
            match cx.send_request(request).block_task().await {
                Ok(resp) => reply.push(format!(
                    "permission:{}",
                    serde_json::to_string(&resp).unwrap_or_else(|_| "null".to_string())
                )),
                Err(err) => reply.push(format!("permission-error:{err}")),
            }
        } else if let Some(script) = line.strip_prefix("TERMINAL_GROK:") {
            // Grok's wire format: one string in `command`, no `args`.
            let request =
                CreateTerminalRequest::new(session_id.clone(), format!("/bin/bash -lc '{script}'"));
            match cx.send_request(request).block_task().await {
                Ok(resp) => reply.push(format!("terminal:{}", resp.terminal_id.0)),
                Err(err) => reply.push(format!("terminal-error:{err}")),
            }
        } else if let Some(path) = line.strip_prefix("READFILE:") {
            let read = ReadTextFileRequest::new(session_id.clone(), path.to_string());
            match cx.send_request(read).block_task().await {
                Ok(resp) => reply.push(format!("read:{}", resp.content)),
                Err(err) => reply.push(format!("read-error:{err}")),
            }
        } else if let Some(title) = line.strip_prefix("TITLE:") {
            // Emit a session_info_update naming the conversation, like real
            // adapters do once they generate a title.
            let update = agent_client_protocol::schema::v1::SessionInfoUpdate::new()
                .title(title.to_string());
            let _ = cx.send_notification(SessionNotification::new(
                session_id.clone(),
                SessionUpdate::SessionInfoUpdate(update),
            ));
            reply.push(format!("titled:{title}"));
        } else if let Some(ms) = line.strip_prefix("SLEEP:") {
            let ms: u64 = ms.parse().unwrap_or(100);
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            loop {
                if mock
                    .state
                    .lock()
                    .unwrap()
                    .sessions
                    .get(&session_id)
                    .map(|s| s.cancelled)
                    .unwrap_or(false)
                {
                    return responder.respond(PromptResponse::new(StopReason::Cancelled));
                }
                if std::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            reply.push(format!("slept:{ms}"));
        } else if let Some(path) = line
            .strip_prefix("WAIT_FILE:")
            .or_else(|| line.strip_prefix("WAIT_FILE_IGNORING_CANCEL:"))
        {
            // Hold the turn open until the test releases it, so a test can
            // observe "still active" without racing a fixed sleep.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                if !line.starts_with("WAIT_FILE_IGNORING_CANCEL:")
                    && mock
                        .state
                        .lock()
                        .unwrap()
                        .sessions
                        .get(&session_id)
                        .map(|s| s.cancelled)
                        .unwrap_or(false)
                {
                    return responder.respond(PromptResponse::new(StopReason::Cancelled));
                }
                if std::path::Path::new(path).exists() || std::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            if mock
                .state
                .lock()
                .unwrap()
                .sessions
                .get(&session_id)
                .is_some_and(|s| s.cancelled)
            {
                return responder.respond(PromptResponse::new(StopReason::Cancelled));
            }
            reply.push(format!("released:{path}"));
        }
    }

    // MCP_CALL:<server> <tool> <json args> — one call each, in order.
    for server_name in text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("MCP_LIST:"))
    {
        let Some(server) = mcp_servers
            .iter()
            .find(|server| matches!(server, McpServer::Stdio(stdio) if stdio.name == server_name))
        else {
            reply.push(format!("mcp-list-error:no {server_name} MCP server"));
            continue;
        };
        let result = match McpClient::spawn(server).await {
            Ok(mut client) => {
                let result = client.request("tools/list", json!({})).await;
                client.shutdown().await;
                result
            }
            Err(error) => Err(error),
        };
        match result {
            Ok(value) => {
                let names = value["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|tool| tool["name"].as_str())
                    .collect::<Vec<_>>();
                reply.push(format!("mcp-list:{server_name}:{}", names.join(",")));
            }
            Err(error) => reply.push(format!("mcp-list-error:{server_name}:{error}")),
        }
    }

    // MCP_CALL:<server> <tool> <json args> — one call each, in order.
    for spec in text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("MCP_CALL:"))
        .map(str::to_string)
        .collect::<Vec<_>>()
    {
        let mut parts = spec.splitn(3, ' ');
        let (Some(server_name), Some(tool)) = (parts.next(), parts.next()) else {
            reply.push(format!("mcp-error:bad MCP_CALL `{spec}`"));
            continue;
        };
        let arguments: Value = parts
            .next()
            .and_then(|a| serde_json::from_str(a).ok())
            .unwrap_or_else(|| json!({}));
        let Some(server) = mcp_servers
            .iter()
            .find(|s| matches!(s, McpServer::Stdio(stdio) if stdio.name == server_name))
        else {
            reply.push(format!("mcp-error:no {server_name} MCP server"));
            continue;
        };
        let result = match McpClient::spawn(server).await {
            Ok(mut client) => {
                let result = client
                    .request("tools/call", json!({"name": tool, "arguments": arguments}))
                    .await;
                client.shutdown().await;
                result
            }
            Err(err) => Err(err),
        };
        match result {
            Ok(value) => {
                let text = value["content"][0]["text"].as_str().unwrap_or("");
                let is_error = value["isError"].as_bool().unwrap_or(false);
                reply.push(format!(
                    "mcp{}:{tool}:{text}",
                    if is_error { "-error" } else { "" }
                ));
            }
            Err(err) => reply.push(format!("mcp-error:{tool}:{err}")),
        }
    }

    let planner_tasks: Vec<_> = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("DELEGATE_WORK:"))
        .filter_map(|spec| {
            let (work_id, task) = spec.split_once(':')?;
            Some((work_id.to_string(), task.replace('|', "\n")))
        })
        .collect();
    if !planner_tasks.is_empty() {
        let delegate_server = mcp_servers.iter().find(
            |server| matches!(server, McpServer::Stdio(stdio) if stdio.name == "router-delegate"),
        );
        match delegate_server {
            Some(server) => {
                for (work_id, task) in planner_tasks {
                    let result = match McpClient::spawn(server).await {
                        Ok(mut client) => {
                            let result = client
                                .request(
                                    "tools/call",
                                    json!({
                                        "name": "delegate_task",
                                        "arguments": {
                                            "task": task,
                                            "work_id": work_id,
                                            "input_ids": [],
                                        },
                                    }),
                                )
                                .await;
                            client.shutdown().await;
                            result
                        }
                        Err(error) => Err(error),
                    };
                    match result {
                        Ok(value) => {
                            let text = value["content"][0]["text"].as_str().unwrap_or("");
                            let is_error = value["isError"].as_bool().unwrap_or(false);
                            reply.push(format!(
                                "delegate-work{}:{text}",
                                if is_error { "-error" } else { "" }
                            ));
                        }
                        Err(error) => reply.push(format!("delegate-work-error:{error}")),
                    }
                }
            }
            None => reply.push("delegate-work-error:no router-delegate MCP server".to_string()),
        }
    }

    // Run all DELEGATE directives concurrently, one MCP client each; the
    // router caps concurrency on its side.
    let delegate_tasks: Vec<&str> = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("DELEGATE:"))
        .collect();
    let delegate_hint: Option<String> = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("DELEGATE_HINT:"))
        .map(|c| c.trim().to_string());
    let delegate_effort: Option<String> = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("DELEGATE_EFFORT:"))
        .map(|c| c.trim().to_string());
    if !delegate_tasks.is_empty() {
        let delegate_server = mcp_servers
            .iter()
            .find(|s| matches!(s, McpServer::Stdio(stdio) if stdio.name == "router-delegate"));
        match delegate_server {
            Some(server) => {
                let futures: Vec<_> = delegate_tasks
                    .iter()
                    .map(|task| {
                        let server = server.clone();
                        let task = task.to_string();
                        let hint = delegate_hint.clone();
                        let effort = delegate_effort.clone();
                        async move {
                            let mut client = McpClient::spawn(&server).await?;
                            let mut arguments = json!({"task": task});
                            if let Some(candidate) = hint {
                                arguments["hints"] = json!({"candidate": candidate});
                            }
                            if let Some(effort) = effort {
                                arguments["hints"]["effort"] = json!(effort);
                            }
                            let result = client
                                .request(
                                    "tools/call",
                                    json!({"name": "delegate_task", "arguments": arguments}),
                                )
                                .await;
                            client.shutdown().await;
                            result
                        }
                    })
                    .collect();
                let results = futures::future::join_all(futures).await;
                for result in results {
                    match result {
                        Ok(value) => {
                            let text = value["content"][0]["text"].as_str().unwrap_or("");
                            let is_error = value["isError"].as_bool().unwrap_or(false);
                            reply.push(format!(
                                "delegate{}:{text}",
                                if is_error { "-error" } else { "" }
                            ));
                        }
                        Err(err) => reply.push(format!("delegate-error:{err}")),
                    }
                }
            }
            None => reply.push("delegate-error:no router-delegate MCP server".to_string()),
        }
    }

    // Background delegation + collection: fire every DELEGATE_BG (immediate
    // acks), then AWAIT_DELEGATES to gather the results — one prompt exercises
    // the whole parallel flow.
    let bg_tasks: Vec<&str> = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("DELEGATE_BG:"))
        .collect();
    let await_spec = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("AWAIT_DELEGATES").map(str::to_string));
    if !bg_tasks.is_empty() || await_spec.is_some() {
        let delegate_server = mcp_servers
            .iter()
            .find(|s| matches!(s, McpServer::Stdio(stdio) if stdio.name == "router-delegate"));
        match delegate_server {
            Some(server) => {
                let mut client = match McpClient::spawn(server).await {
                    Ok(client) => client,
                    Err(err) => {
                        reply.push(format!("delegate-bg-error:{err}"));
                        return finish_prompt(&text, model, session_id, reply, &cx, responder);
                    }
                };
                for task in &bg_tasks {
                    let result = client
                        .request(
                            "tools/call",
                            json!({
                                "name": "delegate_task",
                                "arguments": {"task": task, "background": true},
                            }),
                        )
                        .await;
                    match result {
                        Ok(value) => {
                            let text = value["content"][0]["text"].as_str().unwrap_or("");
                            let is_error = value["isError"].as_bool().unwrap_or(false);
                            reply.push(format!(
                                "delegate-bg{}:{text}",
                                if is_error { "-error" } else { "" }
                            ));
                        }
                        Err(err) => reply.push(format!("delegate-bg-error:{err}")),
                    }
                }
                if let Some(spec) = await_spec {
                    let mut arguments = json!({});
                    if let Some(secs) = spec.strip_prefix(':').and_then(|s| s.parse::<u64>().ok()) {
                        arguments["timeout_seconds"] = json!(secs);
                    }
                    let result = client
                        .request(
                            "tools/call",
                            json!({"name": "delegate_await", "arguments": arguments}),
                        )
                        .await;
                    match result {
                        Ok(value) => {
                            let text = value["content"][0]["text"].as_str().unwrap_or("");
                            let is_error = value["isError"].as_bool().unwrap_or(false);
                            reply.push(format!(
                                "await{}:{text}",
                                if is_error { "-error" } else { "" }
                            ));
                        }
                        Err(err) => reply.push(format!("await-error:{err}")),
                    }
                }
                client.shutdown().await;
            }
            None => reply.push("delegate-bg-error:no router-delegate MCP server".to_string()),
        }
    }

    for shell in text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("BACKGROUND_START:"))
    {
        let router_server = mcp_servers.iter().find(
            |server| matches!(server, McpServer::Stdio(stdio) if stdio.name == "router-delegate"),
        );
        match router_server {
            Some(server) => {
                let mut client = match McpClient::spawn(server).await {
                    Ok(client) => client,
                    Err(err) => {
                        reply.push(format!("background-start-error:{err}"));
                        continue;
                    }
                };
                let result = client
                    .request(
                        "tools/call",
                        json!({
                            "name": "background_start",
                            "arguments": {
                                "command": "/bin/sh",
                                "args": ["-lc", shell],
                            },
                        }),
                    )
                    .await;
                client.shutdown().await;
                match result {
                    Ok(value) => {
                        let text = value["content"][0]["text"].as_str().unwrap_or("");
                        let is_error = value["isError"].as_bool().unwrap_or(false);
                        reply.push(format!(
                            "background-start{}:{text}",
                            if is_error { "-error" } else { "" }
                        ));
                    }
                    Err(err) => reply.push(format!("background-start-error:{err}")),
                }
            }
            None => reply.push("background-start-error:no router MCP server".to_string()),
        }
    }

    if std::env::var("MOCK_EXIT_AFTER_TOOLS").as_deref() == Ok("1") {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        std::process::exit(1);
    }
    if std::env::var("MOCK_EXIT_AFTER_OUTPUT").as_deref() == Ok("1") {
        let _ = cx.send_notification(chunk(&session_id, "partial output before crash".into()));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        std::process::exit(1);
    }
    if std::env::var("MOCK_PROXY_REPLY").as_deref() == Ok("1") {
        let base = std::env::var("OPENAI_BASE_URL").unwrap();
        let response = reqwest::Client::new()
            .post(format!("{base}/responses"))
            .json(&json!({"model": model, "session_id": session_id, "input": text}))
            .send()
            .await
            .unwrap();
        if response.status().is_server_error() {
            let status = response.status();
            let body = response.text().await.unwrap();
            let _ = cx.send_notification(chunk(
                &session_id,
                format!("unexpected status {status}: {body}, url: {base}/responses, cf-ray: synthetic-IAD\n\n"),
            ));
            return responder.respond(PromptResponse::new(StopReason::EndTurn));
        }
        // Fully consume the response before the ACP completion, as an adapter does.
        let _ = response.bytes().await.unwrap();
    }
    if let Ok(notice) = std::env::var("MOCK_STREAM_UNTIL_CANCEL") {
        let _ = cx.send_notification(chunk(&session_id, notice));
        while !mock
            .state
            .lock()
            .unwrap()
            .sessions
            .get(&session_id)
            .is_some_and(|s| s.cancelled)
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        return responder.respond(PromptResponse::new(StopReason::Cancelled));
    }
    finish_prompt(&text, model, session_id, reply, &cx, responder)
}

fn finish_prompt(
    text: &str,
    model: String,
    session_id: String,
    mut reply: Vec<String>,
    cx: &ConnectionTo<ClientRole>,
    responder: Responder<PromptResponse>,
) -> Result<(), AcpError> {
    // A prompt with a `NO_REPLY` line ends the turn normally with no text. The router may
    // put its own context ahead of the human's message, so it need not be the first line. A
    // wake quotes the message it is about and is answered.
    if text.lines().any(|line| line.trim() == "NO_REPLY")
        && !text.contains("[Router-owned child wake]")
    {
        return responder.respond(PromptResponse::new(StopReason::EndTurn));
    }
    if let Ok(text) = std::env::var("MOCK_REPLY_TEXT") {
        let _ = cx.send_notification(chunk(&session_id, text));
        return responder.respond(PromptResponse::new(StopReason::EndTurn));
    }
    if reply.is_empty() {
        reply.push(format!("echo:{model}:{text}"));
    }

    let _ = cx.send_notification(chunk(&session_id, reply.join("\n")));
    // `MAXTOKENS` / `REFUSE` directives end the turn with that stop reason, so
    // tests can exercise post-turn escalation triggers.
    let stop = if text.contains("MAXTOKENS") {
        StopReason::MaxTokens
    } else if text.contains("REFUSE") {
        StopReason::Refusal
    } else {
        StopReason::EndTurn
    };
    responder.respond(PromptResponse::new(stop))
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "off".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let mock = Mock::from_env();

    let m_init = mock.clone();
    let m_auth = mock.clone();
    let m_new = mock.clone();
    let m_set = mock.clone();
    let m_prompt = mock.clone();
    let m_cancel = mock.clone();
    let m_setmode = mock.clone();
    let m_load = mock.clone();
    let m_list = mock.clone();
    let m_close = mock.clone();
    let m_delete = mock.clone();
    let m_resume = mock.clone();
    let m_steer = mock.clone();

    let result = AgentRole
        .builder()
        .name("mock-agent")
        .on_receive_request(
            move |req: InitializeRequest,
                  responder: Responder<InitializeResponse>,
                  cx: ConnectionTo<ClientRole>| {
                let mock = m_init.clone();
                async move {
                    // Record the client capabilities the router forwarded, so
                    // tests can assert a capability survived its typed
                    // round-trip (elicitation is opt-in per client).
                    mock.log(json!({
                        "event": "initialize",
                        "pid": std::process::id(),
                        "client_elicitation_form": req
                            .client_capabilities
                            .elicitation
                            .as_ref()
                            .is_some_and(|e| e.form.is_some()),
                        "client_notices": req.client_capabilities.session.as_ref()
                            .is_some_and(|s| s.notices.is_some()),
                    }));
                    let session_caps = if mock.supports_lifecycle {
                        agent_client_protocol::schema::v1::SessionCapabilities::new()
                            .list(Some(Default::default()))
                            .close(Some(Default::default()))
                            .delete(Some(Default::default()))
                            .resume(Some(Default::default()))
                    } else {
                        Default::default()
                    };
                    // `MOCK_MCP_HTTP=1`: advertise streamable-HTTP MCP support.
                    let mut mcp = agent_client_protocol::schema::v1::McpCapabilities::new();
                    mcp.http = std::env::var("MOCK_MCP_HTTP").is_ok();
                    let caps = AgentCapabilities::new()
                        .mcp_capabilities(mcp)
                        .load_session(mock.supports_lifecycle)
                        .prompt_capabilities(
                            PromptCapabilities::new()
                                .image(mock.caps_image)
                                .embedded_context(true),
                        )
                        .session_capabilities(session_caps);
                    let info = if std::env::var_os("MOCK_PROMPT_STEERING").is_some() {
                        Implementation::new("Antigravity ACP Server", "1.5.29")
                    } else {
                        Implementation::new(mock.name.clone(), "0.1")
                    };
                    let mut resp = InitializeResponse::new(req.protocol_version)
                        .agent_capabilities(caps)
                        .agent_info(info);
                    if mock.auth_required {
                        resp = resp.auth_methods(vec![AuthMethod::Agent(AuthMethodAgent::new(
                            "mock-login",
                            "Mock login",
                        ))]);
                    }
                    if mock.exit_after_init {
                        cx.spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                            std::process::exit(1);
                        })?;
                    }
                    responder.respond(resp)
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |_req: AuthenticateRequest, responder: Responder<AuthenticateResponse>, _cx| {
                let mock = m_auth.clone();
                async move {
                    mock.log(json!({"event": "authenticate"}));
                    if mock.auth_hang {
                        return std::future::pending().await;
                    }
                    mock.state.lock().unwrap().authed = true;
                    responder.respond(AuthenticateResponse::new())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: NewSessionRequest, responder: Responder<NewSessionResponse>, _cx| {
                let mock = m_new.clone();
                async move {
                    let (result, count) = {
                        let mut state = mock.state.lock().unwrap();
                        if mock.auth_required && !state.authed {
                            (Err(AcpError::auth_required()), state.new_successes)
                        } else if mock
                            .fail_new_after
                            .map(|n| state.new_successes >= n)
                            .unwrap_or(false)
                        {
                            (
                                Err(AcpError::internal_error()
                                    .data("mock: session creation disabled")),
                                state.new_successes,
                            )
                        } else {
                            state.next_id += 1;
                            state.new_successes += 1;
                            let sid = format!("{}-sess-{}", mock.name, state.next_id);
                            state.sessions.insert(
                                sid.clone(),
                                SessionState {
                                    model: mock.models[0].clone(),
                                    cancelled: false,
                                    pending_edit: false,
                                    mcp_servers: req.mcp_servers.clone(),
                                },
                            );
                            (Ok(sid), state.new_successes)
                        }
                    };
                    match result {
                        Ok(sid) => {
                            mock.log(json!({
                                "event": "session_new",
                                "sessionId": sid,
                                "count": count,
                                "mcpServers": req.mcp_servers.iter().map(|s| match s {
                                    McpServer::Stdio(st) => st.name.clone(),
                                    _ => "other".to_string(),
                                }).collect::<Vec<_>>(),
                                // HTTP servers in full, for broker tests.
                                "mcpHttp": req.mcp_servers.iter().filter_map(|s| match s {
                                    McpServer::Http(h) => Some(json!({"name": h.name, "url": h.url,
                                        "headers": h.headers.iter().map(|x| json!([x.name, x.value])).collect::<Vec<_>>()})),
                                    _ => None,
                                }).collect::<Vec<_>>(),
                                "configDir": std::env::var("CLAUDE_CONFIG_DIR").ok(),
                            }));
                            if mock.list_delegate_tools {
                                match list_router_delegate_tools(&req.mcp_servers).await {
                                    Ok(tools) => mock.log(json!({
                                        "event": "delegate_tools",
                                        "sessionId": sid,
                                        "tools": tools,
                                    })),
                                    Err(error) => mock.log(json!({
                                        "event": "delegate_tools",
                                        "sessionId": sid,
                                        "error": error,
                                    })),
                                }
                            }
                            let mut resp = NewSessionResponse::new(sid)
                                .config_options(mock.config_options(&mock.models[0], "medium"));
                            if !mock.session_modes.is_empty() {
                                use agent_client_protocol::schema::v1::{
                                    SessionMode, SessionModeState,
                                };
                                resp = resp.modes(SessionModeState::new(
                                    mock.session_modes[0].clone(),
                                    mock.session_modes
                                        .iter()
                                        .map(|m| SessionMode::new(m.clone(), m.clone()))
                                        .collect::<Vec<_>>(),
                                ));
                            }
                            responder.respond(resp)
                        }
                        Err(err) => {
                            mock.log(json!({"event": "session_new_failed"}));
                            responder.respond_with_error(err)
                        }
                    }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: SetSessionConfigOptionRequest,
                  responder: Responder<SetSessionConfigOptionResponse>,
                  _cx| {
                let mock = m_set.clone();
                async move {
                    let sid = req.session_id.0.to_string();
                    let value = match &req.value {
                        SessionConfigOptionValue::ValueId { value } => value.0.to_string(),
                        _ => String::new(),
                    };
                    mock.log(json!({
                        "event": "set_config_option",
                        "agent": mock.name,
                        "sessionId": sid,
                        "configId": req.config_id.0.to_string(),
                        "value": value,
                    }));
                    if req.config_id.0.as_ref() == mock.effort_option && mock.native_efforts {
                        if !["low", "medium", "high", "xhigh", "max"].contains(&value.as_str()) {
                            return responder.respond_with_error(
                                AcpError::invalid_params().data("unknown effort"),
                            );
                        }
                        return responder.respond(SetSessionConfigOptionResponse::new(
                            mock.config_options(
                                &mock.models[0],
                                if mock.ignore_set_config {
                                    "medium"
                                } else {
                                    &value
                                },
                            ),
                        ));
                    }
                    if req.config_id.0.as_ref() != "model" {
                        return responder.respond_with_error(
                            AcpError::invalid_params().data("unknown config id"),
                        );
                    }
                    if !mock.models.contains(&value) {
                        return responder
                            .respond_with_error(AcpError::invalid_params().data("unknown model"));
                    }
                    let current = {
                        let mut state = mock.state.lock().unwrap();
                        let Some(session) = state.sessions.get_mut(&sid) else {
                            return responder.respond_with_error(
                                AcpError::invalid_params().data("unknown session"),
                            );
                        };
                        if !mock.ignore_set_config {
                            session.model = value.clone();
                        }
                        session.model.clone()
                    };
                    responder.respond(SetSessionConfigOptionResponse::new(
                        mock.config_options(&current, "medium"),
                    ))
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: PromptRequest,
                  responder: Responder<PromptResponse>,
                  cx: ConnectionTo<ClientRole>| {
                let mock = m_prompt.clone();
                async move {
                    // Heavy work happens in a task so cancel notifications
                    // keep flowing.
                    if std::env::var_os("MOCK_PROMPT_STEERING").is_some() {
                        cx.spawn(run_native_prompt(mock, req, responder, cx.clone()))
                    } else {
                        cx.spawn(run_prompt(mock, req, responder, cx.clone()))
                    }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: agent_client_protocol::schema::v1::LoadSessionRequest,
                  responder: Responder<agent_client_protocol::schema::v1::LoadSessionResponse>,
                  cx: ConnectionTo<ClientRole>| {
                let mock = m_load.clone();
                async move {
                    let sid = req.session_id.0.to_string();
                    mock.log(json!({"event": "session_load", "sessionId": sid}));
                    let known = {
                        let mut state = mock.state.lock().unwrap();
                        if let Some(s) = state.sessions.get_mut(&sid) {
                            s.mcp_servers = req.mcp_servers.clone();
                            true
                        } else {
                            false
                        }
                    };
                    if !known {
                        return responder.respond_with_error(
                            AcpError::invalid_params().data("unknown session"),
                        );
                    }
                    // Replay one transcript update before responding.
                    let _ = cx.send_notification(chunk(&sid, format!("replayed:{sid}")));
                    responder.respond(
                        agent_client_protocol::schema::v1::LoadSessionResponse::new()
                            .config_options(mock.config_options(&mock.models[0], "medium")),
                    )
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |_req: agent_client_protocol::schema::v1::ListSessionsRequest,
                  responder: Responder<agent_client_protocol::schema::v1::ListSessionsResponse>,
                  _cx| {
                let mock = m_list.clone();
                async move {
                    let sessions: Vec<agent_client_protocol::schema::v1::SessionInfo> = mock
                        .state
                        .lock()
                        .unwrap()
                        .sessions
                        .keys()
                        .map(|sid| {
                            agent_client_protocol::schema::v1::SessionInfo::new(
                                sid.clone(),
                                std::env::temp_dir(),
                            )
                        })
                        .collect();
                    responder.respond(
                        agent_client_protocol::schema::v1::ListSessionsResponse::new(sessions),
                    )
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: agent_client_protocol::schema::v1::CloseSessionRequest,
                  responder: Responder<agent_client_protocol::schema::v1::CloseSessionResponse>,
                  _cx| {
                let mock = m_close.clone();
                async move {
                    let sid = req.session_id.0.to_string();
                    mock.log(json!({"event": "session_close", "sessionId": sid}));
                    // Closing ends the live session but keeps it loadable.
                    responder
                        .respond(agent_client_protocol::schema::v1::CloseSessionResponse::new())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: agent_client_protocol::schema::v1::DeleteSessionRequest,
                  responder: Responder<
                agent_client_protocol::schema::v1::DeleteSessionResponse,
            >,
                  _cx| {
                let mock = m_delete.clone();
                async move {
                    let sid = req.session_id.0.to_string();
                    mock.log(json!({"event": "session_delete", "sessionId": sid}));
                    let removed = mock.state.lock().unwrap().sessions.remove(&sid).is_some();
                    if removed {
                        responder.respond(
                            agent_client_protocol::schema::v1::DeleteSessionResponse::new(),
                        )
                    } else {
                        responder
                            .respond_with_error(AcpError::invalid_params().data("unknown session"))
                    }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: agent_client_protocol::schema::v1::ResumeSessionRequest,
                  responder: Responder<
                agent_client_protocol::schema::v1::ResumeSessionResponse,
            >,
                  _cx| {
                let mock = m_resume.clone();
                async move {
                    let sid = req.session_id.0.to_string();
                    mock.log(json!({"event": "session_resume", "sessionId": sid}));
                    let known = mock.state.lock().unwrap().sessions.contains_key(&sid);
                    if known {
                        responder.respond(
                            agent_client_protocol::schema::v1::ResumeSessionResponse::new(),
                        )
                    } else {
                        responder
                            .respond_with_error(AcpError::invalid_params().data("unknown session"))
                    }
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: agent_client_protocol::schema::v1::SetSessionModeRequest,
                  responder: Responder<
                agent_client_protocol::schema::v1::SetSessionModeResponse,
            >,
                  cx: ConnectionTo<ClientRole>| {
                let mock = m_setmode.clone();
                async move {
                    let sid = req.session_id.0.to_string();
                    let mode = req.mode_id.0.to_string();
                    mock.log(json!({"event": "set_mode", "sessionId": sid, "modeId": mode}));
                    if !mock.session_modes.contains(&mode) {
                        return responder
                            .respond_with_error(AcpError::invalid_params().data("unknown mode"));
                    }
                    if mock.mode_update {
                        let frame = UntypedMessage::new(
                            "session/update",
                            json!({"sessionId": sid, "update": {
                                "sessionUpdate": "current_mode_update", "currentModeId": mode
                            }}),
                        )?;
                        let _ = cx.send_notification(frame);
                    }
                    responder
                        .respond(agent_client_protocol::schema::v1::SetSessionModeResponse::new())
                }
            },
            on_receive_request!(),
        )
        .on_receive_notification(
            move |notif: CancelNotification, cx: ConnectionTo<ClientRole>| {
                let mock = m_cancel.clone();
                async move {
                    let sid = notif.session_id.0.to_string();
                    mock.log(json!({"event": "cancel", "sessionId": sid}));
                    if let Some(s) = mock.state.lock().unwrap().sessions.get_mut(&sid) {
                        s.cancelled = true;
                        if std::mem::take(&mut s.pending_edit) {
                            // Real adapters end cancelled tools with a failed status,
                            // sometimes without any result diagnostics (Gemini 2026-12-02).
                            let _ = cx.send_notification(SessionNotification::new(
                                sid.clone(),
                                SessionUpdate::ToolCall(ToolCall::new("guarded-edit", "Edit")
                                    .kind(ToolKind::Edit).status(ToolCallStatus::Failed)),
                            ));
                        }
                    }
                    Ok(())
                }
            },
            on_receive_notification!(),
        )
        .on_receive_dispatch(
            move |message: Dispatch, _cx| {
                let mock = m_steer.clone();
                async move {
                    match message {
                        Dispatch::Request(msg, responder)
                            if msg.method() == "_session/steering" =>
                        {
                            mock.log(json!({"event": "steer", "params": msg.params()}));
                            if std::env::var_os("MOCK_STEERING_UNSUPPORTED").is_some() {
                                responder.respond_with_error(AcpError::method_not_found())?;
                                return Ok(Handled::Yes);
                            }
                            let declined = msg.params().to_string().contains("DECLINED-STEER");
                            responder.respond(
                                json!({"outcome": if declined { "declined" } else { "injected" }}),
                            )?;
                            Ok(Handled::Yes)
                        }
                        message => Ok(Handled::No {
                            message,
                            retry: false,
                        }),
                    }
                }
            },
            on_receive_dispatch!(),
        )
        .connect_to(kory_router::transport::stdio_lines())
        .await;

    if let Err(err) = result {
        if kory_router::transport::is_disconnect(&err) {
            return;
        }
        eprintln!("mock-agent exited with error: {err}");
        std::process::exit(1);
    }
}
