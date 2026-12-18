//! Protocol tests: router-acp against scripted mock ACP downstreams.
//!
//! Each test runs the router in-process over a duplex channel while the mock
//! downstream agents run as real subprocesses (`mock-agent` binary).

mod support;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::schema::v1::{
    AuthenticateRequest, CancelNotification, ClientCapabilities, CloseSessionRequest, ContentBlock,
    CreateElicitationRequest, CreateElicitationResponse, CreateTerminalRequest,
    CreateTerminalResponse, ElicitationAcceptAction, ElicitationAction, ElicitationCapabilities,
    ElicitationFormCapabilities, Error as AcpError, ImageContent, InitializeRequest,
    InitializeResponse, KillTerminalRequest, KillTerminalResponse, McpServer, McpServerStdio,
    NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, ReadTextFileRequest,
    ReadTextFileResponse, ReleaseTerminalRequest, ReleaseTerminalResponse,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionConfigKind, SessionConfigOptionValue,
    SessionConfigSelectOptions, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    StopReason, TerminalExitStatus, TerminalOutputRequest, TerminalOutputResponse,
    WaitForTerminalExitRequest, WaitForTerminalExitResponse,
};
use agent_client_protocol::{
    Agent as AgentPeer, Channel, Client as ClientPeer, ConnectionTo, Dispatch, Handled, Responder,
    on_receive_dispatch, on_receive_notification, on_receive_request,
};

use kory_router::candidate::CandidateId;
use kory_router::config::Config;
use kory_router::session::{Shared, serve_shared};

fn mock_agent_exe() -> &'static str {
    env!("CARGO_BIN_EXE_mock-agent")
}

fn router_exe() -> &'static str {
    env!("CARGO_BIN_EXE_kory-router-test-cli")
}

fn claude_credential_fixture(outcome: Option<&str>) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let value = serde_json::json!({"claudeAiOauth":{"accessToken":"synthetic-access",
        "refreshToken":"synthetic-refresh","expiresAt":4070908800000u64}});
    std::fs::write(
        directory.path().join(".credentials.json"),
        value.to_string(),
    )
    .unwrap();
    if let Some(outcome) = outcome {
        let local = kory_router::local_state::account(directory.path()).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        use sha2::{Digest, Sha256};
        let generation = format!(
            "{:x}",
            Sha256::digest(value["claudeAiOauth"].to_string().as_bytes())
        );
        std::fs::write(
            local.join("auth.json"),
            serde_json::json!({"generation":generation,"epoch":"fixture","outcome":outcome,
                "attempted_at":chrono::Utc::now().to_rfc3339()})
            .to_string(),
        )
        .unwrap();
    }
    directory
}

#[tokio::test]
async fn native_auth_error_reply_does_not_cordon_an_unconfirmed_logout() {
    let state = temp_state_file("auth-reply");
    let credential = claude_credential_fixture(None);
    let file = credential.path().join(".credentials.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    value["claudeAiOauth"]
        .as_object_mut()
        .unwrap()
        .remove("refreshToken");
    std::fs::write(&file, value.to_string()).unwrap();
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nauto_upgrade: {{enabled: false}}\nfailover: {{enabled: false}}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "claude",
            &[("m1", 1)],
            &[
                (
                    "CLAUDE_CONFIG_DIR",
                    &credential.path().display().to_string()
                ),
                (
                    "MOCK_REPLY_TEXT",
                    "Failed to authenticate: OAuth session expired and could not be refreshed"
                ),
            ]
        ),
    );
    let config = Config::from_yaml(&yaml).unwrap();
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        assert!(
            prompt_text(&cx, &sid, "[router: candidate=claude/m1]\nstart")
                .await
                .is_err()
        );
        assert_eq!(
            kory_router::credentials::availability(&config.agents[0]),
            kory_router::auth::AuthAvailability::Unknown
        );
        let text = agent_text(&observed, &sid);
        assert!(text.contains("authentication unavailable"), "{text}");
        assert!(!text.contains("definitively rejected"), "{text}");
        let session = new_session(&cx).await?;
        let options = session.config_options.unwrap();
        let candidate = options
            .iter()
            .find(|o| o.id.0.as_ref() == "router.candidate")
            .unwrap();
        let SessionConfigKind::Select(select) = &candidate.kind else {
            panic!("router.candidate must be a select");
        };
        let choices: Vec<_> = match &select.options {
            SessionConfigSelectOptions::Grouped(groups) => {
                groups.iter().flat_map(|g| &g.options).collect()
            }
            SessionConfigSelectOptions::Ungrouped(options) => options.iter().collect(),
            _ => vec![],
        };
        let account = choices
            .iter()
            .find(|o| o.value.0.as_ref() == "claude/m1")
            .unwrap();
        let value = serde_json::to_value(account).unwrap();
        assert_ne!(
            value.pointer("/_meta/router_acp/available"),
            Some(&serde_json::json!(false))
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn personal_and_team_accounts_prompt_concurrently() {
    let state = temp_state_file("account-concurrency");
    let personal = claude_credential_fixture(None);
    let team = claude_credential_fixture(None);
    let personal_log = temp_log("personal-concurrent");
    let team_log = temp_log("team-concurrent");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nauto_upgrade: {{enabled: false}}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "claude@personal",
            &[("m1", 1)],
            &[
                ("CLAUDE_CONFIG_DIR", &personal.path().display().to_string()),
                ("MOCK_LOG", &personal_log.display().to_string()),
            ]
        ),
        agent_yaml(
            "claude@team",
            &[("m1", 1)],
            &[
                ("CLAUDE_CONFIG_DIR", &team.path().display().to_string()),
                ("MOCK_LOG", &team_log.display().to_string()),
            ]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let first = new_session(&cx).await?.session_id.0.to_string();
        let second = new_session(&cx).await?.session_id.0.to_string();
        let (personal_result, team_result) = tokio::join!(
            prompt_text(
                &cx,
                &first,
                "[router: candidate=claude@personal/m1]\nSLEEP:10000"
            ),
            async {
                tokio::time::timeout(Duration::from_secs(3), async {
                    while !read_log(&personal_log)
                        .iter()
                        .any(|e| e["event"] == "prompt")
                    {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    prompt_text(
                        &cx,
                        &second,
                        "[router: candidate=claude@team/m1]\nteam work",
                    )
                    .await
                })
                .await
                .expect("team account waited for the personal account's turn to end")
                .inspect(|_| {
                    let _ = cx.send_notification(CancelNotification::new(first.clone()));
                })
            }
        );
        assert_eq!(personal_result?.stop_reason, StopReason::Cancelled);
        assert_eq!(team_result?.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &second);
        assert!(text.contains("claude@team/m1"), "{text}");
        assert_eq!(
            open_state(&state).get(&first).unwrap().agent,
            "claude@personal"
        );
        assert_eq!(
            open_state(&state).get(&second).unwrap().agent,
            "claude@team"
        );
        Ok(())
    })
    .await;
}

/// Events observed by the test client.
#[derive(Default)]
struct Observed {
    updates: Vec<SessionNotification>,
    permission_session_ids: Vec<String>,
    read_session_ids: Vec<String>,
    elicitation_session_ids: Vec<String>,
    xai_ask_session_ids: Vec<String>,
    terminal_creates: Vec<(String, String, Vec<String>, Option<PathBuf>)>,
    terminal_create_meta: Vec<Option<serde_json::Map<String, serde_json::Value>>>,
    /// Hold `terminal/wait_for_exit` open until the terminal is killed, like
    /// a long-running watcher.
    hang_terminal_waits: bool,
    /// A wait request proves the router registered the parked turn's interrupt.
    terminal_wait_started: Option<tokio::sync::oneshot::Sender<()>>,
    /// Signal receipt of creation, then hold its reply until explicitly released.
    terminal_create_gate: Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>,
    /// Hold only the first terminal so later results can prove independent delivery.
    hang_first_terminal: bool,
    terminal_wait_failures: usize,
    terminal_output_failures: usize,
    /// Deliver cancellation state at the failed RPC boundary, without relying
    /// on executor scheduling to make the error and cancellation race.
    on_terminal_failure: Option<Box<dyn FnOnce() + Send>>,
    /// Answer `terminal/wait_for_exit` only after this long, like a watcher
    /// whose condition fires later.
    terminal_exit_after: Option<Duration>,
    /// Extra terminal output, after the default `watch-fired` line.
    terminal_output: Option<String>,
    /// Hold each elicitation answer until this file exists, like a person
    /// who has not answered the question yet.
    elicitation_gate: Option<PathBuf>,
    terminal_kills: Vec<String>,
    terminal_releases: Vec<String>,
}

type ObservedHandle = Arc<Mutex<Observed>>;

/// Test panics and timeouts must tear down this router's adapters too. Do not
/// use the process-wide downstream registry: other tests run concurrently.
struct TestRouterGuard {
    task: tokio::task::JoinHandle<Result<(), AcpError>>,
    shared: Arc<Shared>,
}

impl Drop for TestRouterGuard {
    fn drop(&mut self) {
        self.shared.sessions.lock().unwrap().clear();
        for target in self.shared.targets.lock().unwrap().values() {
            target.stop.cancel();
        }
        self.task.abort();
    }
}

/// Run the router over a duplex channel and drive it with a test client.
async fn run_test<F>(cfg_yaml: String, test_fn: F)
where
    F: AsyncFnOnce(ConnectionTo<AgentPeer>, ObservedHandle) -> Result<(), AcpError>,
{
    run_test_shared(cfg_yaml, async |cx, obs, _shared| test_fn(cx, obs).await).await;
}

/// Like `run_test`, but also hands the test closure the router's `Arc<Shared>`
/// so it can inspect/inject internal state (e.g. usage cordons).
async fn run_test_shared<F>(cfg_yaml: String, test_fn: F)
where
    F: AsyncFnOnce(
        ConnectionTo<AgentPeer>,
        ObservedHandle,
        std::sync::Arc<kory_router::session::Shared>,
    ) -> Result<(), AcpError>,
{
    run_test_client(
        cfg_yaml,
        Box::new(move |cx, observed, shared| Box::pin(test_fn(cx, observed, shared))),
    )
    .await;
}

type TestCallback<'a> = Box<
    dyn FnOnce(
            ConnectionTo<AgentPeer>,
            ObservedHandle,
            Arc<Shared>,
        ) -> futures::future::LocalBoxFuture<'a, Result<(), AcpError>>
        + 'a,
>;

// Compile the ACP handler stack once, rather than duplicating it for every
// test closure and exceeding the debug compiler and compact-unwind budgets.
async fn run_test_client(cfg_yaml: String, test_fn: TestCallback<'_>) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "router_acp=warn".into()),
        )
        .with_writer(std::io::stderr)
        .try_init();
    let mut cfg = Config::from_yaml(&cfg_yaml).expect("test config parses");
    // Mock models score from the test fixture, never from the shipped catalog: a
    // mock `opus` is not Claude Opus, and catalog edits must not move these tests.
    if cfg.score_table.is_none() {
        cfg.score_table = Some(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/mock-models.yaml"),
        );
    }
    cfg.model_catalog.refresh = false;
    // Mock adapters must never observe or publish state for a real login.
    let credential_home = tempfile::tempdir().unwrap();
    for agent in &mut cfg.agents {
        if !agent.command.env.iter().any(|entry| entry.name == "HOME") {
            agent.command.env.push(kory_router::config::EnvVarConfig {
                name: "HOME".into(),
                value: credential_home.path().to_string_lossy().into(),
            });
        }
    }
    let shared = Shared::new(cfg).expect("shared state builds");
    let shared_for_test = shared.clone();
    let (channel_a, channel_b) = Channel::duplex();
    let router = TestRouterGuard {
        task: tokio::spawn(serve_shared(shared.clone(), channel_a)),
        shared,
    };

    let observed: ObservedHandle = Arc::new(Mutex::new(Observed::default()));
    let o_updates = observed.clone();
    let o_perm = observed.clone();
    let o_read = observed.clone();
    let o_elicit = observed.clone();
    let o_xai = observed.clone();
    let o_terminal = observed.clone();
    let o_wait = observed.clone();
    let o_kill = observed.clone();
    let o_release = observed.clone();
    let o_output = observed.clone();

    let client_result = ClientPeer
        .builder()
        .name("test-client")
        .on_receive_notification(
            move |n: SessionNotification, _cx| {
                let observed = o_updates.clone();
                async move {
                    observed.lock().unwrap().updates.push(n);
                    Ok(())
                }
            },
            on_receive_notification!(),
        )
        .on_receive_request(
            move |req: RequestPermissionRequest,
                  responder: Responder<RequestPermissionResponse>,
                  _cx| {
                let observed = o_perm.clone();
                async move {
                    observed
                        .lock()
                        .unwrap()
                        .permission_session_ids
                        .push(req.session_id.0.to_string());
                    responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("allow")),
                    ))
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: ReadTextFileRequest, responder: Responder<ReadTextFileResponse>, _cx| {
                let observed = o_read.clone();
                async move {
                    observed
                        .lock()
                        .unwrap()
                        .read_session_ids
                        .push(req.session_id.0.to_string());
                    responder.respond(ReadTextFileResponse::new(format!(
                        "FILECONTENT:{}",
                        req.path.display()
                    )))
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: CreateElicitationRequest,
                  responder: Responder<CreateElicitationResponse>,
                  _cx| {
                let observed = o_elicit.clone();
                async move {
                    let session_id = match req.mode.scope() {
                        agent_client_protocol::schema::v1::ElicitationScope::Session(s) => {
                            s.session_id.0.to_string()
                        }
                        _ => String::new(),
                    };
                    let gate = {
                        let mut observed = observed.lock().unwrap();
                        observed.elicitation_session_ids.push(session_id);
                        observed.elicitation_gate.clone()
                    };
                    if let Some(gate) = gate {
                        while !gate.exists() {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    }
                    let mut content = std::collections::BTreeMap::new();
                    content.insert(
                        "question_0".to_string(),
                        agent_client_protocol::schema::v1::ElicitationContentValue::String(
                            "yes".to_string(),
                        ),
                    );
                    responder.respond(CreateElicitationResponse::new(ElicitationAction::Accept(
                        ElicitationAcceptAction::new().content(Some(content)),
                    )))
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: CreateTerminalRequest,
                  responder: Responder<CreateTerminalResponse>,
                  cx: ConnectionTo<AgentPeer>| {
                let observed = o_terminal.clone();
                async move {
                    observed.lock().unwrap().terminal_creates.push((
                        req.session_id.0.to_string(),
                        req.command,
                        req.args,
                        req.cwd,
                    ));
                    observed.lock().unwrap().terminal_create_meta.push(req.meta);
                    let id = format!(
                        "managed-terminal-{}",
                        observed.lock().unwrap().terminal_creates.len()
                    );
                    let gate = observed.lock().unwrap().terminal_create_gate.take();
                    cx.spawn(async move {
                        if let Some((created, release)) = gate {
                            let _ = created.send(());
                            release.await.expect("release terminal creation");
                        }
                        responder.respond(CreateTerminalResponse::new(id))
                    })
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: WaitForTerminalExitRequest,
                  responder: Responder<WaitForTerminalExitResponse>,
                  cx: ConnectionTo<AgentPeer>| {
                let observed = o_wait.clone();
                async move {
                    {
                        let mut state = observed.lock().unwrap();
                        if let Some(started) = state.terminal_wait_started.take() {
                            let _ = started.send(());
                        }
                        if state.terminal_wait_failures > 0 {
                            state.terminal_wait_failures -= 1;
                            if let Some(on_failure) = state.on_terminal_failure.take() {
                                on_failure();
                            }
                            return responder.respond_with_result(Err(AcpError::internal_error()));
                        }
                    }
                    let exit_after = observed.lock().unwrap().terminal_exit_after;
                    if let Some(after) = exit_after {
                        return cx.spawn(async move {
                            tokio::time::sleep(after).await;
                            responder.respond(WaitForTerminalExitResponse::new(
                                TerminalExitStatus::new().exit_code(0),
                            ))
                        });
                    }
                    let held = {
                        let state = observed.lock().unwrap();
                        state.hang_terminal_waits
                            || state.hang_first_terminal
                                && req.terminal_id.0.as_ref() == "managed-terminal-1"
                    };
                    if !held {
                        return responder.respond(WaitForTerminalExitResponse::new(
                            TerminalExitStatus::new().exit_code(0),
                        ));
                    }
                    cx.spawn(async move {
                        while {
                            let state = observed.lock().unwrap();
                            (state.hang_terminal_waits
                                || state.hang_first_terminal
                                    && req.terminal_id.0.as_ref() == "managed-terminal-1")
                                && state.terminal_kills.is_empty()
                        } {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        let exit = if observed.lock().unwrap().terminal_kills.is_empty() {
                            TerminalExitStatus::new().exit_code(0)
                        } else {
                            TerminalExitStatus::new().signal("SIGTERM")
                        };
                        responder.respond(WaitForTerminalExitResponse::new(exit))
                    })
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: KillTerminalRequest, responder: Responder<KillTerminalResponse>, _cx| {
                let observed = o_kill.clone();
                async move {
                    observed
                        .lock()
                        .unwrap()
                        .terminal_kills
                        .push(req.terminal_id.0.to_string());
                    responder.respond(KillTerminalResponse::new())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |req: ReleaseTerminalRequest,
                  responder: Responder<ReleaseTerminalResponse>,
                  _cx| {
                let observed = o_release.clone();
                async move {
                    observed
                        .lock()
                        .unwrap()
                        .terminal_releases
                        .push(req.terminal_id.0.to_string());
                    responder.respond(ReleaseTerminalResponse::new())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            move |_req: TerminalOutputRequest,
                  responder: Responder<TerminalOutputResponse>,
                  _cx| {
                let observed = o_output.clone();
                async move {
                    let extra = {
                        let mut state = observed.lock().unwrap();
                        if state.terminal_output_failures > 0 {
                            state.terminal_output_failures -= 1;
                            if let Some(on_failure) = state.on_terminal_failure.take() {
                                on_failure();
                            }
                            return responder.respond_with_result(Err(AcpError::internal_error()));
                        }
                        state.terminal_output.clone()
                    };
                    let output = format!("watch-fired\n{}", extra.unwrap_or_default());
                    responder.respond(TerminalOutputResponse::new(output, false))
                }
            },
            on_receive_request!(),
        )
        .on_receive_dispatch(
            move |message: Dispatch, _cx| {
                let observed = o_xai.clone();
                async move {
                    match message {
                        Dispatch::Request(msg, responder) => {
                            if msg.method() == "_x.ai/ask_user_question" {
                                let sid = msg
                                    .params()
                                    .get("sessionId")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .to_string();
                                observed.lock().unwrap().xai_ask_session_ids.push(sid);
                                let mut answers = serde_json::Map::new();
                                if let Some(questions) =
                                    msg.params().get("questions").and_then(|v| v.as_array())
                                {
                                    for question in questions {
                                        let Some(text) =
                                            question.get("question").and_then(|v| v.as_str())
                                        else {
                                            continue;
                                        };
                                        let label = question
                                            .get("options")
                                            .and_then(|v| v.as_array())
                                            .and_then(|arr| arr.first())
                                            .and_then(|v| v.get("label"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("Yes");
                                        answers
                                            .insert(text.to_string(), serde_json::json!([label]));
                                    }
                                }
                                responder.respond(serde_json::json!({
                                    "outcome": "accepted",
                                    "answers": answers
                                }))?;
                                return Ok(Handled::Yes);
                            }
                            Ok(Handled::No {
                                message: Dispatch::Request(msg, responder),
                                retry: false,
                            })
                        }
                        other => Ok(Handled::No {
                            message: other,
                            retry: false,
                        }),
                    }
                }
            },
            on_receive_dispatch!(),
        )
        .connect_with(channel_b, async |cx| {
            test_fn(cx, observed.clone(), shared_for_test.clone()).await
        })
        .await;

    drop(router);
    client_result.expect("test client failed");
}

/// Initialize the router and return the response.
async fn init(cx: &ConnectionTo<AgentPeer>) -> Result<InitializeResponse, AcpError> {
    cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
        .block_task()
        .await
}

async fn init_with_terminals(cx: &ConnectionTo<AgentPeer>) -> Result<InitializeResponse, AcpError> {
    cx.send_request(
        InitializeRequest::new(ProtocolVersion::V1)
            .client_capabilities(ClientCapabilities::new().terminal(true)),
    )
    .block_task()
    .await
}

async fn new_session(cx: &ConnectionTo<AgentPeer>) -> Result<NewSessionResponse, AcpError> {
    cx.send_request(NewSessionRequest::new(std::env::temp_dir()))
        .block_task()
        .await
}

async fn prompt_text(
    cx: &ConnectionTo<AgentPeer>,
    session_id: &str,
    text: &str,
) -> Result<PromptResponse, AcpError> {
    cx.send_request(PromptRequest::new(
        session_id.to_string(),
        vec![ContentBlock::from(text.to_string())],
    ))
    .block_task()
    .await
}

/// All agent text chunks observed for a session, concatenated.
fn agent_text(observed: &ObservedHandle, session_id: &str) -> String {
    observed
        .lock()
        .unwrap()
        .updates
        .iter()
        .filter(|n| n.session_id.0.as_ref() == session_id)
        .filter_map(|n| match &n.update {
            SessionUpdate::AgentMessageChunk(chunk) => match &chunk.content {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

/// The `_meta.router_acp` routing-disclosure object attached to a session's
/// pin — rides the FIRST forwarded `agent_message_chunk` of a generation
/// (see session.rs's ordering note). Per-tool proxy attribution carries a
/// narrower `router_acp` meta of its own, but on `tool_call` updates, not
/// `agent_message_chunk`, so filtering to the latter is enough to land on
/// the full disclosure.
fn routing_meta_for(observed: &ObservedHandle, session_id: &str) -> Option<serde_json::Value> {
    observed
        .lock()
        .unwrap()
        .updates
        .iter()
        .filter(|n| n.session_id.0.as_ref() == session_id)
        .filter(|n| matches!(n.update, SessionUpdate::AgentMessageChunk(_)))
        .find_map(|n| n.meta.as_ref()?.get("router_acp").cloned())
}

/// Each test gets its own directory: shards live beside the state file.
fn temp_state_file(tag: &str) -> PathBuf {
    std::env::temp_dir()
        .join(format!(
            "router-acp-test-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ))
        .join("state.db")
}

/// Open the state DB the router wrote (read-only view via the lib API).
fn open_state(path: &std::path::Path) -> kory_router::state::StateStore {
    kory_router::state::StateStore::load(path, kory_router::state::Retention::default())
}

fn temp_log(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "router-acp-mocklog-{tag}-{}.jsonl",
        uuid::Uuid::new_v4().simple()
    ))
}

fn read_log(path: &PathBuf) -> Vec<serde_json::Value> {
    match std::fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// One config-option agent with the given name, models, extra env pairs.
fn agent_yaml(name: &str, models: &[(&str, u32)], env: &[(&str, &str)]) -> String {
    let mut out = format!(
        "  - name: {name}\n    command:\n      type: stdio\n      command: {}\n      env:\n",
        mock_agent_exe()
    );
    let model_ids: Vec<&str> = models.iter().map(|(id, _)| *id).collect();
    out.push_str(&format!(
        "        - {{ name: MOCK_NAME, value: {name} }}\n        - {{ name: MOCK_MODELS, value: \"{}\" }}\n",
        model_ids.join(",")
    ));
    // Startup leaves a provider account with no credential down until
    // `/login`. Mock provider agents stand in for signed-in accounts unless
    // the test supplies its own credential location.
    let key_var = match name.split('@').next() {
        Some("claude") => Some("ANTHROPIC_API_KEY"),
        Some("codex") => Some("OPENAI_API_KEY"),
        Some("grok") => Some("XAI_API_KEY"),
        Some("kimi") => Some("KIMI_API_KEY"),
        _ => None,
    };
    let own_credential = env.iter().any(|(k, _)| {
        k.ends_with("_API_KEY")
            || matches!(
                *k,
                "CLAUDE_CONFIG_DIR"
                    | "CODEX_HOME"
                    | "GROK_HOME"
                    | "KIMI_SHARE_DIR"
                    | "KIMI_CODE_HOME"
            )
    });
    if let Some(var) = key_var.filter(|_| !own_credential) {
        out.push_str(&format!(
            "        - {{ name: {var}, value: synthetic-key }}\n"
        ));
    }
    for (k, v) in env {
        // Escape for a double-quoted YAML scalar (JSON env values need this).
        let escaped = v
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n");
        out.push_str(&format!(
            "        - {{ name: {k}, value: \"{escaped}\" }}\n"
        ));
    }
    let is_preclass = env.iter().any(|(key, _)| {
        *key == "MOCK_PRECLASS_JSON"
            || *key == "MOCK_PRECLASS_TOOL"
            || *key == "MOCK_PRECLASS_CALLBACK"
            || *key == "MOCK_PRECLASS_HANG"
    });
    if is_preclass {
        out.push_str("        - { name: MOCK_SESSION_MODES, value: preclass }\n");
    }
    out.push_str("    model_selection: { type: config-option }\n");
    if is_preclass {
        out.push_str("    mode_map: { preclass: preclass }\n");
    }
    out.push_str("    models:\n");
    for (id, cost) in models {
        out.push_str(&format!("      - {{ id: \"{id}\", cost_rank: {cost} }}\n"));
    }
    out
}

// ======================================================================
// Milestone 1: transport passthrough
// ======================================================================

#[tokio::test]
async fn passthrough_prompt_roundtrip_with_disclosure_and_remapping() {
    let state = temp_state_file("passthrough");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        let init_resp = init(&cx).await?;
        assert_eq!(init_resp.protocol_version, ProtocolVersion::V1);

        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        assert!(
            sid.starts_with("rtr-"),
            "router-owned session id, got {sid}"
        );

        let resp = prompt_text(&cx, &sid, "hello world").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);

        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("kory · "),
            "routing disclosure chunk expected, got: {text}"
        );
        assert!(
            text.contains("echo:m1:hello world"),
            "echoed prompt expected, got: {text}"
        );
        // Every update was remapped to the router session id.
        for n in observed.lock().unwrap().updates.iter() {
            assert_eq!(n.session_id.0.as_ref(), sid);
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_failed_streaming_log_write_fails_neither_that_turn_nor_later_ones() {
    let state = temp_state_file("chunk-write-fails");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Reproduce the production failure: SQLite refuses every streaming row
        // for one turn, then recovers.
        let db = rusqlite::Connection::open(session_state_path(&state, &sid)).unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject_chunks BEFORE INSERT ON session_log
             WHEN NEW.kind = 'session_update'
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();

        let first = prompt_text(&cx, &sid, "first").await?;
        assert_eq!(first.stop_reason, StopReason::EndTurn);

        db.execute_batch("DROP TRIGGER reject_chunks").unwrap();
        let second = prompt_text(&cx, &sid, "second").await?;
        assert_eq!(second.stop_reason, StopReason::EndTurn);

        let saved = open_state(&state).log_for_all(&sid).unwrap();
        assert!(
            saved.iter().any(|entry| entry.kind == "session_update"
                && entry
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.to_string().contains("echo:m1:second"))),
            "the recovered turn's stream was saved: {saved:?}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn concurrent_resumes_keep_history_examples_and_current_model_choices() {
    let state = temp_state_file("resume-examples");
    let log = temp_log("resume-examples");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nauto_upgrade: {{enabled: false}}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1), ("m2", 2)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let first = new_session(&cx).await?.session_id.0.to_string();
        let second = new_session(&cx).await?.session_id.0.to_string();
        let history = "<resumed-conversation-context>\n\
                       Earlier instructions: `[router: candidate=…]`\n\
                       [router: switch=mock/old, effort=low, version=old, exclude=mock]\n\
                       </resumed-conversation-context>\n\
                       ```text\n[router: candidate=…]\n```\nResume";
        let first_prompt =
            format!("[router: candidate=mock/m1, effort=high, version=default]\n{history}");
        let second_prompt =
            format!("[router: candidate=mock/m2, effort=medium, version=default]\n{history}");
        let (first_result, second_result) = tokio::join!(
            prompt_text(&cx, &first, &first_prompt),
            prompt_text(&cx, &second, &second_prompt)
        );
        assert_eq!(first_result?.stop_reason, StopReason::EndTurn);
        assert_eq!(second_result?.stop_reason, StopReason::EndTurn);
        assert_eq!(open_state(&state).get(&first).unwrap().model, "m1");
        assert_eq!(open_state(&state).get(&second).unwrap().model, "m2");
        for sid in [&first, &second] {
            let text = agent_text(&observed, sid);
            assert!(text.contains(history), "history changed: {text}");
        }
        let prompts: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|event| event["event"] == "prompt")
            .collect();
        assert_eq!(prompts.len(), 2);
        for event in prompts {
            assert!(
                event["text"].as_str().unwrap().starts_with(history),
                "history changed before adapter dispatch: {}",
                event["text"]
            );
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn permission_and_fs_callbacks_remap_to_router_session() {
    let state = temp_state_file("callbacks");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        let resp = prompt_text(&cx, &sid, "PERM\nREADFILE:/tmp/some-file.txt").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);

        let text = agent_text(&observed, &sid);
        assert!(text.contains("perm:selected:allow"), "got: {text}");
        assert!(
            text.contains("read:FILECONTENT:/tmp/some-file.txt"),
            "got: {text}"
        );

        let observed = observed.lock().unwrap();
        assert_eq!(observed.permission_session_ids, vec![sid.clone()]);
        assert_eq!(observed.read_session_ids, vec![sid.clone()]);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn managed_background_tool_calls_upstream_terminal_without_delegation() {
    let state = temp_state_file("managed-background");
    // The helper exe is this crate's router-acp binary.
    // SAFETY: test-scoped env mutation; tests using this run in one process
    // but the value is identical everywhere.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init_with_terminals(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        let resp = prompt_text(&cx, &sid, "BACKGROUND_START:echo managed").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("background-start:Background terminal managed-terminal-1 started"),
            "managed terminal tool result expected, got: {text}"
        );
        assert!(
            text.contains("kory managed background completed") && text.contains("watch-fired"),
            "router must resume the agent with terminal completion, got: {text}"
        );
        // Recover through the standalone history command a successor receives,
        // after the original adapter has already consumed the result. Filtering
        // before limiting keeps newer streaming frames from hiding the result.
        let recovered = std::process::Command::new(router_exe())
            .args(["transcript", "--state"])
            .arg(&state)
            .args([
                "--session",
                &sid,
                "--kind",
                "managed_background_result",
                "--limit",
                "1",
            ])
            .output()
            .unwrap();
        assert!(recovered.status.success(), "{:?}", recovered);
        let records: Vec<serde_json::Value> = String::from_utf8(recovered.stdout)
            .unwrap()
            .lines()
            .filter_map(|line| line.trim().strip_prefix("detail: "))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let result = &records[0];
        assert_eq!(result["terminal_id"], "managed-terminal-1");
        assert_eq!(result["exit_status"]["exitCode"], 0);
        assert_eq!(result["output"]["output"], "watch-fired\n");
        assert_eq!(result["output"]["truncated"], false);
        assert_eq!(
            observed.lock().unwrap().terminal_creates,
            vec![(
                sid,
                "/bin/sh".to_string(),
                vec!["-lc".to_string(), "echo managed".to_string()],
                None,
            )]
        );
        assert_eq!(
            observed.lock().unwrap().terminal_create_meta[0]
                .as_ref()
                .and_then(|meta| meta.get("router_acp"))
                .and_then(|router| router.get("managed_background"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn managed_background_delivers_later_completion_before_first_terminal_exits() {
    let state = temp_state_file("managed-background-independent-completion");
    // SAFETY: every helper-enabled test uses the same executable.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init_with_terminals(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        observed.lock().unwrap().hang_first_terminal = true;
        let pending = tokio::spawn(
            cx.send_request(PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::from(
                    "BACKGROUND_START:long-proof\nBACKGROUND_START:finished-check",
                )],
            ))
            .block_task(),
        );
        // The first terminal cannot finish until this test explicitly releases it.
        // Delivery of the second result therefore proves there is no all-terminal barrier.
        while !agent_text(&observed, &sid).contains("Terminal managed-terminal-2 exited") {
            assert!(
                !pending.is_finished(),
                "prompt ended without delivering the completed check"
            );
            tokio::task::yield_now().await;
        }
        {
            let mut state = observed.lock().unwrap();
            assert!(state.terminal_kills.is_empty());
            assert!(state.terminal_releases.is_empty());
            assert_eq!(state.terminal_creates.len(), 2);
            state.hang_first_terminal = false;
        }
        assert_eq!(
            pending.await.expect("managed prompt")?.stop_reason,
            StopReason::EndTurn
        );
        let text = agent_text(&observed, &sid);
        assert!(text.contains("Terminal managed-terminal-1 exited"));
        assert_eq!(
            text.matches("Terminal managed-terminal-2 exited").count(),
            1
        );
        assert!(observed.lock().unwrap().terminal_kills.is_empty());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn managed_background_rpc_failure_respects_cancellation_and_retains_uncancelled_operations() {
    // Each RPC boundary has two distinct outcomes: cancellation stops every
    // terminal; a transport error alone preserves them for collection.
    for (fail_wait, cancel) in [(true, false), (false, false), (true, true), (false, true)] {
        let state = temp_state_file("managed-background-rpc-recovery");
        // SAFETY: every helper-enabled test uses the same executable.
        unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
        let yaml = format!(
            "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
            state.display(),
            agent_yaml("mock", &[("m1", 1)], &[])
        );
        run_test_shared(yaml, async move |cx, observed, shared| {
            init_with_terminals(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            {
                let mut state = observed.lock().unwrap();
                state.hang_first_terminal = true;
                if fail_wait {
                    state.terminal_wait_failures = 1;
                } else {
                    state.terminal_output_failures = 1;
                }
                if cancel {
                    let sid = sid.clone();
                    state.on_terminal_failure = Some(Box::new(move || {
                        // Model cancellation delivered while the RPC is in
                        // flight, after the wait's early cancellation check.
                        assert!(
                            shared
                                .background_interrupts
                                .lock()
                                .unwrap()
                                .contains_key(&sid)
                        );
                        shared
                            .with_session(&sid, |session| session.cancelled = true)
                            .unwrap();
                    }));
                }
            }
            let result = prompt_text(
                &cx,
                &sid,
                "BACKGROUND_START:running-operation\nBACKGROUND_START:finished-operation",
            )
            .await;
            let terminals = vec![
                "managed-terminal-1".to_string(),
                "managed-terminal-2".to_string(),
            ];
            if cancel {
                assert_eq!(result?.stop_reason, StopReason::Cancelled);
            } else {
                assert!(result.is_err());
            }
            {
                let mut state = observed.lock().unwrap();
                assert_eq!(state.terminal_creates.len(), 2);
                if cancel {
                    assert_eq!(state.terminal_kills, terminals);
                    assert_eq!(state.terminal_releases, terminals);
                } else {
                    assert!(state.terminal_kills.is_empty());
                    assert!(state.terminal_releases.is_empty());
                }
                state.hang_first_terminal = false;
            }
            assert_eq!(
                prompt_text(&cx, &sid, "Collect the existing operations")
                    .await?
                    .stop_reason,
                StopReason::EndTurn
            );
            let text = agent_text(&observed, &sid);
            assert_eq!(
                text.matches("Terminal managed-terminal-1 exited").count(),
                usize::from(!cancel)
            );
            assert_eq!(
                text.matches("Terminal managed-terminal-2 exited").count(),
                usize::from(!cancel)
            );
            let state = observed.lock().unwrap();
            assert_eq!(state.terminal_creates.len(), 2);
            assert_eq!(state.terminal_kills.len(), if cancel { 2 } else { 0 });
            assert_eq!(state.terminal_releases.len(), if cancel { 2 } else { 0 });
            Ok(())
        })
        .await;
    }
}

/// Start a turn that parks on a never-exiting managed terminal and return
/// its pending prompt once the router actually waits for that terminal.
async fn park_on_managed_background(
    cx: &ConnectionTo<AgentPeer>,
    observed: &ObservedHandle,
    sid: &str,
) -> Result<tokio::task::JoinHandle<Result<PromptResponse, AcpError>>, AcpError> {
    let (started, ready) = tokio::sync::oneshot::channel();
    {
        let mut observed = observed.lock().unwrap();
        observed.hang_terminal_waits = true;
        observed.terminal_wait_started = Some(started);
    }
    let sent = cx.send_request(PromptRequest::new(
        sid.to_string(),
        vec![ContentBlock::from(
            "BACKGROUND_START:sleep 14400".to_string(),
        )],
    ));
    let mut pending = tokio::spawn(sent.block_task());
    tokio::select! {
        result = ready => {
            result.expect("terminal wait readiness sender dropped");
            Ok(pending)
        }
        result = &mut pending => {
            result.expect("managed prompt task failed")?;
            panic!("managed prompt ended before parking on its terminal");
        }
    }
}

#[tokio::test]
async fn unsupported_client_steering_queues_without_cancelling() {
    client_steering_waits_for_boundary(true).await;
}

#[tokio::test]
async fn declined_client_steering_queues_without_cancelling() {
    client_steering_waits_for_boundary(false).await;
}

async fn client_steering_waits_for_boundary(unsupported: bool) {
    let state = temp_state_file("queued-client-steer");
    let log = temp_log("queued-client-steer");
    let release = tempfile::tempdir().unwrap();
    let gate = release.path().join("finish");
    let mut env = vec![("MOCK_LOG", log.to_str().unwrap())];
    if unsupported {
        env.push(("MOCK_STEERING_UNSUPPORTED", "1"));
    }
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &env)
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.to_string();
        let first = format!("first\nWAIT_FILE:{}", gate.display());
        let running = {
            let cx = cx.clone();
            let sid = sid.clone();
            tokio::spawn(async move { prompt_text(&cx, &sid, &first).await })
        };
        wait_for_mock_prompt(&log, "first").await;
        for text in ["DECLINED-STEER second", "DECLINED-STEER third"] {
            let steer = agent_client_protocol::UntypedMessage::new(
                "_session/steering",
                serde_json::json!({"sessionId": sid, "prompt": [{"type":"text","text":text}]}),
            )?;
            assert_eq!(
                cx.send_request(steer).block_task().await?["outcome"],
                "declined"
            );
            assert!(!running.is_finished());
            assert!(
                mock_prompts(&log, text).is_empty(),
                "the client retains custody"
            );
        }
        assert!(!shared.with_session(&sid, |s| s.cancelled).unwrap());
        assert!(!read_log(&log).iter().any(|e| e["event"] == "cancel"));
        std::fs::write(&gate, "").unwrap();
        assert_eq!(running.await.unwrap()?.stop_reason, StopReason::EndTurn);
        for text in ["DECLINED-STEER second", "DECLINED-STEER third"] {
            assert_eq!(
                prompt_text(&cx, &sid, text).await?.stop_reason,
                StopReason::EndTurn
            );
            assert_eq!(mock_prompts(&log, text).len(), 1);
            assert!(agent_text(&observed, &sid).contains(text));
        }
        assert!(!read_log(&log).iter().any(|e| e["event"] == "cancel"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn native_prompt_steering_keeps_the_original_turn_open() {
    let state = temp_state_file("native-client-steer");
    let log = temp_log("native-client-steer");
    let release = tempfile::tempdir().unwrap();
    let gate = release.path().join("finish");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[
                ("MOCK_LOG", log.to_str().unwrap()),
                ("MOCK_PROMPT_STEERING", "1")
            ]
        )
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.to_string();
        let prepin = agent_client_protocol::UntypedMessage::new("_session/steering", serde_json::json!({
            "sessionId": sid, "prompt": [{"type":"text", "text":"prepin-input"}]
        }))?;
        assert_eq!(cx.send_request(prepin).block_task().await?["outcome"], "declined");
        assert!(mock_prompts(&log, "prepin-input").is_empty());
        let first = format!("first\nWAIT_FILE:{}", gate.display());
        let running = { let cx = cx.clone(); let sid = sid.clone(); tokio::spawn(async move { prompt_text(&cx, &sid, &first).await }) };
        wait_for_mock_prompt(&log, "first").await;
        let steer = |text: &str| agent_client_protocol::UntypedMessage::new("_session/steering", serde_json::json!({"sessionId": sid, "prompt": [{"type":"text","text":text}], "_meta":{"test":"preserved"}})).unwrap();
        assert!(cx.send_request(steer("REJECT_NATIVE_STEER")).block_task().await.is_err());
        assert!(!running.is_finished());
        for text in ["second", "third"] {
            let text = format!("{text}\nWAIT_FILE:{}", gate.display());
            let answer = tokio::time::timeout(Duration::from_secs(5), cx.send_request(steer(&text)).block_task()).await.unwrap()?;
            assert_eq!(answer["outcome"], "injected");
            assert!(!running.is_finished(), "Antigravity's old response must not end the upstream turn");
            assert_eq!(mock_prompts(&log, &text).len(), 1);
        }
        assert!(!read_log(&log).iter().any(|e| e["event"] == "cancel" || e["event"] == "steer"));
        std::fs::write(&gate, "").unwrap();
        let answer = running.await.unwrap()?;
        assert_eq!(answer.stop_reason, StopReason::EndTurn);
        assert_eq!(serde_json::to_value(answer)?["usage"]["totalTokens"], 47);
        assert!(agent_text(&observed, &sid).contains("native-complete:third"));
        assert_eq!(cx.send_request(steer("idle-input")).block_task().await?["outcome"], "declined");
        assert!(mock_prompts(&log, "idle-input").is_empty());
        let history = shared.state.lock().unwrap().try_log_for(&sid, 100, &["user_steer"]).unwrap().unwrap();
        assert_eq!(history.len(), 2);
        let cancel_gate = release.path().join("cancelled-turn");
        let other = new_session(&cx).await?.session_id.to_string();
        let start = |target: String, marker: &str| {
            let cx = cx.clone();
            let text = format!("{marker}\nWAIT_FILE:{}", cancel_gate.display());
            tokio::spawn(async move { prompt_text(&cx, &target, &text).await })
        };
        let cancelled = start(sid.clone(), "to-cancel");
        let sibling = start(other, "sibling");
        wait_for_mock_prompt(&log, "to-cancel").await;
        wait_for_mock_prompt(&log, "sibling").await;
        let guidance = format!("cancel-guidance\nWAIT_FILE:{}", cancel_gate.display());
        assert_eq!(cx.send_request(steer(&guidance)).block_task().await?["outcome"], "injected");
        cx.send_notification(CancelNotification::new(sid.clone()))?;
        assert_eq!(cancelled.await.unwrap()?.stop_reason, StopReason::Cancelled);
        assert!(!sibling.is_finished(), "cancellation remains scoped to its session");
        std::fs::write(&cancel_gate, "").unwrap();
        assert_eq!(sibling.await.unwrap()?.stop_reason, StopReason::EndTurn);
        assert_eq!(cx.send_request(steer("after-cancel")).block_task().await?["outcome"], "declined");
        assert!(mock_prompts(&log, "after-cancel").is_empty());

        assert!(read_log(&log).iter().filter(|e| e["event"] == "prompt" && e["text"].as_str().unwrap().starts_with("third")).all(|e| e["meta"]["test"] == "preserved"));
        Ok(())
    }).await;
}

#[tokio::test]
async fn native_prompt_steering_keeps_a_delegate_turn_open() {
    use kory_router::delegate_mcp::{DelegateTaskArgs, run_delegate_task};
    let state = temp_state_file("native-delegate-steer");
    let log = temp_log("native-delegate-steer");
    let release = tempfile::tempdir().unwrap();
    let gate = release.path().join("finish");
    let yaml = format!(
        "state_file: {}\nauto_upgrade: {{enabled: false}}\ndelegation: {{enabled: true}}\nagents:\n{}{}",
        state.display(),
        agent_yaml("parent", &[("opus", 4)], &[]),
        agent_yaml(
            "child",
            &[("haiku", 1)],
            &[
                ("MOCK_LOG", log.to_str().unwrap()),
                ("MOCK_PROMPT_STEERING", "1")
            ]
        )
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.to_string();
        prompt_text(&cx, &sid, "[router: candidate=parent/opus] prepare").await?;
        let task = format!("native-child-first\nWAIT_FILE:{}", gate.display());
        let args = serde_json::from_value::<DelegateTaskArgs>(
            serde_json::json!({"task": task, "hints":{"candidate":"child/haiku"}}),
        )
        .unwrap();
        let delegate = {
            let shared = shared.clone();
            let sid = sid.clone();
            tokio::spawn(async move { run_delegate_task(&shared, &sid, args).await })
        };
        wait_for_mock_prompt(&log, "native-child-first").await;
        let events = read_log(&log);
        let down = events[mock_prompts(&log, "native-child-first")[0]]["sessionId"]
            .as_str()
            .unwrap();
        let child = format!("{sid}::delegate-{down}");
        let text = format!("native-child-guidance\nWAIT_FILE:{}", gate.display());
        let message = agent_client_protocol::UntypedMessage::new(
            "_router/delegate_message",
            serde_json::json!({"sessionId": sid, "delegateSessionId": child, "text": text}),
        )?;
        assert_eq!(
            cx.send_request(message).block_task().await?["delivery"],
            "steered"
        );
        assert!(!delegate.is_finished());
        assert!(!read_log(&log).iter().any(|e| e["event"] == "cancel"));
        std::fs::write(&gate, "").unwrap();
        let result = delegate.await.unwrap().unwrap();
        assert!(
            result.contains("native-complete:native-child-guidance"),
            "{result}"
        );
        assert_eq!(mock_prompts(&log, "native-child-guidance").len(), 1);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn user_steer_interrupts_turn_parked_on_managed_background() {
    let state = temp_state_file("managed-background-steer");
    // SAFETY: test-scoped env mutation; identical value in every test.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init_with_terminals(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Finish adapter setup before controlling the terminal RPC. Readiness
        // must survive slow creation without reporting a parked turn early.
        prompt_text(&cx, &sid, "ready").await?;
        let (created, creation_received) = tokio::sync::oneshot::channel();
        let (release, creation_release) = tokio::sync::oneshot::channel();
        observed.lock().unwrap().terminal_create_gate = Some((created, creation_release));
        let parking = park_on_managed_background(&cx, &observed, &sid);
        tokio::pin!(parking);
        tokio::select! {
            _ = &mut parking => panic!("parking completed before terminal creation"),
            result = creation_received => result.expect("terminal creation received"),
        }
        // Virtual time makes both the old 120s harness deadline and the 300ms
        // readiness guess observable without timing the machine or sleeping.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(121)).await;
        assert!(futures::poll!(&mut parking).is_pending());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(futures::poll!(&mut parking).is_pending());
        tokio::time::resume();
        release.send(()).expect("terminal creation still waiting");
        let pending = parking.await?;

        let steer = agent_client_protocol::UntypedMessage::new(
            "_session/steering",
            serde_json::json!({
                "sessionId": sid,
                "prompt": [{"type": "text", "text": "human: stop waiting"}],
                "_meta": {"steering": {"idleBehavior": "promptRequired"}},
            }),
        )?;
        let ack = cx.send_request(steer).block_task().await?;
        assert_eq!(
            ack.get("outcome").and_then(|v| v.as_str()),
            Some("injected")
        );

        let resp = pending.await.expect("prompt task")?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("managed background interrupted") && text.contains("human: stop waiting"),
            "the parked turn must resume with the user's message, got: {text}"
        );
        let observed = observed.lock().unwrap();
        assert_eq!(
            observed.terminal_kills,
            vec!["managed-terminal-1".to_string()]
        );
        assert_eq!(
            observed.terminal_releases,
            vec!["managed-terminal-1".to_string()]
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn ordinary_planner_wake_preserves_managed_work_and_collects_its_completion() {
    let state = temp_state_file("planner-managed-steer");
    let log = temp_log("planner-managed-steer");
    let repo = planner_wire_repository();
    // SAFETY: every helper-enabled test uses the same executable.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = planner_wire_yaml(&state, &log);
    run_test_shared(yaml, async |cx, observed, shared| {
        init_with_terminals(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement authorized test").await?;
        let pending = park_on_managed_background(&cx, &observed, &sid).await?;
        while !shared
            .background_interrupts
            .lock()
            .unwrap()
            .contains_key(&sid)
        {
            tokio::task::yield_now().await;
        }
        kory_router::planner_preempt::begin_router_turn(&shared, &sid);
        kory_router::planner_workflow::mutate(&shared, &sid, |run| {
            run.wakes.insert(
                "worker:finished".into(),
                kory_router::planner_workflow::Wake {
                    work_id: "worker".into(),
                    reason: "worker result ready for reconciliation".into(),
                    ..Default::default()
                },
            );
            Ok(())
        })
        .unwrap();
        wait_for_mock_prompt(&log, "worker result ready for reconciliation").await;
        while !agent_text(&observed, &sid).contains("worker result ready for reconciliation") {
            tokio::task::yield_now().await;
        }
        assert!(observed.lock().unwrap().terminal_kills.is_empty());
        assert!(observed.lock().unwrap().terminal_releases.is_empty());
        assert!(!pending.is_finished(), "the original work is still running");
        // A monitor correction must arrive now without killing this proof.
        // The same terminal has already survived an ordinary worker wake.
        while !shared
            .background_interrupts
            .lock()
            .unwrap()
            .contains_key(&sid)
        {
            tokio::task::yield_now().await;
        }
        kory_router::planner_input::send_from(
            &shared.state.lock().unwrap(),
            &sid,
            &repo.path().join("repo"),
            "monitor-proof-correction",
            "TEXT:monitor proof correction",
            Some("monitor"),
            true,
        )
        .unwrap();
        wait_for_mock_prompt(&log, "monitor proof correction").await;
        while !agent_text(&observed, &sid).contains("monitor proof correction") {
            tokio::task::yield_now().await;
        }
        assert!(observed.lock().unwrap().terminal_kills.is_empty());
        assert!(observed.lock().unwrap().terminal_releases.is_empty());
        assert!(
            !pending.is_finished(),
            "the correction must retain the proof"
        );
        // The terminal may now finish. The resumed parent must collect that
        // same operation, not start it again or lose its result after the wake.
        observed.lock().unwrap().hang_terminal_waits = false;
        let response = pending.await.expect("parked prompt task")?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &sid).contains("worker result ready for reconciliation"));
        assert!(agent_text(&observed, &sid).contains("watch-fired"));
        // The monitor consumes this public lifecycle evidence, not model prose.
        let lifecycle: Vec<_> = shared
            .state
            .lock()
            .unwrap()
            .log_for_all(&sid)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "managed_background_wait")
            .map(|e| e.detail.expect("lifecycle metadata"))
            .collect();
        let wake = lifecycle
            .iter()
            .position(|e| e["phase"] == "woken" && e["wake"] == "worker:finished")
            .expect("ordinary wake receipt");
        let receipt = &lifecycle[wake];
        assert_eq!(receipt["ordinary"], true);
        let correction = lifecycle[wake + 1..]
            .iter()
            .find(|e| e["phase"] == "woken" && e["wake"] == "input:monitor-proof-correction")
            .expect("monitor correction retains the same operation");
        assert_eq!(correction["terminals"], receipt["terminals"]);
        assert_eq!(correction["ordinary"], false);
        assert!(lifecycle[..wake].iter().any(|e| e["phase"] == "parked"
            && e["wait_id"] == receipt["wait_id"]
            && e["terminals"] == receipt["terminals"]));
        let completed = lifecycle[wake + 1..]
            .iter()
            .find(|e| e["phase"] == "completed")
            .expect("same operation is collected after the wake");
        assert!(
            receipt["terminals"]
                .as_array()
                .unwrap()
                .contains(&completed["terminal"])
        );
        assert!(
            lifecycle[wake + 1..]
                .iter()
                .take_while(|e| e["phase"] != "completed")
                .any(|e| e["phase"] == "parked"
                    && e["wait_id"] == completed["wait_id"]
                    && e["terminals"]
                        .as_array()
                        .unwrap()
                        .contains(&completed["terminal"]))
        );
        assert_eq!(receipt["owner_pid"], completed["owner_pid"]);
        assert_eq!(
            receipt["owner_started_at_ms"],
            completed["owner_started_at_ms"]
        );
        assert!(receipt["owner_pid"].as_u64().unwrap() > 0);
        let observed = observed.lock().unwrap();
        assert_eq!(observed.terminal_creates.len(), 1);
        assert!(observed.terminal_kills.is_empty());
        assert!(observed.terminal_releases.is_empty());
        Ok(())
    })
    .await;
}

/// The live failure: a child parked on a deploy watcher got its parent's
/// message as an agent-origin `session/prompt`. The router queued it behind
/// the parked turn and answered at once with an empty turn, so every message
/// "ended" in 17 ms until the watcher exited. The prompt must reach the
/// parked turn instead.
#[tokio::test]
async fn prompt_reaches_turn_parked_on_managed_background() {
    let state = temp_state_file("managed-background-prompt");
    // SAFETY: test-scoped env mutation; identical value in every test.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init_with_terminals(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let pending = park_on_managed_background(&cx, &observed, &sid).await?;

        let mut meta = serde_json::Map::new();
        meta.insert(
            "router_acp".to_string(),
            serde_json::json!({"agent_origin": true}),
        );
        let resp = cx
            .send_request(
                PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::from("parent: stop watching".to_string())],
                )
                .meta(meta),
            )
            .block_task()
            .await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);

        let resp = pending.await.expect("prompt task")?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("managed background interrupted")
                && text.contains("parent: stop watching"),
            "the parked turn must resume with the message, got: {text}"
        );
        let observed = observed.lock().unwrap();
        assert_eq!(
            observed.terminal_kills,
            vec!["managed-terminal-1".to_string()]
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn cancel_ends_turn_parked_on_managed_background() {
    let state = temp_state_file("managed-background-cancel");
    // SAFETY: test-scoped env mutation; identical value in every test.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init_with_terminals(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let pending = park_on_managed_background(&cx, &observed, &sid).await?;

        cx.send_notification(CancelNotification::new(sid.clone()))?;
        let resp = pending.await.expect("prompt task")?;
        assert_eq!(resp.stop_reason, StopReason::Cancelled);
        let observed = observed.lock().unwrap();
        assert_eq!(
            observed.terminal_kills,
            vec!["managed-terminal-1".to_string()]
        );
        assert_eq!(
            observed.terminal_releases,
            vec!["managed-terminal-1".to_string()]
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn grok_combined_terminal_create_is_split_before_the_client() {
    // Grok sends `/bin/bash -lc '…'` as the `command` string with no args.
    // A spec-compliant client spawn()s that whole string as the executable
    // and ENOENTs. The router must split it on the way through.
    let state = temp_state_file("grok-terminal");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init_with_terminals(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        let resp = prompt_text(&cx, &sid, "TERMINAL_GROK:echo hello-repro").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("terminal:managed-terminal-1"),
            "grok-style terminal create should succeed, got: {text}"
        );
        assert_eq!(
            observed.lock().unwrap().terminal_creates,
            vec![(
                sid,
                "/bin/bash".to_string(),
                vec!["-lc".to_string(), "echo hello-repro".to_string()],
                None,
            )]
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn plan_updates_pass_through_unmodified() {
    // The router never special-cases `sessionUpdate: "plan"` — this pins that
    // TodoWrite-style snapshots survive the generic notification forwarding
    // (Milestone-1-era passthrough), which is what claude-agent-acp/codex-acp
    // emit for the agent's todo list.
    let state = temp_state_file("plan");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        let resp = prompt_text(&cx, &sid, "PLAN:write tests,fix bug!,ship it#").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);

        let plans: Vec<Vec<(String, String)>> = observed
            .lock()
            .unwrap()
            .updates
            .iter()
            .filter(|n| n.session_id.0.as_ref() == sid)
            .filter_map(|n| match &n.update {
                SessionUpdate::Plan(plan) => Some(
                    plan.entries
                        .iter()
                        .map(|e| (e.content.clone(), format!("{:?}", e.status)))
                        .collect(),
                ),
                _ => None,
            })
            .collect();
        assert_eq!(
            plans,
            vec![vec![
                ("write tests".to_string(), "Pending".to_string()),
                ("fix bug".to_string(), "InProgress".to_string()),
                ("ship it".to_string(), "Completed".to_string()),
            ]],
            "plan entries/statuses must round-trip verbatim"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn elicitation_capability_round_trips_and_request_forwards() {
    // The client's advertised elicitation support must survive the typed
    // `initialize` round-trip to the downstream agent (this is what was
    // silently dropped before `unstable_elicitation` was enabled), and a
    // resulting `elicitation/create` request/response must forward like any
    // other client-directed callback.
    let state = temp_state_file("elicit");
    let log = temp_log("elicit");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[("MOCK_LOG", log.to_str().unwrap())])
    );
    run_test(yaml, async |cx, observed| {
        cx.send_request(
            InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
                ClientCapabilities::new()
                    .elicitation(ElicitationCapabilities::new().form(ElicitationFormCapabilities::new())),
            ),
        )
        .block_task()
        .await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        let resp = prompt_text(&cx, &sid, "ELICIT:Do you want fries with that?").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);

        let text = agent_text(&observed, &sid);
        assert!(text.contains(r#"elicit:accept:"yes""#), "got: {text}");

        let logged = read_log(&log);
        assert!(
            logged
                .iter()
                .any(|e| e["event"] == "initialize" && e["client_elicitation_form"] == true),
            "router must forward the real client's elicitation capability to the downstream agent, got: {logged:?}"
        );

        assert_eq!(observed.lock().unwrap().elicitation_session_ids, vec![sid]);
        Ok(())
    })
    .await;
}

/// The live crash: an adapter restart (a stalled-turn watchdog, a failover)
/// killed the agent while its question to the person was open. When the
/// person answered, the answer had no receiver, and that error ended the
/// whole router. The answer must be dropped with a log line instead.
#[tokio::test]
async fn an_answer_to_a_dead_adapters_question_does_not_end_the_router() {
    let state = temp_state_file("elicit-dead");
    let log = temp_log("elicit-dead");
    let gate = std::env::temp_dir().join(format!("elicit-dead-{}", uuid::Uuid::new_v4()));
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1), ("m2", 1)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        )
    );
    let gate_for_test = gate.clone();
    run_test(yaml, async |cx, observed| {
        observed.lock().unwrap().elicitation_gate = Some(gate_for_test.clone());
        cx.send_request(
            InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
                ClientCapabilities::new().elicitation(
                    ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
                ),
            ),
        )
        .block_task()
        .await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let asking = {
            let cx = cx.clone();
            let sid = sid.clone();
            tokio::spawn(async move { prompt_text(&cx, &sid, "ELICIT:Merge it?").await })
        };
        for _ in 0..200 {
            if !observed.lock().unwrap().elicitation_session_ids.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!observed.lock().unwrap().elicitation_session_ids.is_empty());
        let pid = read_log(&log)
            .iter()
            .find(|e| e["event"] == "initialize")
            .and_then(|e| e["pid"].as_u64())
            .unwrap();
        std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(10), asking).await;
        // The person answers after the adapter is gone.
        std::fs::write(&gate_for_test, "").unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        // The router still serves the session.
        let resp = tokio::time::timeout(
            Duration::from_secs(20),
            prompt_text(&cx, &sid, "TEXT:still-here"),
        )
        .await
        .expect("the router answers after the dead adapter's question")?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &sid).contains("still-here"));
        Ok(())
    })
    .await;
    let _ = std::fs::remove_file(&gate);
}

#[tokio::test]
async fn xai_ask_user_question_translates_to_elicitation_when_client_has_form() {
    // Grok emits `_x.ai/ask_user_question`. A form-capable client must see
    // `elicitation/create` under the router session id; the mock agent gets
    // Grok's `{outcome, answers}` shape back.
    let state = temp_state_file("xai-ask");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        cx.send_request(
            InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
                ClientCapabilities::new().elicitation(
                    ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
                ),
            ),
        )
        .block_task()
        .await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        let resp = prompt_text(&cx, &sid, "XAI_ASK:Which color?").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);

        let text = agent_text(&observed, &sid);
        assert!(
            text.contains(r#""outcome":"accepted""#),
            "mock should echo Grok's accepted outcome, got: {text}"
        );
        assert!(
            text.contains("Which color?"),
            "accepted answers should be keyed by the question text, got: {text}"
        );

        let observed = observed.lock().unwrap();
        assert_eq!(observed.elicitation_session_ids, vec![sid.clone()]);
        assert!(
            observed.xai_ask_session_ids.is_empty(),
            "form-capable client must not see the raw vendor method, got: {:?}",
            observed.xai_ask_session_ids
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn xai_ask_user_question_forwards_raw_without_form_capability() {
    // Clients that do not advertise form elicitation keep the raw Grok method.
    let state = temp_state_file("xai-ask-raw");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        let resp = prompt_text(&cx, &sid, "XAI_ASK:Which color?").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);

        let text = agent_text(&observed, &sid);
        assert!(
            text.contains(r#""outcome":"accepted""#),
            "raw-forwarded vendor method should still complete, got: {text}"
        );

        let observed = observed.lock().unwrap();
        assert!(
            observed.elicitation_session_ids.is_empty(),
            "client without form elicitation must not receive elicitation/create, got: {:?}",
            observed.elicitation_session_ids
        );
        assert_eq!(observed.xai_ask_session_ids, vec![sid]);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn cancel_returns_cancelled_promptly() {
    let state = temp_state_file("cancel");
    let log = temp_log("cancel-peer");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[]),
        agent_yaml(
            "peer",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        for activity in ["", "TEXT:partial-before-cancel", "TOOL:edit"] {
            let sid = new_session(&cx).await?.session_id.0.to_string();
            let sent = cx.send_request(PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::from(format!(
                    "[router: candidate=mock/m1]\n{activity}\nSLEEP:30000"
                ))],
            ));
            // Give routing time to pin and produce the requested activity.
            let cx2 = cx.clone();
            let sid2 = sid.clone();
            cx.spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let _ = cx2.send_notification(CancelNotification::new(sid2));
                Ok(())
            })?;
            let resp = sent.block_task().await?;
            assert_eq!(resp.stop_reason, StopReason::Cancelled);
            let text = agent_text(&observed, &sid);
            if activity.starts_with("TEXT:") {
                assert!(
                    text.contains("partial-before-cancel"),
                    "cancellation follows streamed text"
                );
            } else if activity.starts_with("TOOL:") {
                assert!(
                    observed
                        .lock()
                        .unwrap()
                        .updates
                        .iter()
                        .any(|n| n.session_id.0.as_ref() == sid
                            && matches!(&n.update, SessionUpdate::ToolCall(_))),
                    "cancellation follows a completed tool"
                );
            }
            assert!(!text.contains("failover:"));
            assert!(
                !read_log(&log)
                    .iter()
                    .any(|entry| entry["event"] == "prompt")
            );
            let mut headroom = shared.headroom.lock().unwrap();
            assert!(headroom.cordon_active("mock").is_none());
            assert!(!headroom.is_quarantined(&CandidateId::new("mock", "m1")));
        }
        Ok(())
    })
    .await;
}

// ======================================================================
// Milestone 2: config, auth, candidate verification
// ======================================================================

#[tokio::test]
async fn auth_pending_agent_becomes_routeable_after_authenticate() {
    let state = temp_state_file("auth");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[("MOCK_AUTH_REQUIRED", "1")])
    );
    run_test(yaml, async |cx, observed| {
        let init_resp = init(&cx).await?;
        let ids: Vec<String> = init_resp
            .auth_methods
            .iter()
            .map(|m| m.id().0.to_string())
            .collect();
        assert_eq!(
            ids,
            vec!["mock/mock-login".to_string()],
            "namespaced auth methods"
        );

        // Management stays available before login. Model prompts still fail.
        let manage = new_session(&cx).await?;
        let manage_sid = manage.session_id.0.to_string();
        prompt_text(&cx, &manage_sid, "/usage").await?;
        assert!(agent_text(&observed, &manage_sid).contains("Usage"));
        assert!(!agent_text(&observed, &manage_sid).contains("echo:"));

        // Relay authenticate, then the candidate verifies and routing works.
        cx.send_request(AuthenticateRequest::new("mock/mock-login".to_string()))
            .block_task()
            .await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "after auth").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &sid).contains("echo:m1:after auth"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn native_account_priorities_drain_in_order_despite_sibling_headroom() {
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nfailover: {{ pause: false }}\nrouter: auto\nagents:\n{}\n    accounts:\n      - {{name: first, priority: 0}}\n      - {{name: second, priority: 1}}\n      - {{name: third, priority: 2}}\n",
        temp_state_file("account-priority").display(),
        agent_yaml("claude", &[("sonnet", 2)], &[]).trim_end()
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        shared
            .headroom
            .lock()
            .unwrap()
            .set_polled_availability(std::collections::HashMap::from([
                (
                    CandidateId::new("claude@first", "sonnet"),
                    kory_router::headroom::SeatAvailability {
                        plan_headroom: 0.05,
                        on_overage: false,
                        plan_remaining_dollars: None,
                        overage_headroom: None,
                        overage_remaining_dollars: None,
                        source: "poll",
                    },
                ),
                (
                    CandidateId::new("claude@second", "sonnet"),
                    kory_router::headroom::SeatAvailability {
                        plan_headroom: 0.95,
                        on_overage: false,
                        plan_remaining_dollars: None,
                        overage_headroom: None,
                        overage_remaining_dollars: None,
                        source: "poll",
                    },
                ),
            ]));
        for name in ["first", "second", "third"] {
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(&cx, &sid, "fix a typo").await?;
            let selected = shared
                .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                .unwrap();
            assert_eq!(selected, format!("claude@{name}"));
            shared.headroom.lock().unwrap().cordon(
                &selected,
                Some(Duration::from_secs(300)),
                "account reserve ceiling reached",
            );
        }
        let sid = new_session(&cx).await?.session_id.0.to_string();
        assert!(prompt_text(&cx, &sid, "fix a typo").await.is_err());
        prompt_text(&cx, &sid, "/login").await?;
        assert!(agent_text(&observed, &sid).contains("claude (3 accounts)"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn router_login_text_menu_and_usage_never_prompt_a_model() {
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nagents:\n{}\n    accounts: [{{name: expired}}]\n",
        temp_state_file("native-menu").display(),
        agent_yaml("claude", &[("sonnet", 2)], &[]).trim_end()
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        shared.auth.lock().unwrap().set(
            "claude@expired",
            kory_router::auth::AuthAvailability::Unauthenticated {
                reason: "logged out".into(),
            },
        );
        prompt_text(&cx, &sid, "/login").await?;
        prompt_text(&cx, &sid, "1").await?;
        prompt_text(&cx, &sid, "1").await?;
        prompt_text(&cx, &sid, "/usage").await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("claude (1 account)"));
        assert!(text.contains("Add Account"));
        assert!(text.contains("Re-login"));
        assert!(text.contains("Set priority"));
        // Even without usage telemetry, 100% reserves can disable the account.
        assert!(text.contains("Reserve Capacity (System)"));
        assert!(text.contains("Reserve Capacity (Project)"));
        assert!(text.contains("Delete account"));
        assert!(text.contains("auth: unknown"));
        assert!(!text.contains("auth: rejected"));
        assert!(!text.contains("echo:"));
        assert!(shared.with_session(&sid, |s| s.pin.is_none()).unwrap());
        prompt_text(&cx, &sid, "/cancel").await?;
        assert!(shared.account_menus.lock().unwrap().is_empty());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn account_commands_survive_goose_turn_context_block() {
    // goose sends the typed command, then its `<turn-context>` preamble as a
    // second text block.
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nagents:\n{}\n    accounts: [{{name: work}}]\n",
        temp_state_file("native-menu-goose").display(),
        agent_yaml("claude", &[("sonnet", 2)], &[]).trim_end()
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        for command in ["/login", "1", "/usage"] {
            cx.send_request(PromptRequest::new(
                sid.clone(),
                vec![
                    ContentBlock::from(command.to_string()),
                    ContentBlock::from(
                        "<turn-context>\n<current-time>2026-10-07</current-time>\n</turn-context>"
                            .to_string(),
                    ),
                ],
            ))
            .block_task()
            .await?;
        }
        let text = agent_text(&observed, &sid);
        assert!(text.contains("claude (1 account)"), "{text}");
        assert!(text.contains("Add Account"), "{text}");
        assert!(!text.contains("echo:"), "a model was prompted: {text}");
        assert!(shared.with_session(&sid, |s| s.pin.is_none()).unwrap());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn declared_model_missing_downstream_is_flagged_not_dropped() {
    let state = temp_state_file("missing-model");
    // Config declares m1 and bogus; mock only offers m1.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1), ("bogus", 2)], &[]).replace(
            "MOCK_MODELS, value: \"m1,bogus\"",
            "MOCK_MODELS, value: \"m1\""
        )
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        // The router.candidate select is the supported-model contract.
        let options = session.config_options.clone().unwrap_or_default();
        let candidate_opt = options
            .iter()
            .find(|o| o.id.0.as_ref() == "router.candidate")
            .expect("router.candidate option");
        let SessionConfigKind::Select(select) = &candidate_opt.kind else {
            panic!("router.candidate must be a select");
        };
        let choices: Vec<_> = match &select.options {
            SessionConfigSelectOptions::Grouped(groups) => {
                groups.iter().flat_map(|g| g.options.iter()).collect()
            }
            SessionConfigSelectOptions::Ungrouped(opts) => opts.iter().collect(),
            _ => vec![],
        };
        let values: Vec<_> = choices.iter().map(|o| o.value.0.to_string()).collect();
        assert!(
            values.contains(&"mock/m1".to_string()),
            "values: {values:?}"
        );
        // A declared model is never dropped: the one the binary lacks is
        // listed, flagged missing and unavailable.
        let bogus = choices
            .iter()
            .find(|o| o.value.0.as_ref() == "mock/bogus")
            .unwrap_or_else(|| panic!("values: {values:?}"));
        let meta = &bogus.meta.as_ref().expect("meta")["router_acp"];
        assert_eq!(meta["missing"], true, "meta: {meta}");
        assert_eq!(meta["available"], false, "meta: {meta}");
        assert_eq!(meta["unavailable_reason"], "Missing from binary");
        let m1 = choices
            .iter()
            .find(|o| o.value.0.as_ref() == "mock/m1")
            .unwrap();
        let meta = &m1.meta.as_ref().expect("meta")["router_acp"];
        assert!(meta.get("missing").is_none(), "meta: {meta}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn opus_1m_catalog_routes_when_selector_offers_bare_opus() {
    let state = temp_state_file("opus-1m-synonym");
    let log = temp_log("opus-1m-synonym");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nrouter: static\n\
         routers:\n  static: {{ candidate: \"mock/opus[1m]\" }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("opus[1m]", 4)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
        .replace(
            "MOCK_MODELS, value: \"opus[1m]\"",
            "MOCK_MODELS, value: \"opus\""
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let options = session.config_options.clone().unwrap_or_default();
        let candidate_opt = options
            .iter()
            .find(|o| o.id.0.as_ref() == "router.candidate")
            .expect("router.candidate option");
        let SessionConfigKind::Select(select) = &candidate_opt.kind else {
            panic!("router.candidate must be a select");
        };
        let values: Vec<String> = match &select.options {
            SessionConfigSelectOptions::Grouped(groups) => groups
                .iter()
                .flat_map(|g| g.options.iter().map(|o| o.value.0.to_string()))
                .collect(),
            SessionConfigSelectOptions::Ungrouped(opts) => {
                opts.iter().map(|o| o.value.0.to_string()).collect()
            }
            _ => vec![],
        };
        assert!(
            values.contains(&"mock/opus[1m]".to_string()),
            "catalog id stays on the picker: {values:?}"
        );
        let sid = session.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "hello").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(
            agent_text(&observed, &sid).contains("echo:opus:hello"),
            "got: {}",
            agent_text(&observed, &sid)
        );
        let set_events: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "set_config_option")
            .collect();
        assert!(
            set_events.iter().any(|e| e["value"] == "opus"),
            "adapter must receive the offered spelling `opus`, not `opus[1m]`: {set_events:?}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn named_skill_preference_can_fall_back_outside_the_route() {
    let state = temp_state_file("named-skill-fallback");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nrouter: auto\n\
         skill_routing:\n  - pattern: review-test\n    candidates: ['*absent*']\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("available", 2)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let strict = new_session(&cx).await?.session_id.0.to_string();
        let error = prompt_text(&cx, &strict, "[router: skill=review-test]\nReview.")
            .await
            .unwrap_err();
        assert!(format!("{error}").contains("has no available model"));

        let soft = new_session(&cx).await?.session_id.0.to_string();
        let response = prompt_text(
            &cx,
            &soft,
            "[router: skill=review-test, prefer=absent|missing]\nReview.",
        )
        .await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &soft).contains("echo:available:Review."));
        let meta = routing_meta_for(&observed, &soft).expect("routing disclosure");
        assert!(
            meta.to_string()
                .contains("preferred skill model unavailable")
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn static_unrouteable_error_names_selector_miss() {
    let state = temp_state_file("opus-selector-miss");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nrouter: static\n\
         routers:\n  static: {{ candidate: \"mock/opus[1m]\" }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("opus[1m]", 4), ("sonnet", 2)], &[]).replace(
            "MOCK_MODELS, value: \"opus[1m],sonnet\"",
            "MOCK_MODELS, value: \"sonnet\""
        )
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let err = prompt_text(&cx, &sid, "should fail").await.unwrap_err();
        let text = format!("{err}");
        assert!(
            text.contains("Missing from binary"),
            "expected selector-miss reason, got: {text}"
        );
        assert!(
            !text.to_lowercase().contains("authenticate")
                && !text.to_lowercase().contains("sign in"),
            "must not suggest re-auth when the miss is a selector spelling: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn session_new_advertises_candidate_effort_capabilities() {
    let state = temp_state_file("effort-capabilities");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-effort-capabilities-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, effort_levels: [low, high, max], effort_mapping: { low: minimal, high: intensive, max: exhaustive } }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        scores.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let options = serde_json::to_string(&session.config_options).unwrap();
        assert!(
            options.contains(
                "\"capabilities\":{\"effort\":{\"supported\":[\"low\",\"high\",\"max\"]}}"
            ),
            "effort capabilities advertised: {options}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn zero_routeable_candidates_fails_initialize() {
    let state = temp_state_file("zero");
    let yaml = format!(
        "state_file: {}\nprobe_timeout_ms: 5000\ndelegation: {{ enabled: false }}\n\
         agents:\n  - name: broken\n    command: {{ type: stdio, command: /nonexistent-binary-xyz }}\n    \
         model_selection: {{ type: config-option }}\n    models: [{{ id: m1, cost_rank: 1 }}]\n",
        state.display(),
    );
    run_test(yaml, async |cx, _observed| {
        let err = init(&cx).await.unwrap_err();
        let text = format!("{err}");
        assert!(
            text.contains("zero routeable") || text.contains("routeable"),
            "expected config error, got: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn spawn_config_targets_one_process_per_model() {
    let state = temp_state_file("spawncfg");
    // spawn-config agent: each model gets its own process whose MOCK_MODELS
    // is fixed to that model via the process template.
    let yaml = format!(
        r#"state_file: {}
delegation: {{ enabled: false }}
router: static
routers:
  static: {{ candidate: codexish/m2 }}
agents:
  - name: codexish
    command:
      type: stdio
      command: {}
      env:
        - {{ name: MOCK_NAME, value: codexish }}
    model_selection:
      type: spawn-config
      process_template:
        env:
          MOCK_MODELS: "${{model_id}}"
    models:
      - {{ id: m1, cost_rank: 1 }}
      - {{ id: m2, cost_rank: 2 }}
"#,
        state.display(),
        mock_agent_exe()
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "spawned").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        // The m2 process target answered: its only model is m2.
        assert!(
            agent_text(&observed, &sid).contains("echo:m2:spawned"),
            "got: {}",
            agent_text(&observed, &sid)
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Milestone 3: lazy pin and router config options
// ======================================================================

#[tokio::test]
async fn no_downstream_session_before_first_prompt() {
    let state = temp_state_file("lazy");
    let log = temp_log("lazy");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        tokio::time::sleep(Duration::from_millis(300)).await;

        let news = read_log(&log)
            .iter()
            .filter(|e| e["event"] == "session_new")
            .count();
        assert_eq!(
            news, 1,
            "only the probe session exists before the first prompt"
        );

        prompt_text(&cx, &sid, "now pin").await?;
        let news = read_log(&log)
            .iter()
            .filter(|e| e["event"] == "session_new")
            .count();
        assert_eq!(
            news, 2,
            "first prompt created exactly one downstream session"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn model_selection_is_applied_and_verified() {
    let state = temp_state_file("model-select");
    let log = temp_log("model-select");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nrouter: static\n\
         routers:\n  static: {{ candidate: mock/m2 }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1), ("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "which model").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(
            agent_text(&observed, &sid).contains("echo:m2:which model"),
            "downstream ran with the selected model: {}",
            agent_text(&observed, &sid)
        );
        let set_events: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "set_config_option")
            .collect();
        assert!(
            set_events.iter().any(|e| e["value"] == "m2"),
            "set_config_option with m2 expected: {set_events:?}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn silent_noop_model_selection_fails_cleanly() {
    let state = temp_state_file("noop-select");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nrouter: static\n\
         routers:\n  static: {{ candidate: mock/m2 }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1), ("m2", 2)],
            &[("MOCK_IGNORE_SET_CONFIG", "1")]
        )
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let err = prompt_text(&cx, &sid, "should fail").await.unwrap_err();
        let text = format!("{err}");
        assert!(
            text.contains("silent no-op") || text.contains("verification"),
            "verification failure expected, got: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn pre_pin_candidate_override_and_post_pin_rejection() {
    let state = temp_state_file("override");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1), ("m2", 2)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        // Pre-pin: choose a concrete candidate via router.candidate.
        let set = cx
            .send_request(SetSessionConfigOptionRequest::new(
                sid.clone(),
                "router.candidate".to_string(),
                SessionConfigOptionValue::value_id("mock/m2"),
            ))
            .block_task()
            .await?;
        let candidate_opt = set
            .config_options
            .iter()
            .find(|o| o.id.0.as_ref() == "router.candidate")
            .expect("router.candidate present");
        let SessionConfigKind::Select(select) = &candidate_opt.kind else {
            panic!("select expected")
        };
        assert_eq!(select.current_value.0.as_ref(), "mock/m2");

        // Unknown config id errors.
        let err = cx
            .send_request(SetSessionConfigOptionRequest::new(
                sid.clone(),
                "no.such.option".to_string(),
                SessionConfigOptionValue::value_id("x"),
            ))
            .block_task()
            .await
            .unwrap_err();
        assert!(
            format!("{err}").contains("unknown config option"),
            "got {err}"
        );

        prompt_text(&cx, &sid, "explicit").await?;
        assert!(agent_text(&observed, &sid).contains("echo:m2:explicit"));

        // Post-pin candidate changes are rejected.
        let err = cx
            .send_request(SetSessionConfigOptionRequest::new(
                sid.clone(),
                "router.candidate".to_string(),
                SessionConfigOptionValue::value_id("mock/m1"),
            ))
            .block_task()
            .await
            .unwrap_err();
        assert!(
            format!("{err}").contains("already pinned"),
            "post-pin rejection expected, got {err}"
        );
        Ok(())
    })
    .await;
}

/// Owner transcripts quote `[router: …]` tags, slash commands and skill
/// names. A caller that pins its model with `router.candidate` sends that text
/// as data: it must reach the pinned model unchanged and never open a planner
/// run (a quoted `phase=planning` once did, then failed on its input receipt).
#[tokio::test]
async fn config_pin_keeps_quoted_routing_text_as_data() {
    let state = temp_state_file("config-pin-data");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: review-gate\n    candidates: ['mock/m1']\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1), ("m2", 2)], &[])
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.candidate".to_string(),
            SessionConfigOptionValue::value_id("mock/m2"),
        ))
        .block_task()
        .await?;

        let quoted = [
            "[router: candidate=mock/m1, phase=planning]",
            "/plan rewrite the importer",
            "/review-gate this head",
            "[router: switch=mock/m1]",
            "[router: unclosed",
        ];
        let batch = format!("Classify these owner messages.\n{}", quoted.join("\n"));
        let response = prompt_text(&cx, &sid, &batch).await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        let followup = [
            "Second batch.",
            "[router: phase=implementation]",
            "model: mock/m1",
        ];
        let response = prompt_text(&cx, &sid, &followup.join("\n")).await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);

        let text = agent_text(&observed, &sid);
        assert!(text.contains("echo:m2:"), "pinned model answered: {text}");
        assert!(!text.contains("echo:m1:"), "quoted tags re-routed: {text}");
        for line in quoted.iter().chain(followup.iter()) {
            assert!(text.contains(line), "`{line}` reached the model: {text}");
        }
        assert!(
            !text.contains("[kory planner"),
            "planner protocol injected: {text}"
        );
        assert!(
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .is_none(),
            "a data prompt opened a planner run"
        );
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            None
        );
        Ok(())
    })
    .await;
}

/// Without a `router.candidate` pin the same tag is still a live directive,
/// and its `phase=planning` opens the planner run that records the input.
#[tokio::test]
async fn unpinned_session_still_follows_prompt_directives() {
    let state = temp_state_file("unpinned-directive");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1), ("m2", 2)], &[])
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "[router: candidate=mock/m1, phase=planning]\nplan the importer",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("echo:m1:"), "directive pinned m1: {text}");
        assert!(
            !text.contains("[router: candidate=mock/m1"),
            "directive is stripped: {text}"
        );
        assert!(
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .is_some(),
            "phase=planning opens a planner run"
        );
        Ok(())
    })
    .await;
}

/// A `router.candidate` pin on a seat that always fails, beside a healthy
/// configured static candidate that must never answer in its place.
fn failing_config_pin_yaml(sibling: bool) -> String {
    let state = temp_state_file("config-pin-failover");
    let backup = if sibling {
        agent_yaml("claude@backup", &[("sonnet", 2)], &[])
    } else {
        String::new()
    };
    format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         failover: {{ pause: false, max_wait_secs: 0 }}\n\
         router: static\nrouters:\n  static: {{ candidate: 'codex/gpt-5.6', allow_fallback: true }}\n\
         agents:\n{}{}{}",
        state.display(),
        agent_yaml(
            "claude@home",
            &[("sonnet", 2)],
            &[("MOCK_FAIL_PROMPT_MSG", "rate limit")]
        ),
        backup,
        agent_yaml("codex", &[("gpt-5.6", 2)], &[]),
    )
}

async fn prompt_failing_config_pin(
    cx: &ConnectionTo<AgentPeer>,
) -> Result<(String, Result<PromptResponse, AcpError>), AcpError> {
    init(cx).await?;
    let sid = new_session(cx).await?.session_id.0.to_string();
    cx.send_request(SetSessionConfigOptionRequest::new(
        sid.clone(),
        "router.candidate".to_string(),
        SessionConfigOptionValue::value_id("claude@home/sonnet"),
    ))
    .block_task()
    .await?;
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        prompt_text(cx, &sid, "classify this"),
    )
    .await
    .expect("the turn ended");
    Ok((sid, result))
}

/// A failing `router.candidate` seat moves to another account serving the
/// same model.
#[tokio::test]
async fn failed_config_pin_moves_to_a_same_model_seat() {
    run_test(failing_config_pin_yaml(true), async |cx, observed| {
        let (sid, result) = prompt_failing_config_pin(&cx).await?;
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("echo:gpt-5.6:"),
            "static candidate replaced the pin: {text}"
        );
        result?;
        assert!(text.contains("echo:sonnet:"), "sibling seat ran it: {text}");
        Ok(())
    })
    .await;
}

/// With no other seat for the pinned model the turn fails by name; the
/// configured static candidate never answers in its place.
#[tokio::test]
async fn failed_config_pin_without_a_same_model_seat_fails_by_name() {
    run_test(failing_config_pin_yaml(false), async |cx, observed| {
        let (sid, result) = prompt_failing_config_pin(&cx).await?;
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("echo:gpt-5.6:"),
            "static candidate replaced the pin: {text}"
        );
        let message = format!("{}", result.unwrap_err());
        assert!(
            message.contains("claude@home/sonnet"),
            "pin named: {message}"
        );
        Ok(())
    })
    .await;
}

/// A `router.candidate` pin the host cannot run fails by name. Static
/// fallback never substitutes another model for it.
#[tokio::test]
async fn unrouteable_config_pin_fails_by_name_without_fallback() {
    let state = temp_state_file("config-pin-unrouteable");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nrouter: static\n\
         routers:\n  static: {{ candidate: 'mock/m1', allow_fallback: true }}\nagents:\n{}",
        state.display(),
        agent_yaml_models(
            "mock",
            &["m1"],
            &[],
            "      - { id: m1, cost_rank: 1 }\n\
             \x20     - { id: m2, cost_rank: 2 }\n",
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        shared.set_model_invalid(
            &kory_router::downstream::ProcessKey("mock".into()),
            "m2",
            "not offered on this host",
        );
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.candidate".to_string(),
            SessionConfigOptionValue::value_id("mock/m2"),
        ))
        .block_task()
        .await?;
        let err = prompt_text(&cx, &sid, "classify this").await.unwrap_err();
        let message = format!("{err}");
        assert!(
            message.contains("mock/m2"),
            "requested model named: {message}"
        );
        assert!(
            !agent_text(&observed, &sid).contains("echo:m1:"),
            "fallback substituted another model"
        );
        Ok(())
    })
    .await;
}

// goose sets its configured model on the session before the first prompt and
#[tokio::test]
async fn worker_limit_change_is_acknowledged_after_pin_and_visible_to_other_sessions() {
    let state = temp_state_file("worker-limit");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true, max_concurrent: 2 }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        prompt_text(&cx, &sid, "pin").await?;
        let set = cx
            .send_request(SetSessionConfigOptionRequest::new(
                sid.clone(),
                "router.worker_limit".to_string(),
                SessionConfigOptionValue::value_id("5"),
            ))
            .block_task()
            .await?;
        let option = set
            .config_options
            .iter()
            .find(|o| o.id.0.as_ref() == "router.worker_limit")
            .unwrap();
        let SessionConfigKind::Select(select) = &option.kind else {
            panic!("select expected")
        };
        assert_eq!(select.current_value.0.as_ref(), "5");
        let error = cx
            .send_request(SetSessionConfigOptionRequest::new(
                sid,
                "router.worker_limit".to_string(),
                SessionConfigOptionValue::value_id("1"),
            ))
            .block_task()
            .await
            .unwrap_err();
        assert!(error.to_string().contains("restart"));
        let other = new_session(&cx).await?;
        let option = other
            .config_options
            .as_ref()
            .unwrap()
            .iter()
            .find(|o| o.id.0.as_ref() == "router.worker_limit")
            .unwrap();
        let SessionConfigKind::Select(select) = &option.kind else {
            panic!("select expected")
        };
        assert_eq!(select.current_value.0.as_ref(), "5");
        Ok(())
    })
    .await;
}

// goose sets its configured model on the session before the first prompt and
// aborts the run if the set is refused, which took down every scheduled recipe.
// `default`/`auto` carries no preference (router-acp picks), but a concrete
// candidate must be honored rather than silently dropped.
#[tokio::test]
async fn client_model_option_defers_to_router_or_pins_a_candidate() {
    let state = temp_state_file("client-model");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1), ("m2", 2)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;

        // `default` is accepted and leaves the router's own choice intact.
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "model".to_string(),
            SessionConfigOptionValue::value_id("default"),
        ))
        .block_task()
        .await?;

        // A concrete candidate is honored, exactly as router.candidate would be.
        let sid2 = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid2.clone(),
            "model".to_string(),
            SessionConfigOptionValue::value_id("mock/m2"),
        ))
        .block_task()
        .await?;
        prompt_text(&cx, &sid2, "which model").await?;
        assert!(
            agent_text(&observed, &sid2).contains("echo:m2:which model"),
            "client-set model should pin the candidate: {}",
            agent_text(&observed, &sid2)
        );

        // An unusable value is refused rather than silently ignored.
        let sid3 = new_session(&cx).await?.session_id.0.to_string();
        let err = cx
            .send_request(SetSessionConfigOptionRequest::new(
                sid3,
                "model".to_string(),
                SessionConfigOptionValue::value_id("not-a-candidate"),
            ))
            .block_task()
            .await
            .unwrap_err();
        assert!(
            format!("{err}").contains("candidate id"),
            "bad model value should be refused, got {err}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn explicit_effort_precedes_automatic_and_is_reresolved_on_failover() {
    let state = temp_state_file("effort-failover");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-effort-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, default_quality: 3.0, effort_levels: [low, high], effort_mapping: { low: tiny, high: deep } }\n\
         \x20 - { id: m2, default_quality: 1.0, effort_levels: [max], effort_mapping: { max: tiny } }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\nrouters:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "a",
            &[("m1", 2)],
            &[
                ("MOCK_FAIL_PROMPT_MSG", "rate limit"),
                ("MOCK_NATIVE_EFFORTS", "1")
            ]
        ),
        agent_yaml("b", &[("m2", 1)], &[("MOCK_NATIVE_EFFORTS", "1")]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.effort".to_string(),
            SessionConfigOptionValue::value_id("max"),
        ))
        .block_task()
        .await?;
        prompt_text(&cx, &sid, "[router: candidate=a/m1] a tiny typo").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("effort: max → high"),
            "initial resolution: {text}"
        );
        assert!(
            text.contains("effort: max → max"),
            "failover resolution: {text}"
        );
        let routing = open_state(&state).get(&sid).unwrap().routing.unwrap();
        assert_eq!(routing["effort"]["requested"], "max");
        assert_eq!(routing["effort"]["resolved"], "max");
        assert_eq!(routing["effort"]["provider_value"], "max");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn auto_model_routing_requires_the_explicit_effort_level() {
    let state = temp_state_file("effort-auto-constraint");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-effort-auto-constraint-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, default_quality: 3.0, effort_levels: [low], effort_mapping: { low: low } }\n\
         \x20 - { id: m2, default_quality: 1.0, effort_levels: [high], effort_mapping: { high: high } }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\nrouters:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 2)], &[]),
        agent_yaml("b", &[("m2", 1)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.effort".to_string(),
            SessionConfigOptionValue::value_id("high"),
        ))
        .block_task()
        .await?;
        prompt_text(&cx, &sid, "implement this").await?;
        assert!(
            agent_text(&observed, &sid).contains("auto → b/m2"),
            "auto routing must exclude the higher-quality low-effort-only model"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn auto_model_routing_accepts_an_explicit_effort_the_model_lists_without_renaming() {
    // Shipped score tables list effort levels and rename almost none of them.
    let state = temp_state_file("effort-auto-unrenamed");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-effort-auto-unrenamed-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, default_quality: 3.0, effort_levels: [low, medium, high] }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        scores.display(),
        agent_yaml("mock", &[("m1", 1)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.effort".to_string(),
            SessionConfigOptionValue::value_id("medium"),
        ))
        .block_task()
        .await?;
        prompt_text(&cx, &sid, "implement this").await?;
        assert!(
            agent_text(&observed, &sid).contains("auto → mock/m1"),
            "a listed level needs no rename to stay routeable"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn auto_model_routing_errors_when_no_candidate_supports_explicit_effort() {
    let state = temp_state_file("effort-auto-none");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-effort-auto-none-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, effort_levels: [low], effort_mapping: { low: low } }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        scores.display(),
        agent_yaml("mock", &[("m1", 1)], &[]),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.effort".to_string(),
            SessionConfigOptionValue::value_id("high"),
        ))
        .block_task()
        .await?;
        let err = prompt_text(&cx, &sid, "implement this").await.unwrap_err();
        assert!(
            format!("{err}")
                .contains("no routeable candidates support the explicitly requested effort `high`"),
            "clear no-compatible error: {err}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclassifier_omitted_effort_falls_back_to_task_depth_recommendation() {
    let state = temp_state_file("preclass-effort-fallback");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-preclass-effort-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, effort_levels: [xhigh], effort_mapping: { xhigh: deep } }\n",
    )
    .unwrap();
    let preclass = r#"{"routing":{"task_class":"Architecture","complexity":0.72,"confidence":0.9,"reason":"cross-system"}}"#;
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\npre_classifier:\n  enabled: true\n  evaluator: [\"*m1*\"]\nagents:\n{}",
        state.display(),
        scores.display(),
        agent_yaml("mock", &[("m1", 1)], &[("MOCK_PRECLASS_JSON", preclass)]),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "design the architecture").await?;
        let routing = open_state(&state).get(&sid).unwrap().routing.unwrap();
        assert_eq!(routing["effort"]["requested"], "medium");
        assert!(
            routing["effort"]["provider_value"].is_null(),
            "automatic effort must not round up to xhigh"
        );
        Ok(())
    })
    .await;
}

/// A client that never sends `router-acp/delegate_mcp_catalogs` (goose running
/// a recipe holds no live connection into the session it created) used to fail
/// every pin whose pre-classifier asked for a capability. The host-supplied
/// env seed makes the same session pin and receive the catalog's servers.
#[tokio::test]
async fn env_seeded_catalogs_pin_a_session_that_never_registers_any() {
    let state = temp_state_file("seeded-catalogs");
    let log = temp_log("seeded-catalogs");
    let preclass = r#"{"routing":{"task_class":"Ops","complexity":0.2,"confidence":0.9,"reason":"needs telemetry"},"host_tools":{"confidence":0.9,"required_capabilities":["metrics"]}}"#;
    let yaml = format!(
        "state_file: {}\n\
         delegation:\n  enabled: false\n  mcp_catalogs:\n    - catalog: telemetry\n      capabilities: [metrics]\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*m1*\"]\n  dimensions:\n    - id: host_tools\n      description: host-defined tools\n      min_confidence: 0.7\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[
                ("MOCK_PRECLASS_JSON", preclass),
                ("MOCK_LOG", log.to_str().unwrap()),
            ],
        ),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        // Goose already supplies this server in session/new from its native
        // extension config. The separate catalog registration is still absent.
        let client_mcp = McpServer::Stdio(McpServerStdio::new("telemetry-mcp", "/bin/true"));
        let new_with_client_mcp = || {
            cx.send_request(
                NewSessionRequest::new(std::env::temp_dir()).mcp_servers(vec![client_mcp.clone()]),
            )
            .block_task()
        };

        // Today's behavior with client MCP but no registration or seed: the
        // catalog gate ignores the available server and refuses the pin.
        let unseeded = new_with_client_mcp().await?.session_id.0.to_string();
        let err = prompt_text(&cx, &unseeded, "check the error rate")
            .await
            .unwrap_err();
        assert!(
            format!("{err}").contains("MCP catalog `telemetry` is not available in this session"),
            "unseeded session still fails closed: {err}"
        );

        // Same router process, same client, same absent notification — only the
        // host's env seed differs.
        let seed = serde_json::json!({ "telemetry": [client_mcp] }).to_string();
        unsafe { std::env::set_var("ROUTER_ACP_MCP_CATALOGS", seed) };
        let seeded = new_with_client_mcp().await?.session_id.0.to_string();
        prompt_text(&cx, &seeded, "check the error rate").await?;
        unsafe { std::env::remove_var("ROUTER_ACP_MCP_CATALOGS") };

        assert!(!open_state(&state).get(&seeded).unwrap().agent.is_empty());
        let attached = read_log(&log).into_iter().find(|event| {
            event["event"] == "session_new"
                && event["mcpServers"]
                    .as_array()
                    .is_some_and(|servers| servers.iter().any(|s| s == "telemetry-mcp"))
        });
        let servers = attached
            .and_then(|event| event["mcpServers"].as_array().cloned())
            .expect("the seeded catalog's server reached the agent");
        assert_eq!(
            servers
                .iter()
                .filter(|server| *server == "telemetry-mcp")
                .count(),
            1,
            "the client and catalog copies are structurally deduplicated"
        );
        Ok(())
    })
    .await;
}

/// The evaluator used to be allowed to invent arbitrary base-routing
/// capabilities. A prompt that literally named `mcp__datadog__` caused it to
/// emit `mcp_datadog`; with no matching host catalog, the router rejected the
/// turn before the already-attached client MCP could reach the downstream
/// agent. Only configured dimensions may create catalog requirements.
#[tokio::test]
async fn evaluator_cannot_invent_a_catalog_gate_for_client_mcp() {
    let state = temp_state_file("no-invented-catalog");
    let log = temp_log("no-invented-catalog");
    let preclass = r#"{"routing":{"task_class":"Ops","complexity":0.2,"confidence":0.9,"reason":"call the requested tool","required_capabilities":["mcp_datadog"]}}"#;
    let yaml = format!(
        "state_file: {}\n\
         delegation:\n  enabled: false\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*m1*\"]\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[
                ("MOCK_PRECLASS_JSON", preclass),
                ("MOCK_LOG", log.to_str().unwrap()),
            ],
        ),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let datadog = McpServer::Stdio(McpServerStdio::new("datadog", "/bin/true"));
        let sid = cx
            .send_request(NewSessionRequest::new(std::env::temp_dir()).mcp_servers(vec![datadog]))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();

        prompt_text(&cx, &sid, "Call mcp__datadog__search_datadog_monitors").await?;

        let attached = read_log(&log).into_iter().find(|event| {
            event["event"] == "session_new"
                && event["mcpServers"]
                    .as_array()
                    .is_some_and(|servers| servers.iter().any(|server| server == "datadog"))
        });
        assert!(
            attached.is_some(),
            "the client Datadog MCP must reach the agent"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn native_effort_reaches_an_antigravity_thought_level_option() {
    let state = temp_state_file("thought-level");
    let log = state.with_file_name("mock.jsonl");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-thought-level-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n  - { id: m1, effort_levels: [low, high] }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[
                ("MOCK_NATIVE_EFFORTS", "1"),
                ("MOCK_EFFORT_OPTION", "thought_level"),
                ("MOCK_LOG", log.to_str().unwrap()),
            ],
        ),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        for (option, value) in [("router.candidate", "mock/m1"), ("router.effort", "high")] {
            cx.send_request(SetSessionConfigOptionRequest::new(
                sid.clone(),
                option.to_string(),
                SessionConfigOptionValue::value_id(value),
            ))
            .block_task()
            .await?;
        }
        prompt_text(&cx, &sid, "a tiny typo").await?;
        let events = read_log(&log);
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "set_config_option"
                    && event["configId"] == "thought_level"
                    && event["value"] == "high"),
            "effort must be set through thought_level: {events:?}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn post_pin_effort_config_and_directives_apply_without_ignore_notices() {
    let state = temp_state_file("post-pin-effort");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-post-pin-effort-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, effort_levels: [medium, high], effort_mapping: { medium: normal, high: deep } }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        scores.display(),
        agent_yaml("mock", &[("m1", 1)], &[("MOCK_NATIVE_EFFORTS", "1")]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "first task").await?;
        for _ in 0..2 {
            cx.send_request(SetSessionConfigOptionRequest::new(
                sid.clone(),
                "router.effort".to_string(),
                SessionConfigOptionValue::value_id("high"),
            ))
            .block_task()
            .await?;
        }
        let resolution = shared
            .with_session(&sid, |session| session.resolved_effort.clone())
            .flatten()
            .expect("post-pin effort must resolve");
        assert_eq!(
            resolution.requested,
            kory_router::candidate::EffortLevel::High
        );
        assert_eq!(resolution.provider_value.as_deref(), Some("deep"));

        prompt_text(&cx, &sid, "[router: effort=high] follow-up one").await?;
        prompt_text(&cx, &sid, "[router: effort=high] follow-up two").await?;
        assert!(
            !agent_text(&observed, &sid).contains("routing directive ignored"),
            "idempotent post-pin effort directives must be silent"
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Milestone 4: classifier + auto
// ======================================================================

#[tokio::test]
async fn auto_pure_quality_routes_to_best_candidate() {
    let state = temp_state_file("auto-q");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("fancy", &[("opus", 3)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        prompt_text(&cx, &sid, "hi").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("fancy/opus"),
            "disclosure names fancy/opus: {text}"
        );
        assert!(text.contains("echo:opus:hi"), "opus answered: {text}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn auto_pure_cost_routes_to_cheapest() {
    let state = temp_state_file("auto-c");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 10, complexity_floor: 0.99 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("fancy", &[("opus", 3)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        prompt_text(&cx, &sid, "hi").await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("echo:haiku:hi"), "haiku answered: {text}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn capability_required_prompt_filters_candidates() {
    let state = temp_state_file("caps");
    // cheap lacks image support; fancy has it. Pure-cost routing would pick
    // cheap, but the image prompt filters it out.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 10, complexity_floor: 0.99 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("fancy", &[("opus", 3)], &[("MOCK_CAPS_IMAGE", "1")])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let resp = cx
            .send_request(PromptRequest::new(
                sid.clone(),
                vec![
                    ContentBlock::from("describe this image".to_string()),
                    ContentBlock::Image(ImageContent::new("aGk=", "image/png")),
                ],
            ))
            .block_task()
            .await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:opus:"),
            "image-capable candidate answered: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn empty_capability_filtered_pool_is_clean_error() {
    let state = temp_state_file("caps-empty");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[])
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let err = cx
            .send_request(PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::Image(ImageContent::new("aGk=", "image/png"))],
            ))
            .block_task()
            .await
            .unwrap_err();
        assert!(
            format!("{err}").contains("capabilities"),
            "capability error expected, got: {err}"
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Milestone 5: pareto-code and pre-prompt fallbacks
// ======================================================================

#[tokio::test]
async fn pareto_code_picks_cheapest_high_tier() {
    let state = temp_state_file("pareto");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nrouter: pareto-code\nagents:\n{}{}{}",
        state.display(),
        agent_yaml("a", &[("haiku", 1)], &[]),
        agent_yaml("b", &[("sonnet", 2)], &[]),
        agent_yaml("c", &[("opus", 3)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        prompt_text(&cx, &sid, "code stuff").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:sonnet:"),
            "sonnet is the cheapest high-tier candidate: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn pre_prompt_failure_walks_fallback_chain() {
    let state = temp_state_file("fallback");
    // fancy ranks first (pure quality) but fails session/new after its probe;
    // routing must fall back to cheap and still answer.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("fancy", &[("opus", 3)], &[("MOCK_FAIL_NEW_AFTER", "1")])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "resilient").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:haiku:resilient"),
            "fallback answered: {text}"
        );
        assert!(
            text.contains("cheap/haiku"),
            "disclosure shows the fallback: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn downstream_crash_after_pin_surfaces_error() {
    let state = temp_state_file("crash");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[("MOCK_EXIT_ON_PROMPT", "1")])
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let err = prompt_text(&cx, &sid, "boom").await.unwrap_err();
        // No mid-session reroute: the crash surfaces as an error.
        assert!(!format!("{err}").is_empty());
        Ok(())
    })
    .await;
}

// ======================================================================
// Milestone 6: delegation
// ======================================================================

#[tokio::test]
async fn question_guidance_is_injected_on_every_prompt() {
    let log = temp_log("question-guidance");
    let yaml = format!(
        "agents:\n{}",
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "first task").await?;
        prompt_text(&cx, &sid, "second task").await?;

        let prompts: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|event| event["event"] == "prompt")
            .filter_map(|event| event["text"].as_str().map(str::to_string))
            .collect();
        assert_eq!(
            prompts.len(),
            2,
            "expected both downstream prompts: {prompts:?}"
        );
        assert!(
            prompts.iter().all(|text| {
                text.contains("[kory questions]")
                    && text.contains("structured question-asking tool/mechanism")
                    && text.contains("Do not ask the user only in prose")
            }),
            "question guidance must survive every turn: {prompts:?}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn ordinary_delegation_directive_is_scoped_one_shot_and_reinjected_after_switch() {
    let state = temp_state_file("delegate-prompt");
    let log = temp_log("delegate-prompt");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true, inject_prompt: true }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1), ("m2", 2), ("m3", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    let state_path = state.clone();
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=mock/m2]\nfirst task").await?;
        prompt_text(&cx, &sid, "second turn").await?;
        prompt_text(&cx, &sid, "[router: switch=mock/m3]\nthird turn").await?;

        let prompted: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|event| event["event"] == "prompt")
            .filter_map(|event| event["text"].as_str().map(str::to_string))
            .filter(|text| text.contains("[kory delegation]"))
            .collect();
        assert_eq!(
            prompted.len(),
            2,
            "one directive per downstream model session: {prompted:?}"
        );
        assert!(
            prompted.iter().all(|text| {
                text.contains("bounded, independent work")
                    && text.contains("briefing and verification overhead")
                    && text.contains("never use provider-native Task/spawn/subagent tools")
            }),
            "directive carries the safety scope: {prompted:?}"
        );
        let db = open_state(&state_path);
        assert_eq!(
            db.get(&sid)
                .expect("parent row")
                .delegation_directive_injections,
            2,
            "telemetry records both real injections"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn ordinary_delegation_directive_requires_a_cheaper_available_worker() {
    let state = temp_state_file("delegate-prompt-cheapest");
    let log = temp_log("delegate-prompt-cheapest");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true, inject_prompt: true }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1), ("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    let state_path = state.clone();
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=mock/m1]\ncheap task").await?;
        let prompts: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|event| event["event"] == "prompt")
            .filter_map(|event| event["text"].as_str().map(str::to_string))
            .collect();
        assert!(
            prompts
                .iter()
                .all(|text| !text.contains("[kory delegation]")),
            "no directive without an attached delegation tool: {prompts:?}"
        );
        assert!(
            open_state(&state_path)
                .get(&sid)
                .expect("parent row")
                .delegation_directive_injections
                == 0,
            "no injection telemetry without an injection"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn ordinary_native_subagent_bypass_is_reported() {
    let state = temp_state_file("delegate-prompt-bypass");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true, inject_prompt: true }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1), ("m2", 2)], &[])
    );
    let state_path = state.clone();
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "[router: candidate=mock/m2]\nwork directly\nTOOL:mcp:Task",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("delegation bypassed"),
            "bypass disclosed: {text}"
        );
        assert_eq!(
            open_state(&state_path)
                .get(&sid)
                .expect("parent row")
                .native_subagent_calls,
            1,
            "bypass recorded on the prompted parent"
        );
        Ok(())
    })
    .await;
}

fn delegation_yaml(
    state: &std::path::Path,
    log: &std::path::Path,
    max_concurrent: usize,
) -> String {
    let cheap = agent_yaml(
        "cheap",
        &[("haiku", 1)],
        &[
            ("MOCK_LOG", &log.display().to_string()),
            ("MOCK_SESSION_MODES", "default,bypassPermissions"),
        ],
    )
    .replace(
        "    models:\n",
        "    mode_map: { auto: bypassPermissions }\n    models:\n",
    );
    format!(
        "state_file: {}\ndelegation: {{ enabled: true, max_concurrent: {max_concurrent} }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        cheap,
        agent_yaml("fancy", &[("opus", 3)], &[])
    )
}

/// A delegate runs in `auto`, but an agent with no session modes (Grok) still
/// asks before each tool, and a background worker has no client to answer.
/// The router answers as `auto` does, with the agent's "allow always" option.
#[tokio::test]
async fn a_delegate_permission_request_is_answered_as_auto_mode() {
    let state = temp_state_file("delegate-permission");
    let log = temp_log("delegate-permission");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(delegation_yaml(&state, &log, 3), async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "hard integration work\nDELEGATE:ASK_PERMISSION:run the tests",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        let answer = text
            .lines()
            .find_map(|line| line.strip_prefix("permission:"))
            .unwrap_or_else(|| panic!("the worker's request was answered: {text}"));
        let answer: serde_json::Value = serde_json::from_str(answer).unwrap();
        assert_eq!(
            answer,
            serde_json::json!({"outcome": {"outcome": "selected", "optionId": "always"}}),
            "the router allowed it with the agent's own allow-always option"
        );
        Ok(())
    })
    .await;
}

/// A planner wake is a router-owned turn: no client prompt is in flight, so
/// the client cannot answer the parent's permission request (goose fails it,
/// which pauses the run). The router answers it as a delegate's is answered.
#[tokio::test]
async fn a_planner_wake_permission_request_is_answered_by_the_router() {
    let state = temp_state_file("wake-permission");
    let log = temp_log("wake-permission");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[("MOCK_LOG", log.to_str().unwrap())])
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "pin the session").await?;
        // The wake flag is set mid-turn, as a router-owned wake holds it, and
        // the agent asks only after that.
        let gate = log.with_extension("gate");
        let text = format!("WAIT_FILE:{}\nASK_PERMISSION:run the tests", gate.display());
        let (turn, _) = tokio::join!(prompt_text(&cx, &sid, &text), async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            shared.with_session(&sid, |s| s.planner_wake_active = true);
            std::fs::write(&gate, "go").unwrap();
        });
        turn?;
        let text = agent_text(&observed, &sid);
        let answer = text
            .lines()
            .find_map(|line| line.strip_prefix("permission:"))
            .unwrap_or_else(|| panic!("the parent's request was answered: {text}"));
        let answer: serde_json::Value = serde_json::from_str(answer).unwrap();
        assert_eq!(
            answer,
            serde_json::json!({"outcome": {"outcome": "selected", "optionId": "always"}})
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn operator_turn_planner_tool_permissions_are_allowed_without_relay() {
    let state = temp_state_file("operator-planner-permission");
    let log = temp_log("operator-planner-permission");
    let repo = planner_wire_repository();
    let yaml = planner_wire_yaml(&state, &log);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
        for tool in ["planner_workflow", "mcp__router-delegate__delegate_task"] {
            prompt_text(&cx, &sid, &format!("ASK_PERMISSION:{tool}")).await?;
        }
        assert!(
            observed.lock().unwrap().permission_session_ids.is_empty(),
            "planner tool requests never reach the terminal"
        );
        assert_eq!(
            agent_text(&observed, &sid)
                .matches("\"optionId\":\"always\"")
                .count(),
            2
        );
        assert!(
            !shared
                .with_session(&sid, |s| s.planner_wake_active)
                .unwrap()
        );
        prompt_text(&cx, &sid, "ASK_PERMISSION:run an unrelated command").await?;
        assert_eq!(
            observed.lock().unwrap().permission_session_ids,
            vec![sid.clone()],
            "other operator-turn permissions still reach the terminal"
        );
        // Router strategy changes are only supported before the first prompt.
        let ordinary = new_session(&cx).await?.session_id.0.to_string();
        shared.with_session(&ordinary, |s| {
            s.strategy = kory_router::config::StrategyKind::Auto
        });
        prompt_text(&cx, &ordinary, "ASK_PERMISSION:planner_workflow").await?;
        assert_eq!(
            observed.lock().unwrap().permission_session_ids.len(),
            2,
            "the auto-answer is scoped to planner sessions"
        );
        Ok(())
    })
    .await;
}

fn planner_helper_yaml(name: &str, grok_cost: u32) -> String {
    format!(
        "state_file: {}\ndelegation: {{ enabled: true }}\nauto_upgrade: {{ enabled: false }}\n\
         router: planner\nrouters:\n  planner:\n    \
         planning_candidates: [\"*opus*\"]\n    \
         implementation_candidates: [\"*opus*\", \"*grok*\"]\nagents:\n{}{}",
        temp_state_file(name).display(),
        agent_yaml("plan", &[("sonnet", 1), ("opus", 4)], &[]),
        agent_yaml("work", &[("grok-4.7", grok_cost)], &[]),
    )
}

#[tokio::test]
async fn a_planning_helper_never_reaches_an_implementation_only_model() {
    // Grok is cheaper than the Opus parent but listed only for
    // implementation. A lightweight helper of a planning parent ranks as a
    // planning turn, so it refuses rather than leave the planning pool.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(
        planner_helper_yaml("planner-helper", 2),
        async |cx, observed| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(&cx, &sid, "hard integration work\nDELEGATE:read a file").await?;
            let text = agent_text(&observed, &sid);
            assert!(!text.contains("delegated to work/grok-4.7"), "{text}");
            assert!(text.contains("refusing to route outside"), "{text}");
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn a_planner_helper_without_a_cheaper_pool_member_is_not_an_outage() {
    // Opus parent; Sonnet is cheaper but in no pool, and grok costs the same.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(
        planner_helper_yaml("planner-no-helper", 4),
        async |cx, observed| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(&cx, &sid, "hard integration work\nDELEGATE:read a file").await?;
            let text = agent_text(&observed, &sid);
            assert!(text.contains("no model cheaper than `plan/opus`"), "{text}");
            assert!(!text.contains("check account limits"), "{text}");
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn interactive_only_provider_can_delegate_but_cannot_be_a_delegate() {
    let state = temp_state_file("interactive-only-delegate");
    let log = temp_log("interactive-only-delegate");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = delegation_yaml(&state, &log, 3).replace(
        "  - name: fancy\n",
        "  - name: fancy\n    interactive_only: true\n",
    ) + &agent_yaml("parent", &[("frontier", 5)], &[]);
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=fancy/opus] delegate\nDELEGATE:fix button color").await?;
        assert!(agent_text(&observed, &sid).contains("delegate:[delegated to cheap/haiku]"));

        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=parent/frontier] delegate\nDELEGATE_HINT:fancy/opus\nDELEGATE:review").await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("interactive_only excludes this provider from delegated work"), "{text}");
        assert!(!text.contains("[delegated to fancy/opus]"), "{text}");
        Ok(())
    }).await;
}

#[tokio::test]
async fn delegate_task_routes_to_lower_cost_candidate() {
    let state = temp_state_file("delegate");
    let log = temp_log("delegate");
    // The helper exe is this crate's router-acp binary.
    // SAFETY: test-scoped env mutation; tests using this run in one process
    // but the value is identical everywhere.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(delegation_yaml(&state, &log, 3), async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        let resp = prompt_text(
            &cx,
            &sid,
            "hard integration work\nDELEGATE:fix button color",
        )
        .await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("delegate:[delegated to cheap/haiku]"),
            "tool result names the lower-cost candidate: {text}"
        );
        assert!(
            text.contains("echo:haiku:fix button color"),
            "sub-agent output captured into the tool result: {text}"
        );
        // The sub-agent transcript must not stream into the parent transcript
        // as its own updates: the echo text appears only inside the parent's
        // reply (delegate: line), not as a separate haiku echo update.
        let events = read_log(&log);
        let delegate_new = events
            .iter()
            .find(|e| e["event"] == "session_new" && e["count"] == 2)
            .expect("delegate session created on cheap agent");
        let servers: Vec<String> = delegate_new["mcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert!(
            !servers.contains(&"router-delegate".to_string()),
            "no recursive delegate injection: {servers:?}"
        );
        assert!(
            events.iter().any(|e| {
                e["event"] == "set_mode"
                    && e["sessionId"] == delegate_new["sessionId"]
                    && e["modeId"] == "bypassPermissions"
            }),
            "delegate session receives the configured auto-mode mapping: {events:?}"
        );
        let db = open_state(&state);
        let delegate = db
            .all()
            .into_iter()
            .find(|(_, row)| row.parent_session_id.as_deref() == Some(&sid))
            .expect("delegate state row");
        let entries = db.log_for(&delegate.0, 50);
        assert!(entries.iter().any(|e| {
            e.kind == "delegate_task"
                && e.detail.as_ref().and_then(|d| d["task"].as_str()) == Some("fix button color")
        }));
        assert!(entries.iter().any(|e| e.kind == "agent_progress"));
        assert!(entries.iter().any(|e| {
            e.kind == "agent_response"
                && e.detail
                    .as_ref()
                    .and_then(|d| d["text"].as_str())
                    .is_some_and(|text| text.contains("echo:haiku:fix button color"))
        }));
        Ok(())
    })
    .await;
}

/// A frontier parent (`fancy/opus`, rank 3), a same-tier peer from another
/// agent (`peer/sonnet`, rank 3), and a cheaper sibling (`cheap/haiku`).
/// `extra` is spliced into the `delegation:` block.
fn hint_mode_yaml(state: &std::path::Path, extra: &str) -> String {
    format!(
        "state_file: {}\ndelegation: {{ enabled: true, max_concurrent: 3{extra} }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("peer", &[("sonnet", 3)], &[]),
        agent_yaml("fancy", &[("opus", 3)], &[]),
    )
}

/// Hook events appended to `path`, one JSON object per line. Stop events are
/// fired after the tool call returns, so wait (bounded) for `want` of them.
async fn hook_events(path: &std::path::Path, want: usize) -> Vec<serde_json::Value> {
    for _ in 0..100 {
        let events: Vec<serde_json::Value> = std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        if events.len() >= want {
            return events;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!(
        "lifecycle hook did not record {want} events in {}",
        path.display()
    );
}

#[tokio::test]
async fn prefer_hints_never_leave_the_cost_scoped_pool() {
    let state = temp_state_file("hint-prefer");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(hint_mode_yaml(&state, ""), async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "hard integration work\nDELEGATE_HINT:peer/sonnet\nDELEGATE:review the patch",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("delegate:[delegated to cheap/haiku]"),
            "default `prefer` keeps the same-tier hint out of the cheaper pool: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn exact_hints_reach_a_same_tier_model_or_fail_without_substituting() {
    let state = temp_state_file("hint-exact");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(
        hint_mode_yaml(&state, ", candidate_hints: exact"),
        async |cx, observed| {
            init(&cx).await?;
            let session = new_session(&cx).await?;
            let sid = session.session_id.0.to_string();
            prompt_text(
                &cx,
                &sid,
                "hard integration work\nDELEGATE_HINT:peer/sonnet\nDELEGATE:implement the plan",
            )
            .await?;
            let text = agent_text(&observed, &sid);
            assert!(
                text.contains("delegate:[delegated to peer/sonnet]")
                    && text.contains("echo:sonnet:implement the plan"),
                "exact hint reaches the same-tier peer of another agent: {text}"
            );

            let second = new_session(&cx).await?;
            let sid2 = second.session_id.0.to_string();
            prompt_text(
                &cx,
                &sid2,
                "hard integration work\nDELEGATE_HINT:peer/missing\nDELEGATE:implement the plan",
            )
            .await?;
            let text = agent_text(&observed, &sid2);
            assert!(
                text.contains("delegate-error:") && text.contains("not substituting"),
                "an unavailable exact hint fails instead of falling back: {text}"
            );
            assert!(
                !text.contains("[delegated to"),
                "no other model ran the task: {text}"
            );
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn lifecycle_hook_registers_each_delegate_before_it_runs() {
    let state = temp_state_file("hook");
    let events = std::env::temp_dir().join(format!(
        "router-acp-hook-{}.jsonl",
        uuid::Uuid::new_v4().simple()
    ));
    let hook = format!(
        ", candidate_hints: exact, lifecycle_hook: {{ command: /bin/sh, \
         args: [\"-c\", \"cat >> '{}'; echo >> '{}'\"] }}",
        events.display(),
        events.display()
    );
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(hint_mode_yaml(&state, &hook), async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "hard integration work\nDELEGATE_HINT:peer/sonnet\nDELEGATE_EFFORT:low\n\
             DELEGATE:implement the plan",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        let recorded = hook_events(&events, 3).await;
        let (start, turn_end, stop) = (&recorded[0], &recorded[1], &recorded[2]);
        assert_eq!(start["event"], "delegate_start");
        assert_eq!(turn_end["event"], "delegate_turn_end");
        assert_eq!(turn_end["turn"], 1);
        assert!(
            turn_end["last_message"]
                .as_str()
                .is_some_and(|t| t.contains("echo:sonnet")),
            "turn end carries the worker's text: {turn_end}"
        );
        assert_eq!(stop["event"], "delegate_stop");
        assert_eq!(stop["outcome"], "completed");
        assert!(start["router_pid"].as_u64().is_some_and(|pid| pid > 0));
        assert!(
            start["router_started_at_ms"]
                .as_u64()
                .is_some_and(|t| t > 0)
        );
        let worker = start["worker_id"].as_str().unwrap();
        assert!(worker.starts_with("w-"), "foreground worker id: {worker}");
        assert_eq!(stop["worker_id"], start["worker_id"]);
        assert_eq!(start["candidate"], "peer/sonnet");
        assert_eq!(start["parent_candidate"], "fancy/opus");
        assert_eq!(
            start["effort"],
            serde_json::Value::Null,
            "adapter did not advertise native effort"
        );
        let parent_downstream = open_state(&state)
            .all()
            .into_iter()
            .find(|(id, _)| id == &sid)
            .map(|(_, row)| row.downstream_session_id)
            .expect("parent row");
        assert_eq!(start["parent_downstream_session_id"], parent_downstream);
        assert!(
            text.contains(&format!("[delegated to peer/sonnet, worker {worker}]"))
                && text.contains(&format!("[kory delegate] worker id: {worker}")),
            "the worker sees and reports its registered id: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn delegate_candidate_effort_cap_reaches_native_adapter_and_start_hook_without_hint() {
    for with_cap in [true, false] {
        let state = temp_state_file("delegate-effort-cap");
        let events = temp_events("delegate-effort-cap");
        let hook = recording_hook(&events, "");
        let cap = if with_cap {
            ", candidate_effort_caps: { 'peer/*': low }"
        } else {
            ""
        };
        let yaml = format!(
            "state_file: {}\neffort: {{ default: medium }}\ndelegation: {{ enabled: true{cap}{hook} }}\nrouters:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
            state.display(),
            agent_yaml("peer", &[("sonnet", 3)], &[("MOCK_NATIVE_EFFORTS", "1")]),
            agent_yaml("fancy", &[("opus", 5)], &[]),
        );
        unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
        run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let hint = if with_cap { "" } else { "DELEGATE_EFFORT:low\n" };
        prompt_text(
            &cx,
            &sid,
            &format!("hard integration work\nDELEGATE_HINT:peer/sonnet\n{hint}DELEGATE:implement the plan"),
        )
        .await?;
        let recorded = hook_events(&events, 3).await;
        assert_eq!(recorded[0]["event"], "delegate_start");
        assert_eq!(recorded[0]["effort"], "low");
        assert_eq!(recorded[2]["outcome"], "completed");
        assert!(agent_text(&observed, &sid).contains("echo:sonnet"));
        Ok(())
    })
    .await;
    }
}

/// A lifecycle hook that appends each event it accepts to `events` and runs
/// `gate` (shell) first; the gate may `exit 2` with a message.
fn recording_hook(events: &std::path::Path, gate: &str) -> String {
    let script = format!(
        "e=$(cat); {gate} printf '%s\\n' \"$e\" >> '{}'",
        events.display()
    );
    format!(
        ", candidate_hints: exact, lifecycle_hook: {{ command: /bin/sh, args: [\"-c\", {}] }}",
        serde_json::to_string(&script).unwrap()
    )
}

fn temp_events(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "router-acp-hook-{tag}-{}.jsonl",
        uuid::Uuid::new_v4().simple()
    ))
}

#[tokio::test]
async fn turn_end_hook_sends_the_worker_back_until_it_releases() {
    let state = temp_state_file("turn-gate");
    let events = temp_events("turn-gate");
    // Return the first turn; release every later one.
    let gate = "case \"$e\" in *'\"event\":\"delegate_turn_end\"'*'\"turn\":1,'*) \
                echo 'push your branch' >&2; exit 2;; esac;";
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(
        hint_mode_yaml(&state, &recording_hook(&events, gate)),
        async |cx, observed| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(
                &cx,
                &sid,
                "hard integration work\nDELEGATE_HINT:peer/sonnet\nDELEGATE:implement the plan",
            )
            .await?;
            let text = agent_text(&observed, &sid);
            assert!(
                text.contains("the host returned the turn: push your branch")
                    && text.contains("echo:sonnet:push your branch"),
                "the worker received the host's message and answered it: {text}"
            );
            let recorded = hook_events(&events, 3).await;
            let kinds: Vec<_> = recorded.iter().map(|e| e["event"].clone()).collect();
            assert_eq!(
                kinds,
                ["delegate_start", "delegate_turn_end", "delegate_stop"],
                "turn 1 was returned (not recorded); turn 2 released: {recorded:?}"
            );
            assert_eq!(recorded[1]["turn"], 2);
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn workers_name_themselves_hand_off_and_are_followed_up_in_the_background() {
    let state = temp_state_file("worker-tools");
    let events = temp_events("worker-tools");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(
        hint_mode_yaml(&state, &recording_hook(&events, "")),
        async |cx, observed, shared| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            let task = "MCP_CALL:router-worker worker_whoami {}\n\
                        MCP_CALL:router-worker worker_handoff {\"kind\":\"waiting\",\"message\":\"CI build 12\"}";
            let call = serde_json::json!({
                "task": task,
                "hints": {"candidate": "peer/sonnet"},
                "keep_open": true,
            });
            prompt_text(
                &cx,
                &sid,
                &format!("hard integration work\nMCP_CALL:router-delegate delegate_task {call}"),
            )
            .await?;
            let text = agent_text(&observed, &sid);
            let worker = regex::Regex::new(r"worker id: (w-[0-9a-f]+)")
                .unwrap()
                .captures(&text)
                .map(|c| c[1].to_string())
                .unwrap_or_else(|| panic!("worker_whoami answered: {text}"));
            assert!(
                text.contains("Recorded `waiting` handoff"),
                "worker_handoff accepted: {text}"
            );
            let delegate_id = regex::Regex::new(r"delegate_id: (d-[0-9a-f]+)")
                .unwrap()
                .captures(&text)
                .map(|c| c[1].to_string())
                .expect("keep_open returns a delegate_id");
            let recorded = hook_events(&events, 2).await;
            assert_eq!(recorded[1]["event"], "delegate_turn_end");
            assert_eq!(recorded[1]["worker_id"], worker.as_str());
            assert_eq!(recorded[1]["handoff"]["kind"], "waiting");
            assert_eq!(recorded[1]["handoff"]["message"], "CI build 12");

            // Answer it in the background, collect it, then re-read it.
            let followup = serde_json::json!({
                "delegate_id": delegate_id, "message": "carry on", "background": true,
            });
            let result = serde_json::json!({"delegate_id": delegate_id});
            prompt_text(
                &cx,
                &sid,
                &format!(
                    "MCP_CALL:router-delegate delegate_followup {followup}\n\
                     MCP_CALL:router-delegate delegate_await {{}}\n\
                     MCP_CALL:router-delegate delegate_result {result}\n\
                     MCP_CALL:router-delegate delegate_close {result}"
                ),
            )
            .await?;
            let text = agent_text(&observed, &sid);
            assert!(
                text.contains("mcp:delegate_followup:[background delegate b-"),
                "background follow-up acked at once: {text}"
            );
            assert!(
                text.contains("echo:sonnet:carry on"),
                "delegate_await collected the follow-up turn: {text}"
            );
            assert!(
                text.contains(&format!("delegate {delegate_id} on peer/sonnet — open (keep_open)")),
                "delegate_result re-reads the latest output: {text}"
            );
            let recorded = hook_events(&events, 4).await;
            assert_eq!(recorded[2]["event"], "delegate_turn_end");
            assert_eq!(recorded[2]["turn"], 2);
            assert!(recorded[2].get("handoff").is_none(), "a new turn clears the handoff");
            let stop = hook_events(&events, 4).await;
            assert_eq!(stop[3]["event"], "delegate_stop");
            assert_eq!(stop[3]["outcome"], "closed");

            // A closed handle and its completed job must fail at admission, rather
            // than promise a background turn that only later reports an error.
            let jobs_before = shared.background_delegates.lock().unwrap().len();
            let completed_job = regex::Regex::new(r"mcp:delegate_followup:\[background delegate (b-[0-9a-f]+)")
                .unwrap().captures(&text).map(|c| c[1].to_string())
                .expect("acknowledged follow-up job");
            let acknowledgments_before = text.matches("mcp:delegate_followup:[background delegate b-").count();
            for recipient in [&delegate_id, &completed_job] {
                let closed = serde_json::json!({
                    "delegate_id": recipient, "message": "later correction", "background": true,
                });
                prompt_text(&cx, &sid, &format!(
                    "MCP_CALL:router-delegate delegate_followup {closed}"
                )).await?;
                let text = agent_text(&observed, &sid);
                assert!(text.contains(&format!("unknown or closed delegate {recipient}")), "{text}");
                assert_eq!(text.matches("mcp:delegate_followup:[background delegate b-").count(), acknowledgments_before);
                assert_eq!(shared.background_delegates.lock().unwrap().len(), jobs_before);
            }
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn a_failover_reports_the_parents_new_provider_session() {
    let state = temp_state_file("repin");
    let events = temp_events("repin");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true{} }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        recording_hook(&events, ""),
        agent_yaml(
            "fancy",
            &[("opus", 3)],
            &[(
                "MOCK_FAIL_PROMPT_MSG",
                "rate limit reached, try again in 30 minutes"
            )]
        ),
        agent_yaml("peer", &[("sonnet", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "hard integration work").await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("echo:sonnet"), "failed over: {text}");
        let recorded = hook_events(&events, 1).await;
        let repin = &recorded[0];
        assert_eq!(repin["event"], "parent_repinned");
        assert_eq!(repin["parent_router_session_id"], sid.as_str());
        assert_eq!(repin["previous_candidate"], "fancy/opus");
        assert_eq!(repin["candidate"], "peer/sonnet");
        assert_eq!(repin["reason"], "failover");
        assert_ne!(
            repin["previous_downstream_session_id"],
            repin["downstream_session_id"]
        );
        let pinned = open_state(&state).get(&sid).unwrap().downstream_session_id;
        assert_eq!(repin["downstream_session_id"], pinned.as_str());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn max_delegates_bounds_one_agents_concurrent_workers() {
    let state = temp_state_file("agent-slots");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = hint_mode_yaml(&state, ", candidate_hints: exact")
        .replace("  - name: peer\n", "  - name: peer\n    max_delegates: 1\n");
    assert!(yaml.contains("max_delegates: 1"), "{yaml}");
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let started = std::time::Instant::now();
        prompt_text(
            &cx,
            &sid,
            "hard integration work\nDELEGATE_HINT:peer/sonnet\nDELEGATE:SLEEP:400\nDELEGATE:SLEEP:400",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        assert_eq!(text.matches("slept:400").count(), 2, "{text}");
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(800),
            "one slot runs the two workers one after the other ({:?})",
            started.elapsed()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn lifecycle_hook_refusal_fails_the_delegation() {
    let state = temp_state_file("hook-refuse");
    let hook =
        ", lifecycle_hook: { command: /bin/sh, args: [\"-c\", \"echo no-slot >&2; exit 3\"] }";
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(hint_mode_yaml(&state, hook), async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "hard integration work\nDELEGATE:fix button color",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("delegate-error:")
                && text.contains("refused")
                && text.contains("no-slot"),
            "a refused start fails the call with the hook's reason: {text}"
        );
        assert!(
            !text.contains("echo:haiku"),
            "the delegate never ran: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn parent_lists_delegate_tools_during_session_new_before_pin() {
    // Codex lists MCP tools during session/new, which finishes before the
    // router commits session.pin. If tools/list keyed off the pin, the parent
    // would see only background_start.
    let state = temp_state_file("delegate-tools-list");
    let log = temp_log("delegate-tools-list");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let cheap = agent_yaml(
        "cheap",
        &[("haiku", 1)],
        &[("MOCK_LOG", &log.display().to_string())],
    );
    let fancy = agent_yaml(
        "fancy",
        &[("opus", 3)],
        &[
            ("MOCK_LOG", &log.display().to_string()),
            ("MOCK_LIST_DELEGATE_TOOLS", "1"),
        ],
    );
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true, max_concurrent: 3 }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        cheap,
        fancy
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        // Pin opens the downstream session; Codex lists MCP tools inside
        // that session/new, before the router commits session.pin.
        prompt_text(&cx, &sid, "hard integration work").await?;
        let events = read_log(&log);
        // Probe sessions do not receive the delegate MCP server; the pinned
        // session/new does, and that is the call that races the pin commit.
        let listed = events
            .iter()
            .filter(|e| e["event"] == "delegate_tools")
            .find(|e| e.get("error").is_none())
            .expect("pinned session listed router-delegate tools during session/new");
        let names: Vec<&str> = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        for required in [
            "delegate_task",
            "delegate_await",
            "delegate_followup",
            "delegate_close",
        ] {
            assert!(
                names.contains(&required),
                "session/new tools/list omitted {required}: {names:?}"
            );
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn delegate_without_required_auto_mode_fails_closed() {
    let state = temp_state_file("delegate-mode-required");
    let log = temp_log("delegate-mode-required");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    // Cheap advertises modes but none resolve to a non-interactive `auto`
    // (no mode_map, no exact "auto" id). That is the hang risk: the agent
    // would prompt for approval. Agents that advertise *no* modes at all
    // (Grok) are allowed through — there is no permission gate to arm.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true, max_concurrent: 1 }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "cheap",
            &[("haiku", 1)],
            &[
                ("MOCK_LOG", &log.display().to_string()),
                ("MOCK_SESSION_MODES", "default,plan"),
            ],
        ),
        agent_yaml("fancy", &[("opus", 3)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "hard integration work\nDELEGATE:fix button color",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("delegate-error:") && text.contains("no configured auto mode"),
            "delegate must fail instead of prompting under a default mode: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn five_bug_acceptance_scenario() {
    // First prompt routes by auto to the high-quality parent; the parent
    // delegates three isolated fixes which run on the lower-cost candidate
    // under bounded concurrency; the parent integrates the results.
    let state = temp_state_file("fivebug");
    let log = temp_log("fivebug");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(delegation_yaml(&state, &log, 2), async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        let prompt = "fix these 5 bugs across the architecture\n\
                      DELEGATE:fix css bug one\n\
                      DELEGATE:fix copy bug two\n\
                      DELEGATE:fix css bug three";
        let resp = prompt_text(&cx, &sid, prompt).await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);

        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("fancy/opus"),
            "parent routed to high quality: {text}"
        );
        for bug in ["fix css bug one", "fix copy bug two", "fix css bug three"] {
            assert!(
                text.contains(&format!("echo:haiku:{bug}")),
                "delegated fix `{bug}` completed on the cheap candidate: {text}"
            );
        }
        // All three delegated subtasks ran in ephemeral sessions on the
        // cheap agent (probe + 3 delegates = 4 session_new events).
        let news = read_log(&log)
            .iter()
            .filter(|e| e["event"] == "session_new")
            .count();
        assert_eq!(news, 4, "three ephemeral delegate sessions were created");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn background_planner_result_preserves_job_and_child_identity() {
    let state = temp_state_file("planner-background-correlation");
    let log = temp_log("planner-background-correlation");
    let repo = planner_wire_repository();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, observed, shared| {
            init(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
            let task = format!(
                "{}MCP_CALL:router-delegate delegate_task {}",
                planner_admit_wire_prompt(),
                serde_json::json!({"work_id": "work-1", "task": "SLEEP:4000", "background": true})
            );
            prompt_text(&cx, &sid, &task).await?;
            wait_for_mock_prompt(&log, "Here's what I'd like you to work on.").await;
            let text = agent_text(&observed, &sid);
            let job_id = regex::Regex::new(r"background delegate (b-[0-9a-f]+)")
                .unwrap()
                .captures(&text)
                .expect("background dispatch returns its job id")[1]
                .to_string();
            let child_id = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
                .works["work-1"]
                .child_id
                .clone();
            let row = shared
                .state
                .lock()
                .unwrap()
                .all()
                .into_iter()
                .find(|(_, row)| {
                    row.parent_session_id.as_deref() == Some(sid.as_str())
                        && row.routing.as_ref().is_some_and(|routing| {
                            routing["worker_id"].as_str() == Some(child_id.as_str())
                        })
                })
                .expect("the actual started planner child is persisted")
                .1;
            let routing = row.routing.unwrap();
            assert_eq!(routing["background_id"].as_str(), Some(job_id.as_str()));
            let result = kory_router::delegate_mcp::run_delegate_result(
                &shared,
                &sid,
                kory_router::delegate_mcp::DelegateResultArgs {
                    delegate_id: job_id,
                },
            )
            .unwrap();
            assert!(
                result.contains("on planner/sol — still running"),
                "{result}"
            );
            assert!(!result.contains("No child session is linked"), "{result}");
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn background_delegates_run_in_parallel_and_await_collects() {
    // Two `background: true` delegations return immediately and execute
    // CONCURRENTLY (each sub-agent sleeps ~900ms; a serial run would take
    // ≥1800ms just sleeping), then one `delegate_await` collects both results.
    let state = temp_state_file("delegate-bg");
    let log = temp_log("delegate-bg");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(delegation_yaml(&state, &log, 3), async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        let prompt = "parallel work\n\
                      DELEGATE_BG:SLEEP:900\n\
                      DELEGATE_BG:SLEEP:901\n\
                      AWAIT_DELEGATES";
        let resp = prompt_text(&cx, &sid, prompt).await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);

        let text = agent_text(&observed, &sid);
        assert_eq!(
            text.matches("delegate-bg:[background delegate b-").count(),
            2,
            "both background starts acked immediately: {text}"
        );
        for slept in ["slept:900", "slept:901"] {
            assert!(
                text.contains(&format!("— done ===\n[delegated to cheap/haiku]\n{slept}")),
                "await collected `{slept}`: {text}"
            );
        }
        assert!(
            text.contains("All requested background delegates have completed"),
            "{text}"
        );
        // The parallelism assertion proper: both delegate prompts begin
        // together. This excludes debug helper-process startup from the
        // measurement while still failing a serial implementation (~900ms
        // between starts).
        let delegate_starts: Vec<u64> = read_log(&log)
            .iter()
            .filter(|entry| {
                entry["event"] == "prompt"
                    && entry["text"]
                        .as_str()
                        .is_some_and(|text| text == "SLEEP:900" || text == "SLEEP:901")
            })
            .filter_map(|entry| entry["startedAtMs"].as_u64())
            .collect();
        assert_eq!(delegate_starts.len(), 2, "{delegate_starts:?}");
        let start_gap = delegate_starts[0].abs_diff(delegate_starts[1]);
        assert!(
            start_gap < 300,
            "background delegates must overlap (start gap {start_gap}ms)"
        );

        // Everything was consumed — a bare await now reports the misuse.
        let resp = prompt_text(&cx, &sid, "AWAIT_DELEGATES").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("await-error:no background delegates are pending"),
            "{text}"
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Token limits, outages, failover, disclosures
// ======================================================================

#[tokio::test]
async fn disclosure_explains_why_the_model_was_chosen() {
    let state = temp_state_file("why");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("fancy", &[("opus", 3)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        prompt_text(&cx, &sid, "hello").await?;
        let text = agent_text(&observed, &sid);
        // The console line names the strategy, candidate, task class, AND
        // the strategy math explaining the choice.
        assert!(text.contains("kory · auto → "), "got: {text}");
        assert!(text.contains("utility"), "why-math shown: {text}");
        assert!(text.contains("quality"), "why-math shown: {text}");
        assert!(
            text.contains("task CodingGeneral"),
            "task class shown: {text}"
        );
        Ok(())
    })
    .await;
}

const NATIVE_QUOTA_NOTICE: &str = "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 113h42m44s.\n\n";

#[tokio::test]
async fn auxiliary_quota_summary_uses_history_and_leaves_the_new_seat_available() {
    for waiting in [false, true] {
        let state = temp_state_file("summary-quota");
        let log = temp_log("summary-quota");
        let mut fault = vec![
            ("MOCK_FAIL_PROMPT_MSG", NATIVE_QUOTA_NOTICE),
            ("MOCK_FAIL_PROMPT_AFTER", "1"),
            ("MOCK_FAIL_AS_TEXT", "1"),
        ];
        if waiting {
            fault.push(("MOCK_FAIL_WAIT_CANCEL", "1"));
        }
        let yaml = format!(
            "state_file: {}\ndelegation: {{enabled: false}}\nauto_upgrade: {{enabled: false}}\nagents:\n{}{}",
            state.display(),
            agent_yaml("a", &[("sonnet", 2)], &fault),
            agent_yaml(
                "b",
                &[("sonnet", 2)],
                &[("MOCK_LOG", &log.display().to_string())]
            ),
        );
        run_test_shared(yaml, async |cx, observed, shared| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(
                &cx,
                &sid,
                "[router: candidate=a/sonnet]\nremember the saved work",
            )
            .await?;
            let result = tokio::time::timeout(
                Duration::from_secs(30),
                prompt_text(&cx, &sid, "[router: switch=b/sonnet]\ncontinue saved work"),
            )
            .await
            .expect("summary quota interruption must settle")?;
            assert_eq!(result.stop_reason, StopReason::EndTurn);
            assert_eq!(pinned(&shared, &sid), CandidateId::new("b", "sonnet"));
            assert!(shared.headroom.lock().unwrap().cordon_active("a").is_some());
            let prompts = read_log(&log);
            let handoff = prompts.iter().find(|e| e["event"] == "prompt").unwrap()["text"]
                .as_str()
                .unwrap();
            assert!(handoff.contains("transcript --state") && handoff.contains(&sid));
            assert!(!handoff.contains("Individual quota reached"));
            assert!(!agent_text(&observed, &sid).contains("Individual quota reached"));
            prompt_text(&cx, &sid, "next healthy turn").await?;
            assert_eq!(pinned(&shared, &sid), CandidateId::new("b", "sonnet"));
            assert!(shared.headroom.lock().unwrap().cordon_active("b").is_none());
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn auxiliary_quota_delegates_continue_fresh_and_followup_work() {
    use kory_router::delegate_mcp::{
        DelegateFollowupArgs, DelegateTaskArgs, run_delegate_followup, run_delegate_task,
    };
    for (waiting, followup) in [(false, false), (true, false), (false, true), (true, true)] {
        let state = temp_state_file("delegate-quota");
        let peer_log = temp_log("delegate-quota-peer");
        let mut fault = vec![
            ("MOCK_FAIL_PROMPT_MSG", NATIVE_QUOTA_NOTICE),
            ("MOCK_FAIL_PROMPT_AFTER", if followup { "1" } else { "0" }),
            ("MOCK_FAIL_AS_TEXT", "1"),
        ];
        if waiting {
            fault.push(("MOCK_FAIL_WAIT_CANCEL", "1"));
        }
        let yaml = format!(
            "state_file: {}\nauto_upgrade: {{enabled: false}}\ndelegation: {{enabled: true}}\nagents:\n{}{}{}",
            state.display(),
            agent_yaml("parent", &[("opus", 4)], &[]),
            agent_yaml("a", &[("haiku", 1)], &fault),
            agent_yaml(
                "b",
                &[("haiku", 1)],
                &[("MOCK_LOG", &peer_log.display().to_string())]
            ),
        );
        run_test_shared(yaml, async |cx, _observed, shared| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(&cx, &sid, "[router: candidate=parent/opus]\nprepare").await?;
            let args = serde_json::from_value::<DelegateTaskArgs>(serde_json::json!({
                "task": "preserve this assignment", "keep_open": true, "hints": {"candidate": "a/haiku"}
            })).unwrap();
            let (result, retained) = tokio::time::timeout(Duration::from_secs(30), async {
                let result = run_delegate_task(&shared, &sid, args).await.unwrap();
                if !followup { return (result, None); }
                let (id, sub) = {
                    let live = shared.live_delegates.lock().unwrap();
                    let (id, d) = live.iter().next().unwrap();
                    assert_eq!(d.candidate.agent, "a");
                    (id.clone(), d.sub_sid.clone())
                };
                let result = run_delegate_followup(&shared, &sid, DelegateFollowupArgs {
                    delegate_id: id.clone(), message: "continue this assignment".into(), ..Default::default()
                }).await.unwrap();
                (result, Some((id, sub)))
            }).await.expect("delegate quota interruption must settle");
            assert!(result.contains("b/haiku"));
            assert!(!result.contains("Individual quota reached"));
            assert!(shared.headroom.lock().unwrap().cordon_active("a").is_some());
            assert_eq!(pinned(&shared, &sid), CandidateId::new("parent", "opus"));
            let (id, sub) = {
                let live = shared.live_delegates.lock().unwrap();
                assert_eq!(live.len(), 1);
                let (id, d) = live.iter().next().unwrap();
                assert_eq!(d.candidate.agent, "b");
                if let Some((old_id, old_sub)) = &retained {
                    assert_eq!(id, old_id);
                    assert_ne!(&d.sub_sid, old_sub);
                }
                (id.clone(), d.sub_sid.clone())
            };
            let events = read_log(&peer_log);
            let continuation = events.iter().find(|e| e["event"] == "prompt").unwrap()["text"].as_str().unwrap();
            assert!(continuation.contains("transcript --state"));
            if let Some((_, old_sub)) = &retained { assert!(continuation.contains(old_sub)); }
            let quoted = format!("The warning was: {}", NATIVE_QUOTA_NOTICE.trim());
            let healthy = run_delegate_followup(&shared, &sid, DelegateFollowupArgs {
                delegate_id: id.clone(), message: format!("TEXT:{quoted}"), ..Default::default()
            }).await.unwrap();
            assert!(healthy.contains(&quoted));
            assert_eq!(shared.live_delegates.lock().unwrap()[&id].sub_sid, sub);
            assert!(shared.headroom.lock().unwrap().cordon_active("b").is_none());
            Ok(())
        }).await;
    }
}

#[tokio::test]
async fn native_quota_notices_cordon_the_account_and_continue_on_an_eligible_seat() {
    for wire in [
        "MOCK_STREAM_UNTIL_CANCEL",
        "MOCK_REPLY_TEXT",
        "MOCK_FAIL_PROMPT_MSG",
    ] {
        let state = temp_state_file("native-quota");
        let log = temp_log("native-quota");
        let yaml = format!(
            "state_file: {}\ndelegation: {{ enabled: false }}\nauto_upgrade: {{ enabled: false }}\nagents:\n{}{}",
            state.display(),
            agent_yaml(
                "a",
                &[("sonnet", 2), ("opus", 3)],
                &[
                    (wire, NATIVE_QUOTA_NOTICE),
                    ("MOCK_LOG", &log.display().to_string())
                ]
            ),
            agent_yaml(
                "b",
                &[("sonnet", 2)],
                &[("MOCK_LOG", &log.display().to_string())]
            ),
        );
        run_test_shared(yaml, async |cx, observed, shared| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            let result = tokio::time::timeout(
                Duration::from_secs(20),
                prompt_text(
                    &cx,
                    &sid,
                    "[router: candidate=a/sonnet]\nTEXT:Saved useful progress.\ncontinue the task",
                ),
            )
            .await
            .expect("quota recovery must settle the adapter prompt")?;
            assert_eq!(result.stop_reason, StopReason::EndTurn);
            assert_eq!(pinned(&shared, &sid), CandidateId::new("b", "sonnet"));
            assert!(shared.headroom.lock().unwrap().cordon_active("a").is_some());
            let text = agent_text(&observed, &sid);
            assert!(
                !text.contains("Individual quota reached"),
                "a quota warning is not useful answer text"
            );
            if wire != "MOCK_FAIL_PROMPT_MSG" {
                let events = read_log(&log);
                let continuation = events
                    .iter()
                    .find(|e| e["event"] == "prompt" && e["agent"] == "b")
                    .unwrap();
                let prompt = continuation["text"].as_str().unwrap();
                assert!(
                    prompt.contains(&sid) && prompt.contains("transcript --state"),
                    "partial progress must be retained through the history lookup"
                );
                assert!(
                    shared
                        .state
                        .lock()
                        .unwrap()
                        .log_for(&sid, 100)
                        .iter()
                        .any(|entry| entry.kind == "agent_response"
                            && entry.summary == "Saved useful progress."),
                    "the interrupted answer must remain available to the replacement"
                );
            }
            prompt_text(&cx, &sid, "next task").await?;
            let events = read_log(&log);
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e["event"] == "prompt" && e["agent"] == "a")
                    .count(),
                1,
                "never retry the exhausted account or its sibling model"
            );
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn native_quota_wait_preserves_exclusions_and_resumes_on_availability() {
    let state = temp_state_file("native-quota-wait");
    let log = temp_log("native-quota-wait");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nauto_upgrade: {{ enabled: false }}\nagents:\n{}{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("sonnet", 2)],
            &[
                ("MOCK_STREAM_UNTIL_CANCEL", NATIVE_QUOTA_NOTICE),
                ("MOCK_LOG", &log.display().to_string())
            ]
        ),
        agent_yaml(
            "b",
            &[("sonnet", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "excluded",
            &[("opus", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons([(CandidateId::new("b", "sonnet"), far_cordon())].into());
        let turn = prompt_text(
            &cx,
            &sid,
            "[router: candidate=a/sonnet, exclude=excluded/*]\ncontinue",
        );
        tokio::pin!(turn);
        tokio::select! {
            early = &mut turn => panic!("quota wait ended without availability: {early:?}"),
            _ = until("quota wait published", || shared.pause.is_held(&sid)) => {}
        }
        assert_eq!(
            paused_labels(&observed, &sid).last(),
            Some(&Some("usage cap".into()))
        );
        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(Default::default());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(20), turn)
                .await
                .expect("new availability resumes retained work")?
                .stop_reason,
            StopReason::EndTurn
        );
        assert_eq!(pinned(&shared, &sid), CandidateId::new("b", "sonnet"));
        let events = read_log(&log);
        assert_eq!(
            events
                .iter()
                .filter(|e| e["event"] == "prompt" && e["agent"] == "a")
                .count(),
            1
        );
        assert!(
            !events
                .iter()
                .any(|e| e["event"] == "prompt" && e["agent"] == "excluded")
        );
        assert!(!shared.pause.is_held(&sid));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn rate_limit_with_reset_time_cordons_agent_and_fails_over() {
    let state = temp_state_file("ratelimit");
    let log = temp_log("ratelimit");
    // fancy wins on quality but every prompt hits a token limit whose error
    // reports a reset one hour out (Claude Code's `...|<epoch>` format).
    let reset_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "cheap",
            &[("haiku", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "fancy",
            &[("opus", 3)],
            &[(
                "MOCK_FAIL_PROMPT_MSG",
                &format!("Claude AI usage limit reached|{reset_epoch}")
            )]
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        // Prompt: fancy is chosen, hits the limit, cheap answers.
        let resp = prompt_text(&cx, &sid, "first question").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("fancy/opus unavailable — token/usage limit"),
            "user told about the limit: {text}"
        );
        assert!(
            text.contains("model reports reset in ~"),
            "reset time surfaced: {text}"
        );
        assert!(text.contains("failing over"), "failover announced: {text}");
        assert!(
            text.contains("failover: auto → cheap/haiku"),
            "fallback choice disclosed: {text}"
        );
        assert!(
            text.contains("context from earlier turns does not transfer"),
            "context caveat shown: {text}"
        );
        assert!(
            text.contains("echo:haiku:first question"),
            "answer came: {text}"
        );

        // A NEW session must route straight to cheap: fancy is cordoned
        // until its reset time, and the user is told.
        let session2 = new_session(&cx).await?;
        let sid2 = session2.session_id.0.to_string();
        prompt_text(&cx, &sid2, "second question").await?;
        let text2 = agent_text(&observed, &sid2);
        assert!(
            text2.contains("auto → cheap/haiku"),
            "cordoned agent skipped at ranking: {text2}"
        );
        assert!(
            text2.contains("fancy is cordoned: token/usage limit"),
            "cordon disclosed on later sessions: {text2}"
        );
        Ok(())
    })
    .await;
}

/// Every seat is an account (`fancy@one`). A reference written without the
/// account (`fancy/opus`), as people and skills write it, names that seat.
#[tokio::test]
async fn a_reference_without_an_account_names_the_agents_account_seat() {
    let state = temp_state_file("seat-reference");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("fancy@one", &[("opus", 3)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=fancy/opus] which seat").await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("echo:opus:which seat"), "{text}");
        Ok(())
    })
    .await;
}

/// A session saved while its seat was still `fancy` resumes after that seat
/// became the account `fancy@one`, onto that account, not an unknown agent.
#[tokio::test]
async fn a_resumed_session_follows_its_seat_into_an_account() {
    let state = temp_state_file("seat-restore");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("fancy@one", &[("opus", 3)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=fancy@one/opus] first").await?;
        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;

        // The checkpoint as a router before the account rename wrote it.
        let mut persisted = shared.state.lock().unwrap().get(&sid).unwrap();
        let snapshot = persisted.session_config.as_mut().expect("checkpoint");
        snapshot["candidate"] = serde_json::json!("fancy/opus");
        snapshot["preferred_candidate"] = serde_json::json!("fancy/opus");
        shared
            .state
            .lock()
            .unwrap()
            .upsert_checked(sid.clone(), persisted)
            .unwrap();

        cx.send_request(
            agent_client_protocol::schema::v1::ResumeSessionRequest::new(
                sid.clone(),
                std::env::temp_dir(),
            ),
        )
        .block_task()
        .await?;
        let restored = shared
            .with_session(&sid, |s| {
                (
                    s.candidate_override.as_ref().map(ToString::to_string),
                    s.preferred_candidate.as_ref().map(ToString::to_string),
                )
            })
            .unwrap();
        assert_eq!(restored.0.as_deref(), Some("fancy@one/opus"));
        assert_eq!(restored.1.as_deref(), Some("fancy@one/opus"));
        prompt_text(&cx, &sid, "second").await?;
        let text = agent_text(&observed, &sid);
        assert_eq!(text.matches("static → fancy@one/opus").count(), 2, "{text}");
        Ok(())
    })
    .await;
}

/// A session saved on a family alias (`fable`, before catalog ids became exact
/// API ids) resumes on that family's current model instead of failing every
/// turn as an unrouteable static candidate.
#[tokio::test]
async fn a_resumed_session_on_a_retired_family_alias_runs_the_familys_model() {
    let state = temp_state_file("alias-restore");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml_models(
            "fancy@one",
            &["m-2", "m-1"],
            &[],
            "      - { id: m-2, family: m, version: 2, cost_rank: 1 }\n\
             \x20     - { id: m-1, family: m, version: 1, cost_rank: 1 }\n",
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=fancy@one/m-2] first").await?;
        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;

        // The checkpoint as a router that named the family `m` wrote it.
        let mut persisted = shared.state.lock().unwrap().get(&sid).unwrap();
        let snapshot = persisted.session_config.as_mut().expect("checkpoint");
        snapshot["candidate"] = serde_json::json!("fancy@one/m");
        snapshot["preferred_candidate"] = serde_json::json!("fancy@one/m");
        shared
            .state
            .lock()
            .unwrap()
            .upsert_checked(sid.clone(), persisted)
            .unwrap();

        cx.send_request(
            agent_client_protocol::schema::v1::ResumeSessionRequest::new(
                sid.clone(),
                std::env::temp_dir(),
            ),
        )
        .block_task()
        .await?;
        let restored = shared
            .with_session(&sid, |s| {
                (
                    s.candidate_override.as_ref().map(ToString::to_string),
                    s.preferred_candidate.as_ref().map(ToString::to_string),
                )
            })
            .unwrap();
        assert_eq!(restored.0.as_deref(), Some("fancy@one/m-2"));
        assert_eq!(restored.1.as_deref(), Some("fancy@one/m-2"));
        prompt_text(&cx, &sid, "second").await?;
        let text = agent_text(&observed, &sid);
        assert_eq!(text.matches("static → fancy@one/m-2").count(), 2, "{text}");
        Ok(())
    })
    .await;
}

/// A family shorthand (`m:`) with the family on two healthy accounts goes to
/// the first account, not whichever equal-scoring seat is listed last. With
/// the first account out of usage it goes to the second.
#[tokio::test]
async fn a_family_shorthand_takes_the_first_account_with_usage_left() {
    let state = temp_state_file("shorthand-first-seat");
    let model_lines = "      - { id: m-2, family: m, version: 2, cost_rank: 1 }\n";
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ncordon: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml_models("fancy@one", &["m-2"], &[], model_lines),
        agent_yaml_models("fancy@two", &["m-2"], &[], model_lines),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let first = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &first, "m: hello").await?;
        let text = agent_text(&observed, &first);
        assert!(text.contains("fancy@one/m-2"), "{text}");
        assert!(!text.contains("fancy@two/m-2"), "{text}");

        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(std::collections::HashMap::from([(
                CandidateId::new("fancy@one", "m-2"),
                kory_router::headroom::UsageCordon {
                    reason: "weekly limit".into(),
                    resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
                    resets_at_rfc3339: "2099-01-01T00:00:00+00:00".into(),
                    soft: false,
                },
            )]));
        let second = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &second, "m: hello").await?;
        let text = agent_text(&observed, &second);
        assert!(text.contains("fancy@two/m-2"), "{text}");
        assert!(!text.contains("fancy@one/m-2"), "{text}");
        Ok(())
    })
    .await;
}

/// Grok reports an exhausted seat as `402 Payment Required … usage balance
/// exhausted`. That classified as an ordinary error, so every turn routed back
/// to the exhausted seat and failed instead of failing over.
#[tokio::test]
async fn an_exhausted_grok_balance_cordons_the_seat_and_fails_over() {
    let state = temp_state_file("grok-balance");
    let log = temp_log("grok-balance");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "cheap",
            &[("haiku", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "fancy",
            &[("opus", 3)],
            &[(
                "MOCK_FAIL_PROMPT_MSG",
                "API error (status 402 Payment Required): Grok Build usage balance exhausted"
            )]
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "first question").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("failing over"), "failover announced: {text}");
        assert!(
            text.contains("echo:haiku:first question"),
            "the turn was answered: {text}"
        );
        let sid2 = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid2, "second question").await?;
        let text2 = agent_text(&observed, &sid2);
        assert!(
            text2.contains("fancy is cordoned: token/usage limit"),
            "the exhausted seat stays out of routing: {text2}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn outage_fails_over_and_respawn_allows_recovery() {
    let state = temp_state_file("outage");
    // fancy crashes on every prompt; respawn cooldown 0 lets each new pin
    // revive it (proving respawn works), then failover lands on cheap.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         failover: {{ respawn_cooldown_secs: 0 }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("fancy", &[("opus", 3)], &[("MOCK_EXIT_ON_PROMPT", "1")])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;

        // Session 1: fancy pins, crashes, failover to cheap.
        let s1 = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &s1, "one").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &s1);
        assert!(
            text.contains("fancy/opus unavailable — outage"),
            "got: {text}"
        );
        assert!(text.contains("failover: auto → cheap/haiku"), "got: {text}");
        assert!(text.contains("echo:haiku:one"), "got: {text}");

        // Session 2: the router revived fancy (respawn), pins it again,
        // it crashes again, and failover still lands on cheap. Pinning
        // fancy a second time is only possible because respawn worked.
        let s2 = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &s2, "two").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text2 = agent_text(&observed, &s2);
        assert!(
            text2.contains("auto → fancy/opus"),
            "fancy revived and re-pinned after respawn: {text2}"
        );
        assert!(text2.contains("echo:haiku:two"), "got: {text2}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn mid_session_rate_limit_fails_over_on_later_prompt() {
    // The pinned model works for the first turn, then hits its token limit
    // on the second: the RELAY path (not just the first-prompt pin path)
    // must cordon it and fail the session over.
    let state = temp_state_file("mid-limit");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml(
            "fancy",
            &[("opus", 3)],
            &[
                (
                    "MOCK_FAIL_PROMPT_MSG",
                    "rate limit reached, try again in 30 minutes"
                ),
                ("MOCK_FAIL_PROMPT_AFTER", "1"),
            ]
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();

        // Turn 1 works on fancy.
        let resp = prompt_text(&cx, &sid, "turn one").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &sid).contains("echo:opus:turn one"));

        // Turn 2 hits the limit mid-session and fails over to cheap.
        let resp = prompt_text(&cx, &sid, "turn two").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("fancy/opus unavailable — token/usage limit"),
            "mid-session limit disclosed: {text}"
        );
        assert!(
            text.contains("model reports reset in ~30m"),
            "parsed reset time shown: {text}"
        );
        assert!(
            text.contains("failover: auto → cheap/haiku"),
            "mid-session failover disclosed: {text}"
        );
        // The replacement is seeded with the recent records and the transcript
        // command for the rest, then the turn.
        let answer = text.rsplit("echo:haiku:").next().unwrap_or_default();
        assert!(
            answer.contains("transcript --state")
                && answer.contains(&sid)
                && answer.contains("user/user_prompt] turn one")
                && answer.contains("turn two"),
            "answer arrived without prior context: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn resume_of_oversized_history_provides_only_sqlite_lookup() {
    let state = temp_state_file("resume-character-overflow");
    let log = temp_log("resume-character-overflow");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nauto_upgrade: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "fancy",
            &[("opus", 3)],
            &[("MOCK_LOG", log.to_str().unwrap()),]
        ),
        agent_yaml(
            "cheap",
            &[("haiku", 1)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "turn one").await?;
        let output = "saved tool output ".repeat(90_000);
        shared.state.lock().unwrap().log(
            &sid,
            &kory_router::state::LogEntry {
                kind: "tool_call".into(),
                role: "agent".into(),
                summary: "completed inspection".into(),
                detail: Some(serde_json::json!({"output": output})),
                ..Default::default()
            },
        );
        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;
        cx.send_request(
            agent_client_protocol::schema::v1::ResumeSessionRequest::new(
                sid.clone(),
                std::env::temp_dir(),
            ),
        )
        .block_task()
        .await?;
        let response = prompt_text(&cx, &sid, "continue the work").await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        let prompts: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|event| event["event"] == "prompt")
            .collect();
        assert_eq!(prompts.len(), 2);
        let replacement = prompts.last().unwrap()["text"].as_str().unwrap();
        // Only the bounded digest of user and agent records is copied; the
        // 1.6 MB tool output stays behind the transcript command.
        assert!(
            replacement.len() < 24_000,
            "overflowing history was replayed: {}",
            replacement.len()
        );
        assert!(replacement.contains("user/user_prompt] turn one"));
        assert!(!replacement.contains("saved tool output"));
        assert!(replacement.contains(&sid) && replacement.contains("transcript --state"));
        assert!(replacement.contains("continue the work"));
        let stored = shared.state.lock().unwrap().log_for_all(&sid).unwrap();
        assert!(stored.iter().any(|entry| {
            entry
                .detail
                .as_ref()
                .and_then(|detail| detail.get("output"))
                .and_then(|value| value.as_str())
                == Some(output.as_str())
        }));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn context_overflow_fails_over_to_a_larger_window_with_sqlite_lookup() {
    // The dead-end this reproduces: a resumed session pinned on a small-window
    // model hits `Compacting failed: too_few_groups` then `Prompt is too long`.
    // Before ContextOverflow existed this classified as `Other`, which
    // suppresses failover outright — the turn just errored. It must now fail
    // over, and specifically toward the candidate with the ROOMIER window
    // (never the same-size one, which would hit the identical wall), seeding
    // the fresh session with a transcript so it isn't blind.
    let state = temp_state_file("ctx-overflow");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: opus, context_window: 50000, default_quality: 0.9 }\n\
         \x20 - { id: haiku, context_window: 1000000, default_quality: 0.1 }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "fancy",
            &[("opus", 3)],
            &[
                ("MOCK_FAIL_PROMPT_MSG", "Compacting failed: too_few_groups"),
                ("MOCK_FAIL_PROMPT_AFTER", "1"),
            ]
        ),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();

        // Turn 1 works on fancy (the higher-quality, smaller-window pick).
        let resp = prompt_text(&cx, &sid, "turn one").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &sid).contains("echo:opus:turn one"));

        // Turn 2 overflows fancy's window and must fail over to cheap — the
        // ONLY other candidate, and it happens to have the larger window, so
        // this also exercises the larger-context preference.
        let resp = prompt_text(&cx, &sid, "turn two").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("fancy/opus could not fit this turn in its context window"),
            "overflow disclosed with the right symptom, not generic \"unavailable\": {text}"
        );
        assert!(
            text.contains("context overflow"),
            "human-readable reason surfaced: {text}"
        );
        assert!(
            !text.contains("token/usage limit"),
            "must not be cordoned as a usage limit — the model is healthy: {text}"
        );
        assert!(
            text.contains("failover: auto → cheap/haiku"),
            "failed over to the larger-window candidate: {text}"
        );
        assert!(
            text.contains("providing a SQLite history lookup reference"),
            "fresh session told it isn't starting blind: {text}"
        );
        assert!(
            text.contains("prior conversation is available through SQLite lookup"),
            "the failover note reflects that context DID transfer here: {text}"
        );
        assert!(
            !text.contains("context from earlier turns does not"),
            "the generic cold-failover note must not contradict the handoff: {text}"
        );
        // The new pin answered, and what it received began with the handoff
        // block carrying the earlier turn — not a blind `turn two`.
        assert!(text.contains("echo:haiku:"), "answer arrived: {text}");
        assert!(
            text.contains(&sid) && text.contains("transcript --state"),
            "the earlier turn reached the new model: {text}"
        );

        // fancy must not be cordoned/quarantined by the overflow: a later
        // session should still be able to pin it fresh (no accumulated
        // transcript, so no reason to avoid it).
        let sid2 = new_session(&cx).await?.session_id.0.to_string();
        let resp2 = prompt_text(&cx, &sid2, "fresh session").await?;
        assert_eq!(resp2.stop_reason, StopReason::EndTurn);
        assert!(
            agent_text(&observed, &sid2).contains("auto → fancy/opus"),
            "fancy still routeable after an overflow (not cordoned): {}",
            agent_text(&observed, &sid2)
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn hot_failover_after_output_provides_history_lookup_and_continuation() {
    let state = temp_state_file("hot-failover");
    let log = temp_log("hot-failover");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "cheap",
            &[("haiku", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml("fancy", &[("opus", 3)], &[("MOCK_EXIT_AFTER_OUTPUT", "1")])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let response =
            prompt_text(&cx, &sid, "Complete the change once\nTOOL:exec:write-file").await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("partial output before crash"), "got: {text}");
        assert!(
            text.contains("failover: auto → cheap/haiku"),
            "hot failover disclosed: {text}"
        );
        let prompts: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "prompt")
            .collect();
        assert_eq!(
            prompts.len(),
            1,
            "replacement should receive one continuation"
        );
        let handoff = prompts[0]["text"].as_str().unwrap();
        assert!(
            handoff.contains("Hot failover:")
                && handoff.contains("Do not repeat completed actions")
                && handoff.contains(&sid)
                && handoff.contains("agent/agent_response (interrupted)] partial output before crash"),
            "successor receives the partial text marked interrupted and continuation instructions: {handoff}"
        );
        assert!(
            handoff.contains("transcript --state") && handoff.contains("write-file"),
            "tool evidence carried: {handoff}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn chained_hot_failover_preserves_completed_tools_across_a_silent_failure() {
    let state = temp_state_file("chained-hot-failover");
    let log = temp_log("chained-hot-failover");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nheadroom: {{quarantine_failures: 1}}\nrouters:\n  auto: {{cost_quality_tradeoff: 0}}\nagents:\n{}{}{}",
        state.display(),
        agent_yaml("a", &[("opus", 3)], &[("MOCK_EXIT_AFTER_TOOLS", "1")]),
        agent_yaml("b", &[("sonnet", 2)], &[("MOCK_EXIT_ON_PROMPT", "1")]),
        agent_yaml(
            "c",
            &[("haiku", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let response =
            prompt_text(&cx, &sid, "Complete the change once\nTOOL:exec:write-file").await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("failover: auto → b/sonnet") && text.contains("failover: auto → c/haiku"),
            "both failovers occurred: {text}"
        );
        let prompts: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|entry| entry["event"] == "prompt")
            .collect();
        assert_eq!(prompts.len(), 1);
        let handoff = prompts[0]["text"].as_str().unwrap();
        assert!(
            handoff.contains("Hot failover:")
                && handoff.contains("transcript --state")
                && handoff.contains("write-file"),
            "third model retains the original tool evidence: {handoff}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn downstream_death_between_turns_fails_over_with_prior_context() {
    let state = temp_state_file("idle-death");
    let log = temp_log("idle-death-peer");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nfailover: {{respawn_cooldown_secs: 3600}}\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("opus", 3)], &[]),
        agent_yaml(
            "b",
            &[("sonnet", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/opus]\nremember 4271").await?;
        // Simulate the shared adapter dying while the original session is idle.
        let key = shared
            .candidate_runtime(&CandidateId::new("a", "opus"))
            .unwrap()
            .process_key;
        // Inside its respawn cooldown, the pick cannot come back.
        shared
            .targets
            .lock()
            .unwrap()
            .get_mut(&key)
            .unwrap()
            .last_respawn = Some(std::time::Instant::now());
        shared.mark_target_dead(&key, "adapter exited while idle");

        let response = prompt_text(&cx, &sid, "second task").await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("failover: auto → b/sonnet"),
            "idle death disclosed: {text}"
        );
        let prompts: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "prompt")
            .collect();
        let handoff = prompts.last().unwrap()["text"].as_str().unwrap();
        assert!(
            handoff.contains("transcript --state")
                && handoff.contains(&sid)
                && handoff.contains("remember 4271")
                && handoff.contains("second task"),
            "replacement receives both turns: {handoff}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn outage_after_a_human_switch_respawns_the_pick_before_failing_over() {
    // The live failure: a human switched to Codex, its adapter died, and the
    // next attempt failed over to a model nobody chose instead of respawning.
    // A pick that cannot respawn still takes the ordinary failover.
    for (cooldown, revives) in [(0, true), (3600, false)] {
        let state = temp_state_file(&format!("switch-outage-{cooldown}"));
        let yaml = format!(
            "state_file: {}\ndelegation: {{ enabled: false }}\n\
             auto_upgrade: {{ enabled: false }}\n\
             failover: {{ respawn_cooldown_secs: {cooldown} }}\nagents:\n{}{}",
            state.display(),
            agent_yaml("a", &[("m1", 1)], &[]),
            agent_yaml("b", &[("m2", 2)], &[]),
        );
        run_test_shared(yaml, async |cx, observed, shared| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await?;
            prompt_text(&cx, &sid, "[router: switch=b/m2]\ncontinue").await?;
            let b = CandidateId::parse("b/m2").unwrap();
            let key = shared.candidate_runtime(&b).unwrap().process_key;
            if !revives {
                shared
                    .targets
                    .lock()
                    .unwrap()
                    .get_mut(&key)
                    .unwrap()
                    .last_respawn = Some(std::time::Instant::now());
            }
            shared.mark_target_dead(&key, "adapter exited while idle");
            let before = agent_text(&observed, &sid).len();

            let result = prompt_text(&cx, &sid, "next task").await;
            let text = agent_text(&observed, &sid)[before..].to_string();
            assert_eq!(result?.stop_reason, StopReason::EndTurn);
            if revives {
                assert!(text.contains("echo:m2:"), "respawned b/m2: {text}");
                // The resume digest quotes a/m1's earlier replies inside the
                // echoed prompt; a reply from a/m1 itself starts its own line.
                assert!(
                    !text.lines().any(|line| line.starts_with("echo:m1:")),
                    "never routed to a/m1: {text}"
                );
            } else {
                assert!(
                    text.contains("failover:"),
                    "ordinary failover disclosed: {text}"
                );
            }
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn repeat_outage_on_a_human_pick_fails_over_to_another_model() {
    // The live failure: a human-picked Codex model hit transport 503s three
    // times in one long prompt. Every outage re-pinned the same pick, so the
    // turn never left the failing model and ended at the attempt limit. One
    // same-model recovery is enough; the repeat takes the ordinary failover.
    let state = temp_state_file("pick-repeat-outage");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         failover: {{ respawn_cooldown_secs: 0, max_attempts: 3 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 2)],
            &[("MOCK_FAIL_PROMPT_MSG", "503 Service Unavailable")]
        ),
        agent_yaml("b", &[("m2", 1)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let result = prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await;
        let text = agent_text(&observed, &sid);
        assert_eq!(result?.stop_reason, StopReason::EndTurn, "{text}");
        assert!(text.contains("echo:m2:"), "replacement answered: {text}");
        assert!(
            !text.contains("failover attempt limit reached"),
            "never stuck on the failing pick: {text}"
        );
        Ok(())
    })
    .await;
}

/// Every typed notice a session received on its `agent_message_chunk`s.
fn notices_for(observed: &ObservedHandle, session_id: &str) -> Vec<serde_json::Value> {
    observed
        .lock()
        .unwrap()
        .updates
        .iter()
        .filter(|n| n.session_id.0.as_ref() == session_id)
        .filter(|n| matches!(n.update, SessionUpdate::AgentMessageChunk(_)))
        .filter_map(|n| n.meta.as_ref()?.get("router_acp")?.get("notices").cloned())
        .flat_map(|v| v.as_array().cloned().unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn provider_outage_cordons_the_model_on_every_account_and_crosses_families() {
    // During an outage the same model on another account is down too. The
    // failover must leave the model, even for a human pick, and say why.
    let state = temp_state_file("outage-every-account");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}    lineage: x\n{}    lineage: x\n{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 3)],
            &[("MOCK_FAIL_PROMPT_MSG", "503 Service Unavailable")]
        ),
        agent_yaml("a2", &[("m1", 3)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let result = prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await;
        let text = agent_text(&observed, &sid);
        assert_eq!(result?.stop_reason, StopReason::EndTurn, "{text}");
        assert!(text.contains("echo:m2:"), "another family answered: {text}");
        assert!(
            !text.contains("echo:m1:"),
            "never the same model on another account: {text}"
        );
        assert!(
            text.contains("kory · m1 outage: switching to m2"),
            "labeled failover line: {text}"
        );
        let notices = notices_for(&observed, &sid);
        let failover = notices
            .iter()
            .find(|n| n["kind"] == "failover")
            .unwrap_or_else(|| panic!("typed failover notice: {notices:?}"));
        assert_eq!(failover["reason"], "outage");
        assert_eq!(failover["cordon"], "hard");
        assert_eq!(failover["from"], "a/m1");
        assert_eq!(failover["to"], "b/m2");
        assert!(failover["detail"].as_str().unwrap().contains("unavailable"));
        assert!(
            shared
                .headroom
                .lock()
                .unwrap()
                .model_outage("x", "m1")
                .is_some()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn with_no_fallback_the_prompt_waits_out_the_outage_and_retries() {
    // Nothing else can serve: keep the prompt open, show the wait, retry the
    // old model when its cordon ends. A reload replays the same notices.
    let state = temp_state_file("outage-wait");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         failover: {{ outage_cordon_secs: 1 }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[
                ("MOCK_FAIL_PROMPT_MSG", "503 Service Unavailable"),
                ("MOCK_FAIL_PROMPT_TIMES", "1"),
                ("MOCK_SUPPORTS_LIFECYCLE", "1"),
            ]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let result = prompt_text(&cx, &sid, "start").await;
        let text = agent_text(&observed, &sid);
        assert_eq!(result?.stop_reason, StopReason::EndTurn, "{text}");
        assert!(
            text.contains("m1 outage: no other model can serve; retrying m1 in"),
            "the wait is announced: {text}"
        );
        assert!(text.contains("m1 outage: retrying m1 now"), "{text}");
        assert!(text.contains("echo:m1:"), "the old model answered: {text}");
        let notices = notices_for(&observed, &sid);
        let wait = notices
            .iter()
            .find(|n| n["kind"] == "retry_wait")
            .unwrap_or_else(|| panic!("typed wait notice: {notices:?}"));
        assert!(wait["retry_at"].as_str().is_some_and(|at| at.contains('T')));

        observed.lock().unwrap().updates.clear();
        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;
        cx.send_request(agent_client_protocol::schema::v1::LoadSessionRequest::new(
            sid.clone(),
            std::env::temp_dir(),
        ))
        .block_task()
        .await?;
        let replay = agent_text(&observed, &sid);
        assert!(
            replay.contains("no other model can serve") && replay.contains("retrying m1 now"),
            "session/load replays the notices: {replay}"
        );
        assert!(
            notices_for(&observed, &sid)
                .iter()
                .any(|n| n["kind"] == "retry_wait"),
            "replayed with their typed copy"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn quota_wait_resumes_when_another_seat_becomes_available() {
    for exclude_alternative in [false, true] {
        let state = temp_state_file("quota-wait-alternative");
        let failure = if exclude_alternative {
            "usage limit"
        } else {
            "usage limit; retry-after: 60"
        };
        let yaml = format!(
            "state_file: {}\ndelegation: {{ enabled: false }}\nheadroom: {{ cordon_default_secs: 4 }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}{}",
            state.display(),
            agent_yaml(
                "a",
                &[("sonnet", 1)],
                &[
                    ("MOCK_FAIL_PROMPT_MSG", failure),
                    ("MOCK_FAIL_PROMPT_TIMES", "1")
                ]
            ),
            agent_yaml("b", &[("sonnet", 2)], &[]),
        );
        run_test_shared(yaml, async |cx, observed, shared| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            if exclude_alternative {
                shared.with_session(&sid, |session| session.excluded.push("b/*".into()));
            }
            shared.headroom.lock().unwrap().set_usage_cordons(
                [(
                    CandidateId::new("b", "sonnet"),
                    kory_router::headroom::UsageCordon {
                        reason: "weekly reset pending".into(),
                        resets_at: std::time::SystemTime::now() + Duration::from_secs(2),
                        resets_at_rfc3339: String::new(),
                        soft: false,
                    },
                )]
                .into_iter()
                .collect(),
            );
            let result = tokio::time::timeout(
                Duration::from_secs(6),
                prompt_text(
                    &cx,
                    &sid,
                    "[router: candidate=a/sonnet]\nresume existing task",
                ),
            )
            .await
            .expect("retry routing when a seat returns without bypassing exclusions")?;
            assert_eq!(result.stop_reason, StopReason::EndTurn);
            assert_eq!(
                shared.with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.clone()),
                Some(CandidateId::new(
                    if exclude_alternative { "a" } else { "b" },
                    "sonnet"
                ))
            );
            let text = agent_text(&observed, &sid);
            assert!(text.contains("no other model can serve"), "{text}");
            assert!(text.contains("echo:sonnet:"), "{text}");
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn reserve_cordon_interrupts_the_active_parent_turn() {
    let state = temp_state_file("soft-cordon");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\ncordon: {{enabled: false}}\n\
         auto_upgrade: {{ enabled: false }}\nrouters:\n  auto: {{cost_quality_tradeoff: 0}}\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("opus", 3)], &[]),
        agent_yaml("b", &[("sonnet", 2)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let prompt = prompt_text(&cx, &sid, "start\nTOOL:edit\nSLEEP:1500");
        let cordon = async {
            for _ in 0..300 {
                if observed
                    .lock()
                    .unwrap()
                    .updates
                    .iter()
                    .any(|n| matches!(&n.update, SessionUpdate::ToolCall(_)))
                {
                    shared.headroom.lock().unwrap().set_usage_cordons(
                        [(
                            CandidateId::new("a", "opus"),
                            kory_router::headroom::UsageCordon {
                                reason: "Weekly usage limit reached (10% capacity reserved)".into(),
                                resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
                                resets_at_rfc3339: "2099-01-01T00:00:00Z".into(),
                                soft: true,
                            },
                        )]
                        .into_iter()
                        .collect(),
                    );
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("tool activity was never observed");
        };
        let (response, ()) = tokio::join!(prompt, cordon);
        assert_eq!(response?.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("kory · Reserve reached: switching to sonnet"),
            "labeled reserve switch: {text}"
        );
        assert_eq!(
            shared.with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.clone()),
            Some(CandidateId::new("b", "sonnet"))
        );
        let notices = notices_for(&observed, &sid);
        let switch = notices
            .iter()
            .find(|n| n["kind"] == "failover")
            .unwrap_or_else(|| panic!("typed switch notice: {notices:?}"));
        assert_eq!(switch["cordon"], "soft");
        assert_eq!(switch["handoff"], "lookup");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn reserve_cordon_hot_migrates_new_and_kept_open_delegates() {
    use kory_router::delegate_mcp::{
        DelegateCloseArgs, DelegateFollowupArgs, DelegateTaskArgs, run_delegate_close,
        run_delegate_followup, run_delegate_task,
    };
    let state = temp_state_file("delegate-hot-reserve");
    let old_log = temp_log("delegate-hot-old");
    let peer_log = temp_log("delegate-hot-peer");
    let yaml = format!(
        "state_file: {}\ncordon: {{enabled: false}}\nauto_upgrade: {{enabled: false}}\n\
         delegation: {{enabled: true, max_concurrent: 2}}\nagents:\n{}{}{}",
        state.display(),
        agent_yaml("parent", &[("opus", 4)], &[]),
        agent_yaml(
            "a",
            &[("haiku", 1)],
            &[("MOCK_LOG", &old_log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("haiku", 1)],
            &[("MOCK_LOG", &peer_log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=parent/opus]\nprepare").await?;
        let args = |task: &str| {
            serde_json::from_value::<DelegateTaskArgs>(serde_json::json!({
                "task": task, "keep_open": true, "hints": {"candidate": "a/haiku"}
            }))
            .unwrap()
        };
        run_delegate_task(&shared, &sid, args("first completed assignment"))
            .await
            .unwrap();
        let kept_id = shared
            .live_delegates
            .lock()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        let kept_sub = shared.live_delegates.lock().unwrap()[&kept_id]
            .sub_sid
            .clone();
        run_delegate_task(&shared, &sid, args("idle assignment"))
            .await
            .unwrap();
        let idle_id = shared
            .live_delegates
            .lock()
            .unwrap()
            .keys()
            .find(|id| **id != kept_id)
            .unwrap()
            .clone();
        let fresh = run_delegate_task(&shared, &sid, args("new assignment\nTOOL:edit\nSLEEP:1500"));
        let followup = run_delegate_followup(
            &shared,
            &sid,
            DelegateFollowupArgs {
                delegate_id: kept_id.clone(),
                message: "followup assignment\nTOOL:edit\nSLEEP:1500".into(),
                ..Default::default()
            },
        );
        let cordon = async {
            for _ in 0..300 {
                if read_log(&old_log)
                    .iter()
                    .filter(|e| e["event"] == "prompt")
                    .count()
                    == 4
                {
                    shared.headroom.lock().unwrap().set_usage_cordons(
                        [(
                            CandidateId::new("a", "haiku"),
                            kory_router::headroom::UsageCordon {
                                reason: "Weekly usage limit reached (10% capacity reserved)".into(),
                                resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
                                resets_at_rfc3339: "2099-01-01T00:00:00Z".into(),
                                soft: true,
                            },
                        )]
                        .into_iter()
                        .collect(),
                    );
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("both delegate turns must be active before the reserve breach");
        };
        let (fresh, followup, ()) = tokio::join!(fresh, followup, cordon);
        assert!(fresh.unwrap().contains("b/haiku"));
        assert!(followup.unwrap().contains("b/haiku"));
        {
            let live = shared.live_delegates.lock().unwrap();
            assert_eq!(live.len(), 3);
            assert!(
                live.iter()
                    .filter(|(id, _)| **id != idle_id)
                    .all(|(_, d)| d.candidate.agent == "b")
            );
            assert_ne!(
                live[&kept_id].sub_sid, kept_sub,
                "stable public delegate id, fresh downstream"
            );
        }
        let prompts: Vec<_> = read_log(&peer_log)
            .into_iter()
            .filter(|e| e["event"] == "prompt")
            .collect();
        assert_eq!(prompts.len(), 2);
        for prompt in &prompts {
            let text = prompt["text"].as_str().unwrap();
            assert!(
                text.contains("Hot failover:") && text.contains("transcript --state"),
                "{text}"
            );
            assert!(text.contains("Do not repeat completed actions"), "{text}");
        }
        // An idle delegate migrates before sending its next request, retaining
        // its public id. No task or summary is sent to the reserved account.
        run_delegate_followup(
            &shared,
            &sid,
            DelegateFollowupArgs {
                delegate_id: idle_id.clone(),
                message: "continue idle assignment".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            shared.live_delegates.lock().unwrap()[&idle_id]
                .candidate
                .agent,
            "b"
        );
        assert_eq!(
            read_log(&old_log)
                .iter()
                .filter(|e| e["event"] == "prompt")
                .count(),
            4
        );

        // Cancellation wins over a simultaneous capacity signal.
        let followup = run_delegate_followup(
            &shared,
            &sid,
            DelegateFollowupArgs {
                delegate_id: kept_id.clone(),
                message: "cancel this turn\nSLEEP:1500".into(),
                ..Default::default()
            },
        );
        let cancel = async {
            wait_for_mock_prompt(&peer_log, "cancel this turn").await;
            shared.with_session(&sid, |s| s.cancelled = true);
            shared.headroom.lock().unwrap().cordon(
                "b",
                Some(Duration::from_secs(60)),
                "capacity reached",
            );
        };
        let (result, ()) = tokio::join!(followup, cancel);
        assert!(result.unwrap_err().contains("cancelled"));
        assert_eq!(
            read_log(&peer_log)
                .iter()
                .filter(|e| e["event"] == "prompt")
                .count(),
            4
        );
        let ids: Vec<_> = shared
            .live_delegates
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        for delegate_id in ids {
            run_delegate_close(&shared, &sid, DelegateCloseArgs { delegate_id }).unwrap();
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn delegate_choice_is_disclosed_to_the_user() {
    let state = temp_state_file("delegate-why");
    let log = temp_log("delegate-why");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test(delegation_yaml(&state, &log, 3), async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "big work\nDELEGATE:tweak the css").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("kory · delegate_task → cheap/haiku"),
            "delegate routing disclosed: {text}"
        );
        assert!(
            text.contains("tweak the css"),
            "delegated task summarized: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn routing_scales_with_task_complexity_and_prefers_claude() {
    // Replicates the real-world regression: a hello-world session and an
    // hour-long PR/ticket investigation must NOT both land on a mini-class
    // model. Config mirrors the recommended goose setup: claude preferred
    // (+0.05), quality-leaning tradeoff 3, complexity scaling on (default).
    let state = temp_state_file("scaling");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 3 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "claude",
            &[
                ("haiku", 1),
                ("sonnet", 2),
                ("opus", 4),
                ("claude-fable-5", 5)
            ],
            &[]
        )
        .replace(
            "    model_selection:",
            "    preference: 0.05\n    model_selection:"
        ),
        agent_yaml("codex", &[("gpt-5.4-mini", 1), ("gpt-5.5", 3)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;

        // Session 1: trivial prompt -> the minimal claude model, not codex.
        let s1 = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &s1, "hello world").await?;
        let text1 = agent_text(&observed, &s1);
        assert!(
            text1.contains("auto → claude/haiku"),
            "trivial prompt does not spend unused frontier capability: {text1}"
        );

        // Session 2: cross-system investigation -> a frontier claude model.
        let s2 = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &s2,
            "Analyze the pull request and the linear ticket, then leave a comment on the \
             ticket with the status of the current work and the remaining work",
        )
        .await?;
        let text2 = agent_text(&observed, &s2);
        assert!(
            text2.contains("auto → claude/claude-fable-5") || text2.contains("auto → claude/opus"),
            "complex investigation routes to a frontier model: {text2}"
        );
        assert!(
            !text2.contains("mini"),
            "mini-class models must not win complex work: {text2}"
        );
        assert!(
            text2.contains("complexity-scaled"),
            "disclosure explains the tradeoff scaling: {text2}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn manager_rejection_is_not_spawned_and_auto_routes_live_peer() {
    let state = temp_state_file("auth-preflight");
    let claude_log = temp_log("auth-preflight-claude");
    let grok_log = temp_log("auth-preflight-grok");
    let credential = claude_credential_fixture(Some("Rejected"));
    let preclass = r#"{"routing":{"task_class":"Ops","complexity":0.08,"confidence":0.95,"reason":"trivial ops"}}"#;
    let claude = agent_yaml(
        "claude",
        &[("haiku", 1), ("sonnet", 2), ("opus", 4)],
        &[("MOCK_LOG", &claude_log.display().to_string()),
          ("CLAUDE_CONFIG_DIR", &credential.path().display().to_string())],
    )
    .replace(
        "    model_selection:",
        "    auth_probe:\n      command: /bin/sh\n      args: [\"-c\", \"echo Claude is not signed in >&2; exit 1\"]\n    model_selection:",
    );
    let grok = agent_yaml(
        "grok",
        &[("grok-4.5", 5)],
        &[
            ("MOCK_LOG", &grok_log.display().to_string()),
            ("MOCK_PRECLASS_JSON", preclass),
        ],
    );
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\npre_classifier: {{ enabled: true }}\nagents:\n{}{}",
        state.display(),
        claude,
        grok,
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        assert!(
            read_log(&claude_log).is_empty(),
            "definitely logged-out Claude must not be spawned"
        );

        let session = new_session(&cx).await?;
        let options = serde_json::to_value(&session.config_options).unwrap();
        let text = options.to_string();
        for model in ["claude/haiku", "claude/sonnet", "claude/opus"] {
            let pos = text
                .find(model)
                .unwrap_or_else(|| panic!("missing {model}: {text}"));
            let tail = &text[pos..text.len().min(pos + 500)];
            assert!(tail.contains("\"available\":false"), "{model}: {tail}");
            assert!(tail.contains("definitively rejected"), "{model}: {tail}");
            assert!(
                !tail.contains("resets_at"),
                "auth has no reset timestamp: {tail}"
            );
        }

        let sid = session.session_id.0.to_string();
        prompt_text(&cx, &sid, "What tickets are assigned to me?").await?;
        let routed = agent_text(&observed, &sid);
        assert!(routed.contains("auto → grok/grok-4.5"), "{routed}");
        assert!(
            read_log(&claude_log).is_empty(),
            "pre-class and primary routing must both skip Claude"
        );
        let grok_events = read_log(&grok_log);
        assert!(
            grok_events.iter().any(|e| e["event"] == "prompt"),
            "Grok handled classifier and primary prompt: {grok_events:?}"
        );
        Ok(())
    })
    .await;
}

// Observed: with no Grok credential, the startup probe's managed
// `authenticate` became an interactive sign-in that never answered, and
// router initialize hung for every provider (Claude `/login` included).
// An account never signed in is now not started at all until `/login`.
#[tokio::test]
async fn never_signed_in_grok_is_not_started() {
    let state = temp_state_file("grok-unsigned");
    let grok_log = temp_log("grok-unsigned");
    let grok_home = tempfile::tempdir().unwrap();
    let yaml = format!(
        "state_file: {}\nprobe_timeout_ms: 2000\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[]),
        agent_yaml(
            "grok",
            &[("grok-4.5", 5)],
            &[
                ("MOCK_LOG", &grok_log.display().to_string()),
                ("MOCK_AUTH_REQUIRED", "1"),
                ("MOCK_AUTH_HANG", "1"),
                ("GROK_HOME", &grok_home.path().display().to_string()),
                // This fixture asserts no credential exists, including keys
                // inherited from the developer/CI environment. Do not read them.
                ("ANTHROPIC_API_KEY", ""),
                ("ANTHROPIC_AUTH_TOKEN", ""),
                ("CLAUDE_CODE_OAUTH_TOKEN", ""),
                ("OPENAI_API_KEY", ""),
                ("XAI_API_KEY", ""),
                ("KIMI_API_KEY", ""),
            ],
        ),
    );
    run_test(yaml, async |cx, observed| {
        tokio::time::timeout(std::time::Duration::from_secs(10), init(&cx))
            .await
            .expect("initialize completes without a Grok credential")?;
        assert!(
            read_log(&grok_log).is_empty(),
            "a never-signed-in Grok account is not started before /login"
        );
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "hello").await?;
        assert!(agent_text(&observed, &sid).contains("echo:m1:hello"));
        assert!(read_log(&grok_log).is_empty(), "routing leaves it down too");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn saved_grok_credential_still_authenticates_at_startup() {
    let state = temp_state_file("grok-saved");
    let grok_log = temp_log("grok-saved");
    let grok_home = tempfile::tempdir().unwrap();
    std::fs::write(
        grok_home.path().join("auth.json"),
        serde_json::json!({"https://auth.x.ai::fixture": {"key": "synthetic-key",
            "create_time": "2026-10-01T00:00:00Z"}})
        .to_string(),
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "grok",
            &[("grok-4.5", 5)],
            &[
                ("MOCK_LOG", &grok_log.display().to_string()),
                ("MOCK_AUTH_REQUIRED", "1"),
                ("GROK_HOME", &grok_home.path().display().to_string()),
            ],
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        assert!(
            read_log(&grok_log)
                .iter()
                .any(|e| e["event"] == "authenticate"),
            "saved Grok credential authenticates automatically"
        );
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "hello").await?;
        assert!(agent_text(&observed, &sid).contains("echo:grok-4.5:hello"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn silent_grok_authenticate_is_bounded() {
    let state = temp_state_file("grok-silent");
    let grok_log = temp_log("grok-silent");
    let grok_home = tempfile::tempdir().unwrap();
    std::fs::write(
        grok_home.path().join("auth.json"),
        serde_json::json!({"https://auth.x.ai::fixture": {"key": "synthetic-key",
            "create_time": "2026-10-01T00:00:00Z"}})
        .to_string(),
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nprobe_timeout_ms: 2000\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[]),
        agent_yaml(
            "grok",
            &[("grok-4.5", 5)],
            &[
                ("MOCK_LOG", &grok_log.display().to_string()),
                ("MOCK_AUTH_REQUIRED", "1"),
                ("MOCK_AUTH_HANG", "1"),
                ("GROK_HOME", &grok_home.path().display().to_string()),
            ],
        ),
    );
    run_test(yaml, async |cx, _observed| {
        tokio::time::timeout(std::time::Duration::from_secs(10), init(&cx))
            .await
            .expect("a silent managed authenticate cannot block initialize")?;
        assert!(
            read_log(&grok_log)
                .iter()
                .any(|e| e["event"] == "authenticate"),
            "the saved credential was offered"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn static_pin_to_unauthenticated_agent_reports_auth_required_with_live_peer() {
    let state = temp_state_file("auth-static-pin");
    let claude_log = temp_log("auth-static-pin-claude");
    let codex_log = temp_log("auth-static-pin-codex");
    let credential = claude_credential_fixture(Some("Rejected"));
    let claude = agent_yaml(
        "claude",
        &[("fable", 5)],
        &[("MOCK_LOG", &claude_log.display().to_string()),
          ("CLAUDE_CONFIG_DIR", &credential.path().display().to_string())],
    )
    .replace(
        "    model_selection:",
        "    auth_probe:\n      command: /bin/sh\n      args: [\"-c\", \"echo Claude is not signed in >&2; exit 1\"]\n    model_selection:",
    );
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        claude,
        agent_yaml(
            "codex",
            &[("gpt", 2)],
            &[("MOCK_LOG", &codex_log.display().to_string())],
        ),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.candidate".to_string(),
            SessionConfigOptionValue::value_id("claude/fable"),
        ))
        .block_task()
        .await?;
        let err = prompt_text(&cx, &sid, "use fable").await.unwrap_err();
        assert_eq!(err.code, AcpError::auth_required().code, "got: {err}");
        let text = format!("{err}");
        assert!(text.contains("claude/fable"), "candidate named: {text}");
        assert!(
            text.contains("sign in to `claude`"),
            "heal path named: {text}"
        );
        assert!(
            read_log(&claude_log).is_empty(),
            "definitely logged-out Claude must not be spawned"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn authenticated_agent_remains_eligible_for_preclass_and_ops_pin() {
    let state = temp_state_file("auth-preflight-ok");
    let claude_log = temp_log("auth-preflight-ok-claude");
    let grok_log = temp_log("auth-preflight-ok-grok");
    let preclass = r#"{"routing":{"task_class":"Ops","complexity":0.08,"confidence":0.95,"reason":"trivial ops"}}"#;
    let claude = agent_yaml(
        "claude",
        &[("haiku", 1), ("sonnet", 2)],
        &[
            ("MOCK_LOG", &claude_log.display().to_string()),
            ("MOCK_PRECLASS_JSON", preclass),
        ],
    )
    .replace(
        "    model_selection:",
        "    auth_probe:\n      command: /bin/true\n    model_selection:",
    );
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\npre_classifier: {{ enabled: true }}\nagents:\n{}{}",
        state.display(),
        claude,
        agent_yaml(
            "grok",
            &[("grok-4.5", 5)],
            &[("MOCK_LOG", &grok_log.display().to_string())],
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "List my tickets").await?;
        let routed = agent_text(&observed, &sid);
        assert!(routed.contains("auto → claude/haiku"), "{routed}");
        assert!(
            read_log(&claude_log)
                .iter()
                .filter(|e| e["event"] == "prompt")
                .count()
                >= 2,
            "Claude handled preclass and primary prompt"
        );
        assert!(
            !read_log(&grok_log).iter().any(|e| e["event"] == "prompt"),
            "preferred authenticated Claude prevents Grok widening"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn session_auth_error_without_failed_repair_does_not_cordon() {
    let state = temp_state_file("auth-reactive");
    let claude_log = temp_log("auth-reactive-claude");
    let grok_log = temp_log("auth-reactive-grok");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "claude",
            &[("haiku", 1), ("sonnet", 2)],
            &[
                ("MOCK_LOG", &claude_log.display().to_string()),
                ("MOCK_FAIL_PROMPT_MSG", "Authentication required"),
                ("MOCK_FAIL_PROMPT_TIMES", "1"),
            ],
        ),
        agent_yaml(
            "grok",
            &[("grok-4.5", 5)],
            &[("MOCK_LOG", &grok_log.display().to_string())],
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let first = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &first, "First Ops prompt").await?;
        assert!(
            agent_text(&observed, &first).contains("echo:sonnet:"),
            "an unconfirmed session error may try another model on the same account"
        );
        let claude_prompts = read_log(&claude_log)
            .iter()
            .filter(|e| e["event"] == "prompt")
            .count();

        let second_session = new_session(&cx).await?;
        let opts = serde_json::to_string(&second_session.config_options).unwrap();
        assert!(
            opts.contains("claude/haiku") && !opts.contains("definitively rejected"),
            "an unknown repair must not create a logout indication: {opts}"
        );
        assert!(shared.auth_rejection("claude").is_none());
        assert!(
            shared
                .headroom
                .lock()
                .unwrap()
                .cordon_active("claude")
                .is_none()
        );
        let second = second_session.session_id.0.to_string();
        prompt_text(&cx, &second, "Second Ops prompt").await?;
        assert!(
            agent_text(&observed, &second).contains("auto → claude/haiku"),
            "the next session can still use the account"
        );
        assert_eq!(
            read_log(&claude_log)
                .iter()
                .filter(|e| e["event"] == "prompt")
                .count(),
            claude_prompts + 1,
            "next decision never probes another Claude model"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn state_db_records_routing_diagnostics_title_and_tokens() {
    let state = temp_state_file("diagnostics");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1), ("m2", 2)], &[])
    );
    let state_path = state.clone();
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "Fix the login bug on the settings page and add a regression test",
        )
        .await?;

        {
            let db = open_state(&state_path);
            let entry = db.get(&sid).expect("session row");
            assert_eq!(entry.agent, "mock");
            assert_eq!(entry.kind, "primary");
            assert_eq!(
                entry.title.as_deref(),
                Some("Fix the login bug on the settings page and add a regression test")
            );
            let routing = entry.routing.expect("routing recorded");
            assert_eq!(routing["strategy"], "auto");
            assert_eq!(routing["candidate"], "mock/m1");
            assert!(routing["reason"].as_str().unwrap().contains("utility"));
            assert!(routing["weights"]["quality_weight"].is_number());
            assert_eq!(routing["class"], "BugFix");
            assert!(entry.created_at.is_some() && entry.updated_at.is_some());
            // Token accounting: a user_prompt and an agent_response were logged
            // and the session counters were incremented.
            assert!(
                entry.tokens_total > 0,
                "tokens accrued: {}",
                entry.tokens_total
            );
            let log = db.log_for(&sid, 10);
            assert!(
                log.iter()
                    .any(|e| e.kind == "user_prompt" && e.role == "user")
            );
            assert!(
                log.iter()
                    .any(|e| e.kind == "agent_response" && e.role == "agent")
            );
        }

        // A downstream session_info_update replaces the placeholder title.
        prompt_text(&cx, &sid, "TITLE:Login Bug Investigation").await?;
        let db = open_state(&state_path);
        assert_eq!(
            db.get(&sid).unwrap().title.as_deref(),
            Some("Login Bug Investigation")
        );
        // The client title names the pinned model, and every turn publishes
        // busy at its start and idle at its end for the host's title bar.
        let infos: Vec<(Option<String>, Option<bool>)> = observed
            .lock()
            .unwrap()
            .updates
            .iter()
            .filter_map(|notification| match &notification.update {
                SessionUpdate::SessionInfoUpdate(update) => Some((
                    update.title.value().cloned(),
                    update
                        .meta
                        .as_ref()
                        .and_then(|meta| meta.get("routerAcp"))
                        .and_then(|router| router.get("busy"))
                        .and_then(|busy| busy.as_bool()),
                )),
                _ => None,
            })
            .collect();
        assert!(
            infos
                .iter()
                .all(|(title, _)| title.as_deref().is_some_and(|t| t.ends_with(" [m1]"))),
            "{infos:?}"
        );
        assert!(
            infos.iter().any(|(_, busy)| *busy == Some(true)),
            "{infos:?}"
        );
        assert_eq!(
            infos.last().and_then(|(_, busy)| *busy),
            Some(false),
            "{infos:?}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn state_db_prunes_by_history_window() {
    // history: 1s → after a session goes idle past 1s, a later prune drops it.
    let state = temp_state_file("history");
    let yaml = format!(
        "state_file: {}\nhistory: 1s\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    let state_path = state.clone();
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "keep me briefly").await?;
        assert!(open_state(&state_path).get(&sid).is_some());
        Ok(())
    })
    .await;
    // Reopen with the same 1s window after idling; the maintenance prune
    // (opening no longer prunes) removes it. Sleep well past the window — updated_at has second granularity, so a
    // margin under ~2s can round to "not yet expired".
    tokio::time::sleep(Duration::from_secs(3)).await;
    let db = kory_router::state::StateStore::load(
        &state,
        kory_router::state::Retention {
            max_age: std::time::Duration::from_secs(1),
        },
    );
    assert_eq!(db.all().len(), 1, "opening the state DB never prunes");
    assert_eq!(db.prune(), 1);
    assert_eq!(db.all().len(), 0, "history window pruned the idle session");
}

#[tokio::test]
async fn title_generation_does_not_hijack_the_pin() {
    // goose sends a "Generate a short title" meta-prompt first; it must NOT
    // pin the session (which would ignore the real prompt's directive).
    let state = temp_state_file("titlepin");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1), ("m2", 2)], &[])
    );
    let state_path = state.clone();
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();

        // Title-gen meta prompt (no directive) — served but does not pin.
        prompt_text(
            &cx,
            &sid,
            "---BEGIN USER MESSAGES--- do stuff ---END USER MESSAGES---               Generate a short title for the above messages.",
        )
        .await?;
        let unpinned = open_state(&state_path).get(&sid).expect("session/new persists its router id");
        assert!(unpinned.agent.is_empty() && unpinned.downstream_session_id.is_empty());

        // Real prompt WITH a directive now pins per the directive, not the
        // default the title-gen would have caused.
        let resp = prompt_text(&cx, &sid, "[router: candidate=mock/m2]\nthe real task").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("static → mock/m2"), "directive won the pin: {text}");
        assert!(text.contains("echo:m2:the real task"), "ran on m2: {text}");
        assert_eq!(open_state(&state_path).get(&sid).unwrap().model, "m2");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn delegate_subagent_gets_linked_state_row() {
    let state = temp_state_file("delegtree");
    let log = temp_log("delegtree");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let state_path = state.clone();
    // The delegate streams a mode update the moment its mode is set, before
    // the router has finished setting it up (codex does exactly this), and a
    // start hook that takes a while leaves the log flusher time to write that
    // update before the delegate's task is recorded.
    let yaml = delegation_yaml(&state, &log, 3)
        .replace(
            "        - { name: MOCK_SESSION_MODES,",
            "        - { name: MOCK_MODE_UPDATE, value: \"1\" }\n        - { name: MOCK_SESSION_MODES,",
        )
        .replace(
            "delegation: { enabled: true, max_concurrent: 3 }",
            "delegation: { enabled: true, max_concurrent: 3, lifecycle_hook: { command: /bin/sh, \
             args: [\"-c\", \"cat >/dev/null; sleep 1.5\"] } }",
        );
    assert!(
        yaml.contains("MOCK_MODE_UPDATE") && yaml.contains("sleep 1.5"),
        "{yaml}"
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "big work\nDELEGATE:tweak the css").await?;

        let db = open_state(&state_path);
        let parent = db.get(&sid).expect("parent row");
        assert_eq!(parent.kind, "primary");
        // The delegated sub-agent has its own row linked to the parent.
        let children: Vec<_> = db
            .all()
            .into_iter()
            .filter(|(_, s)| s.parent_session_id.as_deref() == Some(sid.as_str()))
            .collect();
        assert_eq!(children.len(), 1, "one delegate row linked to the parent");
        let (_, child) = &children[0];
        assert_eq!(child.kind, "delegate");
        assert_eq!(child.agent, "cheap"); // routed to the lower-cost lineage
        assert!(
            child
                .title
                .as_deref()
                .unwrap_or("")
                .contains("tweak the css")
        );
        // Every update the delegate streamed landed under its row, including
        // the mode update that arrived before the delegate was fully set up.
        // Those first rows used to fail their foreign key and be dropped.
        let (child_sid, _) = &children[0];
        let rows = db.log_for(child_sid, 200);
        let mode_rows = rows
            .iter()
            .filter(|row| {
                row.kind == "session_update"
                    && row
                        .detail
                        .as_ref()
                        .is_some_and(|d| d.to_string().contains("current_mode_update"))
            })
            .count();
        assert_eq!(mode_rows, 1, "{rows:#?}");
        let task_at = rows
            .iter()
            .position(|row| row.kind == "delegate_task")
            .expect("task row");
        let mode_at = rows
            .iter()
            .position(|row| {
                row.detail
                    .as_ref()
                    .is_some_and(|d| d.to_string().contains("current_mode_update"))
            })
            .unwrap();
        assert!(
            mode_at < task_at,
            "the mode update preceded the task: {rows:#?}"
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Prompt routing directives
// ======================================================================

#[tokio::test]
async fn directive_pins_explicit_candidate_and_is_stripped() {
    let state = temp_state_file("directive");
    let log = temp_log("directive");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1), ("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "[router: candidate=mock/m2]\ndo the thing").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("static → mock/m2"),
            "directive pinned the candidate: {text}"
        );
        assert!(text.contains("echo:m2:do the thing"), "got: {text}");
        // The downstream model never saw the directive line.
        let prompts: Vec<String> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "prompt")
            .map(|e| e["text"].as_str().unwrap().to_string())
            .collect();
        assert!(
            prompts.iter().any(|p| {
                p.starts_with("do the thing\n[kory questions]")
                    && p.contains("Do not ask the user only in prose")
            }),
            "directive stripped: {prompts:?}"
        );
        assert!(
            prompts.iter().all(|p| !p.contains("[router:")),
            "no directive leaked downstream: {prompts:?}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn directive_exclude_removes_a_lineage() {
    let state = temp_state_file("directive-excl");
    // fancy (opus) would win pure-quality routing; excluding its agent
    // forces the other lineage — the reviewer-vs-planner separation.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("fancy", &[("opus", 3)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "[router: exclude=fancy]\nreview this work").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("auto → cheap/haiku"),
            "excluded lineage avoided: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn invalid_directive_fails_loudly_and_post_pin_is_ignored() {
    let state = temp_state_file("directive-bad");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Unknown key: loud error so recipes get fixed.
        let err = prompt_text(&cx, &sid, "[router: modell=mock/m1]\nhi")
            .await
            .unwrap_err();
        assert!(
            format!("{err}").contains("unknown routing directive key"),
            "got: {err}"
        );
        // Valid prompt pins the session…
        prompt_text(&cx, &sid, "hello").await?;
        // …and a later directive is stripped + ignored with a notice.
        let resp = prompt_text(&cx, &sid, "[router: prefer=mock/m1]\nfollow-up").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("routing directive ignored (session already pinned"),
            "got: {text}"
        );
        assert!(text.contains("echo:m1:follow-up"), "got: {text}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn restating_the_pinned_candidate_is_silent_and_another_model_keeps_the_note() {
    let state = temp_state_file("directive-restate");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("fancy", &[("opus", 3)], &[])
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=cheap/haiku]\nhello").await?;
        // A host restating the pin on every prompt is a no-op, not a conflict.
        prompt_text(&cx, &sid, "[router: candidate=cheap/haiku]\nfollow-up").await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("echo:haiku:follow-up"), "pin kept: {text}");
        assert!(
            !text.contains("routing directive ignored"),
            "a restated pin must stay silent: {text}"
        );
        // A different model still cannot change the pin, and says so.
        prompt_text(&cx, &sid, "[router: candidate=fancy/opus]\nanother").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("routing directive ignored (session already pinned"),
            "a different model keeps the note: {text}"
        );
        assert!(text.contains("echo:haiku:another"), "pin unchanged: {text}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn switch_directive_hands_off_to_new_model_mid_session() {
    let state = temp_state_file("switch");
    let log = temp_log("switch");
    // Two lineages so the switch target is a genuinely different candidate.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Pin the session to a/m1.
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart the work").await?;
        // Now switch to b/m2 mid-session — directive and task on the SAME line,
        // the way a user actually types it.
        let resp = prompt_text(&cx, &sid, "[router: switch=b/m2] continue the work").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "switch disclosed: {text}"
        );
        // The continuation ran on the new model.
        assert!(text.contains("echo:m2:"), "new model answered: {text}");
        // The summarization turn on the old model must NOT be relayed as its
        // own client message. The client should see exactly two agent chunks:
        // the first prompt's answer and the post-switch answer — not a third
        // chunk carrying the captured summary.
        let chunk_count = observed
            .lock()
            .unwrap()
            .updates
            .iter()
            .filter(|n| n.session_id.0.as_ref() == sid)
            .filter(|n| matches!(&n.update, SessionUpdate::AgentMessageChunk(c) if matches!(&c.content, ContentBlock::Text(t) if !t.text.is_empty())))
            .count();
        assert_eq!(chunk_count, 2, "summary turn was not suppressed: {text}");

        let prompts: Vec<(String, String)> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "prompt")
            .map(|e| {
                (
                    e["model"].as_str().unwrap_or("").to_string(),
                    e["text"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        // The old model was asked to summarize.
        assert!(
            prompts
                .iter()
                .any(|(m, t)| m == "m1" && t.contains("hand this conversation off")),
            "old model summarized: {prompts:?}"
        );
        // The new model received the handoff context + the user's message.
        assert!(
            prompts.iter().any(|(m, t)| m == "m2"
                && t.contains("Handoff context")
                && t.contains("continue the work")),
            "new model got handoff + prompt: {prompts:?}"
        );
        // The switch recorded its lineage: prior_session_id = the downstream
        // session bound before the switch, distinct from the current one.
        let row = open_state(&state).get(&sid).expect("session row");
        let prior = row
            .prior_session_id
            .expect("prior_session_id set on switch");
        assert!(
            prior.starts_with("a-sess-"),
            "prior points to old downstream: {prior}"
        );
        assert!(
            row.downstream_session_id.starts_with("b-sess-"),
            "current downstream is the new model's: {}",
            row.downstream_session_id
        );
        assert_ne!(prior, row.downstream_session_id);
        Ok(())
    })
    .await;
}

/// A managed account whose shared credential manager rejected refresh.
fn logged_out_at_boot_yaml(
    state: &std::path::Path,
    a_log: &std::path::Path,
    b_log: &std::path::Path,
    credential_dir: &std::path::Path,
    b_env: &[(&str, &str)],
) -> String {
    let b_log = b_log.display().to_string();
    let credential_dir = credential_dir.display().to_string();
    let mut env = vec![
        ("MOCK_LOG", b_log.as_str()),
        ("CLAUDE_CONFIG_DIR", credential_dir.as_str()),
    ];
    env.extend_from_slice(b_env);
    let b = agent_yaml("claude@cold", &[("m2", 2)], &env).replace(
        "    model_selection:",
        "    auth_probe:\n      command: /bin/sh\n      args: [\"-c\", \"echo not signed in >&2; exit 1\"]\n    model_selection:",
    );
    format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &a_log.display().to_string())]
        ),
        b,
    )
}

#[tokio::test]
async fn switch_starts_a_target_skipped_at_boot_and_hands_off() {
    // The live failure: the router booted while Claude was logged out, so
    // Claude was never spawned. After sign-in, a chip pick of Opus failed
    // "no live downstream process" after the outgoing model's summary.
    let state = temp_state_file("switch-boot-skipped");
    let a_log = temp_log("switch-boot-skipped-a");
    let b_log = temp_log("switch-boot-skipped-b");
    let credential = claude_credential_fixture(Some("Rejected"));
    let yaml = logged_out_at_boot_yaml(&state, &a_log, &b_log, credential.path(), &[]);
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        assert!(read_log(&b_log).is_empty(), "b not spawned at boot");
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart the work").await?;
        // Native login has replaced the manager's rejected generation.
        std::fs::remove_file(
            kory_router::local_state::account(credential.path())
                .unwrap()
                .join("auth.json"),
        )
        .unwrap();
        let resp = prompt_text(
            &cx,
            &sid,
            "[router: switch=claude@cold/m2] continue the work",
        )
        .await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → claude@cold/m2"),
            "switched: {text}"
        );
        assert!(text.contains("echo:m2:"), "new model answered: {text}");
        assert!(!text.contains("no live downstream"), "{text}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn config_refresh_advertises_a_target_signed_in_after_boot() {
    let state = temp_state_file("config-refresh-signed-in");
    let a_log = temp_log("config-refresh-signed-in-a");
    let b_log = temp_log("config-refresh-signed-in-b");
    let credential = claude_credential_fixture(Some("Rejected"));
    let yaml = logged_out_at_boot_yaml(&state, &a_log, &b_log, credential.path(), &[]);
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let before = serde_json::to_value(&session.config_options)?;
        let before_text = serde_json::to_string(&before)?;
        assert!(
            before_text.contains("claude@cold/m2"),
            "configured target stays visible"
        );
        assert!(
            before_text.contains("\"available\":false"),
            "signed-out target is disabled"
        );

        std::fs::remove_file(
            kory_router::local_state::account(credential.path())
                .unwrap()
                .join("auth.json"),
        )
        .unwrap();
        let refreshed = cx
            .send_request(
                SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    "router.effort".to_string(),
                    SessionConfigOptionValue::value_id("auto"),
                )
                .meta(
                    serde_json::json!({"router_acp": {"refresh_provider": "claude"}})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .block_task()
            .await?;

        let refreshed = serde_json::to_string(&refreshed.config_options)?;
        assert!(
            refreshed.contains("claude@cold/m2"),
            "completed login stays visible"
        );
        assert!(
            !refreshed.contains("\"available\":false"),
            "completed login becomes available: {refreshed}"
        );
        assert!(
            observed.lock().unwrap().updates.iter().any(|notification| {
                notification.session_id.0.as_ref() == sid
                    && matches!(notification.update, SessionUpdate::ConfigOptionUpdate(_))
            }),
            "completed login publishes a config update"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn candidate_status_change_publishes_disabled_model() {
    let state = temp_state_file("candidate-status-update");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        observed.lock().unwrap().updates.clear();

        let key = shared.target_keys().into_iter().next().unwrap();
        shared.mark_target_dead(&key, "provider unavailable");

        for _ in 0..50 {
            if observed.lock().unwrap().updates.iter().any(|notification| {
                notification.session_id.0.as_ref() == sid
                    && matches!(notification.update, SessionUpdate::ConfigOptionUpdate(_))
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let updates = observed.lock().unwrap();
        let notification = updates
            .updates
            .iter()
            .find(|notification| {
                notification.session_id.0.as_ref() == sid
                    && matches!(notification.update, SessionUpdate::ConfigOptionUpdate(_))
            })
            .expect("candidate status change publishes a config update");
        let value = serde_json::to_value(notification).unwrap();
        assert_eq!(
            value.pointer("/update/configOptions/1/options/1/options/0/_meta/router_acp/available"),
            Some(&serde_json::json!(false)),
            "notification: {value}"
        );
        assert!(
            value.to_string().contains("provider unavailable"),
            "notification: {value}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn switch_to_a_still_signed_out_target_fails_before_the_summary() {
    let state = temp_state_file("switch-boot-signed-out");
    let a_log = temp_log("switch-boot-signed-out-a");
    let b_log = temp_log("switch-boot-signed-out-b");
    let credential = claude_credential_fixture(Some("Rejected"));
    let yaml = logged_out_at_boot_yaml(
        &state,
        &a_log,
        &b_log,
        credential.path(),
        &[("MOCK_AUTH_REQUIRED", "1")],
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart the work").await?;

        let failed = prompt_text(
            &cx,
            &sid,
            "[router: switch=claude@cold/m2] continue the work",
        )
        .await;
        assert!(failed.is_err(), "turn fails: {failed:?}");
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switch to claude@cold/m2 failed"),
            "failure named: {text}"
        );
        assert!(
            text.contains("authentication") || text.contains("refresh"),
            "sign-in named: {text}"
        );
        assert!(!text.contains("no live downstream"), "{text}");
        assert!(
            !read_log(&a_log).iter().any(|e| e["event"] == "prompt"
                && e["text"]
                    .as_str()
                    .unwrap_or("")
                    .contains("hand this conversation off")),
            "a was not asked to summarize"
        );

        // Still on a/m1.
        prompt_text(&cx, &sid, "still here").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:m1:still here"),
            "stayed on a/m1: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn switch_directive_alone_switches_and_the_new_model_responds() {
    // A bare `[router: switch=…]` with no task must still switch and produce a
    // response from the new model (a synthesized continuation prompt).
    let state = temp_state_file("switch-only");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await?;
        // Directive only — no task text at all.
        let resp = prompt_text(&cx, &sid, "[router: switch=b/m2]").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "bare switch disclosed: {text}"
        );
        assert!(text.contains("echo:m2:"), "new model responded: {text}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn model_shorthand_switches_mid_session_and_leaves_prose_alone() {
    let state = temp_state_file("shorthand");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await?;

        // `m2: …` shorthand (bare model id) switches and runs the task on b/m2.
        let resp = prompt_text(&cx, &sid, "m2: continue the work").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "shorthand switched: {text}"
        );
        assert!(text.contains("echo:m2:"), "task ran on b/m2: {text}");
        assert!(text.contains("continue the work"), "task forwarded: {text}");
        // The `m2:` shorthand prefix was stripped, not leaked to the model.
        assert!(
            !text.contains("m2: continue the work"),
            "shorthand prefix stripped: {text}"
        );

        // Prose that merely starts with `word:` (no matching model) is left
        // untouched — no switch, forwarded verbatim to the current model.
        let resp = prompt_text(&cx, &sid, "Note: this is just a note").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:m2:Note: this is just a note"),
            "prose passed through unchanged: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn model_picker_wins_when_the_prompt_mentions_a_skill_for_the_current_model() {
    let state = temp_state_file("picker-skill");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: ship-pr\n    candidates: ['a/m1']\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await?;
        prompt_text(
            &cx,
            &sid,
            "[router: switch=b/m2] Run the checks, no ship-pr.",
        )
        .await?;

        let text = agent_text(&observed, &sid);
        assert!(text.contains("switched a/m1 → b/m2"), "{text}");
        assert!(text.contains("echo:m2:"), "{text}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn model_command_switches_a_pinned_session_without_another_prompt() {
    let state = temp_state_file("model-command");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await?;
        prompt_text(&cx, &sid, "/model m2").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "/model ran its handoff before any further prompt: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn model_shorthand_names_a_cordoned_target_and_recovers_after_clear() {
    let state = temp_state_file("shorthand-cordon");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("opus", 2)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await?;
        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(std::collections::HashMap::from([(
                CandidateId::new("b", "opus"),
                kory_router::headroom::UsageCordon {
                    reason: "weekly limit".into(),
                    resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
                    resets_at_rfc3339: "2099-01-01T00:00:00+00:00".into(),
                    soft: false,
                },
            )]));

        let failed = prompt_text(&cx, &sid, "opus: take over now").await;
        assert!(
            failed.is_err(),
            "a cordoned explicit target must fail visibly"
        );
        assert!(
            agent_text(&observed, &sid).contains("switch to b/opus failed"),
            "the shorthand must not be forwarded as prose: {}",
            agent_text(&observed, &sid)
        );

        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(Default::default());
        prompt_text(&cx, &sid, "opus: take over now").await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("switched a/m1 → b/opus") && text.contains("echo:opus:"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn switch_to_unknown_candidate_fails_the_turn_and_keeps_the_session() {
    // `switch=a/bogus` (undeclared) must not break the session: no wasted
    // summary turn and a clear notice. The picked-away-from model must not
    // silently answer the turn, but it keeps serving the next one.
    let state = temp_state_file("switch-bad");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("a", &[("m1", 1), ("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await?;
        let failed = prompt_text(&cx, &sid, "[router: switch=a/bogus] keep going").await;
        assert!(failed.is_err(), "failed pick fails the turn: {failed:?}");
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switch to a/bogus failed"),
            "failure disclosed: {text}"
        );
        assert!(
            !text.contains("echo:m1:keep going"),
            "turn not run on the old model: {text}"
        );
        let resp = prompt_text(&cx, &sid, "next").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &sid).contains("echo:m1:next"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn switch_falls_back_to_sqlite_lookup_when_summary_fails() {
    // When the outgoing model can't summarize (here: a/m1 fails every prompt
    // after the first — a token limit / outage), the handoff is reconstructed
    // from the state-DB logs and seeded into the new model.
    let state = temp_state_file("switch-fallback");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        // a/m1: first prompt (the real turn) succeeds; the summary prompt that
        // switch_pin sends next fails, forcing the transcript fallback.
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[
                ("MOCK_FAIL_PROMPT_MSG", "token limit reached"),
                ("MOCK_FAIL_PROMPT_AFTER", "1"),
            ],
        ),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // A real turn whose content we can later look for in the handoff.
        prompt_text(
            &cx,
            &sid,
            "[router: candidate=a/m1]\nremember the secret code is 4271",
        )
        .await?;
        // Switch: a/m1's summary attempt will fail → log-transcript fallback.
        let resp = prompt_text(&cx, &sid, "[router: switch=b/m2] what was the code?").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("switched a/m1 → b/m2"), "switched: {text}");
        assert!(text.contains("echo:m2:"), "ran on b/m2: {text}");
        let answer = text.rsplit("echo:m2:").next().unwrap_or_default();
        assert!(
            answer.contains("transcript --state")
                && answer.contains(&sid)
                && answer.contains("code is 4271"),
            "log transcript carried prior context: {text}"
        );
        // The disclosure explains that the fallback (not a model summary) was used.
        let lower = text.to_lowercase();
        assert!(
            lower.contains("transcript") || lower.contains("recovered from logs"),
            "fallback disclosed: {text}"
        );
        Ok(())
    })
    .await;
}

const CODEX_SPEND_CAP: &str = r#"{"message":"You hit your spend cap set by the owner of your workspace.","codexErrorInfo":"usageLimitExceeded"}"#;

/// Wait until `id`'s downstream process is gone (the watchdog marks it dead).
async fn wait_for_dead(shared: &Shared, id: &CandidateId) {
    let key = shared.candidate_runtime(id).unwrap().process_key;
    for _ in 0..100 {
        if shared.target_conn(&key).is_none() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("{id} never died");
}

#[tokio::test]
async fn model_shorthand_revives_a_dead_target_and_switches_to_it() {
    // The live deadlock: the picked model's process had died, so `opus:` did
    // not resolve (dead targets are in no routing view) and `switch=` failed
    // with "no live downstream process". Both left the session on the model
    // the human was leaving. A pick revives the process, cooldown or not.
    let state = temp_state_file("switch-revive");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         failover: {{ respawn_cooldown_secs: 3600 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nremember 4271").await?;

        // Crash b from another session, inside its respawn cooldown so no
        // automatic revive brings it back.
        let b = CandidateId::parse("b/m2").unwrap();
        let b_key = shared.candidate_runtime(&b).unwrap().process_key;
        shared
            .targets
            .lock()
            .unwrap()
            .get_mut(&b_key)
            .unwrap()
            .last_respawn = Some(std::time::Instant::now());
        let other = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &other, "[router: candidate=b/m2]\nEXIT_NOW:m2").await?;
        wait_for_dead(&shared, &b).await;

        let resp = prompt_text(&cx, &sid, "m2: what was the code?").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("switched a/m1 → b/m2"), "switched: {text}");
        assert!(text.contains("echo:m2:"), "ran on b/m2: {text}");
        assert!(
            text.contains("what was the code?"),
            "prompt continued: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn spend_capped_model_is_cordoned_and_handoff_provides_sqlite_lookup() {
    // The live failure: Sol's plan hit codex's workspace spend cap, so its
    // handoff summary errored. The switch must still land, seeded from the
    // log transcript, and the capped model must be cordoned.
    let state = temp_state_file("switch-spend-cap");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[
                ("MOCK_FAIL_PROMPT_MSG", CODEX_SPEND_CAP),
                ("MOCK_FAIL_PROMPT_AFTER", "1"),
            ],
        ),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "[router: candidate=a/m1]\nremember the code is 4271",
        )
        .await?;

        let resp = prompt_text(&cx, &sid, "m2: what was the code?").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("switched a/m1 → b/m2"), "switched: {text}");
        assert!(text.contains("echo:m2:"), "ran on b/m2: {text}");
        let answer = text.rsplit("echo:m2:").next().unwrap_or_default();
        assert!(
            answer.contains("transcript --state")
                && answer.contains(&sid)
                && answer.contains("code is 4271")
        );
        let a = CandidateId::parse("a/m1").unwrap();
        assert!(
            shared.headroom.lock().unwrap().usage_cordon(&a).is_some(),
            "spend-capped model cordoned"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn spend_cap_failover_provides_sqlite_lookup_to_the_new_model() {
    // Failover off a capped pin used to start the replacement blind (only a
    // context overflow seeded the transcript), so it could not continue.
    let state = temp_state_file("failover-transcript");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml(
            "fancy",
            &[("opus", 3)],
            &[
                ("MOCK_FAIL_PROMPT_MSG", CODEX_SPEND_CAP),
                ("MOCK_FAIL_PROMPT_AFTER", "1"),
            ],
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "remember the code is 4271").await?;
        assert!(agent_text(&observed, &sid).contains("echo:opus:"));

        let resp = prompt_text(&cx, &sid, "what was the code?").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("spend limit"), "cap recognized: {text}");
        let answer = text.rsplit("echo:haiku:").next().unwrap_or_default();
        assert!(
            answer.contains("transcript --state")
                && answer.contains(&sid)
                && answer.contains("code is 4271"),
            "replacement got the transcript: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn pick_of_a_model_that_cannot_serve_fails_loudly_not_on_the_old_model() {
    // b refuses every session (not signed in): the pick cannot land, and the
    // turn must say so instead of quietly running on the model left behind.
    let state = temp_state_file("switch-cannot-serve");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[("MOCK_AUTH_REQUIRED", "1")]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await?;

        let failed = prompt_text(&cx, &sid, "[router: switch=b/m2] keep going").await;
        assert!(failed.is_err(), "turn fails: {failed:?}");
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switch to b/m2 failed"),
            "failure named: {text}"
        );
        assert!(
            !text.contains("echo:m1:keep going"),
            "never ran on the old model: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn skill_routing_switches_pinned_session_to_required_class() {
    let state = temp_state_file("skill");
    let log = temp_log("skill");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: ship-pr\n    candidates: [\"*m2*\"]\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Pin to a/m1, a model NOT in the skill's required class.
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nwarm up").await?;
        for text in [
            "the ship-pr credentials are already configured",
            "do not run ship-pr",
            "document /ship-pr and its arguments",
        ] {
            prompt_text(&cx, &sid, text).await?;
            assert!(!agent_text(&observed, &sid).contains("switched a/m1 → b/m2"));
        }
        // Invoking ship-pr must steer the session onto the *m2* class.
        let resp = prompt_text(&cx, &sid, "please run ship-pr on this branch").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "skill forced the switch: {text}"
        );
        assert!(text.contains("echo:m2:"), "ran on required class: {text}");
        Ok(())
    })
    .await;
}

/// Live bug: ship-pr candidates include both the current pin (`*opus*`) and a
/// fallback (`*grok*`). When the pin is usage-cordoned (plan at 100%, no
/// overage), skill_routing used to treat the pin as already-ok because the
/// id still matched the skill globs — and stayed on the dead seat. It must
/// switch to the next still-eligible skill candidate.
#[tokio::test]
async fn skill_routing_switches_off_usage_cordoned_pin() {
    let state = temp_state_file("skill-cordon");
    let log = temp_log("skill-cordon");
    // Both m1 and m2 are in the skill class (m2 preferred when free). Poller
    // disabled so we inject the cordon ourselves.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: ship-pr\n    candidates: [\"*m2*\", \"*m1*\"]\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Pin to a/m1 (in the skill class).
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nwarm up").await?;

        // Cordon a/m1 as if its plan hit 100% with no overage headroom.
        let mut cordons = std::collections::HashMap::new();
        cordons.insert(
            kory_router::candidate::CandidateId::new("a", "m1"),
            kory_router::headroom::UsageCordon {
                reason: "5-hour usage limit reached".to_string(),
                resets_at: std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
                resets_at_rfc3339: "2099-01-01T00:00:00+00:00".to_string(),
                soft: false,
            },
        );
        shared.headroom.lock().unwrap().set_usage_cordons(cordons);

        // ship-pr must leave the dead m1 pin for the still-eligible m2.
        let resp = prompt_text(&cx, &sid, "please run ship-pr on this branch").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2") || text.contains("echo:m2:"),
            "skill must leave cordoned pin for eligible skill candidate: {text}"
        );
        assert!(
            !text.contains("echo:m1:please run ship-pr"),
            "must not stay on usage-cordoned m1 for ship-pr: {text}"
        );
        Ok(())
    })
    .await;
}

/// Live bug (measured over 7 days of Kory Code sessions: 19 of 26 skill-forced
/// switches): a session already pinned to a model that is *better* than
/// anything in the skill's candidate list got force-switched anyway, purely
/// because its pin was absent from that list — a full summarize + re-pin,
/// losing the live context, to land on a LESSER model. `also_acceptable` names
/// pins that are fine to stay on without making them switch targets.
#[tokio::test]
async fn skill_routing_leaves_also_acceptable_pin_alone() {
    let state = temp_state_file("skill-also-ok");
    let log = temp_log("skill-also-ok");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: ship-pr\n    candidates: [\"*m2*\"]\n\
         \x20   also_acceptable: [\"*m3*\"]\n\
         agents:\n{}{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "c",
            &[("m3", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Pin to c/m3 — NOT a switch target, but declared already-acceptable.
        prompt_text(&cx, &sid, "[router: candidate=c/m3]\nwarm up").await?;
        let resp = prompt_text(&cx, &sid, "please run ship-pr on this branch").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("switched"),
            "also_acceptable pin must not be re-pinned: {text}"
        );
        assert!(
            text.contains("echo:m3:please run ship-pr"),
            "ship-pr must run on the existing m3 pin: {text}"
        );
        Ok(())
    })
    .await;
}

/// The other half of the split: `also_acceptable` is an acceptance set ONLY.
/// A pin in neither list still switches, and the target comes from
/// `candidates` — never from `also_acceptable`, however high it scores. This
/// is what makes the two lists worth having: merging them would fix the
/// leave-it-alone case above by turning the expensive tier into the default
/// switch target for every genuine switch.
#[tokio::test]
async fn skill_routing_never_switches_to_an_also_acceptable_model() {
    let state = temp_state_file("skill-also-target");
    let log = temp_log("skill-also-target");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: ship-pr\n    candidates: [\"*m2*\"]\n\
         \x20   also_acceptable: [\"*m3*\"]\n\
         agents:\n{}{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "c",
            &[("m3", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Pin to a/m1 — in neither list, so a switch is genuinely warranted.
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nwarm up").await?;
        let resp = prompt_text(&cx, &sid, "please run ship-pr on this branch").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "switch target must come from candidates: {text}"
        );
        assert!(
            !text.contains("c/m3") && !text.contains("echo:m3:"),
            "also_acceptable must never be a switch target: {text}"
        );
        Ok(())
    })
    .await;
}

/// Live bug: grok was the pin, `/finalize-pr` matched `already_ok` (grok is
/// in `candidates`), then a leftover auto-upgrade to Sol (`also_acceptable`)
/// still fired in `send_prompt_with_failover`. Re-invoking an already-ok
/// skill must drop that queued switch.
#[tokio::test]
async fn skill_routing_already_ok_cancels_queued_switch_to_also_acceptable() {
    let state = temp_state_file("skill-cancel-upgrade");
    let log = temp_log("skill-cancel-upgrade");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, default_quality: 0.40 }\n\
         \x20 - { id: m2, default_quality: 0.70 }\n\
         \x20 - { id: m3, default_quality: 0.90 }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: finalize-pr\n    candidates: [\"*m1*\", \"*m2*\"]\n\
         \x20   also_acceptable: [\"*m3*\"]\n\
         agents:\n{}{}{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "c",
            &[("m3", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Pin the skill-approved but under-powered model. Auto-upgrade will
        // queue a switch to c/m3 (highest score, also_acceptable only).
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nwarm up").await?;
        let resp = prompt_text(&cx, &sid, "please run finalize-pr on this branch").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("switched a/m1 → c/m3") && !text.contains("echo:m3:"),
            "skill already-ok must not consume a queued switch onto also_acceptable: {text}"
        );
        assert!(
            text.contains("echo:m1:please run finalize-pr"),
            "finalize-pr must stay on the already-ok m1 pin: {text}"
        );
        Ok(())
    })
    .await;
}

/// `selection: first-match` picks the FIRST candidates glob with an eligible
/// seat behind it, even when a later glob scores strictly higher quality —
/// the whole point of the setting. Without it (the default `best-quality`),
/// list order is only a tie-break and the higher-quality m3 would win instead.
#[tokio::test]
async fn skill_routing_first_match_selection_overrides_quality_order() {
    let state = temp_state_file("skill-first-match");
    let log = temp_log("skill-first-match");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-first-match-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    // b/m2 is listed first in `candidates` but scores lower than c/m3.
    // best-quality would pick c/m3; first-match must pick b/m2.
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m2, default_quality: 1.0 }\n\
         \x20 - { id: m3, default_quality: 3.0 }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: ship-pr\n    selection: first-match\n\
         \x20   candidates: [\"*m2*\", \"*m3*\"]\n\
         agents:\n{}{}{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "c",
            &[("m3", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nwarm up").await?;
        let resp = prompt_text(&cx, &sid, "please run ship-pr on this branch").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "first-match must land on the FIRST listed glob, not the highest-quality one: {text}"
        );
        Ok(())
    })
    .await;
}

/// Live bug (Kory Code spawn): `POST /api/agent/sessions` with
/// `model: claude/sonnet` (rendered as `[router: candidate=…]`) plus a brief
/// that names ship-pr/finalize-pr applied UserPick, then the pre-pin skill
/// steer overwrote it because `current` pin was still None. Explicit
/// candidate must win on prompt 1.
#[tokio::test]
async fn skill_routing_does_not_overwrite_pre_pin_user_pick() {
    let state = temp_state_file("skill-userpick-prepin");
    let log = temp_log("skill-userpick-prepin");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: ship-pr\n    selection: first-match\n\
         \x20   candidates: [\"*m2*\", \"*m3*\"]\n\
         agents:\n{}{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "c",
            &[("m3", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // First prompt: explicit candidate AND a skill mention. m1 is in
        // neither skill list, so the old pre-pin branch would steer to m2.
        let resp = prompt_text(
            &cx,
            &sid,
            "[router: candidate=a/m1, phase=implementation]\nplease run ship-pr on this branch",
        )
        .await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:m1:"),
            "explicit UserPick must pin a/m1 on prompt 1: {text}"
        );
        assert!(
            !text.contains("echo:m2:") && !text.contains("skill `ship-pr` steering"),
            "pre-pin skill steer must not overwrite UserPick: {text}"
        );
        Ok(())
    })
    .await;
}

/// The other half: a plain `/ship-pr` (or skill token) on an unpinned session
/// with no UserPick still follows skill routing. Do not skip the pre-pin
/// steer just because the session has not pinned yet.
#[tokio::test]
async fn skill_routing_still_steers_unpinned_session_without_user_pick() {
    let state = temp_state_file("skill-unpinned-steer");
    let log = temp_log("skill-unpinned-steer");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: ship-pr\n    selection: first-match\n\
         \x20   candidates: [\"*m2*\", \"*m3*\"]\n\
         agents:\n{}{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "c",
            &[("m3", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "please run ship-pr on this branch").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:m2:") || text.contains("skill `ship-pr` steering"),
            "unpinned /ship-pr with no UserPick must still skill-steer: {text}"
        );
        assert!(
            !text.contains("echo:m1:please run ship-pr"),
            "must not fall through to the default first agent: {text}"
        );
        Ok(())
    })
    .await;
}

/// `terse_handoff: true` sends the terse briefing instruction instead of the
/// full summary prompt, and the new model's seeded context is framed as a
/// terse briefing (not "a summary of the conversation").
#[tokio::test]
async fn skill_routing_terse_handoff_sends_brief_instruction() {
    let state = temp_state_file("skill-terse");
    let log = temp_log("skill-terse");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: ship-pr\n    candidates: [\"*m2*\"]\n\
         \x20   terse_handoff: true\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nwarm up").await?;
        let resp = prompt_text(&cx, &sid, "please run ship-pr on PR 42").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "skill switch happened: {text}"
        );

        let prompts: Vec<(String, String)> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "prompt")
            .map(|e| {
                (
                    e["model"].as_str().unwrap_or("").to_string(),
                    e["text"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        // The old model got the TERSE instruction, not the full-summary one.
        assert!(
            prompts
                .iter()
                .any(|(m, t)| m == "m1" && t.contains("Do not summarize the conversation")),
            "old model got the terse briefing instruction, not the full summary prompt: {prompts:?}"
        );
        assert!(
            !prompts
                .iter()
                .any(|(m, t)| m == "m1"
                    && t.contains("Write a concise but complete handoff summary")),
            "old model must NOT get the full-summary instruction on a terse route: {prompts:?}"
        );
        // The new model's seeded context is framed as a terse briefing and
        // points at the transcript command, not framed as "a summary".
        assert!(
            prompts.iter().any(|(m, t)| m == "m2"
                && t.contains("deliberately TERSE briefing")
                && t.contains("transcript --state")
                && t.contains("please run ship-pr on PR 42")),
            "new model got the terse frame + transcript pointer + prompt: {prompts:?}"
        );
        assert!(
            !prompts
                .iter()
                .any(|(m, t)| m == "m2" && t.contains("a summary of the conversation so far")),
            "new model must not be told this is a full summary: {prompts:?}"
        );
        Ok(())
    })
    .await;
}

/// Live bug (Kory Code session `cda39082…`, PR #7328): a mid-flight
/// `/ship-pr` demoted the session to `codex/gpt-5.6-terra` — outside the
/// skill's own `candidates` — because demotion picks the globally
/// highest-quality cheaper candidate with no awareness of the skill pool
/// that elevated the pin. `b` here plays that role: cheaper than the current
/// pin, outside the skill's `["*a*", "*c*"]` target pool, and scored HIGHER
/// than every in-pool alternative, so an unrestricted demotion always prefers
/// it. `d` is cheaper still and has the highest score, but belongs only to
/// `also_acceptable`, whose contract says it is never a switch target. The fix
/// must land the demotion on `c` (in-pool) instead of either one.
#[tokio::test]
async fn demotion_of_a_skill_elevated_pin_stays_inside_the_skill_pool() {
    let state = temp_state_file("skill-demote-pool");
    let scores = skill_pool_demotion_scores("skill-demote-pool");
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ndemotion: {{ after_quiet_turns: 1 }}\n\
         skill_routing:\n  - pattern: ship-pr\n    candidates: [\"*a*\", \"*c*\"]\n\
         \x20   also_acceptable: [\"*d*\"]\n\
         agents:\n{}{}{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 5)], &[]), // current pin: expensive, low quality
        agent_yaml("b", &[("m2", 4)], &[]), // OUTSIDE the skill pool, highest quality
        agent_yaml("c", &[("m3", 3)], &[]), // in-pool, cheapest
        agent_yaml("d", &[("m4", 2)], &[]), // acceptable to stay on, never a target
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nwarm up").await?;
        // ship-pr elevates (a/m1 already matches the skill pool, so this is
        // the "already_ok" path, not a switch). `after_quiet_turns: 1` means
        // this very turn's own (unstruggled) completion already satisfies
        // the clock, queuing the demotion for the next prompt.
        prompt_text(&cx, &sid, "please run ship-pr on this branch").await?;
        let resp = prompt_text(&cx, &sid, "poll status").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → c/m3"),
            "demotion must land inside the skill's own candidate pool: {text}"
        );
        assert!(
            !text.contains("→ b/m2"),
            "demotion must not pick the highest-quality candidate outside the skill pool: {text}"
        );
        assert!(
            !text.contains("→ d/m4"),
            "demotion must not turn also_acceptable into a switch target: {text}"
        );
        Ok(())
    })
    .await;
}

fn skill_pool_demotion_scores(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "router-acp-skillpoolscores-{tag}-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &p,
        "models:\n\
         \x20 - { id: m2, default_quality: 0.90 }\n\
         \x20 - { id: m4, default_quality: 0.95 }\n\
         \x20 - { id: m3, default_quality: 0.60 }\n\
         \x20 - { id: m1, default_quality: 0.40 }\n",
    )
    .unwrap();
    p
}

/// Live bug companion: re-invoking `ship-pr` on an already-compliant pin was
/// a complete no-op, so the demotion clock kept counting from the FIRST
/// invocation — a second `/ship-pr` mid-flow did nothing to stop an elevated
/// pin expiring under it. Re-invocation must reset the quiet-turn clock.
#[tokio::test]
async fn skill_reinvocation_rearms_the_demotion_clock() {
    let state = temp_state_file("skill-rearm");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ndemotion: {{ after_quiet_turns: 3 }}\n\
         skill_routing:\n  - pattern: ship-pr\n    selection: first-match\n\
         \x20   candidates: [\"*a*\", \"*c*\"]\n\
         agents:\n{}{}{}",
        state.display(),
        agent_yaml("a", &[("m1", 2)], &[]),
        agent_yaml("b", &[("m2", 3)], &[]), // starting pin, outside the skill pool
        agent_yaml("c", &[("m3", 1)], &[]), // in-pool demotion target
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Start outside the skill pool, so the FIRST ship-pr is a real steer
        // (the path that sets the elevation), matching the live session.
        prompt_text(&cx, &sid, "[router: candidate=b/m2]\nwarm up").await?;
        // T2: ship-pr switches to a/m1 and elevates. The clock starts at 0,
        // but this turn's own (unstruggled) completion already ticks it to 1.
        prompt_text(&cx, &sid, "please run ship-pr on this branch").await?;
        // T3: a quiet turn — clock at 2.
        prompt_text(&cx, &sid, "CI is still running").await?;
        // T4: re-invoke ship-pr. Without the fix this is a no-op and the
        // clock (already at 2) ticks to 3 at THIS turn's own completion —
        // one turn early. With the fix it re-arms to 0, then ticks to 1.
        prompt_text(&cx, &sid, "please run ship-pr on this branch again").await?;
        // T5: clock at 2 (with the fix) / already demoted (without it).
        prompt_text(&cx, &sid, "still waiting on CI").await?;
        // T6: clock at 3 (with the fix) — demotion queues at THIS turn's
        // completion, to fire on the next prompt.
        let r6 = prompt_text(&cx, &sid, "checking again").await?;
        assert_eq!(r6.stop_reason, StopReason::EndTurn);
        let text_by_t6 = agent_text(&observed, &sid);
        assert!(
            !text_by_t6.contains("switched a/m1"),
            "re-invocation must reset the quiet-turn clock, not no-op \
             (a broken clock would have already demoted by now): {text_by_t6}"
        );
        // T7: the queued demotion fires before forwarding this prompt.
        let r7 = prompt_text(&cx, &sid, "one more poll").await?;
        assert_eq!(r7.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → c/m3"),
            "demotion fires on schedule from the re-armed clock: {text}"
        );
        Ok(())
    })
    .await;
}

/// A pin that becomes usage-cordoned mid-session is proactively switched off
/// even when the prompt does not invoke a skill (no waiting for a rate-limit
/// error to trip reactive failover).
#[tokio::test]
async fn usage_cordoned_pin_switches_proactively() {
    let state = temp_state_file("proactive-cordon");
    let log = temp_log("proactive-cordon");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nwarm up").await?;

        let mut cordons = std::collections::HashMap::new();
        cordons.insert(
            kory_router::candidate::CandidateId::new("a", "m1"),
            kory_router::headroom::UsageCordon {
                reason: "Weekly usage limit reached".to_string(),
                resets_at: std::time::SystemTime::now() + std::time::Duration::from_secs(7200),
                resets_at_rfc3339: "2099-01-01T00:00:00+00:00".to_string(),
                soft: false,
            },
        );
        shared.headroom.lock().unwrap().set_usage_cordons(cordons);

        let resp = prompt_text(&cx, &sid, "continue the work").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("usage cordon") || text.contains("switched a/m1 → b/m2"),
            "proactive switch disclosed: {text}"
        );
        assert!(
            text.contains("echo:m2:"),
            "turn must land on non-cordoned b/m2: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn usage_cordon_recovery_returns_a_session_to_its_displaced_model() {
    let state = temp_state_file("proactive-cordon-recovery");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nwarm up").await?;

        let displaced = CandidateId::new("a", "m1");
        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(std::collections::HashMap::from([(
                displaced.clone(),
                kory_router::headroom::UsageCordon {
                    reason: "weekly limit".into(),
                    resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
                    resets_at_rfc3339: "2099-01-01T00:00:00+00:00".into(),
                    soft: false,
                },
            )]));
        prompt_text(&cx, &sid, "temporarily use the fallback").await?;
        assert!(agent_text(&observed, &sid).contains("echo:m2:"));

        // The account recovers before the next turn. The session must return
        // to the model that the cordon displaced even with auto-upgrade off.
        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(Default::default());
        prompt_text(&cx, &sid, "continue on the recovered account").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched b/m2 → a/m1") && text.contains("echo:m1:"),
            "cordon recovery must re-pin the displaced model: {text}"
        );
        assert_eq!(
            shared
                .with_session(&sid, |s| s.pin.as_ref().map(|p| p.candidate.clone()))
                .flatten(),
            Some(displaced)
        );
        Ok(())
    })
    .await;
}

/// The escape asks the session's active router; it never picks on its own.
/// Here `auto` ranks b/m2 (higher quality, cheaper) first once a/m1 is out.
/// The rule the escape used to apply by itself (drop quality-peers of the
/// dead pin, take the raw-quality max of the rest) would have chosen c/m3.
/// The escape must land exactly where a fresh session of the same router
/// lands with a/m1 excluded.
#[tokio::test]
async fn usage_cordon_escape_follows_the_active_strategy() {
    let state = temp_state_file("proactive-cordon-peer");
    let log = temp_log("proactive-cordon-peer");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    // a/m1 (incumbent) and b/m2 (+0.02 raw) sit in the same quality band;
    // c/m3 is a real step down.
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, default_quality: 2.90 }\n\
         \x20 - { id: m2, default_quality: 2.92 }\n\
         \x20 - { id: m3, default_quality: 2.00 }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         agents:\n{}{}{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "c",
            &[("m3", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nwarm up").await?;

        let mut cordons = std::collections::HashMap::new();
        cordons.insert(
            kory_router::candidate::CandidateId::new("a", "m1"),
            kory_router::headroom::UsageCordon {
                reason: "provider rejected pin rewrite".to_string(),
                resets_at: std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
                resets_at_rfc3339: "2099-01-01T00:00:00+00:00".to_string(),
                soft: false,
            },
        );
        shared.headroom.lock().unwrap().set_usage_cordons(cordons);

        let resp = prompt_text(&cx, &sid, "continue the work").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);

        // What the router itself chooses with the dead pin excluded.
        let fresh = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &fresh, "[router: exclude=a/m1]\ncontinue the work").await?;
        let routed = pinned(&shared, &fresh);
        assert_eq!(routed, CandidateId::new("b", "m2"));
        assert_eq!(
            pinned(&shared, &sid),
            routed,
            "the escape lands where the active router lands: {text}"
        );
        assert!(
            !text.contains("echo:m3:"),
            "the old raw-quality non-peer rule (c/m3) is gone: {text}"
        );
        Ok(())
    })
    .await;
}

/// The operator's fleet and router on 2026-10-16: `router: planner` with the
/// live `model_boosts` (`*opus*` +3, `*gpt-6.1-sol` +2) and implementation
/// pool, two Claude Opus seats in one account group (the drained one first),
/// a Codex Sol seat whose raw quality is above Opus, and a Grok seat whose
/// raw quality the test sets.
fn two_claude_seats_yaml(tag: &str, log: &std::path::Path, grok_quality: f64) -> String {
    let state = temp_state_file(tag);
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        format!(
            "models:\n\
             \x20 - {{ id: opus, default_quality: 2.90 }}\n\
             \x20 - {{ id: gpt-6.1-sol, default_quality: 3.30 }}\n\
             \x20 - {{ id: grok-4.7, default_quality: {grok_quality} }}\n"
        ),
    )
    .unwrap();
    let log = log.display().to_string();
    let env = [("MOCK_LOG", log.as_str())];
    // Reserves (10% on the drained seat, 20% on the fresh one) need a live
    // usage source; the test installs the cordon the poller would derive.
    let mut drained = agent_yaml("claude@drained", &[("opus", 3)], &env);
    drained.push_str("    preference: 0.1\n    account_priority: 0\n");
    let mut fresh = agent_yaml("claude@fresh", &[("opus", 3)], &env);
    fresh.push_str("    preference: 0.1\n    account_priority: 1\n");
    format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         router: planner\nrouters:\n  planner:\n    \
         implementation_candidates: [\"*gpt-6.1-sol\", \"*opus*\", \"*grok*\"]\n    \
         model_boosts:\n      \
         - {{ pattern: \"*opus*\", planning: 3.0, implementation: 3.0 }}\n      \
         - {{ pattern: \"*gpt-6.1-sol\", planning: 2.0, implementation: 2.0 }}\n\
         agents:\n{drained}{}{fresh}{}",
        state.display(),
        scores.display(),
        agent_yaml("codex@seat", &[("gpt-6.1-sol", 3)], &env),
        agent_yaml("grok@seat", &[("grok-4.7", 1)], &env),
    )
}

/// Every Claude seat past its reserve, as the poller cordons them.
fn cordon_both_claude_seats(shared: &kory_router::session::Shared) {
    let cordon = kory_router::headroom::UsageCordon {
        reason: "Weekly usage limit reached (10% capacity reserved)".to_string(),
        resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
        resets_at_rfc3339: "2099-01-01T00:00:00+00:00".to_string(),
        soft: true,
    };
    shared
        .headroom
        .lock()
        .unwrap()
        .set_usage_cordons(std::collections::HashMap::from([
            (CandidateId::new("claude@drained", "opus"), cordon.clone()),
            (CandidateId::new("claude@fresh", "opus"), cordon),
        ]));
}

/// Pin the session to the drained seat in the implementation phase, as the
/// operator's planner parent was.
async fn pin_drained_seat(
    cx: &ConnectionTo<AgentPeer>,
    shared: &kory_router::session::Shared,
) -> Result<String, AcpError> {
    let sid = new_session(cx).await?.session_id.0.to_string();
    prompt_text(cx, &sid, "[router: candidate=claude@drained/opus]\nwarm up").await?;
    shared.with_session(&sid, |s| {
        s.planner_phase = Some(kory_router::config::PlannerPhase::Implementation)
    });
    assert_eq!(
        pinned(shared, &sid),
        CandidateId::new("claude@drained", "opus")
    );
    Ok(sid)
}

/// The drained seat is past its weekly reserve: a soft cordon, exactly what
/// the poller installs for "Weekly usage limit reached (10% capacity
/// reserved)". The fresh seat is at 21% of its week.
fn cordon_drained_seat(shared: &kory_router::session::Shared) {
    let mut headroom = shared.headroom.lock().unwrap();
    headroom.set_usage_cordons(std::collections::HashMap::from([(
        CandidateId::new("claude@drained", "opus"),
        kory_router::headroom::UsageCordon {
            reason: "Weekly usage limit reached (10% capacity reserved)".to_string(),
            resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
            resets_at_rfc3339: "2099-01-01T00:00:00+00:00".to_string(),
            soft: true,
        },
    )]));
    headroom.set_polled_availability(
        [(
            CandidateId::new("claude@fresh", "opus"),
            plan_availability(0.79, false),
        )]
        .into(),
    );
}

fn pinned(shared: &kory_router::session::Shared, sid: &str) -> CandidateId {
    shared
        .with_session(sid, |s| s.pin.as_ref().unwrap().candidate.clone())
        .unwrap()
}

/// One Claude seat capped: the planner router ranks the sibling Claude seat
/// first (same Opus, same +3 boost, the next account in order), so the
/// escape lands there and never on Codex while a Claude seat has headroom.
#[tokio::test]
async fn usage_cordon_escape_moves_to_the_sibling_account_seat_before_another_provider() {
    let log = temp_log("cordon-sibling-seat");
    let yaml = two_claude_seats_yaml("cordon-sibling-seat", &log, 2.0);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = pin_drained_seat(&cx, &shared).await?;

        cordon_drained_seat(&shared);
        prompt_text(&cx, &sid, "continue the work").await?;
        let text = agent_text(&observed, &sid);
        assert_eq!(
            pinned(&shared, &sid),
            CandidateId::new("claude@fresh", "opus"),
            "a capped seat escapes to the same model on the next account, \
             never to Codex while a Claude seat has headroom: {text}"
        );
        assert!(
            !text.contains("codex@seat"),
            "Codex was never a target: {text}"
        );
        Ok(())
    })
    .await;
}

/// Both Claude seats capped and Grok's raw quality above Sol's: the planner
/// router's +2 Sol boost decides, so the escape lands on Sol. The rule the
/// escape used to apply by itself (raw-quality max) would have taken Grok.
#[tokio::test]
async fn usage_cordon_escape_with_every_claude_seat_capped_follows_the_planner_boost() {
    let log = temp_log("cordon-planner-boost");
    let yaml = two_claude_seats_yaml("cordon-planner-boost", &log, 3.6);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = pin_drained_seat(&cx, &shared).await?;

        cordon_both_claude_seats(&shared);
        prompt_text(&cx, &sid, "continue the work").await?;
        let text = agent_text(&observed, &sid);
        assert_eq!(
            pinned(&shared, &sid),
            CandidateId::new("codex@seat", "gpt-6.1-sol"),
            "the planner boost, not raw quality, picks the escape: {text}"
        );
        Ok(())
    })
    .await;
}

/// A planner coordinator on two Claude accounts, each serving Fable and Opus.
/// Opus is cheaper and close enough in quality that the planner score picks
/// it for routine coordination; only a human pick puts the session on Fable.
fn picked_fable_coordinator_yaml(tag: &str) -> String {
    let state = temp_state_file(tag);
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: fable, default_quality: 3.00 }\n\
         \x20 - { id: opus, default_quality: 2.90 }\n",
    )
    .unwrap();
    let mut home = agent_yaml("claude@home", &[("fable", 5), ("opus", 3)], &[]);
    home.push_str("    account_priority: 0\n");
    let mut main = agent_yaml("claude@main", &[("fable", 5), ("opus", 3)], &[]);
    main.push_str("    account_priority: 1\n");
    format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         router: planner\nrouters:\n  planner:\n    \
         planning_candidates: [\"*fable*\", \"*opus*\"]\n    \
         implementation_candidates: [\"*opus*\"]\n\
         agents:\n{home}{main}",
        state.display(),
        scores.display(),
    )
}

fn reserve_cordon(
    seats: &[CandidateId],
) -> std::collections::HashMap<CandidateId, kory_router::headroom::UsageCordon> {
    seats
        .iter()
        .map(|seat| {
            (
                seat.clone(),
                kory_router::headroom::UsageCordon {
                    reason: "5-hour usage limit reached (5% capacity reserved)".to_string(),
                    resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
                    resets_at_rfc3339: "2099-01-01T00:00:00+00:00".to_string(),
                    soft: true,
                },
            )
        })
        .collect()
}

/// The 2026-11-12 coordinator: the owner picked Fable, the account serving it
/// hit its 5-hour reserve, and the next turn ran on Opus because the planner
/// score preferred it, while the other account still served Fable. The pick
/// names the model, so it moves to Fable on the other account and stays a
/// human pick there.
#[tokio::test]
async fn a_coordinator_human_pick_moves_to_another_account_not_to_the_planner_score() {
    let yaml = picked_fable_coordinator_yaml("pick-beats-score");
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let home_fable = CandidateId::new("claude@home", "fable");
        let main_fable = CandidateId::new("claude@main", "fable");

        // Control: with Fable on the home account unavailable, the planner
        // score alone chooses the cheaper Opus.
        let control = new_coordinator_session(&cx).await?;
        coordinator_prompt(
            &cx,
            &control,
            "[router: exclude=claude@home/fable]\nReview Sub-tasks",
        )
        .await?;
        assert_eq!(pinned(&shared, &control).model, "opus");

        let sid = new_coordinator_session(&cx).await?;
        coordinator_prompt(
            &cx,
            &sid,
            "[router: candidate=claude@home/fable]\nReview Sub-tasks",
        )
        .await?;
        assert_eq!(pinned(&shared, &sid), home_fable);

        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(reserve_cordon(std::slice::from_ref(&home_fable)));
        for _ in 0..2 {
            coordinator_prompt(&cx, &sid, "Review Sub-tasks").await?;
            let text = agent_text(&observed, &sid);
            assert_eq!(pinned(&shared, &sid), main_fable, "{text}");
            assert!(
                shared.with_session(&sid, |s| s.pin_user_pick).unwrap(),
                "the moved pick is still the human's: {text}"
            );
        }
        let text = agent_text(&observed, &sid);
        assert!(!text.contains("echo:opus:"), "a turn ran on Opus: {text}");
        Ok(())
    })
    .await;
}

/// A human pick that no account can serve is not replaced silently: the
/// session says the pick cannot run, the turn routes automatically, and the
/// session returns to the pick, still a human pick, once its seat recovers.
#[tokio::test]
async fn a_human_pick_no_account_can_serve_is_disclosed_and_restored_on_recovery() {
    let yaml = picked_fable_coordinator_yaml("pick-cannot-run");
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let home_fable = CandidateId::new("claude@home", "fable");
        let sid = new_coordinator_session(&cx).await?;
        coordinator_prompt(
            &cx,
            &sid,
            "[router: candidate=claude@home/fable]\nReview Sub-tasks",
        )
        .await?;

        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(reserve_cordon(&[
                home_fable.clone(),
                CandidateId::new("claude@main", "fable"),
            ]));
        coordinator_prompt(&cx, &sid, "Review Sub-tasks").await?;
        let text = agent_text(&observed, &sid);
        assert_eq!(pinned(&shared, &sid).model, "opus", "{text}");
        assert!(
            text.contains("your pick claude@home/fable cannot run"),
            "the session names the pick it could not honor: {text}"
        );

        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(std::collections::HashMap::new());
        coordinator_prompt(&cx, &sid, "Review Sub-tasks").await?;
        assert_eq!(pinned(&shared, &sid), home_fable);
        assert!(shared.with_session(&sid, |s| s.pin_user_pick).unwrap());
        Ok(())
    })
    .await;
}

/// A skill-elevated pin escapes inside its skill's candidates, in the
/// route's own order: `first-match` names m1 before m2, although `auto`
/// would rank m2 (higher quality, cheaper) first.
#[tokio::test]
async fn usage_cordon_escape_of_a_skill_pin_follows_the_route_order() {
    let state = temp_state_file("cordon-skill-order");
    let log = temp_log("cordon-skill-order");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m3, default_quality: 2.90 }\n\
         \x20 - { id: m1, default_quality: 2.00 }\n\
         \x20 - { id: m2, default_quality: 3.30 }\n",
    )
    .unwrap();
    let env = [("MOCK_LOG", log.to_str().unwrap())];
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         skill_routing:\n  - pattern: review-branch\n    selection: first-match\n\
         \x20   candidates: [\"*m3*\", \"*m1*\", \"*m2*\"]\nagents:\n{}{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m3", 3)], &env),
        agent_yaml("b", &[("m1", 2)], &env),
        agent_yaml("c", &[("m2", 1)], &env),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m3]\nwarm up").await?;
        prompt_text(&cx, &sid, "Run /review-branch").await?;
        assert_eq!(
            shared
                .with_session(&sid, |s| s.elevation_skill.clone())
                .flatten()
                .as_deref(),
            Some("review-branch")
        );
        assert_eq!(pinned(&shared, &sid), CandidateId::new("a", "m3"));

        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(std::collections::HashMap::from([(
                CandidateId::new("a", "m3"),
                kory_router::headroom::UsageCordon {
                    reason: "Weekly usage limit reached".to_string(),
                    resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
                    resets_at_rfc3339: "2099-01-01T00:00:00+00:00".to_string(),
                    soft: false,
                },
            )]));
        prompt_text(&cx, &sid, "continue the work").await?;
        let text = agent_text(&observed, &sid);
        assert_eq!(
            pinned(&shared, &sid),
            CandidateId::new("b", "m1"),
            "the skill route's order picks the escape: {text}"
        );
        Ok(())
    })
    .await;
}

/// A planner parent is driven by router-owned wake turns, and its human
/// prompts queue behind them; neither enters `dispatch_prompt`. The cordon
/// escape must run on those turns too, or a capped seat is never left.
#[tokio::test]
async fn usage_cordon_escape_runs_on_router_owned_wake_turns() {
    let log = temp_log("cordon-wake-turn");
    let yaml = two_claude_seats_yaml("cordon-wake-turn", &log, 2.0);
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = pin_drained_seat(&cx, &shared).await?;

        cordon_drained_seat(&shared);
        kory_router::planner_workflow::ensure(&shared, &sid).unwrap();
        kory_router::planner_workflow::mutate(&shared, &sid, |run| {
            run.wakes.insert(
                "work-1:attempt-1".into(),
                kory_router::planner_workflow::Wake {
                    reason: "child state: Finished".into(),
                    work_id: "work-1".into(),
                    ..Default::default()
                },
            );
            Ok(())
        })
        .unwrap();

        let events = wait_for_mock_prompt(&log, "[Router-owned child wake]").await;
        let wake = events
            .iter()
            .find(|event| {
                event["event"] == "prompt"
                    && event["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("[Router-owned child wake]"))
            })
            .unwrap();
        assert_eq!(
            wake["agent"], "claude@fresh",
            "the wake turn ran on the sibling seat, not the capped one: {wake}"
        );
        assert_eq!(
            pinned(&shared, &sid),
            CandidateId::new("claude@fresh", "opus")
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn delegate_children_inherit_run_label_and_parent() {
    // A labelled session that delegates gets a linked sub-session row that
    // carries the parent's run label.
    let state = temp_state_file("label-deleg");
    let log = temp_log("label-deleg");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true, max_concurrent: 3 }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "cheap",
            &[("haiku", 1)],
            &[
                ("MOCK_LOG", &log.display().to_string()),
                ("MOCK_SESSION_MODES", "default,bypassPermissions"),
            ]
        )
        .replace(
            "    models:\n",
            "    mode_map: { auto: bypassPermissions }\n    models:\n",
        ),
        agent_yaml("fancy", &[("opus", 3)], &[]),
    );
    let state_path = state.clone();
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // A label directive whose prompt also drives the mock to actually call
        // delegate_task.
        prompt_text(
            &cx,
            &sid,
            "[router: label=nightly]\nhandle it\nDELEGATE:do the subtask",
        )
        .await?;
        let db = open_state(&state_path);
        let parent = db.get(&sid).expect("parent row");
        assert_eq!(parent.run_label.as_deref(), Some("nightly"));
        let children: Vec<_> = db
            .all()
            .into_iter()
            .filter(|(_, s)| s.parent_session_id.as_deref() == Some(sid.as_str()))
            .collect();
        assert_eq!(children.len(), 1, "one delegate row linked to the parent");
        let (_, child) = &children[0];
        assert_eq!(child.kind, "delegate");
        assert_eq!(
            child.run_label.as_deref(),
            Some("nightly"),
            "delegate child inherits the run label"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn low_confidence_pin_auto_upgrades_to_a_more_capable_model() {
    let state = temp_state_file("upgrade");
    // Score table: a/m1 is under-powered (0.40, below the 0.55 default
    // threshold), b/m2 is capable (0.90). Pinning a/m1 should trigger an
    // auto-upgrade to b/m2 on the following prompt.
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, default_quality: 0.40 }\n\
         \x20 - { id: m2, default_quality: 0.90 }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: true }}\nagents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Pin the under-powered model explicitly.
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nfirst turn").await?;
        // Next prompt: the queued auto-upgrade fires before forwarding.
        let resp = prompt_text(&cx, &sid, "second turn").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("below threshold"),
            "auto-upgrade disclosed: {text}"
        );
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "upgraded to the capable model: {text}"
        );
        assert!(
            text.contains("echo:m2:"),
            "ran on the capable model: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn low_confidence_pin_upgrades_across_a_compressed_gap_when_nothing_else_qualifies() {
    let state = temp_state_file("upgrade-compressed");
    // Two peers scored within a hair of each other:
    // b/m2 sits only 0.02 above a/m1 on the raw 0.5..3.5 scale — normalized
    // ~0.007, well under the +0.05 real-upgrade margin. a/m1's 0.85 puts the
    // pinned session's confidence at (0.85−0.5)/(1.2−0.5) = 0.50, below the
    // 0.55 default threshold, so auto-upgrade fires — and its only possible
    // target is the compressed sibling.
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, default_quality: 0.85 }\n\
         \x20 - { id: m2, default_quality: 0.87 }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: true }}\nagents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nfirst turn").await?;
        let resp = prompt_text(&cx, &sid, "second turn").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "upgraded across the compressed gap despite missing the +0.05 margin: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn auto_upgrade_is_off_by_default_and_keeps_the_pinned_model() {
    // Live bug: a Grok pin was auto-upgraded to Opus on an automated relay
    // nudge ("confidence 0.25 below threshold 0.40") — a full summarize +
    // re-pin that dropped the live context onto a model the provider then
    // rejected. The engine is opt-in now: no `auto_upgrade` key, no switch.
    let state = temp_state_file("noupgrade");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, default_quality: 0.40 }\n\
         \x20 - { id: m2, default_quality: 0.90 }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/m1]\nfirst turn").await?;
        let resp = prompt_text(&cx, &sid, "second turn").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("below threshold") && !text.contains("switched"),
            "no upgrade happened: {text}"
        );
        assert!(text.contains("echo:m1:second turn"), "stayed on m1: {text}");
        Ok(())
    })
    .await;
}

// ======================================================================
// escalation router
// ======================================================================

/// Score table making `b/m2` strong (0.90) and `a/m1` weak (0.40), so `b` is a
/// valid escalation target above `a`. Optionally a mid-tier `c/m3` (0.70).
fn escalation_scores(tag: &str, with_mid: bool) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "router-acp-escscores-{tag}-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    let mid = if with_mid {
        "  - { id: m3, default_quality: 0.70 }\n"
    } else {
        ""
    };
    std::fs::write(
        &p,
        format!(
            "models:\n\
             \x20 - {{ id: m2, default_quality: 0.90 }}\n{mid}\
             \x20 - {{ id: m1, default_quality: 0.40 }}\n"
        ),
    )
    .unwrap();
    p
}

#[tokio::test]
async fn escalation_router_starts_on_the_cheapest_candidate() {
    let state = temp_state_file("esc-start");
    let yaml = format!(
        "state_file: {}\nrouter: escalation\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]), // cheapest by cost rank
        agent_yaml("b", &[("m2", 3)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "just say hi").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("escalation → a/m1"),
            "started cheapest: {text}"
        );
        assert!(
            text.contains("echo:m1:"),
            "ran on the cheapest model: {text}"
        );
        Ok(())
    })
    .await;
}

/// True when a mock log recorded at least one `prompt` event (the agent ran a
/// real turn), i.e. the router actually forwarded a prompt to it.
fn got_prompt(log: &PathBuf) -> bool {
    read_log(log).iter().any(|e| e["event"] == "prompt")
}

#[tokio::test]
async fn escalation_escalates_mid_turn_and_leap_skips_the_intermediate() {
    let state = temp_state_file("esc-mid");
    let scores = escalation_scores("mid", true); // a=0.4, c=0.7, b=0.9
    let (logc, logb) = (temp_log("esc-mid-c"), temp_log("esc-mid-b"));
    let yaml = format!(
        "state_file: {}\nscore_table: {}\nrouter: escalation\ndelegation: {{ enabled: false }}\n\
         routers:\n  escalation:\n    escalation_path: leap\n    escalate_after_reads: 3\n\
         agents:\n{}{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml(
            "c",
            &[("m3", 2)],
            &[("MOCK_LOG", &logc.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 3)],
            &[("MOCK_LOG", &logb.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // A task that looks simple but investigates heavily (5 reads > threshold
        // 3) before producing any output → mid-turn escalation.
        let resp = prompt_text(
            &cx,
            &sid,
            "READFILE:/a\nREADFILE:/b\nREADFILE:/c\nREADFILE:/d\nREADFILE:/e\ninvestigate this",
        )
        .await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("escalation → a/m1"), "started cheap: {text}");
        // `leap` jumps straight to the strongest, skipping the mid tier.
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "leaped mid-turn to the strongest model: {text}"
        );
        assert!(got_prompt(&logb), "strongest model b/m2 ran the replay");
        assert!(!got_prompt(&logc), "leap skipped the intermediate tier c");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn escalation_before_side_effects_false_disables_mid_turn() {
    let state = temp_state_file("esc-noeff");
    let scores = escalation_scores("noeff", false);
    let (loga, logb) = (temp_log("esc-noeff-a"), temp_log("esc-noeff-b"));
    let yaml = format!(
        "state_file: {}\nscore_table: {}\nrouter: escalation\ndelegation: {{ enabled: false }}\n\
         routers:\n  escalation:\n    escalate_before_side_effects: false\n    escalate_after_reads: 3\n\
         agents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &loga.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &logb.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(
            &cx,
            &sid,
            "READFILE:/a\nREADFILE:/b\nREADFILE:/c\nREADFILE:/d\ninvestigate this",
        )
        .await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        // Reads alone must NOT escalate when mid-turn is off; stays on cheap.
        assert!(!text.contains("switched"), "no mid-turn escalation: {text}");
        assert!(got_prompt(&loga), "cheap model a/m1 ran");
        assert!(!got_prompt(&logb), "strong model b/m2 never ran");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn escalation_ladder_steps_one_tier_up() {
    let state = temp_state_file("esc-ladder");
    let scores = escalation_scores("ladder", true); // a=0.4, c=0.7, b=0.9
    let (logc, logb) = (temp_log("esc-ladder-c"), temp_log("esc-ladder-b"));
    let yaml = format!(
        "state_file: {}\nscore_table: {}\nrouter: escalation\ndelegation: {{ enabled: false }}\n\
         routers:\n  escalation:\n    escalation_path: ladder\n    escalate_after_reads: 3\n    max_escalations: 1\n\
         agents:\n{}{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml(
            "c",
            &[("m3", 2)],
            &[("MOCK_LOG", &logc.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 3)],
            &[("MOCK_LOG", &logb.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(
            &cx,
            &sid,
            "READFILE:/a\nREADFILE:/b\nREADFILE:/c\nREADFILE:/d\ninvestigate this",
        )
        .await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        // Ladder goes to the NEXT tier up (c/0.70), not straight to b/0.90.
        // Capped at one escalation so it stops at c (proving the single step).
        assert!(
            text.contains("switched a/m1 → c/m3"),
            "ladder stepped one tier up: {text}"
        );
        assert!(got_prompt(&logc), "mid-tier c ran the replay");
        assert!(
            !got_prompt(&logb),
            "ladder stepped to c, not straight to the top b"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn escalation_post_turn_on_max_tokens_stop() {
    let state = temp_state_file("esc-post");
    let scores = escalation_scores("post", false);
    let yaml = format!(
        "state_file: {}\nscore_table: {}\nrouter: escalation\ndelegation: {{ enabled: false }}\n\
         routers:\n  escalation:\n    escalation_path: leap\n    escalate_before_side_effects: false\n\
         agents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // First turn ends with max-tokens on the cheap model → queues escalation.
        let r1 = prompt_text(&cx, &sid, "MAXTOKENS do the thing").await?;
        assert_eq!(r1.stop_reason, StopReason::MaxTokens);
        // Next turn fires the queued escalation before forwarding.
        let r2 = prompt_text(&cx, &sid, "continue").await?;
        assert_eq!(r2.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "post-turn escalation happened: {text}"
        );
        assert!(text.contains("echo:m2:"), "ran on the strong model: {text}");
        assert!(
            text.contains("continue"),
            "the continuation prompt was forwarded: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn demotion_expires_an_escalated_pin_after_quiet_turns() {
    let state = temp_state_file("demote");
    let scores = escalation_scores("demote", false);
    let yaml = format!(
        "state_file: {}\nscore_table: {}\nrouter: escalation\ndelegation: {{ enabled: false }}\n\
         demotion: {{ after_quiet_turns: 2 }}\n\
         routers:\n  escalation:\n    escalation_path: leap\n    escalate_before_side_effects: false\n\
         agents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Turn 1: max-tokens on the cheap model → queues an escalation.
        let r1 = prompt_text(&cx, &sid, "MAXTOKENS do the thing").await?;
        assert_eq!(r1.stop_reason, StopReason::MaxTokens);
        // Turn 2: the escalation fires; a clean turn on the strong model
        // (quiet 1 of 2).
        let r2 = prompt_text(&cx, &sid, "continue").await?;
        assert_eq!(r2.stop_reason, StopReason::EndTurn);
        // Turn 3: second clean turn — the demotion clock expires the verdict.
        let r3 = prompt_text(&cx, &sid, "keep going").await?;
        assert_eq!(r3.stop_reason, StopReason::EndTurn);
        // Turn 4: the queued demotion fires before forwarding; the prompt
        // lands back on the cheap model.
        let r4 = prompt_text(&cx, &sid, "poll status").await?;
        assert_eq!(r4.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "escalation happened first: {text}"
        );
        assert!(
            text.contains("demoting to a/m1"),
            "demotion was disclosed: {text}"
        );
        assert!(
            text.contains("switched b/m2 → a/m1"),
            "demotion switch happened: {text}"
        );
        assert!(
            text.contains("echo:m1:") && text.contains("poll status"),
            "the post-demotion prompt ran on the cheap model: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn demotion_disabled_by_default_keeps_the_escalated_pin() {
    let state = temp_state_file("demote-off");
    let scores = escalation_scores("demote-off", false);
    let yaml = format!(
        "state_file: {}\nscore_table: {}\nrouter: escalation\ndelegation: {{ enabled: false }}\n\
         routers:\n  escalation:\n    escalation_path: leap\n    escalate_before_side_effects: false\n\
         agents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let _ = prompt_text(&cx, &sid, "MAXTOKENS do the thing").await?;
        for p in ["continue", "keep going", "poll status", "one more"] {
            let r = prompt_text(&cx, &sid, p).await?;
            assert_eq!(r.stop_reason, StopReason::EndTurn);
        }
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("demoting to"),
            "no demotion without `demotion.after_quiet_turns`: {text}"
        );
        Ok(())
    })
    .await;
}

/// Build an escalation config that isolates one trigger (others disabled).
fn esc_yaml(state: &std::path::Path, scores: &std::path::Path, body: &str, logb: &str) -> String {
    format!(
        "state_file: {}\nscore_table: {}\nrouter: escalation\ndelegation: {{ enabled: false }}\n\
         routers:\n  escalation:\n    escalation_path: leap\n{body}\
         agents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
        agent_yaml("b", &[("m2", 2)], &[("MOCK_LOG", logb)]),
    )
}

// These drive the REAL `session/update` tool_call path (via the mock's `TOOL:`
// directive), the path claude-agent-acp actually uses — the coverage gap that
// let the mid-turn bug ship.

#[tokio::test]
async fn escalation_mid_turn_on_tool_call_reads() {
    let state = temp_state_file("esc-treads");
    let scores = escalation_scores("treads", false);
    let logb = temp_log("esc-treads-b");
    // read-volume only: activity/failure off.
    let body = "    escalate_after_reads: 3\n    escalate_after_tool_calls: 0\n    escalate_after_tool_failures: 0\n    escalate_on_max_tokens: false\n    escalate_on_refusal: false\n";
    let yaml = esc_yaml(&state, &scores, body, &logb.display().to_string());
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // 8 genuine tool_call reads (no side effect) → escalate at 3.
        let prompt = "TOOL:read\n".repeat(8) + "investigate";
        let resp = prompt_text(&cx, &sid, &prompt).await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "read-volume escalated: {text}"
        );
        assert!(got_prompt(&logb), "strong model ran");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn escalation_read_only_bash_counts_as_investigation() {
    // Regression for the hickory-ai6 bug: `ls … 2>/dev/null || echo` is
    // read-only and must count toward the read trigger, not close the window.
    let state = temp_state_file("esc-robash");
    let scores = escalation_scores("robash", false);
    let logb = temp_log("esc-robash-b");
    let body = "    escalate_after_reads: 3\n    escalate_after_tool_calls: 0\n    escalate_after_tool_failures: 0\n    escalate_on_max_tokens: false\n    escalate_on_refusal: false\n";
    let yaml = esc_yaml(&state, &scores, body, &logb.display().to_string());
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let prompt = "TOOL:exec:ls -la /tmp 2>/dev/null || echo nope\n".repeat(8) + "investigate";
        let resp = prompt_text(&cx, &sid, &prompt).await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "read-only shell counted as investigation and escalated: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn escalation_mid_turn_on_tool_call_volume_despite_side_effects() {
    // The hickory-ai6 case: a turn grinding through many tool calls (with
    // edits/side effects) must escalate on total volume, not need pre-side-
    // effect reads.
    let state = temp_state_file("esc-vol");
    let scores = escalation_scores("vol", false);
    let logb = temp_log("esc-vol-b");
    let body = "    escalate_after_tool_calls: 5\n    escalate_after_reads: 0\n    escalate_after_tool_failures: 0\n    escalate_on_max_tokens: false\n    escalate_on_refusal: false\n";
    let yaml = esc_yaml(&state, &scores, body, &logb.display().to_string());
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // 12 edits (all side effects) → activity trigger fires at 5.
        let prompt = "TOOL:edit\n".repeat(12) + "keep grinding";
        let resp = prompt_text(&cx, &sid, &prompt).await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "tool-call volume escalated despite side effects: {text}"
        );
        assert!(got_prompt(&logb), "strong model ran");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn escalation_mid_turn_on_tool_failures() {
    let state = temp_state_file("esc-fail");
    let scores = escalation_scores("fail", false);
    let logb = temp_log("esc-fail-b");
    let body = "    escalate_after_tool_failures: 3\n    escalate_after_reads: 0\n    escalate_after_tool_calls: 0\n    escalate_on_max_tokens: false\n    escalate_on_refusal: false\n";
    let yaml = esc_yaml(&state, &scores, body, &logb.display().to_string());
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let prompt = "TOOL:fail\n".repeat(6) + "thrash";
        let resp = prompt_text(&cx, &sid, &prompt).await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "tool-failure churn escalated mid-turn: {text}"
        );
        assert!(got_prompt(&logb), "strong model ran");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn escalation_escalates_across_a_compressed_gap_when_nothing_else_qualifies() {
    // Two peers scored within a hair of each other:
    // b/m2 sits only 0.02 above a/m1 on the raw scale — normalized well under
    // the +0.05 real-upgrade margin `escalation_target` prefers — so a bug
    // that survives multiple rounds of thrashing must still be able to climb
    // onto the compressed-ahead sibling instead of getting stuck.
    let state = temp_state_file("esc-fail-compressed");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-escscores-compressed-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m2, default_quality: 1.42 }\n\
         \x20 - { id: m1, default_quality: 1.40 }\n",
    )
    .unwrap();
    let logb = temp_log("esc-fail-compressed-b");
    let body = "    escalate_after_tool_failures: 3\n    escalate_after_reads: 0\n    escalate_after_tool_calls: 0\n    escalate_on_max_tokens: false\n    escalate_on_refusal: false\n";
    let yaml = esc_yaml(&state, &scores, body, &logb.display().to_string());
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let prompt = "TOOL:fail\n".repeat(6) + "thrash";
        let resp = prompt_text(&cx, &sid, &prompt).await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched a/m1 → b/m2"),
            "tool-failure churn escalated across the compressed gap: {text}"
        );
        assert!(got_prompt(&logb), "compressed-ahead model ran");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn escalation_initial_router_delegates_the_start() {
    // `initial_router: auto` starts on auto's pick (quality-weighted) instead
    // of the cheapest, then escalation applies from there.
    let state = temp_state_file("esc-init");
    // auto with pure quality picks the highest-quality candidate.
    let yaml = format!(
        "state_file: {}\nrouter: escalation\ndelegation: {{ enabled: false }}\n\
         routers:\n  escalation:\n    initial_router: auto\n  auto: {{ cost_quality_tradeoff: 0 }}\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml("cheap", &[("haiku", 1)], &[]),
        agent_yaml("strong", &[("opus", 3)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "hello").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        // Delegated to auto (pure quality) → starts on the STRONG model, not cheapest.
        assert!(
            text.contains("escalation → strong/opus"),
            "delegated start to auto's pick: {text}"
        );
        assert!(
            text.contains("delegated to `auto`"),
            "disclosure notes delegation: {text}"
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Milestone 7: lifecycle odds and ends
// ======================================================================

#[tokio::test]
async fn close_unpinned_session_removes_router_state() {
    let state = temp_state_file("close");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;
        // The session is gone: prompting it errors.
        let err = prompt_text(&cx, &sid, "gone").await.unwrap_err();
        assert!(format!("{err}").contains("unknown session"), "got: {err}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn pre_pin_set_mode_is_deferred_and_applied_at_pin() {
    // goose sets its GOOSE_MODE via session/set_mode immediately after
    // session/new, before any prompt. The router must accept it and apply it
    // to the downstream session once pinned.
    let state = temp_state_file("mode-defer");
    let log = temp_log("mode-defer");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[
                ("MOCK_SESSION_MODES", "default,auto"),
                ("MOCK_LOG", &log.display().to_string()),
            ],
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();

        // Pre-pin set_mode must succeed (goose aborts the session otherwise).
        cx.send_request(
            agent_client_protocol::schema::v1::SetSessionModeRequest::new(
                sid.clone(),
                "auto".to_string(),
            ),
        )
        .block_task()
        .await?;
        // Nothing reached the downstream yet.
        assert!(!read_log(&log).iter().any(|e| e["event"] == "set_mode"));

        let resp = prompt_text(&cx, &sid, "after mode").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &sid).contains("echo:m1:after mode"));

        // The deferred mode was applied to the pinned downstream session.
        let set_modes: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "set_mode")
            .collect();
        assert_eq!(set_modes.len(), 1, "{set_modes:?}");
        assert_eq!(set_modes[0]["modeId"], "auto");
        Ok(())
    })
    .await;
}

/// A client that never sets a mode (goose's `run --no-session`, 2026-11-11: every Linux Chordzy
/// LLM smoke routed to Codex kept its sandboxed default, with no network) gets the configured
/// `default_mode`, translated through `mode_map` exactly like a client-requested mode.
#[tokio::test]
async fn a_session_without_a_client_mode_gets_the_configured_default_mode() {
    let state = temp_state_file("mode-default");
    let log = temp_log("mode-default");
    let yaml = format!(
        "state_file: {}\ndefault_mode: auto\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[
                ("MOCK_SESSION_MODES", "default,agent-full-access"),
                ("MOCK_LOG", &log.display().to_string()),
            ],
        )
        .replace(
            "    model_selection:",
            "    mode_map: { auto: agent-full-access }\n    model_selection:"
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "no client mode").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &sid).contains("echo:m1:no client mode"));
        let set_modes: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "set_mode")
            .collect();
        assert_eq!(set_modes.len(), 1, "{set_modes:?}");
        assert_eq!(set_modes[0]["modeId"], "agent-full-access");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn pre_pin_set_mode_with_mode_map_translation() {
    let state = temp_state_file("mode-map");
    let log = temp_log("mode-map");
    // The client asks for `auto`; this agent only has `yolo`, and the config
    // translates auto -> yolo.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[
                ("MOCK_SESSION_MODES", "default,yolo"),
                ("MOCK_LOG", &log.display().to_string()),
            ],
        )
        .replace(
            "    model_selection:",
            "    mode_map: { auto: yolo }\n    model_selection:"
        )
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        cx.send_request(
            agent_client_protocol::schema::v1::SetSessionModeRequest::new(
                sid.clone(),
                "auto".to_string(),
            ),
        )
        .block_task()
        .await?;
        prompt_text(&cx, &sid, "mapped").await?;
        let set_modes: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "set_mode")
            .collect();
        assert_eq!(set_modes.len(), 1, "{set_modes:?}");
        assert_eq!(set_modes[0]["modeId"], "yolo");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn unsupported_mode_is_skipped_without_failing_the_session() {
    let state = temp_state_file("mode-skip");
    let log = temp_log("mode-skip");
    // Downstream advertises no modes at all: set_mode still succeeds
    // upstream (pre- and post-pin), and nothing is forwarded.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())],
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        cx.send_request(
            agent_client_protocol::schema::v1::SetSessionModeRequest::new(
                sid.clone(),
                "auto".to_string(),
            ),
        )
        .block_task()
        .await?;
        let resp = prompt_text(&cx, &sid, "still works").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &sid).contains("echo:m1:still works"));
        // Post-pin unsupported mode is also lenient.
        cx.send_request(
            agent_client_protocol::schema::v1::SetSessionModeRequest::new(
                sid.clone(),
                "auto".to_string(),
            ),
        )
        .block_task()
        .await?;
        assert!(!read_log(&log).iter().any(|e| e["event"] == "set_mode"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_reloaded_session_gets_its_router_tools_back() {
    let state = temp_state_file("reload-tools");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true, candidate_hints: exact }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("fancy", &[("opus", 3)], &[("MOCK_SUPPORTS_LIFECYCLE", "1")]),
        agent_yaml("peer", &[("sonnet", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "hard integration work").await?;
        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;
        cx.send_request(agent_client_protocol::schema::v1::LoadSessionRequest::new(
            sid.clone(),
            std::env::temp_dir(),
        ))
        .block_task()
        .await?;
        prompt_text(
            &cx,
            &sid,
            "MCP_CALL:router-delegate delegate_task {\"task\":\"after reload\",\"hints\":{\"candidate\":\"peer/sonnet\"}}",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:sonnet:after reload"),
            "the reloaded parent can still delegate: {text}"
        );
        Ok(())
    })
    .await;
}

async fn run_prompt_cli(
    home: &std::path::Path,
    config: &std::path::Path,
    args: &[&str],
    timeout: Duration,
) -> std::process::Output {
    struct ChildGuard(Option<tokio::process::Child>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                support::stop_router(&mut child);
            }
        }
    }

    let mut command = tokio::process::Command::from(support::router_command());
    command
        .env("HOME", home)
        .arg("prompt")
        .arg("--config")
        .arg(config)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().expect("spawn prompt cli");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = tokio::io::AsyncReadExt::read_to_end(&mut stdout, &mut buf).await;
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = tokio::io::AsyncReadExt::read_to_end(&mut stderr, &mut buf).await;
        buf
    });
    let mut guard = ChildGuard(Some(child));
    let status = match tokio::time::timeout(timeout, guard.0.as_mut().unwrap().wait()).await {
        Ok(res) => {
            guard.0.take();
            res.expect("wait prompt cli")
        }
        Err(_) => {
            if let Some(mut child) = guard.0.take() {
                support::stop_router(&mut child);
                let _ = child.wait().await;
            }
            let out = stdout_task.await.unwrap_or_default();
            let err = stderr_task.await.unwrap_or_default();
            panic!(
                "prompt cli timed out after {timeout:?} (args={args:?})\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out),
                String::from_utf8_lossy(&err),
            );
        }
    };
    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();
    std::process::Output {
        status,
        stdout,
        stderr,
    }
}

#[tokio::test]
async fn prompt_command_answers_without_a_client_and_finds_sessions_by_provider_id() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let config = dir.path().join("router.yaml");
    std::fs::write(
        &config,
        format!(
            "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
            dir.path().join("state.db").display(),
            agent_yaml(
                "mock",
                &[("m1", 1)],
                &[
                    ("MOCK_SUPPORTS_LIFECYCLE", "1"),
                    ("HOME", &home.display().to_string()),
                ]
            )
        ),
    )
    .unwrap();
    let timeout = Duration::from_secs(30);
    let first = run_prompt_cli(&home, &config, &["--message", "hello there"], timeout).await;
    let stdout = String::from_utf8_lossy(&first.stdout);
    let stderr = String::from_utf8_lossy(&first.stderr);
    assert!(first.status.success(), "{stderr}");
    assert!(
        stdout.contains("hello there"),
        "the turn streams to stdout: {stdout}"
    );
    let router_sid = regex::Regex::new(r"kory session: (rtr-[0-9a-f-]+)")
        .unwrap()
        .captures(&stderr)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| panic!("session id reported: {stderr}"));

    // A supervisor knows only the provider session id its hooks recorded.
    let downstream = kory_router::state::StateStore::load(
        &dir.path().join("state.db"),
        kory_router::state::Retention::default(),
    )
    .get(&router_sid)
    .unwrap()
    .downstream_session_id;
    let second = run_prompt_cli(
        &home,
        &config,
        &["--session", &downstream, "--message", "again"],
        timeout,
    )
    .await;
    let second_stdout = String::from_utf8_lossy(&second.stdout);
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(second.status.success(), "resumed prompt failed: {stderr}");
    assert!(
        stderr.contains(&format!("kory session: {router_sid}")),
        "resolved by provider id: {stderr}"
    );
    assert!(
        second_stdout.contains("again"),
        "resumed turn streams to stdout: {second_stdout}"
    );
    let log = kory_router::state::StateStore::load(
        &dir.path().join("state.db"),
        kory_router::state::Retention::default(),
    )
    .log_for_all(&router_sid)
    .unwrap();
    let responses = log.iter().filter(|e| e.kind == "agent_response").count();
    assert!(
        responses >= 2,
        "headless shutdown must flush both turns' agent_response rows (found {responses})"
    );
    let unknown = run_prompt_cli(
        &home,
        &config,
        &["--session", "nope", "--message", "x"],
        timeout,
    )
    .await;
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("no router session matches `nope`"));
}

#[cfg(unix)]
#[tokio::test]
async fn prompt_command_reaps_downstream_adapter_on_sigterm() {
    struct ChildGuard(Option<tokio::process::Child>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                support::stop_router(&mut child);
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mock_log = dir.path().join("mock.jsonl");
    let config = dir.path().join("router.yaml");
    std::fs::write(
        &config,
        format!(
            "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
            dir.path().join("state.db").display(),
            agent_yaml(
                "mock",
                &[("m1", 1)],
                &[
                    ("MOCK_LOG", &mock_log.display().to_string()),
                    ("HOME", &home.display().to_string()),
                ]
            )
        ),
    )
    .unwrap();

    let mut command = tokio::process::Command::from(support::router_command());
    command
        .env("HOME", &home)
        .arg("prompt")
        .arg("--config")
        .arg(&config)
        .args(["--message", "SLEEP:30000\nstill waiting"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().expect("spawn prompt cli");
    let mut guard = ChildGuard(Some(child));

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mock_pid = loop {
        if let Ok(raw) = std::fs::read_to_string(&mock_log)
            && let Some(pid) = raw.lines().find_map(|line| {
                let v: serde_json::Value = serde_json::from_str(line).ok()?;
                (v.get("event").and_then(|e| e.as_str()) == Some("initialize"))
                    .then(|| v.get("pid").and_then(|p| p.as_u64()))
                    .flatten()
            })
        {
            break pid as i32;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "mock-agent never logged initialize before timeout"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    if let Some(mut child) = guard.0.take() {
        support::stop_router(&mut child);
        let _ = child.wait().await;
    }

    let reap_deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let alive = unsafe { libc::kill(mock_pid, 0) } == 0;
        if !alive {
            break;
        }
        if std::time::Instant::now() >= reap_deadline {
            unsafe {
                libc::kill(mock_pid, libc::SIGKILL);
            }
            panic!("downstream mock-agent pid {mock_pid} survived SIGTERM to prompt CLI");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn codex_diagnostics_are_readable_live_and_on_replay() {
    use serde_json::{Value, json};

    let state = temp_state_file("codex-diagnostics");
    let log = temp_log("codex-diagnostics");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "codex",
            &[("gpt-5.6", 1)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let notice = |title: &str, detail: &str| {
            json!({"sessionUpdate":"notice", "severity":"warning",
                   "title":title, "description":detail})
        };
        let delta = |id: &str, text: &str| {
            let mut update = json!({"sessionUpdate":"tool_call_update", "toolCallId":id,
                   "_meta":{"terminal_output_delta":{"terminal_id":id, "data":text}}});
            if id == "failed-b" {
                update["content"] = json!([{"type":"terminal", "terminalId":id}]);
            }
            update
        };
        let finish = |id: &str, status: &str, code: i32| {
            json!({"sessionUpdate":"tool_call_update", "toolCallId":id, "status":status,
                   "_meta":{"terminal_exit":{"terminal_id":id, "exit_code":code, "signal":null}}})
        };
        let script = |updates: &[Value]| format!("ACP_UPDATES:{}", json!(updates));
        let title = "PreToolUse hook blocked the tool call";
        let ordinary = format!("{title}: This sentence is from the model.\n\n");
        let legacy = json!({"sessionUpdate":"agent_message_chunk",
                            "content":{"type":"text", "text":format!("{title}: Check the file.\n\n")}});
        let mut updates = vec![notice(title, "Check the file."), legacy];
        for id in ["ok", "failed-a", "failed-b"] {
            let mut update = json!({"sessionUpdate":"tool_call", "toolCallId":id, "kind":"execute",
                                "name":"exec_command", "title":id, "status":"in_progress"});
            if id != "failed-b" {
                update["content"] = json!([{"type":"terminal", "terminalId":id}]);
            }
            updates.push(update);
        }
        updates.extend([
            delta("failed-a", "first "),
            delta("failed-b", "second"),
            delta("failed-a", "failure"),
            finish("failed-b", "failed", 9),
            finish("failed-a", "failed", 7),
            delta("ok", "successful output"),
            finish("ok", "completed", 0),
            json!({"sessionUpdate":"agent_message_chunk", "messageId":"model-message",
                   "content":{"type":"text", "text":ordinary}}),
        ]);
        let response = prompt_text(&cx, &sid, &script(&updates)).await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        assert!(read_log(&log).iter().any(|row|
            row["event"] == "initialize" && row["client_notices"] == true));

        // A new turn may report the same denial, even if the turn ends before
        // Codex emits any model text.
        let stop = script(&[notice(title, "Check the file."),
            notice("UserPromptSubmit hook blocked the prompt", "Change the prompt.")]);
        assert_eq!(prompt_text(&cx, &sid, &stop).await?.stop_reason, StopReason::EndTurn);
        let check_updates = || {
            let notices = notices_for(&observed, &sid);
            let details: Vec<_> = notices.iter().filter(|n| n["kind"] == "hook")
                .map(|n| n["detail"].as_str().unwrap()).collect();
            assert_eq!(details, ["Check the file.", "Check the file.", "Change the prompt."]);
            let text = agent_text(&observed, &sid);
            assert!(text.contains(&ordinary), "{text}");
            assert!(text.contains("Change the prompt."), "{text}");
            let finished: Vec<Value> = observed.lock().unwrap().updates.iter()
                .filter_map(|n| match &n.update {
                    SessionUpdate::ToolCallUpdate(update) if update.fields.status.is_some() => {
                        Some(serde_json::to_value(update).unwrap())
                    }
                    _ => None,
                }).collect();
            assert_eq!(finished.len(), 3, "{finished:?}");
            assert_eq!(finished[0]["toolCallId"], "failed-b");
            assert_eq!(finished[0]["content"][0]["terminalId"], "failed-b");
            assert_eq!(finished[0]["content"][1]["content"]["text"], "Command exited with code 9.\n\nsecond");
            assert_eq!(finished[1]["toolCallId"], "failed-a");
            assert_eq!(finished[1]["content"][1]["content"]["text"], "Command exited with code 7.\n\nfirst failure");
            assert_eq!(finished[2]["toolCallId"], "ok");
            assert!(finished[2].get("content").is_none(), "{finished:?}");
        };
        check_updates();
        observed.lock().unwrap().updates.clear();
        cx.send_request(agent_client_protocol::schema::v1::LoadSessionRequest::new(
            sid.clone(), std::env::temp_dir(),
        )).block_task().await?;
        check_updates();
        Ok(())
    }).await;
}

#[tokio::test]
async fn codex_delegate_returns_diagnostics_on_each_turn() {
    use kory_router::delegate_mcp::{
        DelegateFollowupArgs, DelegateTaskArgs, run_delegate_followup, run_delegate_task,
    };
    use serde_json::json;

    let state = temp_state_file("codex-delegate-diagnostics");
    let yaml = format!(
        "state_file: {}\nauto_upgrade: {{enabled: false}}\ndelegation: {{enabled: true}}\nagents:\n{}{}",
        state.display(),
        agent_yaml("parent", &[("opus", 4)], &[]),
        agent_yaml("codex", &[("gpt-5.6", 1)], &[]),
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=parent/opus]\nprepare").await?;
        let denial = "PreToolUse hook blocked the tool call: Check the file.";
        let script = |output: &str, code: i32| {
            format!(
                "ACP_UPDATES:{}",
                json!([
                    {"sessionUpdate":"notice", "severity":"warning",
                     "title":"PreToolUse hook blocked the tool call", "description":"Check the file."},
                    {"sessionUpdate":"agent_message_chunk",
                     "content":{"type":"text", "text":format!("{denial}\n\n")}},
                    {"sessionUpdate":"tool_call_update", "toolCallId":"shell",
                     "_meta":{"terminal_output_delta":{"terminal_id":"shell", "data":output}}},
                    {"sessionUpdate":"tool_call_update", "toolCallId":"shell", "status":"failed",
                     "_meta":{"terminal_exit":{"terminal_id":"shell", "exit_code":code}}},
                    {"sessionUpdate":"agent_message_chunk", "messageId":"model-message",
                     "content":{"type":"text", "text":"Model response."}}
                ])
            )
        };
        let args = serde_json::from_value::<DelegateTaskArgs>(json!({
            "task": script("first stderr", 7),
            "keep_open": true,
            "hints": {"candidate": "codex/gpt-5.6"}
        })).unwrap();
        let first = run_delegate_task(&shared, &sid, args).await.unwrap();
        assert_eq!(first.matches(denial).count(), 1, "{first}");
        assert!(first.contains("Tool call shell: Command exited with code 7.\n\nfirst stderr"), "{first}");
        assert!(first.contains("Model response."), "{first}");
        let delegate_id = shared.live_delegates.lock().unwrap().keys().next().unwrap().clone();
        let second = run_delegate_followup(&shared, &sid, DelegateFollowupArgs {
            delegate_id,
            message: script("second stderr", 9),
            ..Default::default()
        }).await.unwrap();
        assert_eq!(second.matches(denial).count(), 1, "{second}");
        assert!(second.contains("Tool call shell: Command exited with code 9.\n\nsecond stderr"), "{second}");
        assert!(!second.contains("first stderr"), "{second}");
        Ok(())
    }).await;
}

#[tokio::test]
async fn lifecycle_list_load_delete_roundtrip() {
    let state = temp_state_file("lifecycle");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[("MOCK_SUPPORTS_LIFECYCLE", "1")])
    );
    run_test(yaml, async |cx, observed| {
        let init_resp = init(&cx).await?;
        // Downstream supports lifecycle -> the router advertises it.
        assert!(init_resp.agent_capabilities.load_session);
        assert!(
            init_resp
                .agent_capabilities
                .session_capabilities
                .list
                .is_some()
        );

        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        prompt_text(&cx, &sid, "persist me").await?;

        // session/list merges downstream lists rewritten to router ids.
        let list = cx
            .send_request(agent_client_protocol::schema::v1::ListSessionsRequest::new())
            .block_task()
            .await?;
        let listed: Vec<String> = list
            .sessions
            .iter()
            .map(|s| s.session_id.0.to_string())
            .collect();
        assert!(listed.contains(&sid), "router id in list: {listed:?}");
        // Downstream ids (mock-sess-*) never leak upstream.
        assert!(listed.iter().all(|s| s.starts_with("rtr-")), "{listed:?}");

        // Close the live session, then load it back by router id.
        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;
        let load = cx
            .send_request(agent_client_protocol::schema::v1::LoadSessionRequest::new(
                sid.clone(),
                std::env::temp_dir(),
            ))
            .block_task()
            .await?;
        assert!(load.config_options.is_some());
        // The router replays its own SQLite transcript under the router id.
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:m1:persist me"),
            "replay relayed: {text}"
        );

        // The rehydrated pin routes follow-up prompts to the same session.
        let resp = prompt_text(&cx, &sid, "after load").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let restored = agent_text(&observed, &sid);
        assert!(
            restored.contains("after load"),
            "follow-up delivered: {restored}"
        );
        assert!(restored.contains("<resumed-conversation-context>"));

        // Delete removes downstream and router state.
        cx.send_request(agent_client_protocol::schema::v1::DeleteSessionRequest::new(sid.clone()))
            .block_task()
            .await?;
        let err = prompt_text(&cx, &sid, "deleted").await.unwrap_err();
        assert!(format!("{err}").contains("unknown session"), "got: {err}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn router_lifecycle_capabilities_are_independent_of_downstream_support() {
    let state = temp_state_file("caps-adv");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[])
    );
    run_test(yaml, async |cx, _observed| {
        let init_resp = init(&cx).await?;
        let caps = &init_resp.agent_capabilities;
        assert!(caps.load_session);
        assert!(caps.session_capabilities.list.is_some());
        assert!(caps.session_capabilities.resume.is_some());
        assert!(caps.session_capabilities.close.is_some());
        // The mock advertises embedded_context: the union carries it.
        assert!(caps.prompt_capabilities.embedded_context);
        assert!(!caps.prompt_capabilities.image);
        Ok(())
    })
    .await;
}

// ======================================================================
// Provider usage-cap cordons
// ======================================================================

fn ordered_accounts_yaml(name: &str, availability: bool) -> String {
    let state = temp_state_file(name);
    let agents = ["first", "second", "third"]
        .iter()
        .enumerate()
        .map(|(priority, name)| {
            let mut agent = agent_yaml(&format!("claude@{name}"), &[("sonnet", 2)], &[]);
            agent.push_str(&format!("    account_priority: {priority}\n"));
            agent
        })
        .collect::<String>();
    format!(
        "state_file: {}\ndelegation: {{enabled: false}}\ncordon: {{enabled: false}}\navailability_preference: {{enabled: {availability}}}\nagents:\n{agents}",
        state.display()
    )
}

fn plan_availability(free: f64, paid: bool) -> kory_router::headroom::SeatAvailability {
    kory_router::headroom::SeatAvailability {
        plan_headroom: free,
        plan_remaining_dollars: None,
        on_overage: paid,
        overage_headroom: paid.then_some(1.0),
        overage_remaining_dollars: paid.then_some(100.0),
        source: "poll",
    }
}

#[tokio::test]
async fn full_reserve_disables_unknown_usage_even_for_an_explicit_pick() {
    for window in ["weekly", "session"] {
        let yaml = ordered_accounts_yaml("account-disabled-reserve", false).replacen(
            "    account_priority: 0",
            &format!("    account_priority: 0\n    reserve_capacity: {{{window}: 100}}"),
            1,
        );
        run_test_shared(yaml, async |cx, _observed, shared| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(&cx, &sid, "Complete the task").await?;
            assert_eq!(
                shared
                    .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                    .unwrap(),
                "claude@second"
            );
            shared.account_config.lock().unwrap().agents[1]
                .reserve_capacity
                .weekly = 100.0;
            prompt_text(&cx, &sid, "Continue the task").await?;
            assert_eq!(
                shared
                    .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                    .unwrap(),
                "claude@third"
            );
            let sid = new_session(&cx).await?.session_id.0.to_string();
            shared.with_session(&sid, |s| {
                s.candidate_override = Some(CandidateId::new("claude@first", "sonnet"));
                s.candidate_override_source =
                    Some(kory_router::strategies::OverrideSource::UserPick);
            });
            // An explicit pick may be refused or routed to an eligible fallback;
            // it must never open the disabled account.
            let _ = prompt_text(&cx, &sid, "Complete the task").await;
            assert!(
                !shared
                    .with_session(&sid, |s| s
                        .pin
                        .as_ref()
                        .is_some_and(|p| p.candidate.agent == "claude@first"))
                    .unwrap()
            );
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn account_priority_drains_first_then_second_then_third_without_bypassing_cordons() {
    for availability in [true, false] {
        let yaml = format!(
            "failover: {{ pause: false }}\n{}",
            ordered_accounts_yaml("account-priority", availability)
        );
        run_test_shared(yaml, async |cx, _observed, shared| {
            init(&cx).await?;
            shared.headroom.lock().unwrap().set_polled_availability(
                [
                    (
                        CandidateId::new("claude@first", "sonnet"),
                        plan_availability(0.01, false),
                    ),
                    (
                        CandidateId::new("claude@second", "sonnet"),
                        plan_availability(0.80, false),
                    ),
                    (
                        CandidateId::new("claude@third", "sonnet"),
                        plan_availability(1.0, false),
                    ),
                ]
                .into(),
            );
            let sid = new_session(&cx).await?.session_id.0.to_string();
            for (turn, name) in ["first", "first", "second", "third"]
                .into_iter()
                .enumerate()
            {
                prompt_text(&cx, &sid, "Continue the task").await?;
                assert_eq!(
                    shared
                        .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                        .unwrap(),
                    format!("claude@{name}")
                );
                if turn > 0 {
                    shared.headroom.lock().unwrap().cordon(
                        &format!("claude@{name}"),
                        Some(Duration::from_secs(3600)),
                        "capacity reserved",
                    );
                }
            }
            let error = prompt_text(&cx, &sid, "Continue the task")
                .await
                .expect_err("all accounts are cordoned");
            assert!(
                format!("{error}").contains("cordoned")
                    || format!("{error}").contains("no available")
            );
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn account_priority_honors_exclusions_and_only_user_overrides_bypass_order() {
    let yaml = ordered_accounts_yaml("account-priority-overrides", true);
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        for source in [
            kory_router::strategies::OverrideSource::Skill("review".into()),
            kory_router::strategies::OverrideSource::UserPick,
        ] {
            let user = source == kory_router::strategies::OverrideSource::UserPick;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            shared.with_session(&sid, |s| {
                s.candidate_override = Some(CandidateId::new("claude@second", "sonnet"));
                s.candidate_override_source = Some(source);
            });
            prompt_text(&cx, &sid, "Complete the task").await?;
            let expected = if user {
                "claude@second"
            } else {
                "claude@first"
            };
            assert_eq!(
                shared
                    .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                    .unwrap(),
                expected
            );
        }
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "[router: exclude=claude@first]\nComplete the task",
        )
        .await?;
        assert_eq!(
            shared
                .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                .unwrap(),
            "claude@second"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn account_priority_spends_later_included_plan_before_earlier_overage() {
    for availability in [true, false] {
        let yaml = ordered_accounts_yaml("account-priority-overage", availability);
        run_test_shared(yaml, async |cx, _observed, shared| {
            init(&cx).await?;
            shared.headroom.lock().unwrap().set_polled_availability(
                [
                    (
                        CandidateId::new("claude@first", "sonnet"),
                        plan_availability(0.0, true),
                    ),
                    (
                        CandidateId::new("claude@second", "sonnet"),
                        plan_availability(0.25, false),
                    ),
                    (
                        CandidateId::new("claude@third", "sonnet"),
                        plan_availability(1.0, false),
                    ),
                ]
                .into(),
            );
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(&cx, &sid, "Complete the task").await?;
            assert_eq!(
                shared
                    .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                    .unwrap(),
                "claude@second"
            );
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(
                &cx,
                &sid,
                "[router: candidate=claude@first/sonnet]\nComplete the task",
            )
            .await?;
            assert_eq!(
                shared
                    .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                    .unwrap(),
                "claude@first"
            );
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn account_priority_filters_skill_models_before_plan_and_account_order() {
    for selection in ["best-quality", "first-match"] {
        for earlier_opus_overage in [false, true] {
            let first_model = if earlier_opus_overage {
                "opus"
            } else {
                "sonnet"
            };
            let second_model = if earlier_opus_overage {
                "sonnet"
            } else {
                "opus"
            };
            let expected = if earlier_opus_overage {
                "claude@first"
            } else {
                "claude@second"
            };
            let other = if earlier_opus_overage {
                "claude@second"
            } else {
                "claude@first"
            };
            let mut first = agent_yaml("claude@first", &[(first_model, 3)], &[]);
            first.push_str("    account_priority: 0\n");
            let mut second = agent_yaml("claude@second", &[(second_model, 3)], &[]);
            second.push_str("    account_priority: 1\n");
            let yaml = format!(
                "state_file: {}\ndelegation: {{enabled: false}}\ncordon: {{enabled: false}}\n\
                 auto_upgrade: {{enabled: false}}\nskill_routing:\n  - pattern: review-branch\n\
                 \x20   selection: {selection}\n    candidates: [\"*opus*\"]\nagents:\n{first}{second}",
                temp_state_file("priority-skill-models").display()
            );
            run_test_shared(yaml, async |cx, _observed, shared| {
                init(&cx).await?;
                shared.headroom.lock().unwrap().set_polled_availability(
                    [
                        (
                            CandidateId::new("claude@first", first_model),
                            plan_availability(
                                if earlier_opus_overage { 0.0 } else { 1.0 },
                                earlier_opus_overage,
                            ),
                        ),
                        (
                            CandidateId::new("claude@second", second_model),
                            plan_availability(0.25, false),
                        ),
                    ]
                    .into(),
                );
                let sid = new_session(&cx).await?.session_id.0.to_string();
                prompt_text(&cx, &sid, "Run /review-branch").await?;
                assert_eq!(
                    shared
                        .with_session(&sid, |session| session
                            .pin
                            .as_ref()
                            .unwrap()
                            .candidate
                            .clone())
                        .unwrap(),
                    CandidateId::new(expected, "opus")
                );

                let sid = new_session(&cx).await?.session_id.0.to_string();
                prompt_text(
                    &cx,
                    &sid,
                    &format!("[router: candidate={other}/sonnet]\nwarm up"),
                )
                .await?;
                prompt_text(&cx, &sid, "Run /review-branch").await?;
                assert_eq!(
                    shared
                        .with_session(&sid, |session| session
                            .pin
                            .as_ref()
                            .unwrap()
                            .candidate
                            .clone())
                        .unwrap(),
                    CandidateId::new(expected, "opus")
                );
                Ok(())
            })
            .await;
        }
    }
}

#[tokio::test]
async fn native_accounts_fail_over_without_cordoning_the_other_login() {
    let state = temp_state_file("accounts");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nagents:\n{}    accounts:\n      - name: work\n        env: [{{name: MOCK_FAIL_PROMPT_MSG, value: 'HTTP 429 usage limit reached'}}]\n      - name: personal\n        env: []\n",
        state.display(),
        agent_yaml("claude", &[("sonnet", 2)], &[])
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let response = prompt_text(
            &cx,
            &sid,
            "[router: candidate=claude@work/sonnet]\nComplete the task",
        )
        .await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        assert!(agent_text(&observed, &sid).contains("failover: static → claude@personal/sonnet"));
        let mut headroom = shared.headroom.lock().unwrap();
        assert!(headroom.cordon_active("claude@work").is_some());
        assert!(headroom.cordon_active("claude@personal").is_none());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn provider_terms_gate_fails_over_to_another_native_account() {
    let state = temp_state_file("account-terms");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nagents:\n{}    accounts:\n      - name: gated\n        env: [{{name: MOCK_FAIL_PROMPT_MSG, value: \"API Error: 400 We've updated our Consumer Terms and Privacy Policy. You'll need to accept them in claude.ai to continue.\"}}]\n      - name: ready\n        env: []\n",
        state.display(),
        agent_yaml("claude", &[("sonnet", 2), ("opus", 3)], &[])
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let response = prompt_text(
            &cx,
            &sid,
            "[router: candidate=claude@gated/sonnet]\nComplete the task",
        )
        .await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("failover: static → claude@ready/"),
            "terms-gated account must fail over: {text}"
        );
        let mut headroom = shared.headroom.lock().unwrap();
        assert!(headroom.cordon_active("claude@gated").is_some());
        assert!(headroom.cordon_active("claude@ready").is_none());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn all_usage_cordoned_returns_unavailable_without_prompting_any_model() {
    let state = temp_state_file("all-cordoned");
    let log = temp_log("all-cordoned");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nfailover: {{ pause: false }}\ncordon: {{enabled: false}}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("opus", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("sonnet", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let cordons = [("a", "opus"), ("b", "sonnet")]
            .into_iter()
            .map(|(agent, model)| {
                (
                    CandidateId::new(agent, model),
                    kory_router::headroom::UsageCordon {
                        reason: "Weekly usage limit reached (10% capacity reserved)".into(),
                        resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
                        resets_at_rfc3339: "2099-01-01T00:00:00Z".into(),
                        soft: false,
                    },
                )
            })
            .collect();
        shared.headroom.lock().unwrap().set_usage_cordons(cordons);
        let err = prompt_text(&cx, &sid, "Complete the task")
            .await
            .unwrap_err();
        assert!(
            format!("{err}").contains("no available candidate"),
            "clear inability: {err}"
        );
        assert!(
            !read_log(&log)
                .iter()
                .any(|entry| entry["event"] == "prompt"),
            "cordoned models must never be prompted"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn cordon_during_active_tool_turn_interrupts_and_continues_on_peer() {
    let state = temp_state_file("active-cordon");
    let log = temp_log("active-cordon-peer");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\ncordon: {{enabled: false}}\nrouters:\n  auto: {{cost_quality_tradeoff: 0}}\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("opus", 3)], &[]),
        agent_yaml(
            "b",
            &[("sonnet", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let prompt = prompt_text(
            &cx,
            &sid,
            "[router: candidate=a/opus]\nTOOL:edit\nSLEEP:3000",
        );
        let cordon = async {
            for _ in 0..200 {
                if agent_text(&observed, &sid).contains("tool:")
                    || observed
                        .lock()
                        .unwrap()
                        .updates
                        .iter()
                        .any(|n| matches!(&n.update, SessionUpdate::ToolCall(_)))
                {
                    shared.headroom.lock().unwrap().cordon(
                        "a",
                        Some(Duration::from_secs(3600)),
                        "capacity reserved",
                    );
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("tool activity was never observed");
        };
        let (response, ()) = tokio::join!(prompt, cordon);
        assert_eq!(response?.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("failover: auto → b/sonnet"),
            "active cordon must fail over: {text}"
        );
        let prompts: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|entry| entry["event"] == "prompt")
            .collect();
        assert_eq!(prompts.len(), 1, "one continuation reaches the peer");
        let handoff = prompts[0]["text"].as_str().unwrap();
        assert!(
            handoff.contains("transcript --state")
                && handoff.contains(&sid)
                && !handoff.contains("Tool: Edit [completed]"),
            "handoff preserves tool status: {handoff}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn cordon_after_terminal_callback_without_text_uses_hot_continuation() {
    let state = temp_state_file("callback-cordon");
    let log = temp_log("callback-cordon-peer");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\ncordon: {{enabled: false}}\nagents:\n{}{}",
        state.display(),
        agent_yaml("a", &[("opus", 3)], &[]),
        agent_yaml(
            "b",
            &[("sonnet", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        )
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let prompt = prompt_text(
            &cx,
            &sid,
            "[router: candidate=a/opus]\nTERMINAL_GROK:run-once\nSLEEP:3000",
        );
        let cordon = async {
            for _ in 0..200 {
                if !observed.lock().unwrap().terminal_creates.is_empty() {
                    shared.headroom.lock().unwrap().cordon(
                        "a",
                        Some(Duration::from_secs(3600)),
                        "capacity reserved",
                    );
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("terminal callback never arrived");
        };
        let (response, ()) = tokio::join!(prompt, cordon);
        assert_eq!(response?.stop_reason, StopReason::EndTurn);
        let prompts: Vec<_> = read_log(&log)
            .into_iter()
            .filter(|e| e["event"] == "prompt")
            .collect();
        let handoff = prompts[0]["text"].as_str().unwrap();
        assert!(
            handoff.contains("Hot failover:")
                && handoff.contains("transcript --state")
                && handoff.contains(&sid),
            "callback side effects must reach the handoff: {handoff}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn agent_cordon_between_turns_never_sends_another_prompt_to_that_account() {
    let state = temp_state_file("between-cordon");
    let log = temp_log("between-cordon");
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\ncordon: {{enabled: false}}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("opus", 3)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml("b", &[("sonnet", 2)], &[])
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=a/opus]\nfirst task").await?;
        shared.headroom.lock().unwrap().cordon(
            "a",
            Some(Duration::from_secs(3600)),
            "capacity reserved",
        );
        prompt_text(&cx, &sid, "second task").await?;
        assert!(agent_text(&observed, &sid).contains("failover: auto → b/sonnet"));
        assert_eq!(
            read_log(&log)
                .iter()
                .filter(|entry| entry["event"] == "prompt")
                .count(),
            1,
            "no prompt or summary should hit the cordoned account"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn usage_cordon_excludes_advertises_and_redirects() {
    let state = temp_state_file("cordon");
    let log = temp_log("cordon");
    // cordon.enabled=false so the real poller never runs; the test injects the
    // cordon it would have computed. Pure-quality routing (tradeoff 0) so
    // a/fable-5 (higher quality) would win but for the cordon.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("fable-5", 5)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("sonnet", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;

        // Compute the cordon from a real-shaped payload: Fable weekly-scoped at
        // 100% critical, overage exhausted. Far-future reset so it stays active.
        let payload = serde_json::json!({
            "extra_usage": { "is_enabled": true, "utilization": 100.0 },
            "spend": { "enabled": true, "percent": 100 },
            "limits": [{
                "kind": "weekly_scoped", "percent": 100, "severity": "critical",
                "is_active": true, "resets_at": "2099-01-01T00:00:00+00:00",
                "scope": { "model": { "id": serde_json::Value::Null, "display_name": "Fable" } }
            }]
        });
        let cands = vec![
            (
                kory_router::candidate::CandidateId::new("a", "fable-5"),
                "Fable".to_string(),
            ),
            (
                kory_router::candidate::CandidateId::new("b", "sonnet"),
                "Sonnet".to_string(),
            ),
        ];
        let cordons =
            kory_router::usage::anthropic_cordons(&payload, &cands, std::time::SystemTime::now());
        assert!(!cordons.is_empty(), "payload should cordon fable");
        shared.headroom.lock().unwrap().set_usage_cordons(cordons);

        // (a) Advertised: a/fable-5 is marked available:false with a reason.
        let sess = new_session(&cx).await?;
        let opts = serde_json::to_string(&sess.config_options).unwrap();
        assert!(
            opts.contains("\"available\":false")
                && opts.contains("Weekly Fable limit reached")
                && opts.contains("\"capabilities\":{\"effort\""),
            "cordoned candidate advertised unavailable: {opts}"
        );

        // (b) Auto excludes the cordoned candidate → routes to b/sonnet even
        // though pure-quality routing would otherwise pick a/fable-5.
        let sid = sess.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "do the thing").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:sonnet:"),
            "routed to non-cordoned b/sonnet: {text}"
        );

        // (b') The turn's routing metadata carries the full active usage-cordon
        // set (not just a redirect), so a client that cached the candidate list
        // at session/new can refresh availability mid-session.
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|s| s.routing)
            .expect("routing recorded");
        let cordoned: Vec<String> = routing["usage_cordons"]
            .as_array()
            .expect("usage_cordons array in metadata")
            .iter()
            .map(|c| c["candidate"].as_str().unwrap_or_default().to_string())
            .collect();
        assert!(
            cordoned.iter().any(|c| c == "a/fable-5"),
            "per-turn metadata lists the cordoned candidate: {routing}"
        );

        // (c) Explicit pin to the cordoned candidate is refused → falls back to
        // b/sonnet with a cordon disclosure line in the failover format.
        let sid2 = new_session(&cx).await?.session_id.0.to_string();
        let resp2 = prompt_text(&cx, &sid2, "[router: candidate=a/fable-5]\ndo it").await?;
        assert_eq!(resp2.stop_reason, StopReason::EndTurn);
        let text2 = agent_text(&observed, &sid2);
        assert!(
            text2.contains("failover: cordon"),
            "cordon redirect disclosed in failover format: {text2}"
        );
        assert!(
            text2.contains("echo:sonnet:"),
            "redirected to b/sonnet: {text2}"
        );

        // (d) Headroom payload → nothing cordoned → fable available again.
        let ok_payload = serde_json::json!({
            "extra_usage": { "is_enabled": true, "utilization": 40.0 },
            "spend": { "enabled": true, "percent": 40 },
            "limits": []
        });
        let ok = kory_router::usage::anthropic_cordons(
            &ok_payload,
            &cands,
            std::time::SystemTime::now(),
        );
        assert!(ok.is_empty(), "headroom → no cordons");
        shared.headroom.lock().unwrap().set_usage_cordons(ok);
        let sess3 = new_session(&cx).await?;
        let opts3 = serde_json::to_string(&sess3.config_options).unwrap();
        assert!(
            !opts3.contains("\"available\":false"),
            "no cordon advertised: {opts3}"
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Availability hints → dynamic preference
// ======================================================================

#[tokio::test]
async fn account_overage_permission_gates_native_readings_without_quota_hints() {
    for scaling in [true, false] {
        let state = temp_state_file("account-consent");
        let log = temp_log("account-consent");
        let yaml = format!(
            "state_file: {}\nrouter: static\nrouters:\n  static: {{ candidate: 'claude@personal/sonnet', allow_fallback: true }}\n\
             delegation: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
             availability_preference: {{ enabled: {scaling} }}\nagents:\n{}{}{}",
            state.display(),
            agent_yaml("claude", &[("sonnet", 2)], &[]),
            agent_yaml(
                "claude@personal",
                &[("sonnet", 2)],
                &[("MOCK_LOG", &log.display().to_string())]
            ),
            agent_yaml("codex", &[("gpt-5.6", 2)], &[]),
        );
        run_test_shared(yaml, async |cx, observed, shared| {
            init(&cx).await?;
            let id = kory_router::candidate::CandidateId::new("claude@personal", "sonnet");
            let home = kory_router::candidate::CandidateId::new("claude", "sonnet");
            let paying = kory_router::headroom::SeatAvailability {
                plan_headroom: 0.0,
                plan_remaining_dollars: None,
                on_overage: true,
                overage_headroom: Some(0.9),
                overage_remaining_dollars: Some(90.0),
                source: "poll",
            };
            shared.headroom.lock().unwrap().set_polled_availability(
                std::collections::HashMap::from([
                    (id.clone(), paying.clone()),
                    (home.clone(), paying.clone()),
                ]),
            );
            cx.send_notification(agent_client_protocol::UntypedMessage::new(
                "router-acp/availability_hint",
                serde_json::json!({"ttl_secs": 1, "agents": [
                    {"agent": "claude", "overage_allowed": false},
                    {"agent": "claude@personal", "overage_allowed": false},
                ]}),
            )?)?;
            for _ in 0..50 {
                if shared.headroom.lock().unwrap().seat_exhausted(&id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(shared.headroom.lock().unwrap().seat_exhausted(&id));
            // A native refresh must not erase consent or borrow sibling quota.
            shared.headroom.lock().unwrap().set_polled_availability(
                std::collections::HashMap::from([
                    (id.clone(), paying.clone()),
                    (home.clone(), paying),
                ]),
            );
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(&cx, &sid, "hello").await?;
            assert!(agent_text(&observed, &sid).contains("echo:gpt-5.6:"));

            for (permission, expires, exhausted) in [
                (serde_json::json!(true), "2099-01-01T00:00:00Z", false),
                (serde_json::json!(true), "2000-01-01T00:00:00Z", true),
                (serde_json::Value::Null, "", false),
            ] {
                cx.send_notification(agent_client_protocol::UntypedMessage::new(
                    "router-acp/availability_hint",
                    serde_json::json!({"agents": [{
                        "agent": "claude@personal", "overage_allowed": permission,
                        "overage_expires_at": expires,
                    }]}),
                )?)?;
                for _ in 0..50 {
                    if shared.headroom.lock().unwrap().seat_exhausted(&id) == exhausted {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert_eq!(
                    shared.headroom.lock().unwrap().seat_exhausted(&id),
                    exhausted
                );
                let sid = new_session(&cx).await?.session_id.0.to_string();
                prompt_text(&cx, &sid, "hello").await?;
                let expected = if exhausted {
                    "echo:gpt-5.6:"
                } else {
                    "echo:sonnet:"
                };
                assert!(agent_text(&observed, &sid).contains(expected));
            }
            assert!(shared.headroom.lock().unwrap().seat_exhausted(&home));
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn account_overage_grant_outlives_short_quota_hint_ttl() {
    let state = temp_state_file("account-grant-expiry");
    let log = temp_log("account-grant-expiry");
    let yaml = format!(
        "state_file: {}\nrouter: static\nrouters:\n  static: {{ candidate: 'claude@personal/sonnet', allow_fallback: true }}\n\
         delegation: {{ enabled: false }}\ncordon: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "claude@personal",
            &[("sonnet", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml("codex", &[("gpt-5.6", 2)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let id = CandidateId::new("claude@personal", "sonnet");
        let paying = kory_router::headroom::SeatAvailability {
            plan_headroom: 0.0,
            plan_remaining_dollars: None,
            on_overage: true,
            overage_headroom: Some(0.9),
            overage_remaining_dollars: Some(90.0),
            source: "poll",
        };
        shared
            .headroom
            .lock()
            .unwrap()
            .set_polled_availability(std::collections::HashMap::from([(id.clone(), paying)]));

        cx.send_notification(agent_client_protocol::UntypedMessage::new(
            "router-acp/availability_hint",
            serde_json::json!({
                "ttl_secs": 1,
                "agents": [{
                    "agent": "claude@personal",
                    "windows": [{ "percent": 100, "scope": serde_json::Value::Null, "active": true }],
                    "overage": { "enabled": true, "percent": 10 },
                    "overage_allowed": true,
                    "overage_expires_at": "2099-01-01T00:00:00Z"
                }]
            }),
        )?)?;

        for _ in 0..50 {
            if shared
                .headroom
                .lock()
                .unwrap()
                .availability(&id)
                .is_some_and(|a| a.source == "hint")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            shared
                .headroom
                .lock()
                .unwrap()
                .availability(&id)
                .map(|a| a.source),
            Some("hint"),
            "the quota hint should apply before its TTL expires"
        );

        for _ in 0..100 {
            if shared
                .headroom
                .lock()
                .unwrap()
                .availability(&id)
                .is_some_and(|a| a.source == "poll")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let availability = shared.headroom.lock().unwrap().availability(&id);
        assert_eq!(
            availability.as_ref().map(|a| a.source),
            Some("poll"),
            "quota hint must expire on its own TTL"
        );
        assert!(
            !shared.headroom.lock().unwrap().seat_exhausted(&id),
            "the explicit grant must survive the shorter quota hint TTL"
        );

        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "hello").await?;
        assert!(agent_text(&observed, &sid).contains("echo:sonnet:"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn explicit_pin_to_spent_account_fails_over_to_available_sibling() {
    let state = temp_state_file("spent-account-pin");
    let yaml = format!(
        "state_file: {}\nrouter: auto\nrouters:\n  static: {{ candidate: 'claude@home/sonnet', allow_fallback: false }}\n\
         delegation: {{ enabled: false }}\ncordon: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        agent_yaml("claude@home", &[("sonnet", 2)], &[]),
        agent_yaml("claude@backup", &[("sonnet", 2)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let home = CandidateId::new("claude@home", "sonnet");
        shared
            .headroom
            .lock()
            .unwrap()
            .set_polled_availability(std::collections::HashMap::from([(
                home.clone(),
                kory_router::headroom::SeatAvailability {
                    plan_headroom: 0.0,
                    plan_remaining_dollars: None,
                    on_overage: true,
                    overage_headroom: Some(0.9),
                    overage_remaining_dollars: Some(90.0),
                    source: "poll",
                },
            )]));
        cx.send_notification(agent_client_protocol::UntypedMessage::new(
            "router-acp/availability_hint",
            serde_json::json!({"agents": [{"agent": "claude@home", "overage_allowed": false}]}),
        )?)?;
        for _ in 0..50 {
            if shared.headroom.lock().unwrap().seat_exhausted(&home) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(shared.headroom.lock().unwrap().seat_exhausted(&home));
        assert!(
            shared
                .headroom
                .lock()
                .unwrap()
                .usage_cordon(&home)
                .is_none()
        );

        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "[router: candidate=claude@home/sonnet] continue the work",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("claude@backup/sonnet"),
            "fallback must be disclosed: {text}"
        );
        assert!(
            text.contains("account plan exhausted with no usable overage"),
            "the exhausted pin must be explained: {text}"
        );
        assert!(
            text.contains("echo:sonnet:"),
            "the sibling must answer: {text}"
        );
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|s| s.routing)
            .expect("routing recorded");
        assert_eq!(routing["candidate"], "claude@backup/sonnet");
        assert_eq!(routing["cordon_redirect"]["from"], "claude@home/sonnet");
        assert!(routing["cordon_redirect"]["resets_at"].is_null());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn availability_hint_penalizes_overage_seat() {
    let state = temp_state_file("avail-hint");
    let log = temp_log("avail-hint");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: fable-5, default_quality: 1.2 }\n\
         \x20 - { id: sonnet, default_quality: 1.1 }\n",
    )
    .unwrap();
    // Pure-quality routing: a narrowly beats b — until a client hint reports
    // agent `a` past its cap and burning paid overage. The default 0.25
    // penalty hands the win to the comparable free seat.
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         cordon: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "a",
            &[("fable-5", 5)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("sonnet", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;

        // Baseline: quality routing picks a/fable-5.
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "do the thing").await?;
        assert!(
            agent_text(&observed, &sid).contains("echo:fable-5:"),
            "baseline routes to the higher-quality candidate"
        );

        // Client hint: agent `a` weekly cap saturated, overage absorbing.
        let hint = agent_client_protocol::UntypedMessage::new(
            "router-acp/availability_hint",
            serde_json::json!({
                "ttl_secs": 300,
                "agents": [{
                    "agent": "a",
                    "windows": [{ "percent": 100, "scope": serde_json::Value::Null, "active": true }],
                    "overage": { "enabled": true, "percent": 40 }
                }]
            }),
        )?;
        cx.send_notification(hint)?;

        // The notification is processed asynchronously; wait for it to land.
        let fable = kory_router::candidate::CandidateId::new("a", "fable-5");
        for _ in 0..50 {
            if shared
                .headroom
                .lock()
                .unwrap()
                .availability(&fable)
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let avail = shared
            .headroom
            .lock()
            .unwrap()
            .availability(&fable)
            .expect("hint applied");
        assert!(avail.on_overage && avail.source == "hint", "{avail:?}");

        // New sessions now route to the free seat despite the quality gap.
        let sid2 = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid2, "do the thing").await?;
        assert!(
            agent_text(&observed, &sid2).contains("echo:sonnet:"),
            "overage-penalized seat loses to the free seat: {}",
            agent_text(&observed, &sid2)
        );

        // The pin metadata discloses the availability inputs.
        let routing = open_state(&state)
            .get(&sid2)
            .and_then(|s| s.routing)
            .expect("routing recorded");
        let availability = routing["availability"]
            .as_array()
            .expect("availability array in metadata");
        assert!(
            availability.iter().any(|a| a["candidate"] == "a/fable-5"
                && a["on_overage"] == true
                && a["source"] == "hint"),
            "availability disclosed: {routing}"
        );
        Ok(())
    })
    .await;
}

// Live routing regression (session `rtr-067e9f43`, 2026-08-06), dollar-
// normalized: two seats both past their included plan and paying overage,
// at equal quality, must rank on real remaining DOLLARS, not on the
// fraction of each seat's own (differently-sized) cap. A percent-only
// comparison — the first version of this fix — ranks `a` ahead here (its
// fraction is higher); the fix must still route to `b` because $900 is more
// real budget than $300.
#[tokio::test]
async fn overage_seat_with_more_dollars_left_beats_higher_fraction_smaller_cap() {
    let state = temp_state_file("avail-overage-grade");
    let log = temp_log("avail-overage-grade");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: worker, default_quality: 2.0 }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         cordon: {{ enabled: false }}\n\
         availability_preference: {{ headroom_scale_dollars: 2000 }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 10 }}\nagents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "a",
            &[("worker", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("worker", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;

        // Both seats saturated and paying overage. `a` reports a HIGHER free
        // overage FRACTION (10%) but its cap is small ($3,000 → $300 left);
        // `b` reports a lower fraction (3%) on a much bigger cap ($30,000 →
        // $900 left). A percent-only comparison would pick `a`;
        // dollar-normalized ranking must pick `b`. The config's
        // `headroom_scale_dollars: 2000` keeps both figures below the
        // saturation ceiling so the comparison stays dollar-driven, not a
        // tie at 1.0.
        let hint = agent_client_protocol::UntypedMessage::new(
            "router-acp/availability_hint",
            serde_json::json!({
                "ttl_secs": 300,
                "agents": [
                    {
                        "agent": "a",
                        "windows": [{ "percent": 100, "scope": serde_json::Value::Null, "active": true }],
                        "overage": { "enabled": true, "percent": 90, "remaining_dollars": 300.0 }
                    },
                    {
                        "agent": "b",
                        "windows": [{ "percent": 100, "scope": serde_json::Value::Null, "active": true }],
                        "overage": { "enabled": true, "percent": 97, "remaining_dollars": 900.0 }
                    }
                ]
            }),
        )?;
        cx.send_notification(hint)?;

        let a = kory_router::candidate::CandidateId::new("a", "worker");
        for _ in 0..50 {
            if shared.headroom.lock().unwrap().availability(&a).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Both flagged on_overage with identical (zeroed) plan_headroom, and
        // `a` has the HIGHER overage fraction — a percent-only comparison
        // would rank `a` ahead. The dollar figures invert that.
        let (avail_a, avail_b) = {
            let headroom = shared.headroom.lock().unwrap();
            (
                headroom.availability(&a).expect("a hinted"),
                headroom
                    .availability(&kory_router::candidate::CandidateId::new("b", "worker"))
                    .expect("b hinted"),
            )
        };
        assert!(avail_a.on_overage && avail_b.on_overage);
        assert!((avail_a.plan_headroom - avail_b.plan_headroom).abs() < 1e-9);
        assert!(
            avail_a.overage_headroom.unwrap() > avail_b.overage_headroom.unwrap(),
            "a's fraction must be HIGHER than b's, so the eventual win for b proves this \
             isn't a fraction-driven outcome: a={avail_a:?} b={avail_b:?}"
        );
        const SCALE: f64 = 2000.0;
        assert!(
            avail_a.seat_budget(SCALE) < avail_b.seat_budget(SCALE),
            "a's smaller dollar pool must read as less budget despite its higher fraction: \
             a={avail_a:?} b={avail_b:?}"
        );

        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "do the thing").await?;
        assert_eq!(
            open_state(&state)
                .get(&sid)
                .map(|session| session.agent.clone()),
            Some("b".to_string()),
            "the seat with more real overage dollars left must win, even with a lower fraction"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn partial_plan_headroom_changes_effective_cost() {
    let state = temp_state_file("avail-headroom");
    let log = temp_log("avail-headroom");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: worker, default_quality: 2.0 }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         cordon: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 10 }}\nagents:\n{}{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "a",
            &[("worker", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("worker", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;

        // Equal quality, rank, preference, and local usage: config order wins.
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "small task").await?;
        assert!(agent_text(&observed, &sid).contains("echo:worker:"));
        assert_eq!(
            open_state(&state)
                .get(&sid)
                .map(|session| session.agent.clone()),
            Some("a".to_string())
        );

        // Both seats remain inside their plans, but b has four times the
        // weekly headroom. That makes b effectively cheaper before overage.
        let hint = agent_client_protocol::UntypedMessage::new(
            "router-acp/availability_hint",
            serde_json::json!({
                "ttl_secs": 300,
                "agents": [
                    {
                        "agent": "a",
                        "windows": [{ "percent": 80, "scope": serde_json::Value::Null }]
                    },
                    {
                        "agent": "b",
                        "windows": [{ "percent": 20, "scope": serde_json::Value::Null }]
                    }
                ]
            }),
        )?;
        cx.send_notification(hint)?;

        let a = kory_router::candidate::CandidateId::new("a", "worker");
        for _ in 0..50 {
            if shared.headroom.lock().unwrap().availability(&a).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let sid2 = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid2, "small task").await?;
        assert_eq!(
            open_state(&state)
                .get(&sid2)
                .map(|session| session.agent.clone()),
            Some("b".to_string()),
            "the candidate with more included-plan headroom should be cheaper"
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Ticket-context loading
// ======================================================================

#[tokio::test]
async fn ticket_reference_enriches_prompt() {
    let state = temp_state_file("ticket-enrich");
    let state_path = state.clone();
    let log = temp_log("ticket-enrich");
    // The fetch command emits the ticket body, which is injected into the
    // bare prompt "Fix HAI-1234" before it reaches the downstream model.
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         ticket_context:\n\
         \x20 - prefix: \"HAI-\"\n\
         \x20   command: [\"/bin/sh\", \"-c\", \"printf '# %s: upgrade pipeline\\n1. add extractor\\n2. wire routes\\n3. add tests\\n' $TICKET\"]\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
        agent_yaml(
            "b",
            &[("m2", 2)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, _shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Bare mention — no list in the user's own text.
        let resp = prompt_text(&cx, &sid, "Fix HAI-1234").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("loaded ticket HAI-1234"),
            "ticket load disclosed: {text}"
        );
        assert!(
            text.contains("HAI-1234: upgrade pipeline"),
            "ticket content reached the downstream model: {text}"
        );
        assert_eq!(
            open_state(&state_path)
                .get(&sid)
                .expect("session persisted")
                .title
                .as_deref(),
            Some("Fix HAI-1234"),
            "the placeholder title must use the user prompt, not injected ticket context"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn ticket_fetch_failure_fails_open() {
    let state = temp_state_file("ticket-fail");
    let log = temp_log("ticket-fail");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         ticket_context:\n\
         \x20 - prefix: \"HAI-\"\n\
         \x20   command: [\"/bin/sh\", \"-c\", \"echo $TICKET >&2; exit 3\"]\n\
         agents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "Fix HAI-77 please").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn, "turn still succeeds");
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("could not load ticket HAI-77"),
            "failure disclosed: {text}"
        );
        assert!(
            text.contains("echo:m1:Fix HAI-77 please"),
            "original prompt passed through unchanged: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn ticket_enrichment_chars_rides_the_pin_and_resets_next_turn() {
    // A host measuring fixed per-turn context (e.g. a startup-cost check)
    // needs to tell "the ticket was big" apart from an actual settings
    // regression — that's what this field exists for.
    let state = temp_state_file("ticket-enrich-chars");
    let log = temp_log("ticket-enrich-chars");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         ticket_context:\n\
         \x20 - prefix: \"ABC-\"\n\
         \x20   command: [\"/bin/sh\", \"-c\", \"printf 'body of $TICKET'\"]\n\
         agents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 1)],
            &[("MOCK_LOG", &log.display().to_string())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();

        prompt_text(&cx, &sid, "Fix ABC-500").await?;
        let expected_chars = kory_router::tickets::frame_ticket("ABC-500", "body of ABC-500").len();
        let meta = routing_meta_for(&observed, &sid).expect("first chunk carries routing meta");
        assert_eq!(
            meta.get("ticket_enrichment_chars"),
            Some(&serde_json::json!(expected_chars)),
            "meta: {meta:?}"
        );

        // Same session, a turn that references no ticket at all. The full
        // disclosure only rides a (re)pin, so assert the reset on session
        // state directly: were a switch/failover to rebuild `details` on this
        // turn, this is the value it would read.
        prompt_text(&cx, &sid, "now just chatting").await?;
        let pending = shared
            .with_session(&sid, |s| s.pending_ticket_enrichment_chars)
            .expect("session exists");
        assert_eq!(
            pending, None,
            "must not carry the prior turn's enrichment forward"
        );
        Ok(())
    })
    .await;
}

// ---------------------------------------------------------------------------
// Pre-classifier (HAI-7056)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn preclass_mode_less_evaluator_runs_without_set_mode() {
    let state = temp_state_file("preclass-mode-less");
    let log = temp_log("preclass-mode-less");
    let preclass_json = r#"{"routing":{"task_class":"BugFix","complexity":0.4,"confidence":0.9,"reason":"fallback"}}"#;
    let agent = agent_yaml(
        "grok",
        &[("grok-4.5", 1)],
        &[
            ("MOCK_LOG", &log.display().to_string()),
            ("MOCK_PRECLASS_JSON", preclass_json),
        ],
    )
    .replace(
        "        - { name: MOCK_SESSION_MODES, value: preclass }\n",
        "",
    )
    .replace("    mode_map: { preclass: preclass }\n", "");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\npre_classifier:\n  enabled: true\n  evaluator: [\"*grok*\"]\nagents:\n{}",
        state.display(),
        agent
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "classify this").await?;
        let events = read_log(&log);
        assert!(
            events.iter().any(|event| event["event"] == "prompt"),
            "mode-less evaluator must receive the classifier prompt: {events:?}"
        );
        assert!(
            !events.iter().any(|event| event["event"] == "set_mode"),
            "mode-less evaluator must not receive set_mode: {events:?}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_mode_less_tool_violation_falls_back_to_static_classifier() {
    // A mode-less evaluator (Grok) that fires a tool_call during pre-class is
    // a structural miss, not a service failure: cancel the tool, do not cordon,
    // and fall back to the static keyword classifier so session start is not
    // hard-blocked. The same seat remains eligible to take the real turn.
    let state = temp_state_file("preclass-modeless-tool");
    let log = temp_log("preclass-modeless-tool");
    let agent = agent_yaml(
        "grok",
        &[("grok-4.5", 1)],
        &[
            ("MOCK_LOG", &log.display().to_string()),
            ("MOCK_PRECLASS_TOOL", "1"),
        ],
    )
    .replace(
        "        - { name: MOCK_SESSION_MODES, value: preclass }\n",
        "",
    )
    .replace("    mode_map: { preclass: preclass }\n", "");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nauto_upgrade: {{ enabled: false }}\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*grok*\"]\n  disclose: true\n\
         agents:\n{}",
        state.display(),
        agent
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let response = prompt_text(
            &cx,
            &sid,
            "Fix the login bug on the settings page and add a regression test",
        )
        .await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        assert!(
            read_log(&log)
                .iter()
                .any(|event| event["event"] == "cancel"),
            "tool attempt must cancel the evaluator"
        );
        let entry = open_state(&state).get(&sid).expect("session row");
        assert_eq!(
            entry.agent, "grok",
            "session must pin to the mode-less seat"
        );
        let routing = entry.routing.expect("static-fallback routing persisted");
        assert_eq!(routing["candidate"], "grok/grok-4.5", "{routing}");
        assert!(routing.get("class").is_some(), "{routing}");
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("static fallback"),
            "disclosure must mention static fallback: {text}"
        );
        assert!(
            !text.contains("could not classify"),
            "mode-less tool violation must not hard-fail session start: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_stalled_evaluator_fails_over_instead_of_hanging() {
    // Regression: an evaluator that opens fine, then never answers and streams
    // nothing, used to hang the prompt forever — the turn never started and the
    // session showed no activity at all. It must now be bounded by
    // `stall_timeout_ms`, cordoned, and failed over to the next evaluator.
    let state = temp_state_file("preclass-stall");
    let hang_log = temp_log("preclass-stall-hang");
    let ok_log = temp_log("preclass-stall-ok");
    let preclass_json = r#"{"routing":{"task_class":"Ops","complexity":0.31,"confidence":0.9,"reason":"after stall failover"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*m1*\"]\n  stall_timeout_ms: 1500\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml(
            "hang",
            &[("m1", 1)],
            &[
                ("MOCK_LOG", &hang_log.display().to_string()),
                ("MOCK_PRECLASS_HANG", "1"),
            ]
        ),
        agent_yaml(
            "ok",
            &[("m2", 2)],
            &[
                ("MOCK_LOG", &ok_log.display().to_string()),
                ("MOCK_PRECLASS_JSON", preclass_json),
            ]
        ),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "fix the failing build").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        // The stalled evaluator got its safe mode set (so Phase 1 succeeded and
        // the wedge really was in the generation phase) and was prompted.
        let hang_events = read_log(&hang_log);
        assert!(
            hang_events
                .iter()
                .any(|event| event["event"] == "set_mode" && event["modeId"] == "preclass"),
            "stalled evaluator must have opened successfully: {hang_events:?}"
        );
        assert!(
            hang_events.iter().any(|event| event["event"] == "prompt"),
            "stalled evaluator must have been prompted: {hang_events:?}"
        );
        // Failover landed on the healthy evaluator, whose classification stuck.
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|session| session.routing)
            .expect("routing persisted after stall failover");
        assert_eq!(routing["class"], "Ops", "{routing}");
        assert_eq!(routing["complexity"], 0.31, "{routing}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_dead_evaluator_peer_fails_over_promptly() {
    // Characterization, not a regression: unlike the stall case above, this
    // path already resolved correctly before `guard_turn` existed —
    // `send_request(..).block_task()`'s wait runs on the *upstream*
    // connection, so a downstream peer dying surfaces as an error result
    // directly, without the dropped-consuming-task hang `relay_request`
    // documents for `forward_response_to`. `stall_timeout_ms` is set far
    // longer than the test can afford to wait, so passing proves the turn
    // ended via peer death, not via the (much later) stall guard tripping.
    let state = temp_state_file("preclass-dead");
    let ok_log = temp_log("preclass-dead-ok");
    let preclass_json = r#"{"routing":{"task_class":"BugFix","complexity":0.44,"confidence":0.9,"reason":"after peer death"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*m1*\"]\n  stall_timeout_ms: 600000\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml("dead", &[("m1", 1)], &[("MOCK_EXIT_ON_PROMPT", "1")]),
        agent_yaml(
            "ok",
            &[("m2", 2)],
            &[
                ("MOCK_LOG", &ok_log.display().to_string()),
                ("MOCK_PRECLASS_JSON", preclass_json),
            ]
        ),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "fix the failing build").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|session| session.routing)
            .expect("routing persisted after peer-death failover");
        assert_eq!(routing["class"], "BugFix", "{routing}");
        assert_eq!(routing["complexity"], 0.44, "{routing}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_preferred_evaluator_beats_grok_fallback() {
    let state = temp_state_file("preclass-preferred");
    let codex_log = temp_log("preclass-preferred-codex");
    let grok_log = temp_log("preclass-preferred-grok");
    let preclass_json = r#"{"routing":{"task_class":"BugFix","complexity":0.4,"confidence":0.9,"reason":"preferred"}}"#;
    let codex = agent_yaml(
        "codex",
        &[("gpt-5.4-mini", 1)],
        &[
            ("MOCK_LOG", &codex_log.display().to_string()),
            ("MOCK_PRECLASS_JSON", preclass_json),
        ],
    );
    let grok = agent_yaml(
        "grok",
        &[("grok-4.5", 2)],
        &[
            ("MOCK_LOG", &grok_log.display().to_string()),
            ("MOCK_PRECLASS_JSON", preclass_json),
        ],
    )
    .replace(
        "        - { name: MOCK_SESSION_MODES, value: preclass }\n",
        "",
    )
    .replace("    mode_map: { preclass: preclass }\n", "");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\npre_classifier:\n  enabled: true\n  evaluator: [\"*mini*\"]\nagents:\n{}{}",
        state.display(),
        codex,
        grok
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "classify this").await?;
        let codex_events = read_log(&codex_log);
        assert!(
            codex_events.iter().any(|event| event["event"] == "prompt"),
            "preferred Codex evaluator must run"
        );
        assert!(
            codex_events
                .iter()
                .any(|event| event["event"] == "set_mode"),
            "preferred Codex evaluator must enter its explicit preclass mode"
        );
        assert!(
            !read_log(&grok_log)
                .iter()
                .any(|event| event["event"] == "prompt"),
            "Grok must remain a fallback when preferred Codex succeeds"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_requires_an_explicit_advertised_safe_mode_before_prompting() {
    let state = temp_state_file("preclass-no-safe-mode");
    let log = temp_log("preclass-no-safe-mode");
    let agent = agent_yaml(
        "a",
        &[("m1", 1)],
        &[
            ("MOCK_LOG", &log.display().to_string()),
            ("MOCK_SESSION_MODES", "preclass"),
        ],
    )
    .replace("    mode_map: { preclass: preclass }\n", "");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\npre_classifier:\n  enabled: true\n  evaluator: [\"*m1*\"]\nagents:\n{}",
        state.display(),
        agent
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "classify this").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert!(
            !read_log(&log).iter().any(|event| {
                event["event"] == "prompt"
                    && event["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("[kory pre-classifier]"))
            }),
            "no classifier prompt may be sent without mode_map.preclass"
        );
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|session| session.routing)
            .expect("static-fallback routing persisted");
        assert!(routing.get("class").is_some(), "{routing}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_tool_attempt_is_cancelled_and_fails_over() {
    let state = temp_state_file("preclass-tool-violation");
    let bad_log = temp_log("preclass-tool-violation-bad");
    let good = r#"{"routing":{"task_class":"BugFix","complexity":0.4,"confidence":0.9,"reason":"fallback"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nauto_upgrade: {{ enabled: false }}\npre_classifier:\n  enabled: true\n  evaluator: [\"*bad*\", \"*good*\"]\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("bad", 1)],
            &[
                ("MOCK_LOG", &bad_log.display().to_string()),
                ("MOCK_PRECLASS_TOOL", "1"),
                ("MOCK_PRECLASS_CALLBACK", "1"),
                ("MOCK_PRECLASS_JSON", good),
            ],
        ),
        agent_yaml("b", &[("good", 2)], &[("MOCK_PRECLASS_JSON", good)]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let response = prompt_text(&cx, &sid, "fix it").await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        assert!(
            read_log(&bad_log)
                .iter()
                .any(|event| event["event"] == "cancel"),
            "tool attempt must cancel the evaluator"
        );
        assert!(
            observed.lock().unwrap().permission_session_ids.is_empty(),
            "pre-class callback must not be forwarded to the parent client"
        );
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|session| session.routing)
            .expect("fallback routing persisted");
        assert_eq!(routing["class"], "BugFix");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_no_routing_falls_back_to_static_classifier() {
    // Valid JSON with no `routing` block: the LLM walk yields no classification.
    // Session start proceeds on the static keyword classifier rather than
    // hard-failing.
    let state = temp_state_file("preclass-no-routing");
    let preclass_json = r#"{"notes":{"reason":"no routing block"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*m1*\"]\n  disclose: true\n\
         agents:\n{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[("MOCK_PRECLASS_JSON", preclass_json)]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(
            &cx,
            &sid,
            "Fix the login bug on the settings page and add a regression test",
        )
        .await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|session| session.routing)
            .expect("static-fallback routing persisted");
        assert!(routing.get("class").is_some(), "{routing}");
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("static fallback"),
            "disclosure must mention static fallback: {text}"
        );
        assert!(
            !text.contains("could not classify"),
            "missing routing must not hard-fail: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_fails_over_to_next_evaluator() {
    // A down / erroring evaluator must not sink pre-classification: the router
    // fails over to the next eligible evaluator (its known failure handling),
    // and the turn proceeds on that evaluator's classification. If failover were
    // broken this would instead hard-fail.
    let state = temp_state_file("preclass-failover");
    let good = r#"{"routing":{"task_class":"BugFix","task_classes":["BugFix"],"categories":["backend"],"complexity":0.4,"confidence":0.9,"reason":"targeted fix"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*opus*\", \"*haiku*\"]\n  disclose: true\n\
         agents:\n{}{}",
        state.display(),
        // opus ranks first for the evaluator pool but errors its prompt turn.
        agent_yaml(
            "a",
            &[("opus", 3)],
            &[(
                "MOCK_FAIL_PROMPT_MSG",
                "rate limit exceeded; retry after 30s"
            )]
        ),
        // haiku is the fallback evaluator and returns a real classification.
        agent_yaml("b", &[("haiku", 1)], &[("MOCK_PRECLASS_JSON", good)]),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // Must NOT hard-fail: failover produced a classification.
        let resp = prompt_text(&cx, &sid, "fix the crash").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|session| session.routing)
            .expect("routing persisted from the fallback evaluator");
        assert_eq!(routing["class"], "BugFix", "{routing}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_widens_to_any_model_when_preferred_unavailable() {
    // Preferred evaluator globs (haiku/mini/flash) match nothing, but another
    // model is available. That model MUST be used as the evaluator — "no
    // evaluator candidate" is only legal when zero models of any kind exist.
    // Regression: without the any-model widen, this session would skip the
    // classifier (or hard-fail) while still being able to pin Grok for the turn.
    let state = temp_state_file("preclass-any-fallback");
    let good = r#"{"routing":{"task_class":"BugFix","task_classes":["BugFix"],"categories":["backend"],"complexity":0.35,"confidence":0.9,"reason":"targeted fix"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*haiku*\", \"*mini*\", \"*flash*\"]\n  disclose: true\n\
         agents:\n{}",
        state.display(),
        // Only Grok is configured — does not match preferred globs.
        agent_yaml("a", &[("grok", 2)], &[("MOCK_PRECLASS_JSON", good)]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "fix the crash").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("pre-class"),
            "pre-class must run on any-model fallback: {text}"
        );
        assert!(
            !text.contains("no evaluator candidate"),
            "must not report no evaluator when a model exists: {text}"
        );
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|session| session.routing)
            .expect("routing persisted from any-model evaluator fallback");
        assert_eq!(routing["class"], "BugFix", "{routing}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_widens_after_preferred_pool_exhausted() {
    // Preferred evaluator is present but fails; a non-preferred model must still
    // be tried (widen to any), not "no evaluator candidate".
    let state = temp_state_file("preclass-widen-after-fail");
    let good = r#"{"routing":{"task_class":"Feature","task_classes":["Feature"],"categories":["backend"],"complexity":0.5,"confidence":0.9,"reason":"feature work"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*haiku*\"]\n  disclose: true\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("haiku", 1)],
            &[(
                "MOCK_FAIL_PROMPT_MSG",
                "rate limit exceeded; retry after 30s"
            )]
        ),
        agent_yaml("b", &[("grok", 2)], &[("MOCK_PRECLASS_JSON", good)]),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "build the widget").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|session| session.routing)
            .expect("routing persisted after preferred exhausted + any-model widen");
        assert_eq!(routing["class"], "Feature", "{routing}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_dimension_injects_ui_planning() {
    let state = temp_state_file("preclass-ui");
    let log = temp_log("preclass-ui");
    let preclass_json = r#"{"routing":{"task_class":"UiTweak","task_classes":["UiTweak","Feature"],"categories":["UX","frontend"],"complexity":0.55,"confidence":0.92,"reason":"new UI surface"},"ui_planning":{"mode":"planning","confidence":0.88,"reason":"redesign request"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*m1*\"]\n  timeout_ms: 5000\n\
         \x20 disclose: true\n\
         \x20 dimensions:\n\
         \x20   - id: ui_planning\n\
         \x20     description: UI mockup planning\n\
         \x20     min_confidence: 0.70\n\
         \x20     act_when: {{ field: mode, equals: planning }}\n\
         \x20     inject_prompt: |\n\
         \x20       [kory-code] PLANNING INJECT\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[
                ("MOCK_LOG", &log.display().to_string()),
                ("MOCK_PRECLASS_JSON", preclass_json),
            ]
        ),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "Redesign the settings page with better density").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("pre-class"), "pre-class disclosure: {text}");
        assert!(
            text.contains("[kory-code] PLANNING INJECT"),
            "ui_planning inject must ride the prompt: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn preclass_unparseable_reply_falls_back_to_static_classifier() {
    // An unparseable evaluator reply yields no classification from the LLM
    // walk. With no other evaluator to fail over to, routing falls back to the
    // static keyword classifier instead of hard-failing the turn.
    let state = temp_state_file("preclass-badjson");
    let malformed_reply = "Shipping PR regression sentinel\n\n## Rollout\n\n- Verify the canary\n- Watch the deploy logs";
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*m1*\"]\n  disclose: true\n\
         agents:\n{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[("MOCK_PRECLASS_JSON", malformed_reply)],
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "add a flag and wire it up").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let routing = open_state(&state)
            .get(&sid)
            .and_then(|session| session.routing)
            .expect("static-fallback routing persisted");
        assert!(routing.get("class").is_some(), "{routing}");
        let parent_transcript = agent_text(&observed, &sid);
        assert!(
            !parent_transcript.contains("could not classify"),
            "unparseable classifier reply must not hard-fail: {parent_transcript}"
        );
        assert!(
            parent_transcript.contains("static fallback"),
            "disclosure must mention static fallback: {parent_transcript}"
        );
        assert!(
            !parent_transcript.contains("raw reply:"),
            "raw evaluator reply marker must stay out of parent transcript: {parent_transcript}"
        );
        assert!(
            !parent_transcript.contains("Shipping PR regression sentinel"),
            "raw evaluator body must stay out of parent transcript: {parent_transcript}"
        );
        assert!(
            parent_transcript.contains("parse failed: JSON parse failed"),
            "compact parse-failure metadata must remain in parent transcript: {parent_transcript}"
        );
        assert!(
            !parent_transcript.contains("parse failure: evaluator reply was not valid JSON"),
            "bare parse-failure note must stay out of parent transcript: {parent_transcript}"
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Explicit-only candidates and `pinned_versions`
// ======================================================================

/// Like `agent_yaml`, but the model entries are written out verbatim (so they
/// can carry `auto_eligible` / `versions`) and the mock's model selector
/// advertises exactly `advertised` — which is how a real adapter behaves: it
/// offers a fixed alias set and refuses any other value.
fn agent_yaml_models(
    name: &str,
    advertised: &[&str],
    env: &[(&str, &str)],
    model_lines: &str,
) -> String {
    let mut out = format!(
        "  - name: {name}\n    command:\n      type: stdio\n      command: {}\n      env:\n",
        mock_agent_exe()
    );
    out.push_str(&format!(
        "        - {{ name: MOCK_NAME, value: {name} }}\n\
         \x20       - {{ name: MOCK_MODELS, value: \"{}\" }}\n",
        advertised.join(",")
    ));
    for (key, value) in env {
        let escaped = value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n");
        out.push_str(&format!(
            "        - {{ name: {key}, value: \"{escaped}\" }}\n"
        ));
    }
    out.push_str("    model_selection: { type: config-option }\n    models:\n");
    out.push_str(model_lines);
    out
}

/// A score table making `legacy` the strongest candidate, so a pure-quality
/// `auto` would pick it if it were in the pool at all.
fn legacy_scores(tag: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "router-acp-{tag}-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &path,
        "models:\n\
         \x20 - { id: legacy, default_quality: 3.0 }\n\
         \x20 - { id: m1, default_quality: 1.0 }\n\
         \x20 - { id: m1-old, default_quality: 1.0 }\n",
    )
    .unwrap();
    path
}

#[tokio::test]
async fn auto_ineligible_candidate_is_advertised_and_explicitly_pinnable_but_never_auto_chosen() {
    // `auto_eligible` is derived, never configured: the superseded version (`m-1` beside the
    // newer `m-2`) is the ineligible one. It scores higher, so pure-quality auto would pick it.
    let state = temp_state_file("auto-ineligible");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-auto-ineligible-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m-1, default_quality: 3.0 }\n\
         \x20 - { id: m-2, default_quality: 1.0 }\n",
    )
    .unwrap();
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}",
        state.display(),
        scores.display(),
        agent_yaml_models(
            "a",
            &["m-2", "m-1"],
            &[],
            "      - { id: m-2, family: m, version: 2, cost_rank: 1 }\n\
             \x20     - { id: m-1, family: m, version: 1, cost_rank: 1 }\n",
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;

        // Advertised in the picker (explicit selection is its only route in),
        // flagged so a client can present it as manual-only.
        let session = new_session(&cx).await?;
        let options = serde_json::to_value(&session.config_options)
            .unwrap()
            .to_string();
        let legacy_at = options
            .find("a/m-1")
            .unwrap_or_else(|| panic!("a/m-1 must be advertised: {options}"));
        assert!(
            options[legacy_at..options.len().min(legacy_at + 400)]
                .contains("\"auto_eligible\":false"),
            "a/m-1 must carry auto_eligible:false — {options}"
        );
        let m1_at = options.find("a/m-2").expect("a/m-2 advertised");
        assert!(
            !options[m1_at..legacy_at.max(m1_at)].contains("auto_eligible"),
            "an auto-eligible candidate omits the key entirely: {options}"
        );

        // Pure-quality auto would pick `m-1` (quality 3.0 vs 1.0); it must
        // not even be a candidate.
        let sid = session.session_id.0.to_string();
        prompt_text(&cx, &sid, "implement the feature").await?;
        let routed = agent_text(&observed, &sid);
        assert!(
            routed.contains("auto → a/m-2"),
            "auto must never choose a superseded version — {routed}"
        );

        // Explicitly naming it still works.
        let sid2 = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid2,
            "[router: candidate=a/m-1]\nimplement the feature",
        )
        .await?;
        let routed2 = agent_text(&observed, &sid2);
        assert!(
            routed2.contains("static → a/m-1"),
            "an explicit directive must reach the superseded version — {routed2}"
        );
        assert_eq!(open_state(&state).get(&sid2).unwrap().model, "m-1");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn pinned_version_keeps_the_candidate_and_discloses_the_version() {
    let state = temp_state_file("pinned-versions");
    let scores = legacy_scores("pinned-versions");
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         pinned_versions:\n  \"a/m1\": m1-old\nagents:\n{}",
        state.display(),
        scores.display(),
        agent_yaml_models(
            "a",
            &["m1"],
            &[],
            "      - { id: m1, cost_rank: 1, versions: [ { api_model: m1-old } ] }\n",
        ),
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let session = new_session(&cx).await?;
        let options = serde_json::to_value(&session.config_options)
            .unwrap()
            .to_string();
        assert!(
            options.contains(r#""api_model":"m1""#) && options.contains(r#""versions":["m1-old"]"#),
            "the picker is told which versions it can select — {options}"
        );
        let sid = session.session_id.0.to_string();
        prompt_text(&cx, &sid, "implement the feature").await?;
        let routed = agent_text(&observed, &sid);
        assert!(
            routed.contains("auto → a/m1"),
            "routing never sees the pin — {routed}"
        );
        assert!(
            routed.contains("pinned version m1-old"),
            "the disclosure names the version that serves — {routed}"
        );
        assert_eq!(open_state(&state).get(&sid).unwrap().model, "m1");

        // A live pin changes version on the next message, without a switch.
        prompt_text(&cx, &sid, "[router: version=default]\nkeep going").await?;
        let routed = agent_text(&observed, &sid);
        assert!(
            routed.contains("version: a/m1 runs m1"),
            "the version change is disclosed — {routed}"
        );
        prompt_text(&cx, &sid, "[router: version=m9]\nkeep going").await?;
        let routed = agent_text(&observed, &sid);
        assert!(
            routed.contains("m9 is not a version of a/m1; it runs m1-old"),
            "an undeclared version is named, not hidden — {routed}"
        );
        assert_eq!(open_state(&state).get(&sid).unwrap().model, "m1");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn native_effort_is_confirmed_before_account_failover_prompt() {
    let state = temp_state_file("native-effort-account-failover");
    let log = temp_log("native-effort-account-failover");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-native-effort-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        // One model, so one row for both seats: a score belongs to the model, not the account.
        r#"models:
  - { id: sonnet, default_quality: 3.0, effort_levels: [high], effort_mapping: { high: xhigh } }
"#,
    )
    .unwrap();
    let mut claude = agent_yaml(
        "claude",
        &[("sonnet", 2)],
        &[
            ("MOCK_LOG", log.to_str().unwrap()),
            ("MOCK_NATIVE_EFFORTS", "1"),
        ],
    );
    claude.push_str(
        r#"    accounts:
      - name: work
        env: [{ name: MOCK_NAME, value: "claude@work" }, { name: MOCK_FAIL_PROMPT_MSG, value: "rate limit" }]
      - name: personal
        env: [{ name: MOCK_NAME, value: "claude@personal" }]
"#,
    );
    let yaml = format!(
        r#"state_file: {}
score_table: {}
delegation: {{ enabled: false }}
routers:
  auto: {{ cost_quality_tradeoff: 0 }}
agents:
{}"#,
        state.display(),
        scores.display(),
        claude
    );
    run_test_shared(yaml, async |cx, observed, _shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.candidate".to_string(),
            SessionConfigOptionValue::value_id("claude@work/sonnet"),
        ))
        .block_task()
        .await?;
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.effort".to_string(),
            SessionConfigOptionValue::value_id("high"),
        ))
        .block_task()
        .await?;

        let response = prompt_text(&cx, &sid, "Fix the login bug").await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("failover: static → claude@personal/sonnet")
                && text.contains("echo:sonnet:Fix the login bug"),
            "the failed account resumed on its sibling: {text}"
        );

        let events = read_log(&log);
        let work_effort = events.iter().position(|event| {
            event["event"] == "set_config_option"
                && event["agent"] == "claude@work"
                && event["configId"] == "reasoning_effort"
                && event["value"] == "xhigh"
        });
        let work_prompt = events
            .iter()
            .position(|event| event["event"] == "prompt" && event["agent"] == "claude@work");
        let personal_effort = events.iter().position(|event| {
            event["event"] == "set_config_option"
                && event["agent"] == "claude@personal"
                && event["configId"] == "reasoning_effort"
                && event["value"] == "xhigh"
        });
        let personal_prompt = events
            .iter()
            .position(|event| event["event"] == "prompt" && event["agent"] == "claude@personal");
        assert!(
            work_effort
                .zip(work_prompt)
                .is_some_and(|(effort, prompt)| effort < prompt),
            "work native effort must be confirmed before its prompt: {events:?}"
        );
        assert!(
            personal_effort
                .zip(personal_prompt)
                .is_some_and(|(effort, prompt)| effort < prompt),
            "failover native effort must be confirmed before its prompt: {events:?}"
        );
        let routing = open_state(&state).get(&sid).unwrap().routing.unwrap();
        assert_eq!(routing["class"], "BugFix");
        assert_eq!(routing["effort"]["provider_value"], "xhigh");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn effort_auto_switch_resets_native_metadata_without_losing_classification() {
    let state = temp_state_file("native-effort-switch-auto");
    let log = temp_log("native-effort-switch-auto");
    let scores = std::env::temp_dir().join(format!(
        "router-acp-native-switch-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        // One model, so one row for both seats: a score belongs to the model, not the account.
        r#"models:
  - { id: sonnet, default_quality: 3.0, effort_levels: [medium, high], effort_mapping: { medium: max } }
"#,
    )
    .unwrap();
    let mut claude = agent_yaml(
        "claude",
        &[("sonnet", 2)],
        &[
            ("MOCK_LOG", log.to_str().unwrap()),
            ("MOCK_NATIVE_EFFORTS", "1"),
        ],
    );
    claude.push_str(
        r#"    accounts:
      - name: work
        env: [{ name: MOCK_NAME, value: "claude@work" }]
      - name: personal
        env: [{ name: MOCK_NAME, value: "claude@personal" }]
"#,
    );
    let yaml = format!(
        r#"state_file: {}
score_table: {}
delegation: {{ enabled: false }}
agents:
{}"#,
        state.display(),
        scores.display(),
        claude
    );
    run_test_shared(yaml, async |cx, observed, _shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.effort".to_string(),
            SessionConfigOptionValue::value_id("high"),
        ))
        .block_task()
        .await?;
        // A `router.candidate` pin would make the later `switch=` tag data.
        prompt_text(
            &cx,
            &sid,
            "[router: candidate=claude@work/sonnet]\nFix the login bug",
        )
        .await?;
        let before = open_state(&state).get(&sid).unwrap().routing.unwrap();
        assert_eq!(before["class"], "BugFix");
        assert_eq!(before["effort"]["provider_value"], "high");

        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.effort".to_string(),
            SessionConfigOptionValue::value_id("auto"),
        ))
        .block_task()
        .await?;
        prompt_text(
            &cx,
            &sid,
            "[router: switch=claude@personal/sonnet]\nFix the login bug",
        )
        .await?;

        let after = open_state(&state).get(&sid).unwrap().routing.unwrap();
        assert_eq!(after["class"], before["class"]);
        assert_eq!(after["effort"]["explicit"], false);
        assert_eq!(after["effort"]["requested"], "medium");
        assert_eq!(after["effort"]["provider_value"], "max");
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched claude@work/sonnet → claude@personal/sonnet")
                && text.contains("echo:sonnet:Fix the login bug"),
            "switch ran with the reset effort metadata: {text}"
        );
        Ok(())
    })
    .await;
}
// ======================================================================
// Planner strategy: plan-first protocol and phase-directive handoff
// ======================================================================

fn planner_user_prompts(log: &PathBuf) -> Vec<String> {
    read_log(log)
        .into_iter()
        .filter(|event| event["event"] == "prompt")
        .filter_map(|event| event["text"].as_str().map(str::to_string))
        .filter(|text| !text.contains("[kory pre-classifier]"))
        .collect()
}

#[tokio::test]
async fn planner_plan_ready_false_injects_protocol_not_current_plan_question() {
    // First-turn path that reproduced the defect: pre-class says
    // implementation + plan_ready=false, so maybe_update_planner_phase used
    // to inject "proceed with the current plan?" and return before host
    // planning_instructions. Both the built-in protocol and the host text
    // must land, and the premature question must not.
    let state = temp_state_file("planner-plan-ready-false");
    let log = temp_log("planner-plan-ready-false");
    let preclass = r#"{"routing":{"task_class":"BugFix","complexity":0.4,"confidence":0.9,"reason":"fix the bug"},"planner_phase":{"phase":"implementation","confidence":0.9,"plan_ready":false,"reason":"no plan attached"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         router: planner\n\
         routers:\n  planner:\n    planning_candidates: [\"*sol*\"]\n    \
         implementation_candidates: [\"*opus*\"]\n    \
         planning_instructions: HOST-PLAN-INSTRUCTIONS-MARKER\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*sol*\"]\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("sol", 1)],
            &[
                ("MOCK_PRECLASS_JSON", preclass),
                ("MOCK_LOG", log.to_str().unwrap()),
            ]
        ),
        agent_yaml(
            "work",
            &[("opus", 2)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "fix the login bug").await?;

        let phase = shared.with_session(&sid, |s| s.planner_phase).flatten();
        assert_eq!(
            phase,
            Some(kory_router::config::PlannerPhase::Planning),
            "implementation + plan_ready=false must stay in planning"
        );

        let prompts = planner_user_prompts(&log);
        assert_eq!(prompts.len(), 1, "one downstream user prompt: {prompts:?}");
        let prompt = &prompts[0];
        assert!(
            prompt.contains(kory_router::strategies::planner::PLAN_PROTOCOL_HEADER),
            "built-in plan-first protocol missing: {prompt}"
        );
        assert!(prompt.contains("Local Markdown workflow"));
        assert!(
            !prompt.contains("Linear"),
            "default must not require a ticket service"
        );
        assert!(
            !prompt.contains("Create EPIC"),
            "handoff policy belongs to the repository"
        );
        assert!(
            prompt.contains("HOST-PLAN-INSTRUCTIONS-MARKER"),
            "host planning_instructions skipped: {prompt}"
        );
        assert!(
            !prompt.contains("with the current plan"),
            "premature current-plan question must be absent: {prompt}"
        );
        assert!(
            !prompt.contains("should we proceed to implementation"),
            "premature approval question must be absent: {prompt}"
        );

        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:sol:"),
            "planning candidate should serve the first turn: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_planning_preclass_also_injects_protocol_and_host_instructions() {
    let state = temp_state_file("planner-planning-preclass");
    let log = temp_log("planner-planning-preclass");
    let preclass = r#"{"routing":{"task_class":"Feature","complexity":0.5,"confidence":0.9,"reason":"design first"},"planner_phase":{"phase":"planning","confidence":0.95,"plan_ready":false,"reason":"user asked for a plan"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         router: planner\n\
         routers:\n  planner:\n    planning_candidates: [\"*sol*\"]\n    \
         implementation_candidates: [\"*opus*\"]\n    \
         planning_instructions: HOST-PLAN-INSTRUCTIONS-MARKER\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*sol*\"]\n\
         agents:\n{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("sol", 1)],
            &[
                ("MOCK_PRECLASS_JSON", preclass),
                ("MOCK_LOG", log.to_str().unwrap()),
            ]
        ),
    );
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "draft a plan for the feature").await?;
        let prompts = planner_user_prompts(&log);
        let prompt = prompts.last().expect("downstream prompt");
        assert!(
            prompt.contains(kory_router::strategies::planner::PLAN_PROTOCOL_HEADER),
            "planning preclass must still inject the protocol: {prompt}"
        );
        assert!(
            prompt.contains("HOST-PLAN-INSTRUCTIONS-MARKER"),
            "planning preclass must still inject host instructions: {prompt}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_phase_implementation_directive_switches_pinned_session() {
    // A `[router: phase=implementation]` directive used to set the phase and
    // then skip maybe_update_planner_phase (explicit_routing), so the pin
    // stayed on the planning model. It must summarize-and-re-pin onto
    // implementation. Kory's accepted-plan handoff adds `[planner-handoff]`
    // and makes a durable parent instead (`epic_parent_proceed_handoff_*`).
    let state = temp_state_file("planner-phase-directive-switch");
    let log = temp_log("planner-phase-directive-switch");
    let preclass = r#"{"routing":{"task_class":"BugFix","complexity":0.4,"confidence":0.9,"reason":"fix the bug"},"planner_phase":{"phase":"planning","confidence":0.9,"plan_ready":false,"reason":"needs a plan"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         router: planner\n\
         routers:\n  planner:\n    planning_candidates: [\"*sol*\"]\n    \
         implementation_candidates: [\"*opus*\"]\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*sol*\"]\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("sol", 1)],
            &[
                ("MOCK_PRECLASS_JSON", preclass),
                ("MOCK_LOG", log.to_str().unwrap()),
            ]
        ),
        agent_yaml(
            "work",
            &[("opus", 2)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "fix the login bug").await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Planning)
        );
        assert!(
            agent_text(&observed, &sid).contains("echo:sol:"),
            "first turn on the planning candidate"
        );

        prompt_text(&cx, &sid, "[router: phase=implementation]\nstart the work").await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Implementation)
        );
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:opus:"),
            "phase=implementation must switch onto the implementation candidate: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_ready_implementation_plan_picks_boosted_implementation_candidate() {
    // Live-shaped: router: planner, implementation pool terra/opus/grok with a
    // +2 grok boost and planning on sol. The accepted handoff enters the
    // implementation phase and must route to grok, not sol.
    let state = temp_state_file("planner-impl-boost");
    let log = temp_log("planner-impl-boost");
    let preclass = r#"{"routing":{"task_class":"Architecture","task_classes":["Architecture"],"categories":["backend"],"complexity":0.55,"confidence":0.9,"reason":"implementation-ready ticket"},"planner_phase":{"phase":"implementation","confidence":0.95,"plan_ready":true,"reason":"ticket is ready to build"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         router: planner\n\
         routers:\n  planner:\n    planning_candidates: [\"*sol*\"]\n    \
         implementation_candidates: [\"*terra*\", \"*opus*\", \"*grok*\"]\n    \
         model_boosts:\n      - {{ pattern: \"*grok*\", implementation: 2.0, planning: 0.0 }}\n    \
         phase_upgrade_confidence: 0.7\n    apex_complexity: 0.85\n    floor_complexity: 0.15\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*sol*\"]\n  disclose: true\n\
         agents:\n{}{}{}",
        state.display(),
        agent_yaml(
            "codex",
            &[("sol", 1)],
            &[
                ("MOCK_PRECLASS_JSON", preclass),
                ("MOCK_LOG", log.to_str().unwrap()),
            ]
        ),
        agent_yaml(
            "claude",
            &[("terra", 2), ("opus", 3)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
        agent_yaml(
            "grok",
            &[("grok", 4)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "[router: phase=implementation]\nBuild the attached ticket",
        )
        .await?;

        let phase = shared
            .with_session(&sid, |s| s.planner_phase)
            .expect("session");
        assert_eq!(
            phase,
            Some(kory_router::config::PlannerPhase::Implementation),
            "the accepted handoff must enter implementation phase"
        );

        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("echo:grok:"),
            "implementation + grok boost must pin grok, not sol: {text}"
        );
        assert!(
            !text.contains("echo:sol:"),
            "the planning candidate must not take an implementation turn: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_hard_prefix_pins_fable_not_opus() {
    let state = temp_state_file("planner-hard-prefix");
    let preclass = r#"{"routing":{"task_class":"Architecture","complexity":0.4,"confidence":0.9,"reason":"plan"},"planner_phase":{"phase":"planning","confidence":0.9,"plan_ready":false,"reason":"no plan"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         router: planner\n\
         routers:\n  planner:\n    planning_candidates: [\"*opus*\", \"*fable*\"]\n    \
         implementation_candidates: [\"*opus*\"]\n    \
         easy_planning_candidates: [\"*opus*\"]\n    \
         hard_planning_candidates: [\"*fable*\"]\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*opus*\"]\n\
         agents:\n{}",
        state.display(),
        agent_yaml(
            "claude",
            &[("opus", 4), ("fable", 5)],
            &[("MOCK_PRECLASS_JSON", preclass)]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "hard: redesign the auth stack").await?;
        let pin = shared
            .with_session(&sid, |s| s.pin.as_ref().map(|p| p.candidate.to_string()))
            .flatten();
        assert!(
            pin.as_deref().is_some_and(|p| p.contains("fable")),
            "hard: must pin fable, got {pin:?}"
        );
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("`hard:` prefix"),
            "disclosure should name the prefix: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_easy_prefix_pins_opus_even_at_apex_complexity() {
    let state = temp_state_file("planner-easy-prefix");
    let preclass = r#"{"routing":{"task_class":"Architecture","complexity":0.95,"confidence":0.9,"reason":"hard plan"},"planner_phase":{"phase":"planning","confidence":0.9,"plan_ready":false,"reason":"no plan"}}"#;
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         router: planner\n\
         routers:\n  auto:\n    apex_complexity: 0.9\n  planner:\n    \
         planning_candidates: [\"*opus*\", \"*fable*\"]\n    \
         implementation_candidates: [\"*opus*\"]\n    \
         easy_planning_candidates: [\"*opus*\"]\n    \
         hard_planning_candidates: [\"*fable*\"]\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*opus*\"]\n\
         agents:\n{}",
        state.display(),
        agent_yaml(
            "claude",
            &[("opus", 4), ("fable", 5)],
            &[("MOCK_PRECLASS_JSON", preclass)]
        ),
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "easy: list the endpoints").await?;
        let pin = shared
            .with_session(&sid, |s| s.pin.as_ref().map(|p| p.candidate.to_string()))
            .flatten();
        assert!(
            pin.as_deref().is_some_and(|p| p.contains("opus")),
            "easy: must pin opus even at apex complexity, got {pin:?}"
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Coordinator role: `_meta.router_acp.session_role = "coordinator"` pins
// the session to Planning / planning_candidates on every automatic path.
// Only an explicit human pick moves it.
// ======================================================================

fn coordinator_meta() -> agent_client_protocol::schema::v1::Meta {
    let mut meta = agent_client_protocol::schema::v1::Meta::new();
    meta.insert(
        "router_acp".to_string(),
        serde_json::json!({"session_role": "coordinator"}),
    );
    meta
}

async fn new_coordinator_session(cx: &ConnectionTo<AgentPeer>) -> Result<String, AcpError> {
    let resp = cx
        .send_request(NewSessionRequest::new(std::env::temp_dir()).meta(coordinator_meta()))
        .block_task()
        .await?;
    Ok(resp.session_id.0.to_string())
}

async fn coordinator_prompt(
    cx: &ConnectionTo<AgentPeer>,
    session_id: &str,
    text: &str,
) -> Result<PromptResponse, AcpError> {
    cx.send_request(
        PromptRequest::new(
            session_id.to_string(),
            vec![ContentBlock::from(text.to_string())],
        )
        .meta(coordinator_meta()),
    )
    .block_task()
    .await
}

/// `router: planner` with a planning `plan/sol` and an implementation-only
/// `work/opus`. `extra` is appended top-level config; `preclass` drives the
/// evaluator (served by sol).
fn coordinator_yaml(name: &str, preclass: &str, extra: &str, sol_env: &[(&str, &str)]) -> String {
    let state = temp_state_file(name);
    let mut env = vec![("MOCK_PRECLASS_JSON", preclass)];
    env.extend_from_slice(sol_env);
    format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\n\
         router: planner\n\
         routers:\n  planner:\n    planning_candidates: [\"*sol*\", \"*fable*\"]\n    \
         implementation_candidates: [\"*opus*\"]\n\
         pre_classifier:\n  enabled: true\n  evaluator: [\"*sol*\", \"*fable*\"]\n\
         {extra}agents:\n{}{}",
        state.display(),
        agent_yaml("plan", &[("sol", 1)], &env),
        agent_yaml("work", &[("opus", 2)], &[("MOCK_PRECLASS_JSON", preclass)]),
    )
}

const IMPL_READY_PRECLASS: &str = r#"{"routing":{"task_class":"BugFix","complexity":0.5,"confidence":0.9,"reason":"review"},"planner_phase":{"phase":"implementation","confidence":0.9,"plan_ready":true,"reason":"plan is ready"}}"#;
const PLANNING_PRECLASS: &str = r#"{"routing":{"task_class":"BugFix","complexity":0.5,"confidence":0.9,"reason":"plan"},"planner_phase":{"phase":"planning","confidence":0.9,"plan_ready":false,"reason":"needs a plan"}}"#;

#[tokio::test]
async fn interactive_only_routes_interactive_sessions_but_not_coordinators_or_workers() {
    let yaml = coordinator_yaml("interactive-only", PLANNING_PRECLASS, "", &[]).replace(
        "  - name: plan\n",
        "  - name: plan\n    interactive_only: true\n",
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=plan/sol] hello").await?;
        let route = routing_meta_for(&observed, &sid).expect("interactive routing disclosure");
        assert_eq!(route["candidate"], "plan/sol");
        // The mock joins prompt blocks with newlines, including any router context.
        let text = agent_text(&observed, &sid);
        let (_, echo) = text.split_once("echo:sol:").expect("reply from sol");
        assert!(echo.lines().any(|line| line == "hello"), "{text}");

        let coordinator = new_coordinator_session(&cx).await?;
        let error =
            coordinator_prompt(&cx, &coordinator, "[router: candidate=plan/sol] coordinate")
                .await
                .expect_err("explicit picks cannot bypass automation policy");
        assert!(
            format!("{error:?}").contains("interactive_only"),
            "{error:?}"
        );

        let worker = cx
            .send_request(
                NewSessionRequest::new(std::env::temp_dir()).meta(
                    serde_json::json!({"router_acp": {"session_role": "worker"}})
                        .as_object()
                        .cloned(),
                ),
            )
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        let error = prompt_text(&cx, &worker, "[router: candidate=plan/sol] implement")
            .await
            .expect_err("a host worker cannot use restricted providers");
        assert!(
            format!("{error:?}").contains("interactive_only"),
            "{error:?}"
        );

        let error = coordinator_prompt(&cx, &sid, "coordinate after interactive use")
            .await
            .expect_err("a previously interactive pin cannot coordinate");
        assert!(
            format!("{error:?}").contains("interactive_only"),
            "{error:?}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn coordinator_ignores_implementation_preclass_directive_and_prose() {
    // The live incident: an automated "Review Sub-tasks" nudge classified
    // implementation / plan_ready=true and re-pinned the parent onto the
    // workhorse. Automatic signals must not move a coordinator off a planning
    // model, while an authentic phase directive may update the workflow phase.
    let yaml = coordinator_yaml("coord-phase", IMPL_READY_PRECLASS, "", &[]);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_coordinator_session(&cx).await?;
        let planning = Some(kory_router::config::PlannerPhase::Planning);

        coordinator_prompt(&cx, &sid, "Review Sub-tasks: two children have PRs").await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            planning
        );

        coordinator_prompt(&cx, &sid, "[router: phase=implementation]\nstart the work").await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Implementation)
        );

        coordinator_prompt(&cx, &sid, "ok, implement the plan").await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Implementation)
        );
        assert!(shared.with_session(&sid, |s| s.coordinator).unwrap());
        assert_eq!(
            shared
                .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.to_string())
                .unwrap(),
            "plan/sol"
        );

        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("echo:opus:"),
            "coordinator reached the workhorse: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn non_coordinator_stays_planning_on_an_implementation_preclass() {
    // A pre-classifier guess is not a human handoff: even plan_ready=true
    // keeps an ordinary session in planning until the human accepts.
    let yaml = coordinator_yaml("coord-control", IMPL_READY_PRECLASS, "", &[]);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "Review Sub-tasks: two children have PRs").await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Planning)
        );
        let text = agent_text(&observed, &sid);
        assert!(!text.contains("echo:opus:"), "pre-class handed off: {text}");
        assert!(text.contains("echo:sol:"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn coordinator_role_on_a_prompt_is_sticky_and_pulls_back_to_planning() {
    // Untagged session/new; the first tagged prompt sets the role, and a
    // later untagged prompt does not clear it.
    let yaml = coordinator_yaml("coord-sticky", PLANNING_PRECLASS, "", &[]);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        coordinator_prompt(&cx, &sid, "plan the epic").await?;
        assert!(shared.with_session(&sid, |s| s.coordinator).unwrap());
        prompt_text(&cx, &sid, "go ahead and build it").await?;
        assert!(shared.with_session(&sid, |s| s.coordinator).unwrap());
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Planning)
        );
        assert!(!agent_text(&observed, &sid).contains("echo:opus:"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn coordinator_ignores_prompt_skill_routes() {
    let yaml = coordinator_yaml(
        "coord-skill",
        PLANNING_PRECLASS,
        "skill_routing:\n  - pattern: ship-pr\n    candidates: [\"*opus*\"]\n    \
         marks_implementation_phase: true\n",
        &[],
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_coordinator_session(&cx).await?;
        coordinator_prompt(&cx, &sid, "plan the epic").await?;
        coordinator_prompt(&cx, &sid, "please run ship-pr on the child").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("echo:opus:"),
            "skill moved the coordinator: {text}"
        );
        assert!(
            !text.contains("skill `ship-pr` requires"),
            "coordinator prose must not request a skill handoff: {text}"
        );
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Planning)
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn coordinator_honors_explicit_human_picks() {
    // The model chip (`[router: switch=…]`) and the `model:` shorthand are
    // human picks and still move a coordinator anywhere.
    let yaml = coordinator_yaml("coord-user-pick", PLANNING_PRECLASS, "", &[]);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_coordinator_session(&cx).await?;
        coordinator_prompt(&cx, &sid, "plan the epic").await?;
        coordinator_prompt(&cx, &sid, "opus: take this one yourself").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched plan/sol → work/opus — requested via `opus:` shorthand"),
            "shorthand pick honored: {text}"
        );
        coordinator_prompt(&cx, &sid, "[router: switch=plan/sol]\nback to planning").await?;
        coordinator_prompt(&cx, &sid, "[router: switch=work/opus]\nagain").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched plan/sol → work/opus — requested via [router: switch=…]"),
            "switch= pick honored: {text}"
        );
        assert!(shared.with_session(&sid, |s| s.coordinator).unwrap());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn coordinator_honors_a_pre_pin_model_chip() {
    let yaml = coordinator_yaml("coord-chip", PLANNING_PRECLASS, "", &[]);
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_coordinator_session(&cx).await?;
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.candidate".to_string(),
            SessionConfigOptionValue::value_id("work/opus"),
        ))
        .block_task()
        .await?;
        coordinator_prompt(&cx, &sid, "plan the epic").await?;
        assert!(agent_text(&observed, &sid).contains("echo:opus:"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn coordinator_failover_fails_visibly_instead_of_leaving_the_planning_pool() {
    // The only planning candidate is rate-limited, so the coordinator errors
    // instead of failing over to work/opus.
    let yaml = format!(
        "failover: {{ pause: false }}\n{}",
        coordinator_yaml(
            "coord-failover",
            PLANNING_PRECLASS,
            "",
            &[("MOCK_FAIL_PROMPT_MSG", "rate limit")],
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_coordinator_session(&cx).await?;
        let result = coordinator_prompt(&cx, &sid, "plan the epic").await;
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("echo:opus:"),
            "failover left the pool: {text}"
        );
        let err = result.expect_err("no planner candidate → the turn fails");
        assert!(
            format!("{err:?}").contains("rate limit")
                || format!("{err:?}").contains("no planning candidate"),
            "{err:?}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn non_coordinator_planning_failover_stays_in_the_planning_pool() {
    // Without the coordinator role the rate-limited planner still never
    // fails over onto the implementation-only work/opus.
    let yaml = format!(
        "failover: {{ pause: false }}\n{}",
        coordinator_yaml(
            "coord-failover-control",
            PLANNING_PRECLASS,
            "",
            &[("MOCK_FAIL_PROMPT_MSG", "rate limit")],
        )
    );
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let result = prompt_text(&cx, &sid, "plan the epic").await;
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("echo:opus:"),
            "failover left the pool: {text}"
        );
        result.expect_err("no planning candidate → the turn fails");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn coordinator_keeps_a_human_pick_across_later_prompts() {
    // The model chip is a one-message `[router: switch=…]`. Later coordinator
    // prompts (nudges included) must not pull the session back.
    let yaml = coordinator_yaml("coord-pick-sticks", PLANNING_PRECLASS, "", &[]);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_coordinator_session(&cx).await?;
        coordinator_prompt(&cx, &sid, "plan the epic").await?;
        coordinator_prompt(&cx, &sid, "[router: switch=work/opus]\nyou take it").await?;
        coordinator_prompt(&cx, &sid, "[router: phase=planning]\nReview Sub-tasks").await?;
        coordinator_prompt(&cx, &sid, "and another nudge").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("work/opus → plan/sol"),
            "human pick undone: {text}"
        );
        assert!(shared.with_session(&sid, |s| s.pin_user_pick).unwrap());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_prose_never_hands_off_to_implementation() {
    // The live incident: "We wish to build this as its own tooling." matched
    // a hardcoded `build this` phrase and moved a planning session onto the
    // workhorse. Prose and a bare leading verb are not a handoff.
    let yaml = coordinator_yaml("prose-no-handoff", PLANNING_PRECLASS, "", &[]);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "plan the tooling").await?;
        prompt_text(&cx, &sid, "We wish to build this as its own tooling.").await?;
        prompt_text(&cx, &sid, "implement the login fix").await?;
        prompt_text(&cx, &sid, "ok, ship it").await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Planning)
        );
        let text = agent_text(&observed, &sid);
        assert!(!text.contains("echo:opus:"), "prose handed off: {text}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn accepted_handoff_moves_an_unpicked_session_to_implementation() {
    // Control: without a human model pick, the accepted handoff still
    // re-pins onto the implementation pool.
    let yaml = coordinator_yaml("handoff-unpicked", PLANNING_PRECLASS, "", &[]);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "plan the tooling").await?;
        prompt_text(
            &cx,
            &sid,
            "[router: phase=implementation]\nThe user accepted the plan.",
        )
        .await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Implementation)
        );
        assert!(agent_text(&observed, &sid).contains("echo:opus:"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn accepted_handoff_keeps_a_human_picked_model() {
    // A phase change updates the workflow, not model authority. A later
    // explicit human switch still moves the session.
    let yaml = coordinator_yaml("handoff-picked", PLANNING_PRECLASS, "", &[]);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=plan/sol]\nplan the tooling").await?;
        assert!(shared.with_session(&sid, |s| s.pin_user_pick).unwrap());
        prompt_text(&cx, &sid, "We wish to build this as its own tooling.").await?;
        prompt_text(
            &cx,
            &sid,
            "[router: phase=implementation]\nThe user accepted the plan.",
        )
        .await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Implementation)
        );
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("echo:opus:"),
            "phase change replaced the pick: {text}"
        );
        assert!(
            text.contains("keeping your picked model plan/sol"),
            "the disclosure names the authority that held: {text}"
        );

        prompt_text(&cx, &sid, "[router: switch=work/opus]\nyou take it").await?;
        assert!(agent_text(&observed, &sid).contains("echo:opus:"));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_reloaded_human_pick_survives_the_accepted_handoff() {
    let yaml = coordinator_yaml(
        "handoff-picked-reload",
        PLANNING_PRECLASS,
        "",
        &[("MOCK_SUPPORTS_LIFECYCLE", "1")],
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=plan/sol]\nplan the tooling").await?;
        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;
        cx.send_request(agent_client_protocol::schema::v1::LoadSessionRequest::new(
            sid.clone(),
            std::env::temp_dir(),
        ))
        .block_task()
        .await?;
        assert!(shared.with_session(&sid, |s| s.pin_user_pick).unwrap());
        // Re-pin from the restored state first, so the handoff meets a live pin.
        prompt_text(&cx, &sid, "back to the plan").await?;
        prompt_text(
            &cx,
            &sid,
            "[router: phase=implementation]\nThe user accepted the plan.",
        )
        .await?;
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("echo:opus:"),
            "reloaded pick replaced: {text}"
        );
        assert!(
            text.contains("keeping your picked model plan/sol"),
            "the guard held the restored pick: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn coordinator_role_pulls_an_automatic_workhorse_pin_back_to_planning() {
    // The incident shape: an untagged turn auto-upgraded onto work/opus. The
    // next tagged prompt switches back to the planning pool.
    let yaml = coordinator_yaml("coord-pull-back", IMPL_READY_PRECLASS, "", &[]);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "[router: phase=implementation]\nReview Sub-tasks",
        )
        .await?;
        assert!(agent_text(&observed, &sid).contains("echo:opus:"));
        coordinator_prompt(&cx, &sid, "Review Sub-tasks again").await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("switched work/opus → plan/sol — coordinator returns"),
            "coordinator pulled back: {text}"
        );
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Implementation)
        );
        assert!(shared.with_session(&sid, |s| s.coordinator).unwrap());
        assert_eq!(
            shared
                .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.to_string())
                .unwrap(),
            "plan/sol"
        );
        Ok(())
    })
    .await;
}

// ======================================================================
// Durable orchestration parent: a leading `Implement …` / `/implement`
// makes the session a planner-run parent that selects, assigns and
// reviews work. Workflow phase is Implementation, but the parent's model
// pool stays planning_candidates; only its children use the implementation
// pool. Incident: `Implement EPIC …` pinned Grok (implementation pool, apex
// ranking) while sibling Claude and Codex seats had 81% / 87% headroom.
// ======================================================================

/// The incident's fleet: cordoned home Claude/Codex accounts, healthy
/// siblings, and an implementation-only Grok with the top raw quality.
fn epic_parent_yaml(tag: &str, log: &std::path::Path) -> String {
    let state = temp_state_file(tag);
    let scores = std::env::temp_dir().join(format!(
        "router-acp-scores-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: fable, default_quality: 2.90 }\n\
         \x20 - { id: opus, default_quality: 2.90 }\n\
         \x20 - { id: gpt-6.1-sol, default_quality: 3.00 }\n\
         \x20 - { id: grok-4.7, default_quality: 3.10 }\n",
    )
    .unwrap();
    let log = log.display().to_string();
    let env = [("MOCK_LOG", log.as_str())];
    format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\ncordon: {{ enabled: false }}\n\
         router: planner\nrouters:\n  planner:\n    \
         planning_candidates: [\"*fable*\", \"*gpt-6.1-sol\"]\n    \
         implementation_candidates: [\"*opus*\", \"*grok*\"]\n\
         agents:\n{}{}{}{}{}",
        state.display(),
        scores.display(),
        agent_yaml("claude@home", &[("fable", 3), ("opus", 2)], &env),
        agent_yaml("claude@sibling", &[("fable", 3), ("opus", 2)], &env),
        agent_yaml("codex@home", &[("gpt-6.1-sol", 3)], &env),
        agent_yaml("codex@sibling", &[("gpt-6.1-sol", 3)], &env),
        agent_yaml("grok@seat", &[("grok-4.7", 1)], &env),
    )
}

fn epic_cordon(reason: &str) -> kory_router::headroom::UsageCordon {
    kory_router::headroom::UsageCordon {
        reason: reason.to_string(),
        resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
        resets_at_rfc3339: "2099-01-01T00:00:00+00:00".to_string(),
        soft: true,
    }
}

/// Home accounts past their reserve; siblings at the incident's headroom.
fn cordon_home_accounts(shared: &kory_router::session::Shared, also: &[CandidateId]) {
    let mut cordons: std::collections::HashMap<_, _> = [
        CandidateId::new("claude@home", "fable"),
        CandidateId::new("claude@home", "opus"),
        CandidateId::new("codex@home", "gpt-6.1-sol"),
    ]
    .into_iter()
    .chain(also.iter().cloned())
    .map(|c| {
        (
            c,
            epic_cordon("Weekly usage limit reached (10% capacity reserved)"),
        )
    })
    .collect();
    let mut headroom = shared.headroom.lock().unwrap();
    headroom.set_usage_cordons(std::mem::take(&mut cordons));
    headroom.set_polled_availability(
        [
            (
                CandidateId::new("claude@sibling", "fable"),
                plan_availability(0.81, false),
            ),
            (
                CandidateId::new("codex@sibling", "gpt-6.1-sol"),
                plan_availability(0.87, false),
            ),
        ]
        .into(),
    );
}

/// The exact `session/prompt` Kory Code's SessionManager sends: one text
/// block, `_meta.router_acp.{input_id, agent_origin}`, plus the coordinator
/// role only once the relay has latched Create EPIC.
async fn session_manager_prompt(
    cx: &ConnectionTo<AgentPeer>,
    session_id: &str,
    text: &str,
    coordinator: bool,
) -> Result<PromptResponse, AcpError> {
    let mut router = serde_json::json!({
        "input_id": uuid::Uuid::new_v4().to_string(),
        "agent_origin": false,
    });
    if coordinator {
        router["session_role"] = serde_json::json!("coordinator");
    }
    let meta: agent_client_protocol::schema::v1::Meta =
        serde_json::from_value(serde_json::json!({ "router_acp": router })).unwrap();
    cx.send_request(
        PromptRequest::new(
            session_id.to_string(),
            vec![ContentBlock::from(text.to_string())],
        )
        .meta(meta),
    )
    .block_task()
    .await
}

const EPIC_COMMAND: &str = "/implement EPIC HAI-11556 — fan the planner fixes out to child tickets";

fn assert_planner_parent(
    shared: &kory_router::session::Shared,
    observed: &ObservedHandle,
    sid: &str,
) {
    let text = agent_text(observed, sid);
    let pin = pinned(shared, sid);
    assert!(
        shared.in_planning_pool(&pin),
        "the parent left planning_candidates for {pin}: {text}"
    );
    assert!(
        !pin.agent.ends_with("@home"),
        "a cordoned home account was selected: {pin}"
    );
    assert!(
        !text.contains("grok@seat") || text.contains("skipped"),
        "an implementation-only model ran the parent: {text}"
    );
    assert!(
        text.contains("planner parent: planning_candidates"),
        "the parent role is disclosed: {text}"
    );
    assert!(
        text.contains("planning_candidates"),
        "the routing line names the planning pool: {text}"
    );
    assert!(shared.with_session(sid, |s| s.coordinator).unwrap());
    assert_eq!(
        shared.with_session(sid, |s| s.planner_phase).flatten(),
        Some(kory_router::config::PlannerPhase::Implementation),
        "workflow phase stays Implementation"
    );
    let run = kory_router::planner_workflow::load(shared, sid)
        .unwrap()
        .unwrap();
    assert!(run.coordinator, "the durable run records the parent role");
    assert_eq!(run.phase, kory_router::config::PlannerPhase::Implementation);
}

#[tokio::test]
async fn epic_parent_implement_command_routes_through_the_planning_pool() {
    let log = temp_log("epic-parent-incident");
    let yaml = epic_parent_yaml("epic-parent-incident", &log);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        cordon_home_accounts(&shared, &[]);
        // Independent concurrent sessions: the incident's epic command, a
        // plan-file command, and a control that is not a durable parent.
        let epic = new_session(&cx).await?.session_id.0.to_string();
        let slash = new_session(&cx).await?.session_id.0.to_string();
        let control = new_session(&cx).await?.session_id.0.to_string();
        let (a, b, c) = tokio::join!(
            session_manager_prompt(&cx, &epic, EPIC_COMMAND, false),
            session_manager_prompt(&cx, &slash, "/implement plans/epic.md", false),
            session_manager_prompt(
                &cx,
                &control,
                "[router: phase=implementation]\nbuild the accepted change",
                false
            ),
        );
        a?;
        b?;
        c?;
        assert_planner_parent(&shared, &observed, &epic);
        assert_planner_parent(&shared, &observed, &slash);
        assert!(
            !shared.with_session(&control, |s| s.coordinator).unwrap(),
            "a parent's role never leaks into another session"
        );
        assert!(
            !shared.in_planning_pool(&pinned(&shared, &control)),
            "a non-parent implementation session keeps implementation_candidates"
        );

        // An owned wake (agent-origin, untagged) keeps the parent in place.
        let meta: agent_client_protocol::schema::v1::Meta =
            serde_json::from_value(serde_json::json!({"router_acp":{"agent_origin":true}}))
                .unwrap();
        cx.send_request(
            PromptRequest::new(epic.clone(), vec![ContentBlock::from("child report ready")])
                .meta(meta),
        )
        .block_task()
        .await?;
        assert!(shared.in_planning_pool(&pinned(&shared, &epic)));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn epic_parent_create_epic_handoff_stays_on_the_planning_pool() {
    let log = temp_log("epic-parent-handoff");
    let yaml = epic_parent_yaml("epic-parent-handoff", &log);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        cordon_home_accounts(&shared, &[]);
        let sid = new_session(&cx).await?.session_id.0.to_string();
        session_manager_prompt(&cx, &sid, "/plan split HAI-11556 into child tickets", false)
            .await?;
        // `plannerHandoffPrompt` after an accepted Create EPIC.
        session_manager_prompt(
            &cx,
            &sid,
            "[router: phase=implementation]\n[planner-handoff] The user accepted the plan. \
             Continue from the plan just presented; do not re-plan unless it is insufficient.\n\
             https://linear.app/hickoryai/issue/HAI-11556",
            true,
        )
        .await?;
        session_manager_prompt(&cx, &sid, EPIC_COMMAND, true).await?;
        assert_planner_parent(&shared, &observed, &sid);
        Ok(())
    })
    .await;
}

/// Kory Code's "Proceed with implementation" answer sends `plannerHandoffPrompt`
/// with no coordinator role. That session admits the work and delegates its
/// children, so it is the durable parent and stays on `planning_candidates`.
#[tokio::test]
async fn epic_parent_proceed_handoff_stays_on_the_planning_pool() {
    let log = temp_log("epic-parent-proceed");
    let yaml = epic_parent_yaml("epic-parent-proceed", &log);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        cordon_home_accounts(&shared, &[]);
        let sid = new_session(&cx).await?.session_id.0.to_string();
        session_manager_prompt(&cx, &sid, "/plan fix the planner parent pool", false).await?;
        assert!(shared.in_planning_pool(&pinned(&shared, &sid)));
        session_manager_prompt(
            &cx,
            &sid,
            "[router: phase=implementation]\n[planner-handoff] The user accepted the plan. \
             Continue from the plan just presented; do not re-plan unless it is insufficient.\n\
             https://linear.app/hickoryai/issue/HAI-11584",
            false,
        )
        .await?;
        assert_planner_parent(&shared, &observed, &sid);
        // A run saved before the role was stored is still the handoff's parent.
        let mut run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        run.coordinator = false;
        assert!(
            run.parent_role(),
            "the admitted handoff identifies the parent"
        );

        // An agent-origin wake after the handoff keeps the parent in place.
        let meta: agent_client_protocol::schema::v1::Meta =
            serde_json::from_value(serde_json::json!({"router_acp":{"agent_origin":true}}))
                .unwrap();
        cx.send_request(
            PromptRequest::new(sid.clone(), vec![ContentBlock::from("child report ready")])
                .meta(meta),
        )
        .block_task()
        .await?;
        assert!(shared.in_planning_pool(&pinned(&shared, &sid)));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn epic_parent_reports_when_no_planner_is_eligible() {
    let log = temp_log("epic-parent-no-planner");
    let yaml = format!(
        "failover: {{ pause: false }}\n{}",
        epic_parent_yaml("epic-parent-no-planner", &log)
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        cordon_home_accounts(
            &shared,
            &[
                CandidateId::new("claude@sibling", "fable"),
                CandidateId::new("codex@sibling", "gpt-6.1-sol"),
            ],
        );
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let err = session_manager_prompt(&cx, &sid, EPIC_COMMAND, false)
            .await
            .expect_err("no planner → the parent reports it instead of routing");
        let message = format!("{err:?}");
        assert!(
            message.contains("no planning candidate is routeable"),
            "{message}"
        );
        // The refusal names each planning seat and why it is out, so the
        // operator can see which reserve (and which file) governs.
        for seat in ["claude@home", "claude@sibling", "codex@sibling"] {
            assert!(message.contains(seat), "{seat} unnamed: {message}");
        }
        assert!(
            message.contains("Weekly usage limit reached (10% capacity reserved)"),
            "cordon cause unnamed: {message}"
        );
        let text = agent_text(&observed, &sid);
        assert!(!text.contains("echo:"), "a model answered anyway: {text}");
        assert!(shared.with_session(&sid, |s| s.pin.is_none()).unwrap());

        // A router-owned wake retried against the same cause records it once;
        // a new cause, or the same cause after a turn started, records again.
        for cause in ["no planner: A", "no planner: A", "no planner: B"] {
            kory_router::session::record_delivery_failure(&shared, &sid, cause);
        }
        kory_router::session::clear_delivery_failure(&shared, &sid);
        kory_router::session::record_delivery_failure(&shared, &sid, "no planner: B");
        shared.state.lock().unwrap().flush_log_or_warn();
        let recorded: Vec<String> = shared
            .state
            .lock()
            .unwrap()
            .log_for_all(&sid)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "router_notice" && e.summary.contains("could not start"))
            .map(|e| e.summary)
            .collect();
        assert_eq!(recorded.len(), 3, "{recorded:?}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn epic_parent_fails_over_inside_the_planning_pool() {
    let log = temp_log("epic-parent-failover");
    let yaml = epic_parent_yaml("epic-parent-failover", &log);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        cordon_home_accounts(&shared, &[]);
        let sid = new_session(&cx).await?.session_id.0.to_string();
        session_manager_prompt(&cx, &sid, EPIC_COMMAND, false).await?;
        let first = pinned(&shared, &sid);
        // The parent's model becomes unavailable between turns.
        cordon_home_accounts(&shared, std::slice::from_ref(&first));
        session_manager_prompt(&cx, &sid, "continue reviewing the children", false).await?;
        let next = pinned(&shared, &sid);
        let text = agent_text(&observed, &sid);
        assert_ne!(next, first, "{text}");
        assert!(
            shared.in_planning_pool(&next),
            "failover left the planning pool for {next}: {text}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn epic_parent_honors_an_explicit_human_pick() {
    let log = temp_log("epic-parent-user-pick");
    let yaml = epic_parent_yaml("epic-parent-user-pick", &log);
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        cordon_home_accounts(&shared, &[]);
        let sid = new_session(&cx).await?.session_id.0.to_string();
        session_manager_prompt(
            &cx,
            &sid,
            &format!("[router: candidate=grok@seat/grok-4.7]\n{EPIC_COMMAND}"),
            false,
        )
        .await?;
        assert_eq!(
            pinned(&shared, &sid),
            CandidateId::new("grok@seat", "grok-4.7")
        );
        assert!(shared.with_session(&sid, |s| s.coordinator).unwrap());
        session_manager_prompt(&cx, &sid, "keep going", false).await?;
        assert_eq!(
            pinned(&shared, &sid),
            CandidateId::new("grok@seat", "grok-4.7"),
            "a human pick survives later parent turns"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn epic_parent_role_survives_native_resume_of_a_pre_fix_run() {
    let log = temp_log("epic-parent-resume");
    let yaml = epic_parent_yaml("epic-parent-resume", &log);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        cordon_home_accounts(&shared, &[]);
        let sid = new_session(&cx).await?.session_id.0.to_string();
        session_manager_prompt(&cx, &sid, EPIC_COMMAND, false).await?;
        // A run written before the parent role was recorded, and snapshots
        // that do not carry it either.
        kory_router::planner_workflow::mutate(&shared, &sid, |run| {
            run.coordinator = false;
            Ok(())
        })
        .unwrap();
        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;
        let mut persisted = shared.state.lock().unwrap().get(&sid).unwrap();
        for snapshot in [&mut persisted.routing, &mut persisted.session_config] {
            let snapshot = snapshot.as_mut().expect("planner session checkpoint");
            snapshot["coordinator"] = serde_json::Value::Bool(false);
            snapshot["candidate"] = serde_json::Value::Null;
        }
        shared
            .state
            .lock()
            .unwrap()
            .upsert_checked(sid.clone(), persisted)
            .unwrap();
        cx.send_request(
            agent_client_protocol::schema::v1::ResumeSessionRequest::new(
                sid.clone(),
                std::env::temp_dir(),
            ),
        )
        .block_task()
        .await?;
        assert!(
            shared.with_session(&sid, |s| s.coordinator).unwrap(),
            "the restored parent keeps its role"
        );
        session_manager_prompt(&cx, &sid, "child report ready", false).await?;
        assert!(
            shared.in_planning_pool(&pinned(&shared, &sid)),
            "{}",
            agent_text(&observed, &sid)
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn epic_parent_children_keep_the_implementation_pool() {
    let state = temp_state_file("epic-parent-child-pool");
    let log = temp_log("epic-parent-child-pool");
    let repo = planner_wire_repository();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let env = [("MOCK_LOG", log.to_str().unwrap())];
    let yaml = format!(
        "state_file: {}\nrouter: planner\nauto_upgrade: {{enabled: false}}\n\
         delegation: {{enabled: true}}\nrouters:\n  planner:\n    \
         planning_candidates: ['plan/sol']\n    implementation_candidates: ['work/opus']\n\
         agents:\n{}{}",
        state.display(),
        agent_yaml("plan", &[("sol", 3)], &env),
        agent_yaml("work", &[("opus", 3)], &env),
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        session_manager_prompt(&cx, &sid, EPIC_COMMAND, false).await?;
        assert_eq!(pinned(&shared, &sid), CandidateId::new("plan", "sol"));
        let task = format!(
            "{}MCP_CALL:router-delegate delegate_task {{\"work_id\":\"work-1\",\"task\":\"child-pool-wire\"}}",
            planner_admit_wire_prompt(),
        );
        prompt_text(&cx, &sid, &task).await?;
        let events = wait_for_mock_prompt(&log, "Here's what I'd like you to work on.").await;
        let child = events
            .iter()
            .find(|event| {
                event["event"] == "prompt"
                    && event["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("Here's what I'd like you to work on."))
            })
            .unwrap();
        assert_eq!(child["agent"], "work", "the child runs on implementation_candidates");
        assert_eq!(pinned(&shared, &sid), CandidateId::new("plan", "sol"));
        Ok(())
    })
    .await;
}

fn capacity_failover_yaml(label: &str, failover: &str) -> String {
    let state = temp_state_file(label);
    let scores = std::env::temp_dir().join(format!(
        "router-acp-{label}-{}.yaml",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(
        &scores,
        "models:\n\
         \x20 - { id: m1, default_quality: 0.90 }\n\
         \x20 - { id: m2, default_quality: 0.50 }\n\
         \x20 - { id: m3, default_quality: 0.85 }\n",
    )
    .unwrap();
    format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\n\
         auto_upgrade: {{ enabled: false }}\nfailover: {failover}\nagents:\n{}{}{}",
        state.display(),
        scores.display(),
        agent_yaml(
            "a",
            &[("m1", 3)],
            &[(
                "MOCK_REPLY_TEXT",
                "Selected model is at capacity. Please try a different model.\n\n"
            )]
        ),
        agent_yaml("b", &[("m2", 1)], &[]),
        agent_yaml("c", &[("m3", 2)], &[]),
    )
}

/// Live bug: Codex answered a human-picked Sol with "Selected model is at
/// capacity" as a normal reply, so the turn ended there and every Retry hit
/// the same wall. The router must cordon that model and move the pick to the
/// model nearest its quality (c/m3, not the cheaper b/m2), and stay there.
#[tokio::test]
async fn model_at_capacity_reply_cordons_and_moves_pick_to_nearest_quality() {
    let yaml = capacity_failover_yaml("capacity-failover", "{}");
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        prompt_text(&cx, &sid, "next").await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("a/m1 is at capacity"), "{text}");
        assert!(
            text.contains("failover: static → c/m3"),
            "the replay must land on the nearest-quality model: {text}"
        );
        assert!(
            text.contains("echo:m3:next"),
            "the next turn must stay on it: {text}"
        );
        assert!(!text.contains("echo:m2:"), "{text}");
        Ok(())
    })
    .await;
}

/// A `router.candidate` pin at capacity never moves to the nearest-quality
/// model, the way a prompt-directive pick does.
#[tokio::test]
async fn model_at_capacity_keeps_a_config_pin_on_its_model() {
    let yaml = capacity_failover_yaml("capacity-config-pin", "{ pause: false, max_wait_secs: 0 }");
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        cx.send_request(SetSessionConfigOptionRequest::new(
            sid.clone(),
            "router.candidate".to_string(),
            SessionConfigOptionValue::value_id("a/m1"),
        ))
        .block_task()
        .await?;
        let result = tokio::time::timeout(Duration::from_secs(60), prompt_text(&cx, &sid, "start"))
            .await
            .expect("the turn ended");
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("echo:m3:") && !text.contains("echo:m2:"),
            "another model answered the pin: {text}"
        );
        if let Err(err) = result {
            assert!(format!("{err}").contains("a/m1"), "pin named: {err}");
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn model_at_capacity_reply_passes_through_when_disabled() {
    let yaml = capacity_failover_yaml("capacity-off", "{ on_model_capacity: false }");
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let resp = prompt_text(&cx, &sid, "[router: candidate=a/m1]\nstart").await?;
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("Selected model is at capacity"), "{text}");
        assert!(!text.contains("echo:m3:"), "{text}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn transport_error_as_text_recovers_the_human_pick_with_hot_context() {
    use axum::http::StatusCode;
    use axum::{Router, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};

    for (enabled, recovers) in [(true, true), (false, true), (true, false)] {
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let app = Router::new().route("/responses", post(move || {
            let counter = counter.clone();
            async move {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 || !recovers {
                    (StatusCode::SERVICE_UNAVAILABLE, "upstream connect error or disconnect/reset before headers. reset reason: remote connection failure")
                } else {
                    (StatusCode::OK, "{}")
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let state = temp_state_file("transport-text");
        let log = temp_log("transport-text");
        let yaml = format!(
            "state_file: {}\ndelegation: {{ enabled: false }}\n\
             auto_upgrade: {{ enabled: false }}\n\
             failover: {{ enabled: {enabled}, pause: false, respawn_cooldown_secs: 0, max_attempts: 2, \
             outage_cordon_secs: 1 }}\n\
             llm_proxy: {{ enabled: true, listen: '127.0.0.1:0' }}\nagents:\n{}\
             \x20   llm_proxy:\n      base_url_env: OPENAI_BASE_URL\n\
             \x20     upstream_base_url: 'http://{address}'\n      protocol: openai\n",
            state.display(),
            agent_yaml(
                "a",
                &[("m1", 1)],
                &[
                    ("MOCK_PROXY_REPLY", "1"),
                    ("MOCK_LOG", &log.display().to_string())
                ]
            ),
        );
        let log_for_test = log.clone();
        run_test_shared(yaml, async move |cx, observed, shared| {
            init(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            let result = prompt_text(
                &cx,
                &sid,
                "[router: candidate=a/m1]\nTEXT:Artifact published.\nTOOL:edit",
            )
            .await;
            let text = agent_text(&observed, &sid);
            if enabled && recovers {
                result?;
                assert_eq!(requests.load(Ordering::SeqCst), 2, "one recovery, same pin");
                assert!(text.contains("Provider transport unavailable"), "{text}");
                assert!(
                    text.contains("> provider: unexpected status 503"),
                    "the raw error rides the notice, not the prose: {text}"
                );
                assert!(text.contains("tool:edit"), "replacement answered: {text}");
                let prompts: Vec<_> = read_log(&log_for_test)
                    .into_iter()
                    .filter(|e| e["event"] == "prompt")
                    .collect();
                assert_eq!(prompts.len(), 2);
                assert_eq!(prompts[1]["model"], "m1");
                let partial = shared.state.lock().unwrap().log_for(&sid, 100);
                let saved = partial
                    .iter()
                    .find(|entry| {
                        entry.kind == "agent_response"
                            && entry
                                .detail
                                .as_ref()
                                .and_then(|d| d["interrupted"].as_bool())
                                == Some(true)
                    })
                    .expect("partial progress is saved for recovery");
                assert!(saved.summary.contains("Artifact published."));
                assert!(!saved.summary.contains("unexpected status"));
                let retry = prompts[1]["text"].as_str().unwrap();
                assert!(retry.contains("Do not repeat completed actions"), "{retry}");
                assert!(
                    retry.contains(" transcript --state "),
                    "history lookup: {retry}"
                );
                // A later successful turn must not inherit the old HTTP 503.
                prompt_text(&cx, &sid, "next task").await?;
                assert_eq!(requests.load(Ordering::SeqCst), 3);
            } else {
                assert!(
                    result.is_err(),
                    "failed HTTP request must not complete successfully"
                );
                assert_eq!(requests.load(Ordering::SeqCst), if enabled { 2 } else { 1 });
                assert!(text.contains("unexpected status 503"), "{text}");
                if enabled {
                    assert!(text.contains("failover attempt limit reached"), "{text}");
                } else {
                    assert!(!text.contains("failing over"), "{text}");
                }
            }
            Ok(())
        })
        .await;
        server.abort();
    }
}

#[tokio::test]
async fn sharded_delegates_live_with_their_parent_and_stay_queryable() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state.db");
    let checkout = dir.path().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    let log = temp_log("sharded-delegate");
    let yaml = delegation_yaml(&state, &log, 3);
    let config = dir.path().join("router.yaml");
    std::fs::write(&config, &yaml).unwrap();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let shard = kory_router::state_layout::StateLayout::new(&state)
        .shard_path(&kory_router::state_layout::tag_for_cwd(&checkout));
    let parent = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let seen = parent.clone();
    run_test(yaml, async move |cx, observed| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(checkout.clone()))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        *seen.lock().unwrap() = sid.clone();
        let call = serde_json::json!({"task": "fix button color", "keep_open": true});
        prompt_text(
            &cx,
            &sid,
            &format!("hard integration work\nMCP_CALL:router-delegate delegate_task {call}"),
        )
        .await?;
        let text = agent_text(&observed, &sid);
        let delegate_id = regex::Regex::new(r"delegate_id: (d-[0-9a-f]+)")
            .unwrap()
            .captures(&text)
            .map(|c| c[1].to_string())
            .unwrap_or_else(|| panic!("keep_open returns a delegate_id: {text}"));
        let result = serde_json::json!({"delegate_id": delegate_id});
        prompt_text(
            &cx,
            &sid,
            &format!(
                "MCP_CALL:router-delegate delegate_result {result}\n\
                 MCP_CALL:router-delegate delegate_close {result}"
            ),
        )
        .await?;
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains(&format!("delegate {delegate_id} on cheap/haiku")),
            "delegate_result found the delegate in the parent's shard: {text}"
        );
        Ok(())
    })
    .await;

    let parent = parent.lock().unwrap().clone();
    let conn = rusqlite::Connection::open(&shard).unwrap();
    let ids: Vec<String> = conn
        .prepare("SELECT router_session_id FROM sessions ORDER BY created_at")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert_eq!(ids[0], parent);
    assert!(
        ids[1].starts_with(&format!("{parent}::delegate-")),
        "{ids:?}"
    );
    let delegate_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM session_log WHERE router_session_id = ?1",
            [&ids[1]],
            |row| row.get(0),
        )
        .unwrap();
    assert!(delegate_rows > 0);
    assert!(open_state(&state).all().len() == 2);
    let legacy = rusqlite::Connection::open(&state).unwrap();
    let legacy_sessions: i64 = legacy
        .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(legacy_sessions, 0);

    let output = std::process::Command::new(router_exe())
        .args(["state-query", "--config", config.to_str().unwrap()])
        .args(["v1", "delegates", "--session", &parent])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let delegates: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(delegates["data"]["children"][0]["id"], ids[1].as_str());
}

/// `router: auto` keeps ordinary routing until the operator explicitly asks for
/// the planner workflow; goose sends a typed `/implement` that names a
/// repository skill as that skill's expansion.
#[tokio::test]
async fn an_explicit_command_opts_an_auto_session_into_the_planner_workflow() {
    let repo = tempfile::tempdir().unwrap();
    let dir = repo.path().join(".agents/skills/implement");
    std::fs::create_dir_all(&dir).unwrap();
    let duty =
        "PARENT-DUTY: deploy and verify staging within the admitted scope and existing gates.";
    let restriction =
        "SCOPE-LIMIT: production publication is excluded; preserve every review refusal.";
    let contract = format!("{duty}\n{restriction}");
    std::fs::write(dir.join("SKILL.md"), &contract).unwrap();
    let log = temp_log("auto-opt-in");
    let state = temp_state_file("auto-opt-in");
    let yaml = format!(
        "state_file: {}\nrouter: auto\ndelegation: {{ enabled: false }}\nrouters:\n  planner:\n    planning_candidates: ['plan/*']\n    implementation_candidates: ['work/*']\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("sol", 1)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
        agent_yaml(
            "work",
            &[("opus", 2)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path()))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "implement the login fix").await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.strategy).unwrap(),
            kory_router::config::StrategyKind::Auto,
            "prose that starts with the verb stays an ordinary auto prompt"
        );
        assert!(
            planner_user_prompts(&log)
                .iter()
                .all(|p| !p.contains("[kory planner role")),
            "no planner role reached the provider"
        );
        assert!(planner_user_prompts(&log).iter().all(|p| !p.contains(duty) && !p.contains(restriction)),
            "an uninvoked repository skill grants no workflow scope");
        cx.send_request(PromptRequest::new(sid.clone(), vec![ContentBlock::from("/implement an agent claim")])
            .meta(serde_json::from_value::<agent_client_protocol::schema::v1::Meta>(
                serde_json::json!({"router_acp":{"agent_origin":true}})).unwrap()))
            .block_task().await?;
        assert!(kory_router::planner_workflow::load(&shared, &sid).unwrap().is_none(),
            "an agent claim cannot admit the repository implementation contract");
        let expanded = format!("<turn-context>\nnow\n</turn-context>\n# Loaded Skill: implement (skill)\nDescription.\n\n## Content\n\n{contract}\n\nARGUMENTS: Docs/Plans/X.md\n\n## Supporting Files\n\nSkill directory: x\n");
        prompt_text(
            &cx,
            &sid,
            &expanded,
        )
        .await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.strategy).unwrap(),
            kory_router::config::StrategyKind::Planner
        );
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Implementation)
        );
        let delivered = planner_user_prompts(&log);
        let last = delivered.last().expect("the role invocation reached the provider");
        assert!(last.contains("[kory planner role: select-plan]"), "{last}");
        assert!(last.contains("Arguments: Docs/Plans/X.md"), "{last}");
        assert!(!last.contains("# Loaded Skill"), "{last}");
        assert_eq!(last.matches(duty).count(), 1, "explicit parent duty is delivered once");
        assert_eq!(last.matches(restriction).count(), 1, "explicit restrictive scope is delivered once");
        assert!(!last.contains("[kory planner role: implement-work]"));
        prompt_text(&cx, &sid, "Report local progress; retain all restrictions.").await?;
        let delivered = planner_user_prompts(&log);
        let followup = delivered.last().unwrap();
        assert!(!followup.contains(duty) && !followup.contains(restriction),
            "ordinary follow-up does not replay the entrypoint body");
        Ok(())
    })
    .await;
}

/// An explicit `/implement` makes its session the durable planner parent, so
/// it pins from `planning_candidates` even when `implementation_candidates`
/// would win on boosts; only its `work_id` children use the implementation
/// pool (`epic_parent_children_keep_the_implementation_pool`).
#[tokio::test]
async fn an_explicit_implement_command_pins_its_parent_from_the_planning_pool() {
    let repo = tempfile::tempdir().unwrap();
    let dir = repo.path().join(".agents/skills/implement");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), "REPOSITORY-WORK-SENTINEL").unwrap();
    let log = temp_log("explicit-implement-pool");
    let state = temp_state_file("explicit-implement-pool");
    let yaml = format!(
        "state_file: {}\nrouter: auto\ndelegation: {{ enabled: false }}\nrouters:\n  planner:\n    apex_complexity: 0.0\n    planning_candidates: ['plan/*']\n    implementation_candidates: ['work/*']\n    model_boosts:\n    - {{ pattern: 'plan/*', planning: 9.0, implementation: 9.0 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("fable", 1)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
        agent_yaml(
            "work",
            &[("opus", 2)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path()))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(
            &cx,
            &sid,
            "# Loaded Skill: implement (skill)\nDescription.\n\n## Content\n\nREPOSITORY-WORK-SENTINEL\n\nARGUMENTS:\n\n## Supporting Files\n\nSkill directory: x\n",
        )
        .await?;
        let pinned = shared
            .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
            .unwrap();
        assert_eq!(pinned, "plan");
        assert!(shared.with_session(&sid, |s| s.coordinator).unwrap());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_commands_reverse_phase_and_preserve_repository_guidance_once() {
    let repo = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("plan", "REPOSITORY-PLAN-SENTINEL"),
        ("implement", "REPOSITORY-WORK-SENTINEL"),
    ] {
        let dir = repo.path().join(".agents/skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), text).unwrap();
    }
    let log = temp_log("explicit-workflow-commands");
    let state = temp_state_file("explicit-workflow-commands");
    let yaml = format!(
        "state_file: {}\nrouter: planner\ndelegation: {{ enabled: false }}\nrouters:\n  planner:\n    planning_candidates: ['plan/*']\n    implementation_candidates: ['work/*']\n    create-plan: {{ skill: plan }}\n    implement-work: {{ skill: implement }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("sol", 1)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
        agent_yaml(
            "work",
            &[("opus", 2)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path()))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/plan a local Markdown change").await?;
        assert_eq!(
            shared
                .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                .unwrap(),
            "plan"
        );
        let delivered = planner_user_prompts(&log);
        assert_eq!(
            delivered
                .last()
                .unwrap()
                .matches("REPOSITORY-PLAN-SENTINEL")
                .count(),
            1
        );
        assert!(
            delivered
                .last()
                .unwrap()
                .contains("Arguments: a local Markdown change")
        );
        prompt_text(
            &cx,
            &sid,
            "[router: effort=medium] /implement plans/local.md keep these arguments",
        )
        .await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Implementation)
        );
        // The `/implement` session is the durable parent: it stays on the
        // planning pool while the workflow phase is Implementation.
        assert_eq!(
            shared
                .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                .unwrap(),
            "plan"
        );
        assert!(
            planner_user_prompts(&log)
                .last()
                .unwrap()
                .contains("Arguments: plans/local.md keep these arguments")
        );
        prompt_text(&cx, &sid, "/plan refine the same plan").await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Planning)
        );
        assert_eq!(
            shared
                .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.agent.clone())
                .unwrap(),
            "plan"
        );
        assert_eq!(
            planner_user_prompts(&log)
                .last()
                .unwrap()
                .matches("REPOSITORY-PLAN-SENTINEL")
                .count(),
            1
        );
        prompt_text(
            &cx,
            &sid,
            "Example: `/implement plans/local.md` and quoted \"/implement\" stay examples",
        )
        .await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Planning)
        );
        let meta: agent_client_protocol::schema::v1::Meta = serde_json::from_value(
            serde_json::json!({"router_acp":{"planner_role":"create-plan","agent_origin":true}}),
        )
        .unwrap();
        cx.send_request(
            PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::from("/implement internal guidance")],
            )
            .meta(meta),
        )
        .block_task()
        .await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Planning)
        );
        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        assert_eq!(run.commands.len(), 3);
        assert!(
            run.inputs
                .values()
                .filter(|i| i.origin == "human")
                .all(|i| i.delivered_to.contains(&sid))
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn coordinator_implement_command_changes_workflow_without_changing_planner_role() {
    let yaml = coordinator_yaml("explicit-coordinator-workflow", PLANNING_PRECLASS, "", &[]);
    run_test_shared(yaml, async |cx, _, shared| {
        init(&cx).await?;
        let sid = new_coordinator_session(&cx).await?;
        coordinator_prompt(&cx, &sid, "/plan local scope").await?;
        coordinator_prompt(&cx, &sid, "/implement the admitted scope").await?;
        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Implementation)
        );
        assert!(shared.with_session(&sid, |s| s.coordinator).unwrap());
        assert_eq!(
            shared
                .with_session(&sid, |s| s.pin.as_ref().unwrap().candidate.to_string())
                .unwrap(),
            "plan/sol"
        );
        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        assert!(run.coordinator);
        assert_eq!(run.phase, kory_router::config::PlannerPhase::Implementation);

        coordinator_prompt(&cx, &sid, "/plan refine").await?;
        assert_eq!(
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
                .phase,
            kory_router::config::PlannerPhase::Planning
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn missing_explicit_planner_mapping_fails_before_downstream_execution() {
    let state = temp_state_file("missing-planner-skill");
    let log = temp_log("missing-planner-skill");
    let repo = tempfile::tempdir().unwrap();
    let yaml = format!(
        "state_file: {}\nrouter: planner\nrouters:\n  planner:\n    finish-work: {{ skill: unavailable-skill }}\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[("MOCK_LOG", log.to_str().unwrap())])
    );
    run_test(yaml, async |cx, _| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path()))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        let error = prompt_text(&cx, &sid, "/plan change").await.unwrap_err();
        assert!(format!("{error}").contains("explicit planner mapping finish-work.skill"));
        assert!(planner_user_prompts(&log).is_empty());
        Ok(())
    })
    .await;
}

fn session_state_path(state: &std::path::Path, sid: &str) -> PathBuf {
    use kory_router::state_layout::{SessionHome, StateLayout, home_of};
    match home_of(sid) {
        SessionHome::Legacy => state.to_path_buf(),
        SessionHome::Shard(tag) => StateLayout::new(state).shard_path(&tag),
    }
}

fn planner_wire_repository() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["config", "user.email", "protocol-test@example.invalid"][..],
        &["config", "user.name", "Protocol Test"][..],
    ] {
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(repo.join("README.md"), "planner wire test\n").unwrap();
    for args in [
        &["add", "README.md"][..],
        &["commit", "--quiet", "-m", "initial"][..],
    ] {
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    tmp
}

fn planner_wire_yaml(state: &std::path::Path, log: &std::path::Path) -> String {
    format!(
        r#"state_file: {}
router: planner
delegation: {{ enabled: true, max_concurrent: 1 }}
routers:
  planner:
    planning_candidates: ["planner/sol"]
    implementation_candidates: ["planner/sol"]
agents:
{}"#,
        state.display(),
        agent_yaml(
            "planner",
            &[("sol", 3), ("haiku", 1)],
            &[
                ("MOCK_LOG", log.to_str().unwrap()),
                ("MOCK_CAPS_IMAGE", "1"),
            ],
        )
    )
}

async fn wait_for_mock_prompt(log: &PathBuf, marker: &str) -> Vec<serde_json::Value> {
    // Up to 15 s: a router-delivered follow-up (a background completion, a
    // wake) can take several seconds under a parallel suite. Success returns
    // at once, so the bound costs nothing when the test passes.
    for _ in 0..150 {
        let events = read_log(log);
        if events.iter().any(|event| {
            event["event"] == "prompt"
                && event["text"]
                    .as_str()
                    .is_some_and(|text| text.contains(marker))
        }) {
            return events;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("mock agent did not receive prompt containing {marker:?}");
}

async fn wait_for_mock_prompt_count(log: &PathBuf, marker: &str, count: usize) {
    for _ in 0..150 {
        if mock_prompts(log, marker).len() >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "mock agent did not receive {count} prompts containing {marker:?}: {:?}",
        read_log(log)
    );
}

fn planner_admit_wire_prompt() -> &'static str {
    r#"MCP_CALL:router-delegate planner_workflow {"action":"admit","key":"admit-wire","work":{"work_id":"work-1","plan_id":"plan-1","scope":"implement the admitted wire test","dependencies":[],"required_checks":[],"required_integration_evidence":[],"external_id":"external-work"}}
"#
}

#[tokio::test]
async fn planner_streaming_write_failure_preserves_pending_receipt_without_poisoning_next_turn() {
    let state = temp_state_file("planner-streaming-failure");
    let log = temp_log("planner-streaming-failure");
    let repo = planner_wire_repository();
    run_test_shared(planner_wire_yaml(&state, &log), async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx.send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task().await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
        let db = rusqlite::Connection::open(session_state_path(&state, &sid)).unwrap();
        db.execute_batch("CREATE TRIGGER synthetic_write_failure BEFORE INSERT ON session_log WHEN NEW.kind = 'session_update' BEGIN SELECT RAISE(FAIL, 'synthetic transcript write failure'); END;").unwrap();
        let request = |id: &str| PromptRequest::new(sid.clone(), vec![ContentBlock::from("TEXT:answer remains available")])
            .meta(serde_json::from_value(serde_json::json!({"router_acp": {"input_id": id}})).ok());
        let result = cx.send_request(request("failed-stream-input")).block_task().await?;
        assert_eq!(result.stop_reason, StopReason::EndTurn);
        let run = kory_router::planner_workflow::load(&shared, &sid).unwrap().unwrap();
        assert!(!run.inputs["failed-stream-input"].delivered_to.contains(&sid));
        db.execute_batch("DROP TRIGGER synthetic_write_failure;").unwrap();
        let result = cx.send_request(request("next-stream-input")).block_task().await?;
        assert_eq!(result.stop_reason, StopReason::EndTurn);
        let run = kory_router::planner_workflow::load(&shared, &sid).unwrap().unwrap();
        assert!(!run.inputs["failed-stream-input"].delivered_to.contains(&sid));
        assert!(run.inputs["next-stream-input"].delivered_to.contains(&sid));
        Ok(())
    }).await;
}

#[tokio::test]
async fn planner_child_streaming_failure_fences_initial_and_followup_receipts() {
    let state = temp_state_file("planner-child-streaming-failure");
    let log = temp_log("planner-child-streaming-failure");
    let repo = planner_wire_repository();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(planner_wire_yaml(&state, &log), async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx.send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task().await?.session_id.0.to_string();
        let implementation = PromptRequest::new(sid.clone(), vec![ContentBlock::from("/implement carry original input")])
            .meta(serde_json::from_value(serde_json::json!({"router_acp": {"input_id": "child-input"}})).ok());
        cx.send_request(implementation).block_task().await?;
        prompt_text(&cx, &sid, planner_admit_wire_prompt()).await?;
        let db = rusqlite::Connection::open(session_state_path(&state, &sid)).unwrap();
        db.execute_batch("CREATE TRIGGER synthetic_child_write_failure BEFORE INSERT ON session_log WHEN NEW.kind = 'session_update' AND NEW.router_session_id LIKE '%::delegate-%' BEGIN SELECT RAISE(FAIL, 'synthetic child transcript write failure'); END;").unwrap();
        let task = format!("MCP_CALL:router-delegate delegate_task {}", serde_json::json!({
            "work_id": "work-1", "task": "TEXT:initial-child-answer", "input_ids": ["child-input"]
        }));
        prompt_text(&cx, &sid, &task).await?;
        let events = wait_for_mock_prompt(&log, "Here's what I'd like you to work on.").await;
        assert!(events.iter().any(|event| {
            event["text"].as_str().is_some_and(|text| text.contains("Here's what I'd like you to work on.\n\nTEXT:initial-child-answer"))
                && event["meta"]["router_acp"]["agent_origin"] == true
                && event["meta"]["router_acp"]["work_id"] == "work-1"
        }));
        let run = kory_router::planner_workflow::load(&shared, &sid).unwrap().unwrap();
        assert!(!run.inputs["child-input"].delivered_to.contains("work-1"), "initial child receipt must remain pending");
        let delegate_id = shared.live_delegates.lock().unwrap().keys().next().cloned().unwrap();
        for (label, healthy) in [("failed-followup", false), ("healthy-followup", true)] {
            if healthy { db.execute_batch("DROP TRIGGER synthetic_child_write_failure;").unwrap(); }
            let followup = format!("MCP_CALL:router-delegate delegate_followup {}", serde_json::json!({
                "delegate_id": delegate_id, "message": format!("TEXT:{label}"), "input_ids": ["child-input"]
            }));
            prompt_text(&cx, &sid, &followup).await?;
            let expected = format!("Here's what I'd like you to do next.\n\nTEXT:{label}");
            let events = wait_for_mock_prompt(&log, &expected).await;
            assert!(events.iter().any(|event| {
                event["text"].as_str().is_some_and(|text| text.contains(&expected))
                    && event["meta"]["router_acp"]["agent_origin"] == true
                    && event["meta"]["router_acp"]["work_id"] == "work-1"
            }));
            let delivered = || {
                kory_router::planner_workflow::load(&shared, &sid).unwrap().unwrap().inputs["child-input"]
                    .delivered_to
                    .contains("work-1")
            };
            if healthy {
                // The child's receipt lands once its transcript write is
                // confirmed, which can follow the parent's tool result.
                let _ = tokio::time::timeout(Duration::from_secs(10), async {
                    while !delivered() {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await;
            }
            assert_eq!(delivered(), healthy, "{label}");
        }
        Ok(())
    }).await;
}

#[tokio::test]
async fn reserve_cordon_preserves_planner_child_attempt_and_workspace() {
    use kory_router::delegate_mcp::{DelegateTaskArgs, run_delegate_task};
    let state = temp_state_file("planner-child-hot-reserve");
    let log = temp_log("planner-child-hot-reserve");
    let peer_log = temp_log("planner-child-hot-peer");
    let repo = planner_wire_repository();
    let yaml = planner_wire_yaml(&state, &log).replace(
        "implementation_candidates: [\"planner/sol\"]",
        "implementation_candidates: [\"planner/sol\", \"peer/sol\"]",
    ) + &agent_yaml(
        "peer",
        &[("sol", 3)],
        &[
            ("MOCK_LOG", peer_log.to_str().unwrap()),
            ("MOCK_CAPS_IMAGE", "1"),
        ],
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
        prompt_text(&cx, &sid, planner_admit_wire_prompt()).await?;
        let cordon_seat = |agent: &str| {
            shared.headroom.lock().unwrap().set_usage_cordons(
                [(
                    CandidateId::new(agent, "sol"),
                    kory_router::headroom::UsageCordon {
                        reason: "Weekly reserve reached".into(),
                        resets_at: std::time::SystemTime::now() + Duration::from_secs(3600),
                        resets_at_rfc3339: "2099-01-01T00:00:00Z".into(),
                        soft: true,
                    },
                )]
                .into_iter()
                .collect(),
            );
        };
        // Candidate hints are advisory. Make the first seat deterministic, then
        // make the spare eligible at the exact observed mid-turn transition.
        cordon_seat("peer");
        let args = serde_json::from_value::<DelegateTaskArgs>(serde_json::json!({
            "work_id": "work-1", "task": "durable-reserve-task\nTOOL:edit\nSLEEP:1500",
            "hints": {"candidate": "planner/sol"}
        }))
        .unwrap();
        let task = run_delegate_task(&shared, &sid, args);
        let cordon = async {
            wait_for_mock_prompt(&log, "durable-reserve-task").await;
            let before = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
                .works["work-1"]
                .clone();
            cordon_seat("planner");
            before
        };
        let (result, before) = tokio::join!(task, cordon);
        assert!(result.unwrap().contains("peer/sol"));
        let after = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap()
            .works["work-1"]
            .clone();
        assert_eq!(after.child_id, before.child_id);
        assert_eq!(
            after.attempt.as_ref().unwrap().id,
            before.attempt.as_ref().unwrap().id
        );
        assert_eq!(
            after.workspace.as_ref().unwrap().path,
            before.workspace.as_ref().unwrap().path
        );
        let live = shared.live_delegates.lock().unwrap();
        let delegate = &live[after
            .attempt
            .as_ref()
            .unwrap()
            .delegate_id
            .as_ref()
            .unwrap()];
        assert_eq!(delegate.candidate, CandidateId::new("peer", "sol"));
        assert_eq!(delegate.worker_id, before.child_id);
        assert_eq!(
            delegate.planner.as_ref().unwrap().attempt_id,
            before.attempt.as_ref().unwrap().id
        );
        let child_session = delegate.downstream_sid.clone();
        drop(live);
        let prompts: Vec<_> = read_log(&peer_log)
            .into_iter()
            // The parent can independently migrate for a queued wake. Separate mock
            // adapters reuse session IDs, so bind both the session and assignment.
            .filter(|e| {
                e["event"] == "prompt"
                    && e["sessionId"].as_str() == Some(child_session.as_str())
                    && e["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("durable-reserve-task"))
            })
            .collect();
        assert_eq!(
            prompts.len(),
            1,
            "one hot continuation, without a parent instruction"
        );
        assert!(
            prompts[0]["text"]
                .as_str()
                .unwrap()
                .contains("Hot failover:")
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_durable_child_uses_account_qualified_runtime_and_generation() {
    let state = temp_state_file("planner-account-child");
    let log = temp_log("planner-account-child");
    let repo = planner_wire_repository();
    let planning = claude_credential_fixture(None);
    let implementation = claude_credential_fixture(None);
    let file = implementation.path().join(".credentials.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    value["claudeAiOauth"]["accessToken"] = serde_json::json!("synthetic-worker-access");
    std::fs::write(file, value.to_string()).unwrap();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = format!(
        "state_file: {}\nrouter: planner\nauto_upgrade: {{enabled: false}}\ndelegation: {{enabled: true, candidate_hints: exact}}\nrouters:\n  planner:\n    planning_candidates: ['claude@planning/sol']\n    implementation_candidates: ['claude@implementation/sol']\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "claude@planning",
            &[("sol", 3)],
            &[
                ("CLAUDE_CONFIG_DIR", planning.path().to_str().unwrap()),
                ("MOCK_LOG", log.to_str().unwrap())
            ],
        ),
        agent_yaml(
            "claude@implementation",
            &[("sol", 3)],
            &[
                ("CLAUDE_CONFIG_DIR", implementation.path().to_str().unwrap()),
                ("MOCK_LOG", log.to_str().unwrap())
            ],
        ),
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx.send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task().await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=claude@planning/sol] /implement prepare the assignment").await?;
        let parent_candidate = CandidateId::parse("claude@planning/sol").unwrap();
        let child_candidate = CandidateId::parse("claude@implementation/sol").unwrap();
        assert_eq!(shared.with_session(&sid, |session| session.pin.as_ref().unwrap().candidate.clone()), Some(parent_candidate.clone()));
        let parent_generation = kory_router::auth::request_access_generation(&shared, &parent_candidate).unwrap();
        let child_generation = kory_router::auth::request_access_generation(&shared, &child_candidate).unwrap();
        assert_ne!(parent_generation, child_generation);
        let task = format!(
            "{}MCP_CALL:router-delegate delegate_task {{\"work_id\":\"work-1\",\"task\":\"account-child-wire MCP_CALL:router-worker worker_whoami {{}}\",\"hints\":{{\"candidate\":\"claude@implementation/sol\"}}}}",
            planner_admit_wire_prompt(),
        );
        prompt_text(&cx, &sid, &task).await?;
        let events = wait_for_mock_prompt(&log, "Here's what I'd like you to work on.").await;
        let event = events.iter().find(|event| event["event"] == "prompt"
            && event["text"].as_str().is_some_and(|text| text.contains("Here's what I'd like you to work on."))).unwrap();
        assert_eq!(event["agent"], "claude@implementation");
        assert_eq!(event["model"], "sol");
        let route = shared.planner_child_routes.lock().unwrap().values().next().cloned().unwrap();
        assert_eq!(route.work_id, "work-1");
        assert_eq!(route.candidate, "claude@implementation/sol");
        let persisted = shared.state.lock().unwrap().get(&route.state_sid).unwrap();
        assert_eq!(persisted.agent, "claude@implementation");
        assert_eq!(persisted.model, "sol");
        assert_eq!(persisted.parent_session_id.as_deref(), Some(sid.as_str()));
        let key = shared.planner_child_targets.lock().unwrap().iter().next().cloned().unwrap();
        let targets = shared.targets.lock().unwrap();
        let target = &targets[&key];
        assert_eq!(target.spec.agent_name, "claude@implementation");
        assert_eq!(target.credential_generation.as_deref(), Some(child_generation.as_str()));
        assert_ne!(target.credential_generation.as_deref(), Some(parent_generation.as_str()));
        Ok(())
    }).await;
}

#[tokio::test]
async fn planner_worker_wire_delivers_attachment_and_fences_parent_actions() {
    let state = temp_state_file("planner-worker-wire");
    let log = temp_log("planner-worker-wire");
    let repo = planner_wire_repository();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = planner_wire_yaml(&state, &log);
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();

        let mut implementation = PromptRequest::new(
            sid.clone(),
            vec![
                ContentBlock::from("/implement carry the attached scope"),
                ContentBlock::Image(ImageContent::new("aGk=", "image/png")),
            ],
        );
        implementation.meta = serde_json::from_value(serde_json::json!({
            "router_acp": {"input_id": "impl-input"}
        }))
        .ok();
        cx.send_request(implementation).block_task().await?;

        let child_task = concat!(
            "MCP_LIST:router-worker|",
            "MCP_CALL:router-worker worker_whoami {}|",
            "MCP_CALL:router-worker planner_workflow {\"action\":\"review\",\"key\":\"worker-review\",\"work_id\":\"work-1\",\"revision\":\"ignored\",\"accepted\":true,\"evidence\":[],\"corrections\":null}|",
            "MCP_CALL:router-worker planner_workflow {\"action\":\"integrate\",\"key\":\"worker-integrate\",\"work_id\":\"work-1\",\"receipt\":{\"revision\":\"ignored\",\"evidence\":{\"merge\":\"verified\"}}}|",
            "MCP_CALL:router-worker planner_workflow {\"action\":\"complete\",\"key\":\"worker-complete\",\"queue_evidence\":\"verified\"}"
        );
        let parent_prompt = format!(
            "{}DELEGATE_WORK:work-1:{}",
            planner_admit_wire_prompt(),
            child_task
        );
        prompt_text(&cx, &sid, &parent_prompt).await?;

        let events = wait_for_mock_prompt(&log, "[Router-owned child wake]").await;
        let child = events
            .iter()
            .find(|event| {
                event["event"] == "prompt"
                    && event["model"] == "sol"
                    && event["blocks"].as_array().is_some_and(|blocks| {
                        blocks.iter().any(|block| {
                            block["type"] == "image" && block["data"] == "aGk="
                        })
                    })
            })
            .expect("the admitted worker receives the original image block");
        assert_eq!(child["agent"], "planner");
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("mcp-list:router-worker:")
                && text.contains("worker_whoami")
                && text.matches("implementation children cannot coordinate").count() >= 3,
            "worker MCP bind, identity and parent-action fencing reached the wire: {text}"
        );

        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        let wake_id = run.wakes.keys().next().cloned().expect("child stop wake");
        assert_eq!(run.wakes[&wake_id].deliveries, 1);
        assert!(!run.wakes[&wake_id].acknowledged);

        for _ in 0..30 {
            if !shared
                .with_session(&sid, |session| session.planner_wake_active)
                .unwrap_or(false)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let acknowledge = format!(
            "MCP_CALL:router-delegate planner_workflow {{\"action\":\"acknowledge-input\",\"key\":\"ack-input-wire\",\"input_id\":\"impl-input\",\"owner\":\"work-1\"}}\n\
             MCP_CALL:router-delegate planner_workflow {{\"action\":\"acknowledge-wake\",\"key\":\"ack-wake-wire\",\"wake_id\":\"{wake_id}\"}}"
        );
        prompt_text(&cx, &sid, &acknowledge).await?;
        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        assert!(run.inputs["impl-input"].acknowledged);
        assert!(run.wakes[&wake_id].acknowledged);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn closed_finished_owner_receives_originals_without_reopening_work() {
    use kory_router::delegate_mcp::{DelegateFollowupArgs, run_delegate_followup};
    use kory_router::planner_release::{Checkpoint, Release, Stage};
    use kory_router::planner_workflow as workflow;

    let state = temp_state_file("closed-owner");
    let log = temp_log("closed-owner");
    let repo = planner_wire_repository();
    let owner_agent = agent_yaml(
        "receipt-owner",
        &[("sol", 3)],
        &[
            ("MOCK_LOG", log.to_str().unwrap()),
            ("MOCK_CAPS_IMAGE", "1"),
        ],
    )
    .replace(
        "    models:",
        "    mode_map: { preclass: read-only }\n    models:",
    );
    let yaml = format!("{}{}", planner_wire_yaml(&state, &log), owner_agent);
    run_test_shared(yaml, async |cx, _, shared| {
        let sid = open_planner_parent(&cx, &repo).await?;
        let artifact_revision = "a".repeat(40);
        let image =
            serde_json::to_value(ContentBlock::Image(ImageContent::new("aGk=", "image/png")))
                .unwrap();
        workflow::mutate(&shared, &sid, |run| {
            let mut work: workflow::Work = serde_json::from_value(serde_json::json!({
                "spec": {"work_id": "owner", "plan_id": "owner", "scope": "prior implementation"},
                "child_id": "child-owner", "status": "finished",
                "attempt": {"id": "closed-attempt", "delegate_id": "d-closed",
                            "ended": true, "router_pid": 1, "router_started_at_ms": 1},
                "last_output": "[delegated to receipt-owner/sol, worker child-owner] [delegate_id: d-closed — retained result]",
                "artifact": {"revision": artifact_revision, "changed_paths": ["guide.md"],
                             "checks": {"gate": "pass"}, "evidence": ["verified"]},
                "finish": {"revision": artifact_revision, "evidence": {"proof": "retained"}}
            }))
            .unwrap();
            run.works.insert("owner".into(), work.clone());
            work.spec.work_id = "other".into();
            work.child_id = "child-other".into();
            work.attempt = None;
            run.works.insert("other".into(), work);
            let selection = Checkpoint {
                stage: Stage::Selected,
                revision: "b".repeat(40),
                works: [("owner".into(), artifact_revision.clone())].into(),
                replaces: None,
                evidence: [("selection".into(), "frozen".into())].into(),
            };
            run.releases.insert(
                "round".into(),
                Release {
                    candidate: selection.revision.clone(),
                    works: selection.works.clone(),
                    checkpoints: vec![selection],
                    superseded_by: None,
                },
            );
            for (id, owner, text, attachments) in [
                (
                    "original",
                    "owner",
                    "verbatim operator input",
                    vec![image.clone()],
                ),
                ("another-owner", "other", "keep assigned to other", vec![]),
                ("tool-attempt", "owner", "test denial\nTOOL:edit", vec![]),
            ] {
                run.inputs.insert(
                    id.into(),
                    workflow::InputReceipt {
                        origin: "human".into(),
                        replayed_from: None,
                        text: text.into(),
                        attachments,
                        owner: Some(owner.into()),
                        acknowledged: false,
                        delivered_to: Default::default(),
                    },
                );
            }
            Ok(())
        })
        .unwrap();
        shared.state.lock().unwrap().upsert(
            "old-owner-session".into(),
            kory_router::state::PersistedSession {
                parent_session_id: Some(sid.clone()),
                kind: "delegate".into(),
                agent: "receipt-owner".into(),
                model: "sol".into(),
                cwd: repo.path().join("repo"),
                routing: Some(serde_json::json!({"worker_id":"child-owner"})),
                ..Default::default()
            },
        );
        shared.state.lock().unwrap().upsert(
            "unrelated-old-attempt".into(),
            kory_router::state::PersistedSession {
                parent_session_id: Some(sid.clone()),
                kind: "delegate".into(),
                agent: "other-account".into(),
                model: "sol".into(),
                routing: Some(serde_json::json!({"worker_id":"child-owner"})),
                ..Default::default()
            },
        );

        let follow = |ids: &[&str]| DelegateFollowupArgs {
            delegate_id: "d-closed".into(),
            delivery_only: true,
            input_ids: ids.iter().map(|id| id.to_string()).collect(),
            ..Default::default()
        };
        let ack = |key: &str, owner: &str| workflow::Operation::AcknowledgeInput {
            key: key.into(),
            input_id: "original".into(),
            owner: Some(owner.into()),
        };
        let read = || workflow::load(&shared, &sid).unwrap().unwrap();
        assert!(
            workflow::operate(&shared, &sid, None, ack("before-delivery", "owner"))
                .await
                .is_err()
        );
        assert!(
            run_delegate_followup(&shared, &sid, follow(&["original", "another-owner"]))
                .await
                .is_err()
        );
        workflow::mutate(&shared, &sid, |run| {
            run.works
                .get_mut("owner")
                .unwrap()
                .attempt
                .as_mut()
                .unwrap()
                .ended = false;
            Ok(())
        })
        .unwrap();
        assert!(
            run_delegate_followup(&shared, &sid, follow(&["original"]))
                .await
                .is_err()
        );
        assert!(read().inputs["original"].delivered_to.is_empty());
        assert!(mock_prompts(&log, "[Router receipt-only turn").is_empty());
        workflow::mutate(&shared, &sid, |run| {
            run.works
                .get_mut("owner")
                .unwrap()
                .attempt
                .as_mut()
                .unwrap()
                .ended = true;
            Ok(())
        })
        .unwrap();
        let before = read();

        shared.headroom.lock().unwrap().set_usage_cordons(
            [(CandidateId::new("receipt-owner", "sol"), far_cordon())].into());
        assert!(run_delegate_followup(&shared, &sid, follow(&["original"])).await.is_err());
        assert!(read().inputs["original"].delivered_to.is_empty());
        assert!(mock_prompts(&log, "[Router receipt-only turn").is_empty());
        shared.headroom.lock().unwrap().set_usage_cordons(Default::default());

        assert!(
            run_delegate_followup(&shared, &sid, follow(&["tool-attempt"]))
                .await
                .is_err()
        );
        assert!(read().inputs["tool-attempt"].delivered_to.is_empty());
        run_delegate_followup(&shared, &sid, follow(&["original", "original"]))
            .await
            .unwrap();
        run_delegate_followup(&shared, &sid, follow(&["original"]))
            .await
            .unwrap();

        let events = read_log(&log);
        let served: Vec<_> = events
            .iter()
            .filter(|event| {
                event["event"] == "prompt"
                    && event["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("verbatim operator input"))
            })
            .collect();
        assert_eq!(
            served.len(),
            1,
            "duplicates must not start another delivery"
        );
        let prompt = served[0];
        assert_eq!(prompt["agent"], "receipt-owner");
        assert_eq!(
            prompt["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|block| **block == image)
                .count(),
            1
        );
        let native = &prompt["sessionId"];
        assert!(events.iter().any(|event| event["event"] == "session_new"
            && &event["sessionId"] == native
            && event["mcpServers"] == serde_json::json!([])));
        let after = read();
        assert_eq!(
            serde_json::to_value(&after.works).unwrap(),
            serde_json::to_value(&before.works).unwrap()
        );
        assert_eq!(after.releases, before.releases);
        assert_eq!(
            after.inputs["original"]
                .delivered_to
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["owner"]
        );
        assert!(!after.inputs["original"].acknowledged);
        let deliveries: Vec<serde_json::Value> = after.receipts.iter()
            .filter(|(key, _)| key.starts_with("closed-owner-delivery:"))
            .map(|(_, value)| serde_json::from_str(value).unwrap()).collect();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0]["attempt_id"], "closed-attempt");
        assert_eq!(deliveries[0]["input_ids"], serde_json::json!(["original"]));
        assert_eq!(deliveries[0]["release_revisions"]["round"], artifact_revision);
        assert_eq!(deliveries[0]["work_status"], "finished");
        assert_eq!(deliveries[0]["attempt_ended"], true);
        let receipt_sid = deliveries[0]["session_id"].as_str().unwrap();
        assert_ne!(receipt_sid, sid);
        let transcript = shared.state.lock().unwrap().log_for(receipt_sid, 10);
        assert!(transcript.iter().any(|entry| entry.kind == "user_prompt"
            && entry.detail.as_ref().is_some_and(|detail| detail.to_string().contains("verbatim operator input"))));
        assert!(transcript.iter().any(|entry| entry.kind == "agent_response"));
        assert!(after.inputs["another-owner"].delivered_to.is_empty());
        assert!(
            workflow::operate(&shared, &sid, None, ack("wrong-owner", "other"))
                .await
                .is_err()
        );
        workflow::operate(&shared, &sid, None, ack("after-delivery", "owner"))
            .await
            .unwrap();
        assert!(read().inputs["original"].acknowledged);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_native_resume_restores_durable_role_before_lazy_pin() {
    let state = temp_state_file("planner-native-resume");
    let log = temp_log("planner-native-resume");
    let repo = planner_wire_repository();
    run_test_shared(planner_wire_yaml(&state, &log), async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")).meta(coordinator_meta()))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement resume the durable planner run").await?;
        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        assert!(run.coordinator);
        assert_eq!(run.phase, kory_router::config::PlannerPhase::Implementation);

        // The durable invocation must survive even after it no longer fits in
        // the bounded conversation digest sent to a fresh adapter.
        for index in 0..70 {
            shared.state.lock().unwrap().log(
                &sid,
                &kory_router::state::LogEntry {
                    kind: "agent_response".into(),
                    role: "agent".into(),
                    summary: format!("Completed unrelated inspection {index}"),
                    ..Default::default()
                },
            );
        }
        kory_router::planner_workflow::mutate(&shared, &sid, |run| {
            run.checkpoint = Some(kory_router::planner_workflow::CheckpointReceipt {
                event: "shutdown".into(),
                run_revision: run.revision,
                saved_at_ms: 1234,
            });
            Ok(())
        })
        .unwrap();

        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;

        // The run, rather than either persisted router snapshot, owns these
        // workflow facts. This also makes the native resume path distinct from
        // an in-memory planner session surviving a close.
        let mut persisted = shared.state.lock().unwrap().get(&sid).unwrap();
        for snapshot in [&mut persisted.routing, &mut persisted.session_config] {
            let snapshot = snapshot.as_mut().expect("planner session checkpoint");
            snapshot["planner_phase"] = serde_json::Value::Null;
            snapshot["coordinator"] = serde_json::Value::Bool(false);
        }
        shared
            .state
            .lock()
            .unwrap()
            .upsert_checked(sid.clone(), persisted)
            .unwrap();

        let resume = cx
            .send_request(
                agent_client_protocol::schema::v1::ResumeSessionRequest::new(
                    sid.clone(),
                    repo.path().join("repo"),
                ),
            )
            .block_task()
            .await?;
        let meta = serde_json::to_value(resume.meta).unwrap();
        assert_eq!(meta["router_acp"]["planner_phase"], "implementation");
        assert_eq!(meta["router_acp"]["coordinator"], true);
        let restored = shared
            .with_session(&sid, |session| {
                (
                    session.planner_phase,
                    session.coordinator,
                    session.pin.is_none(),
                    session.resolved_effort.is_none(),
                )
            })
            .expect("native resume restores the exact router session id");
        assert_eq!(
            restored.0,
            Some(kory_router::config::PlannerPhase::Implementation)
        );
        assert!(restored.1, "planner run restores the coordinator role");
        assert!(
            restored.2,
            "resume does not open an adapter before a prompt"
        );
        assert!(
            restored.3,
            "resume does not claim confirmed effective effort before pinning"
        );
        let current =
            "Resume local preparation only; the earlier publication refusal still applies.";
        prompt_text(&cx, &sid, current).await?;
        let events = read_log(&log);
        let forwarded = events[mock_prompts(&log, current)[0]]["text"]
            .as_str()
            .unwrap();
        assert!(forwarded.contains("<resumed-conversation-context>"));
        assert!(
            !forwarded.contains("[Original user command:"),
            "original invocation aged out of the digest"
        );
        let execution: serde_json::Value = serde_json::from_str(
            forwarded
                .split("[Recorded human execution request]\n")
                .nth(1)
                .expect("fresh restored adapter receives durable execution context")
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            execution["input_id"],
            run.execution_input_id.as_deref().unwrap()
        );
        assert_eq!(execution["origin"], "human");
        assert_eq!(execution["command"], "implement");
        assert_eq!(execution["arguments"], "resume the durable planner run");
        assert_eq!(execution["run_status"], "running");
        assert!(execution["run_revision"].as_u64().unwrap() >= run.revision);
        assert_eq!(execution["last_checkpoint"]["event"], "shutdown");
        assert_eq!(execution["last_checkpoint"]["saved_at_ms"], 1234);
        assert!(
            forwarded.contains(current),
            "current restriction is retained verbatim"
        );

        // A model switch uses the same provenance even if a handoff summary
        // happens to contain old context. Inspect the standalone router block.
        let switched_request =
            "[router: switch=planner/haiku]\nReview locally; publication remains refused.";
        prompt_text(&cx, &sid, switched_request).await?;
        let events = read_log(&log);
        let switched = &events[*mock_prompts(&log, "Review locally; publication remains refused.")
            .last()
            .unwrap()];
        assert_eq!(switched["model"], "haiku");
        let contexts = execution_blocks(switched);
        assert_eq!(
            contexts.len(),
            1,
            "one authoritative context block per dispatch"
        );
        assert_eq!(contexts[0]["input_id"], execution["input_id"]);
        assert_eq!(contexts[0]["arguments"], execution["arguments"]);

        // Acknowledged human scope can continue, but agent origin or an
        // explicit withdrawal can never become human authority on dispatch.
        let input_id = run.execution_input_id.as_ref().unwrap();
        for control in ["agent", "withdrawn"] {
            kory_router::planner_workflow::mutate(&shared, &sid, |run| {
                run.inputs.get_mut(input_id).unwrap().origin =
                    if control == "agent" { "agent" } else { "human" }.into();
                if control == "withdrawn" {
                    run.receipts.insert(
                        format!("input-withdrawal:{input_id}"),
                        serde_json::to_string(&kory_router::planner_workflow::InputWithdrawal {
                            at_ms: 2,
                            reason: "operator withdrew the scope".into(),
                        })
                        .unwrap(),
                    );
                }
                Ok(())
            })
            .unwrap();
            let current = format!("Inspect current state for {control}; do not publish.");
            prompt_text(&cx, &sid, &current).await?;
            let events = read_log(&log);
            let event = &events[*mock_prompts(&log, &current).last().unwrap()];
            assert!(
                execution_blocks(event).is_empty(),
                "invalid source: {control}"
            );
            assert!(event["text"].as_str().unwrap().contains(&current));
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_lifecycle_delete_refuses_admitted_work_and_close_keeps_assignment() {
    let state = temp_state_file("planner-lifecycle-admitted-work");
    let log = temp_log("planner-lifecycle-admitted-work");
    let repo = planner_wire_repository();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(planner_wire_yaml(&state, &log), async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement admit this assignment").await?;
        prompt_text(
            &cx,
            &sid,
            &format!(
                "{}DELEGATE_WORK:work-1:leave this assignment unfinished",
                planner_admit_wire_prompt()
            ),
        )
        .await?;
        let assigned = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap()
            .works["work-1"]
            .child_id
            .clone();

        let error = cx
            .send_request(agent_client_protocol::schema::v1::DeleteSessionRequest::new(sid.clone()))
            .block_task()
            .await
            .expect_err("admitted planner work prevents lifecycle deletion");
        assert!(
            format!("{error}").contains("reconcile unfinished planner work"),
            "delete explains the durable-work fence: {error}"
        );

        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;
        assert!(shared.with_session(&sid, |_| ()).is_none());
        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .expect("close preserves durable planner work");
        assert_eq!(run.works["work-1"].child_id, assigned);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn direct_human_roadmap_request_authorizes_durable_work() {
    let state = temp_state_file("planner-human-roadmap");
    let log = temp_log("planner-human-roadmap");
    let repo = planner_wire_repository();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(planner_wire_yaml(&state, &log), async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        let original = format!("/implement ROADMAP.md\n{}", planner_admit_wire_prompt());
        prompt_text(&cx, &sid, &original).await?;
        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        assert_eq!(run.phase, kory_router::config::PlannerPhase::Implementation);
        assert_eq!(run.execution_request.as_deref(), Some(original.as_str()));
        assert_eq!(
            run.works["work-1"].status,
            kory_router::planner_workflow::WorkStatus::Admitted
        );
        let events = read_log(&log);
        assert!(events.iter().any(|event| {
            event["event"] == "prompt"
                && event["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("[kory planner role: select-plan]"))
        }));
        for text in [
            "Implement ROADMAP.md",
            "`implement ROADMAP.md`",
            "Example: implement ROADMAP.md",
            "Do not implement ROADMAP.md",
        ] {
            let request = PromptRequest::new(sid.clone(), vec![ContentBlock::from(text)]);
            assert_eq!(kory_router::planner_workflow::command(&request), None);
        }
        let mut internal =
            PromptRequest::new(sid, vec![ContentBlock::from("implement ROADMAP.md")]);
        internal.meta =
            serde_json::from_value(serde_json::json!({"router_acp":{"agent_origin":true}})).ok();
        assert_eq!(kory_router::planner_workflow::command(&internal), None);
        Ok(())
    })
    .await;
}

/// Kory Code's coordinator `/approve-plan` reaches a checkpointed child as an
/// agent-origin `[router: phase=implementation]` prompt. Only the client's
/// `delegated_approval` attestation makes it the child's authentic
/// implementation request; it never makes the child a parent.
#[tokio::test]
async fn delegated_coordinator_approval_authorizes_child_implementation() {
    let state = temp_state_file("planner-delegated-approval");
    let log = temp_log("planner-delegated-approval");
    let repo = planner_wire_repository();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(planner_wire_yaml(&state, &log), async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/plan back the Daily Huddle measures").await?;
        let send = async |text: &str, router: serde_json::Value| {
            let meta: agent_client_protocol::schema::v1::Meta =
                serde_json::from_value(serde_json::json!({ "router_acp": router })).unwrap();
            cx.send_request(
                PromptRequest::new(sid.clone(), vec![ContentBlock::from(text.to_string())])
                    .meta(meta),
            )
            .block_task()
            .await
        };
        let load = || {
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
        };
        let approval = "[router: phase=implementation]\n[kory-code] Your plan is approved. \
                        Implement it now, as reported.";

        // An unattested agent directive, and an attested planning directive,
        // leave the run where it was.
        send(approval, serde_json::json!({"agent_origin": true})).await?;
        send(
            "[router: phase=planning]\nrevise",
            serde_json::json!({"agent_origin": true, "delegated_approval": {"by": "coordinator"}}),
        )
        .await?;
        let run = load();
        assert_eq!(run.phase, kory_router::config::PlannerPhase::Planning);
        assert!(run.execution_request.is_none());

        send(
            approval,
            serde_json::json!({"agent_origin": true, "delegated_approval": {"by": "coordinator"}}),
        )
        .await?;
        let run = load();
        assert_eq!(run.phase, kory_router::config::PlannerPhase::Implementation);
        assert!(
            run.execution_request
                .as_deref()
                .is_some_and(|r| r.contains("Your plan is approved"))
        );
        let input = &run.inputs[run.execution_input_id.as_ref().unwrap()];
        assert_eq!(input.origin, "coordinator");
        assert!(
            !run.coordinator,
            "a delegated approval never makes a parent"
        );
        assert!(!shared.with_session(&sid, |s| s.coordinator).unwrap());
        Ok(())
    })
    .await;
}

/// A coordinator-spawned plan-checkpoint child sends its first prompt as
/// agent-origin. Its leading planning directive must choose the planning pool
/// even when the ticket brief itself starts with "Implement".
#[tokio::test]
async fn agent_origin_plan_checkpoint_child_starts_on_the_planning_pool() {
    let state = temp_state_file("checkpoint-child-planning-pool");
    let log = temp_log("checkpoint-child-planning-pool");
    let yaml = format!(
        "state_file: {}\nrouter: planner\ndelegation: {{ enabled: false }}\nrouters:\n  planner:\n    planning_candidates: ['plan/sol']\n    implementation_candidates: ['work/grok']\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("sol", 2)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
        agent_yaml(
            "work",
            &[("grok", 1)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, _, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let prompt = "[router: phase=planning]\nImplement the ticket from the approved brief.\n\n\
                      [kory-code] This ticket has a plan checkpoint. Stay in the planning phase.";
        let meta: agent_client_protocol::schema::v1::Meta = serde_json::from_value(
            serde_json::json!({"router_acp":{"input_id":"checkpoint-child-first","agent_origin":true}}),
        )
        .unwrap();
        cx.send_request(
            PromptRequest::new(sid.clone(), vec![ContentBlock::from(prompt)]).meta(meta),
        )
        .block_task()
        .await?;

        assert_eq!(
            shared.with_session(&sid, |s| s.planner_phase).flatten(),
            Some(kory_router::config::PlannerPhase::Planning)
        );
        assert_eq!(pinned(&shared, &sid), CandidateId::new("plan", "sol"));
        Ok(())
    })
    .await;
}

/// The relay sends a coordinator's cancel of its own child as the same bare
/// session/cancel a person's Stop sends, and the coordinator's correction is
/// agent-origin. Only a coordinator is held, so the child's correction and its
/// worker result both still reach it.
#[tokio::test]
async fn an_agent_cancel_of_a_child_leaves_its_wakes_delivering() {
    let state = temp_state_file("planner-child-cancel");
    let log = temp_log("planner-child-cancel");
    let repo = planner_wire_repository();
    let release = repo.path().join("release-worker");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(planner_wire_yaml(&state, &log), async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        let agent = |id: &str, text: String, router: serde_json::Value| {
            let mut router = router;
            router["input_id"] = serde_json::json!(id);
            router["agent_origin"] = serde_json::json!(true);
            PromptRequest::new(sid.clone(), vec![ContentBlock::from(text)])
                .meta(serde_json::from_value(serde_json::json!({ "router_acp": router })).ok())
        };
        let load = || {
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
        };
        prompt_text(&cx, &sid, "/plan the child cancellation test").await?;
        cx.send_request(agent(
            "child-approval",
            "[router: phase=implementation]\n[kory-code] Your plan is approved. Implement it now."
                .into(),
            serde_json::json!({"delegated_approval": {"by": "coordinator"}}),
        ))
        .block_task()
        .await?;
        assert!(!load().parent_role(), "a relay child is not a coordinator");
        let active = cx
            .send_request(agent(
                "child-work",
                format!(
                    "{}DELEGATE_WORK:work-1:WAIT_FILE:{}",
                    planner_admit_wire_prompt(),
                    release.display()
                ),
                serde_json::json!({}),
            ))
            .block_task();
        wait_for_mock_prompt(&log, &format!("\nWAIT_FILE:{}", release.display())).await;
        // The coordinator stops its child (relay cancelSpawnedChild).
        cx.send_notification(CancelNotification::new(sid.clone()))?;
        tokio::time::sleep(Duration::from_millis(750)).await;
        assert!(
            load().client_stop_at.is_none(),
            "a cancel never holds a non-coordinator run"
        );
        std::fs::write(&release, "continue").unwrap();
        active.await?;
        cx.send_request(agent(
            "child-correction",
            "COORDINATOR-CORRECTION".into(),
            serde_json::json!({}),
        ))
        .block_task()
        .await?;
        assert!(!mock_prompts(&log, "COORDINATOR-CORRECTION").is_empty());
        wait_for_mock_prompt(&log, "[Router-owned child wake]").await;
        let run = load();
        assert!(!run.stopped_by_client());
        assert!(run.client_stop_at.is_none());
        Ok(())
    })
    .await;
}

fn coordinator_cancel(sid: &str, origin: &str, auto_ship_armed: bool) -> CancelNotification {
    CancelNotification::new(sid.to_string()).meta(
        serde_json::from_value::<agent_client_protocol::schema::v1::Meta>(serde_json::json!({
            "router_acp": {"cancel_origin": origin, "auto_ship_armed": auto_ship_armed}
        }))
        .unwrap(),
    )
}

const QUEUED_REVIEW: &str = "Review Sub-tasks after the stopped turn";
const QUEUED_REVIEW_ID: &str = "stop-queued-review";

fn queue_stop_review(shared: &kory_router::session::Shared, sid: &str, cwd: &std::path::Path) {
    kory_router::planner_input::send(
        &shared.state.lock().unwrap(),
        sid,
        cwd,
        QUEUED_REVIEW_ID,
        QUEUED_REVIEW,
    )
    .unwrap();
}

async fn coordinator_cancel_delivers_queued_review(origin: &str, auto_ship_armed: bool) {
    let state = temp_state_file("planner-cancel-queued-review");
    let log = temp_log("planner-cancel-queued-review");
    let repo = planner_wire_repository();
    let release = repo.path().join("release-parent");
    let blocked = format!("WAIT_FILE:{}", release.display());
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let active = cx
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::from(blocked.clone())],
                ))
                .block_task();
            wait_for_mock_prompt(&log, &blocked).await;
            queue_stop_review(&shared, &sid, &repo.path().join("repo"));
            assert!(mock_prompts(&log, QUEUED_REVIEW).is_empty());
            cx.send_notification(coordinator_cancel(&sid, origin, auto_ship_armed))?;
            let response = tokio::time::timeout(Duration::from_secs(15), active)
                .await
                .expect("cancel did not settle the active turn")?;
            assert_eq!(response.stop_reason, StopReason::Cancelled);
            let run = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap();
            assert!(run.client_stop_at.is_none());
            wait_for_mock_prompt(&log, QUEUED_REVIEW).await;
            assert!(!release.exists());
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn planner_auto_ship_stop_delivers_queued_review_without_human_input() {
    coordinator_cancel_delivers_queued_review("human_stop", true).await;
}

#[tokio::test]
async fn planner_lifecycle_cancel_does_not_hold_queued_review() {
    coordinator_cancel_delivers_queued_review("lifecycle", false).await;
}

#[tokio::test]
async fn planner_parent_cancel_stops_only_the_parent_turn() {
    let state = temp_state_file("planner-cancel-idle");
    let log = temp_log("planner-cancel-idle");
    let repo = planner_wire_repository();
    let release = repo.path().join("release-worker");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(planner_wire_yaml(&state, &log), async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement the cancellation test").await?;
        let active = cx
            .send_request(PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::from(format!(
                    "{}DELEGATE_WORK:work-1:WAIT_FILE:{}",
                    planner_admit_wire_prompt(),
                    release.display()
                ))],
            ))
            .block_task();
        wait_for_mock_prompt(&log, &format!("\nWAIT_FILE:{}", release.display())).await;
        assert!(!shared.planner_child_targets.lock().unwrap().is_empty());
        let attempt = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap()
            .works["work-1"]
            .attempt
            .clone();
        assert!(
            !attempt.as_ref().unwrap().ended,
            "the cancellation control needs a live worker"
        );
        cx.send_notification(coordinator_cancel(&sid, "human_stop", false))?;
        tokio::time::sleep(Duration::from_millis(750)).await;
        assert!(!shared.planner_child_routes.lock().unwrap().is_empty());
        assert!(!shared.planner_child_targets.lock().unwrap().is_empty());
        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        assert_eq!(
            run.status,
            kory_router::planner_workflow::RunStatus::Running
        );
        assert!(run.works["work-1"].workspace.is_some());
        let after = run.works["work-1"].attempt.as_ref().unwrap();
        let before = attempt.as_ref().unwrap();
        assert_eq!((&after.id, after.ended), (&before.id, before.ended));
        assert!(
            run.client_stop_at.is_some(),
            "Stop holds the parent's router-started turns"
        );
        queue_stop_review(&shared, &sid, &repo.path().join("repo"));
        std::fs::write(&release, "continue").unwrap();
        active.await?;
        // The worker's result arrives during the hold and waits for the parent.
        tokio::time::timeout(Duration::from_secs(15), async {
            while !kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
                .works["work-1"]
                .attempt
                .as_ref()
                .is_some_and(|attempt| attempt.ended)
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the worker finishes while the parent is held");
        let parent_prompts = || {
            let events = read_log(&log);
            let parent = events
                .iter()
                .find(|e| {
                    e["event"] == "prompt"
                        && e["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("the cancellation test"))
                })
                .map(|e| e["sessionId"].clone())
                .unwrap();
            events
                .iter()
                .filter(|e| e["event"] == "prompt" && e["sessionId"] == parent)
                .count()
        };
        let prompts = parent_prompts();
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(
            mock_prompts(&log, "[Router-owned child wake]").is_empty(),
            "no router wake reaches a stopped parent"
        );
        assert_eq!(parent_prompts(), prompts, "no router-started parent turn");
        assert!(mock_prompts(&log, QUEUED_REVIEW).is_empty());
        let held = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        assert!(held.client_stop_at.is_some());
        assert!(
            held.parent_queue
                .iter()
                .any(|input| input.input_id == QUEUED_REVIEW_ID)
        );
        assert!(
            !held.wakes.is_empty(),
            "the worker result stays parked for the parent"
        );
        // A run an older router paused, with a stale permission wait, resumes
        // on the person's next message, even a plain question.
        kory_router::planner_workflow::mutate(&shared, &sid, |run| {
            run.status = kory_router::planner_workflow::RunStatus::Paused;
            run.approval_waits.insert("stale:1".into());
            Ok(())
        })
        .unwrap();
        prompt_text(&cx, &sid, "what is the worker doing?").await?;
        // The human's message releases the hold and the parked worker result.
        wait_for_mock_prompt(&log, QUEUED_REVIEW).await;
        wait_for_mock_prompt(&log, "[Router-owned child wake]").await;
        assert!(
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
                .client_stop_at
                .is_none()
        );
        // Under load a router wake turn can hold the parent when the message arrives; the
        // message is then queued and the run resumes when it is delivered, after prompt_text
        // returns. Wait for that delivery (bounded) instead of reading the status at once.
        let mut run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        for _ in 0..100 {
            if run.status == kory_router::planner_workflow::RunStatus::Running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            run = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap();
        }
        assert_eq!(
            run.status,
            kory_router::planner_workflow::RunStatus::Running
        );
        assert!(run.approval_waits.is_empty());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn queued_planner_turn_collects_managed_background_without_client_cancellation() {
    let state = temp_state_file("planner-queued-background");
    let log = temp_log("planner-queued-background");
    let repo = planner_wire_repository();
    // SAFETY: every helper-enabled test uses the same executable.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(
        planner_wire_yaml(&state, &log),
        async |cx, observed, shared| {
            init_with_terminals(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &sid, "/implement authorized test").await?;
            // Held open until the background request is queued behind it.
            let release = log.with_extension("release");
            let _ = std::fs::remove_file(&release);
            let active = cx
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::from(format!(
                        "original-active-turn\nWAIT_FILE:{}",
                        release.display()
                    ))],
                ))
                .block_task();
            wait_for_mock_prompt(&log, "original-active-turn").await;
            // Its response arrives only once its own turn has run, so it is
            // awaited after the active turn is released.
            let queued = cx
                .send_request(
                    PromptRequest::new(
                        sid.clone(),
                        vec![ContentBlock::from("BACKGROUND_START:echo managed")],
                    )
                    .meta(
                        serde_json::from_value(
                            serde_json::json!({"router_acp":{"input_id":"queued-background"}}),
                        )
                        .ok(),
                    ),
                )
                .block_task();
            tokio::time::timeout(Duration::from_secs(10), async {
                while !kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .parent_queue
                    .iter()
                    .any(|input| input.input_id == "queued-background")
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the background request queued behind the active turn");
            std::fs::write(&release, "").unwrap();
            active.await?;
            queued.await?;
            wait_for_mock_prompt(&log, "kory managed background completed").await;
            // The completion turn's reply streams after its prompt is logged.
            let text = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let text = agent_text(&observed, &sid);
                    if text.contains("watch-fired") {
                        return text;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap_or_else(|_| agent_text(&observed, &sid));
            assert!(text.contains("watch-fired"), "{text}");
            assert_eq!(observed.lock().unwrap().terminal_creates.len(), 1);
            // The queue entry is retired when that turn finishes, a moment
            // after the provider receives its prompt.
            tokio::time::timeout(Duration::from_secs(10), async {
                while !kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .parent_queue
                    .is_empty()
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the queued background turn retired its queue entry");
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn queued_planner_turn_waits_out_outage_without_client_cancellation() {
    let state = temp_state_file("planner-queued-outage");
    let log = temp_log("planner-queued-outage");
    let repo = planner_wire_repository();
    let yaml = format!(
        r#"state_file: {}
router: planner
delegation: {{ enabled: false }}
auto_upgrade: {{ enabled: false }}
failover: {{ outage_cordon_secs: 1 }}
routers:
  planner:
    planning_candidates: ['planner/sol']
    implementation_candidates: ['planner/sol']
agents:
{}"#,
        state.display(),
        agent_yaml(
            "planner",
            &[("sol", 3)],
            &[
                ("MOCK_LOG", log.to_str().unwrap()),
                ("MOCK_FAIL_PROMPT_MSG", "503 Service Unavailable"),
                ("MOCK_FAIL_PROMPT_AFTER", "2"),
                ("MOCK_FAIL_PROMPT_TIMES", "1"),
            ],
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement authorized test").await?;
        let active = cx
            .send_request(PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::from("SLEEP:1000 original-active-turn")],
            ))
            .block_task();
        wait_for_mock_prompt(&log, "original-active-turn").await;
        cx.send_request(
            PromptRequest::new(sid.clone(), vec![ContentBlock::from("queued-outage-turn")]).meta(
                serde_json::from_value(
                    serde_json::json!({"router_acp":{"input_id":"queued-outage"}}),
                )
                .ok(),
            ),
        )
        .block_task()
        .await?;
        active.await?;
        for _ in 0..40 {
            let queue_empty = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
                .parent_queue
                .is_empty();
            if queue_empty && agent_text(&observed, &sid).contains("queued-outage-turn") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let text = agent_text(&observed, &sid);
        assert!(text.contains("no other model can serve"), "{text}");
        assert!(text.contains("retrying sol now"), "{text}");
        assert!(text.contains("queued-outage-turn"), "{text}");
        assert!(
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
                .parent_queue
                .is_empty()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn queued_planner_commands_keep_fifo_controls_and_original_images() {
    let state = temp_state_file("planner-fifo-controls");
    let log = temp_log("planner-fifo-controls");
    let repo = planner_wire_repository();
    let yaml = format!(
        "state_file: {}\nrouter: planner\nrouters:\n  planner:\n    planning_candidates: ['plan/sol']\n    implementation_candidates: ['work/sol']\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("sol", 2)],
            &[
                ("MOCK_LOG", log.to_str().unwrap()),
                ("MOCK_CAPS_IMAGE", "1")
            ]
        ),
        agent_yaml(
            "work",
            &[("sol", 2)],
            &[
                ("MOCK_LOG", log.to_str().unwrap()),
                ("MOCK_CAPS_IMAGE", "1")
            ]
        )
    );
    run_test_shared(yaml, async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement initial admitted scope").await?;
        // The active turn stays open until the assertions below have run;
        // a fixed sleep let it finish first on a loaded machine.
        let release = log.with_extension("release");
        let _ = std::fs::remove_file(&release);
        let active = cx
            .send_request(PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::from(format!(
                    "[router: effort=low] original-active-turn\nWAIT_FILE:{}",
                    release.display()
                ))],
            ))
            .block_task();
        wait_for_mock_prompt(&log, "original-active-turn").await;
        for (id, text) in [
            (
                "queued-one",
                "[router: switch=plan/sol, effort=medium] /plan fifo-plan",
            ),
            (
                "queued-two",
                "[router: switch=work/sol, effort=high] /implement fifo-implement",
            ),
        ] {
            let mut request = PromptRequest::new(
                sid.clone(),
                vec![
                    ContentBlock::from(text),
                    ContentBlock::Image(ImageContent::new(id, "image/png")),
                ],
            );
            request.meta =
                serde_json::from_value(serde_json::json!({"router_acp":{"input_id":id}})).ok();
            cx.send_request(request).block_task().await?;
        }
        let malformed = cx
            .send_request(PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::from("[router: effort=bogus] /plan invalid")],
            ))
            .block_task()
            .await;
        assert!(
            malformed.is_err(),
            "malformed queued controls fail through ACP"
        );
        assert_eq!(
            shared.with_session(&sid, |s| s.effort_request).flatten(),
            Some(kory_router::candidate::EffortLevel::Low)
        );
        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        assert_eq!(
            run.parent_queue
                .iter()
                .map(|input| input.input_id.as_str())
                .collect::<Vec<_>>(),
            ["queued-one", "queued-two"]
        );
        assert!(
            run.inputs["queued-one"]
                .text
                .starts_with("[router: switch=plan/sol")
        );
        std::fs::write(&release, "").unwrap();
        active.await?;
        let events = wait_for_mock_prompt(&log, "fifo-implement").await;
        let first = events
            .iter()
            .position(|event| {
                event["event"] == "prompt"
                    && event["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("Arguments: fifo-plan"))
            })
            .expect("planning command delivered");
        let second = events
            .iter()
            .position(|event| {
                event["event"] == "prompt"
                    && event["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("Arguments: fifo-implement"))
            })
            .expect("implementation command delivered");
        assert!(first < second);
        for (index, agent, image) in [
            (first, "plan", "queued-one"),
            (second, "work", "queued-two"),
        ] {
            assert_eq!(events[index]["agent"], agent);
            assert!(
                events[index]["blocks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|block| block["type"] == "image" && block["data"] == image)
            );
        }
        assert_eq!(
            shared.with_session(&sid, |s| s.effort_request).flatten(),
            Some(kory_router::candidate::EffortLevel::High)
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_coordinator_never_routes_incidental_skills_even_within_the_planning_pool() {
    let state = temp_state_file("planner-incidental-skill");
    let log = temp_log("planner-incidental-skill");
    let repo = planner_wire_repository();
    let yaml = format!(
        "state_file: {}\nrouter: planner\nauto_upgrade: {{enabled: false}}\nrouters:\n  planner:\n    planning_candidates: ['plan/sol', 'review/opus']\n    implementation_candidates: ['work/sol']\nskill_routing:\n  - pattern: smokescreen\n    candidates: ['review/opus']\nagents:\n{}{}{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("sol", 2)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
        agent_yaml("work", &[("sol", 2)], &[]),
        agent_yaml(
            "review",
            &[("opus", 3)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = cx.send_request(NewSessionRequest::new(repo.path().join("repo"))).block_task().await?.session_id.to_string();
        prompt_text(&cx, &sid, "[router: candidate=plan/sol] /implement initial scope").await?;
        assert!(shared.with_session(&sid, |s| s.coordinator).unwrap());
        let original = shared.with_session(&sid, |s| s.pin.as_ref().unwrap().downstream_sid.clone()).unwrap();
        for text in [
            "The NAS mount and agents.env file with the smokescreen credentials are unchanged. Fix the code.",
            "Please run smokescreen on the child, not on the coordinator.",
            "/smokescreen development",
        ] {
            prompt_text(&cx, &sid, text).await?;
        }
        cx.send_request(PromptRequest::new(sid.clone(), vec![ContentBlock::from("run smokescreen")])
            .meta(serde_json::from_value(serde_json::json!({"router_acp":{"agent_origin":true}})).ok()))
            .block_task().await?;
        shared.with_session(&sid, |s| {
            let pin = s.pin.as_ref().unwrap();
            assert_eq!(pin.candidate, CandidateId::new("plan", "sol"));
            assert_eq!(pin.downstream_sid, original);
            assert!(s.elevation_skill.is_none());
            assert!(s.pending_switch.is_none());
        }).unwrap();
        let text = agent_text(&observed, &sid);
        assert!(!text.contains("skill `smokescreen` requires"));
        assert!(!text.contains("switched plan/sol"));
        Ok(())
    }).await;
}

#[tokio::test]
async fn queued_planner_role_honors_repository_skill_routing() {
    let state = temp_state_file("planner-queued-skill");
    let log = temp_log("planner-queued-skill");
    let repo = planner_wire_repository();
    let yaml = format!(
        "state_file: {}\nrouter: planner\nrouters:\n  planner:\n    planning_candidates: ['plan/sol', 'review/opus']\n    implementation_candidates: ['work/sol']\nskill_routing:\n  - pattern: create-plan\n    candidates: ['review/opus']\nagents:\n{}{}{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("sol", 2)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
        agent_yaml(
            "work",
            &[("sol", 2)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
        agent_yaml(
            "review",
            &[("opus", 3)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, _, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(
            &cx,
            &sid,
            "[router: candidate=work/sol] /implement initial scope",
        )
        .await?;
        let active = cx
            .send_request(PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::from("SLEEP:1000 queued-skill-active")],
            ))
            .block_task();
        wait_for_mock_prompt(&log, "queued-skill-active").await;
        prompt_text(&cx, &sid, "/plan use-repository-model-policy").await?;
        active.await?;
        let events = wait_for_mock_prompt(&log, "Arguments: use-repository-model-policy").await;
        let delivered = events
            .iter()
            .find(|event| {
                event["event"] == "prompt"
                    && event["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("Arguments: use-repository-model-policy"))
            })
            .expect("queued role guidance delivered");
        assert_eq!(delivered["agent"], "review");
        assert_eq!(delivered["model"], "opus");
        assert_eq!(
            shared
                .with_session(&sid, |s| s.elevation_skill.clone())
                .flatten()
                .as_deref(),
            Some("create-plan")
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_wake_loop_suppresses_active_paused_and_approval_parent() {
    let state = temp_state_file("planner-wake-fences");
    let log = temp_log("planner-wake-fences");
    let repo = planner_wire_repository();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(
        planner_wire_yaml(&state, &log),
        async |cx, _observed, shared| {
            init(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &sid, "/implement prepare a bounded assignment").await?;
            prompt_text(&cx, &sid, planner_admit_wire_prompt()).await?;

            let identity = kory_router::planner_workflow::begin_work(&shared, &sid, "work-1")
                .await
                .map_err(|error| AcpError::internal_error().data(error))?
                .0;
            kory_router::planner_workflow::attempt_ended(
                &shared,
                &sid,
                &identity,
                None,
                "child stopped during the wire fence test".into(),
                true,
            )
            .map_err(|error| AcpError::internal_error().data(error))?;

            shared.with_session(&sid, |session| session.prompt_activity = 1);
            tokio::time::sleep(Duration::from_millis(1200)).await;
            assert_eq!(
                kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .wakes
                    .values()
                    .next()
                    .unwrap()
                    .deliveries,
                0,
                "active parent suppresses automatic wake"
            );

            shared.with_session(&sid, |session| session.prompt_activity = 0);
            kory_router::planner_workflow::mutate(&shared, &sid, |run| {
                run.status = kory_router::planner_workflow::RunStatus::Paused;
                Ok(())
            })
            .map_err(|error| AcpError::internal_error().data(error))?;
            tokio::time::sleep(Duration::from_millis(1200)).await;
            assert_eq!(
                kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .wakes
                    .values()
                    .next()
                    .unwrap()
                    .deliveries,
                0,
                "paused parent suppresses automatic wake"
            );

            kory_router::planner_workflow::mutate(&shared, &sid, |run| {
                run.status = kory_router::planner_workflow::RunStatus::Running;
                run.approval_waits.insert("approval-1".into());
                Ok(())
            })
            .map_err(|error| AcpError::internal_error().data(error))?;
            tokio::time::sleep(Duration::from_millis(1200)).await;
            assert_eq!(
                kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .wakes
                    .values()
                    .next()
                    .unwrap()
                    .deliveries,
                0,
                "approval wait suppresses automatic wake"
            );

            kory_router::planner_workflow::mutate(&shared, &sid, |run| {
                run.approval_waits.remove("approval-1");
                Ok(())
            })
            .map_err(|error| AcpError::internal_error().data(error))?;
            wait_for_mock_prompt(&log, "[Router-owned child wake]").await;
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let run = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap();
            assert_eq!(
                run.wakes.values().next().unwrap().deliveries,
                1,
                "retry fencing prevents duplicate delivery inside the retry window"
            );
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn planner_child_status_restores_only_the_current_router_attempt() {
    let state = temp_state_file("planner-child-status");
    let log = temp_log("planner-child-status");
    let repo = planner_wire_repository();
    run_test_shared(planner_wire_yaml(&state, &log), async |cx, _, shared| {
        cx.send_request(
            InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
                serde_json::from_value(serde_json::json!({
                    "_meta": {"router_acp": {"planner_children": true}}
                }))
                .unwrap(),
            ),
        )
        .block_task()
        .await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        let mut run = kory_router::planner_workflow::ensure(&shared, &sid).unwrap();
        run.phase = kory_router::config::PlannerPhase::Implementation;
        run.execution_request = Some("authorized test execution".into());
        kory_router::planner_workflow::save(&shared, &sid, &mut run).unwrap();
        kory_router::planner_workflow::operate(
            &shared,
            &sid,
            None,
            kory_router::planner_workflow::Operation::Admit {
                key: "admit-status-wire".into(),
                work: kory_router::planner_workflow::WorkSpec {
                    work_id: "work-1".into(),
                    plan_id: "plan-1".into(),
                    scope: "restore the child presentation".into(),
                    dependencies: Vec::new(),
                    ready_dependencies: Default::default(),
                    legacy_owned_paths: (),
                    required_checks: Vec::new(),
                    required_integration_evidence: Vec::new(),
                    repository: None,
                    external_id: Some("external-work".into()),
                    completion_contract_version: None,
                },
            },
        )
        .await
        .unwrap();
        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .unwrap();
        let child = run.works["work-1"].child_id.clone();
        let request = || {
            agent_client_protocol::UntypedMessage::new(
                "router-acp/planner-child",
                serde_json::json!({
                    "sessionId": sid, "child_id": child, "action": "status"
                }),
            )
            .unwrap()
        };
        let idle = cx.send_request(request()).block_task().await?;
        assert_eq!(idle["active"], false);
        assert_eq!(idle["effort_confirmed"], false);
        let (actor, _, _, _) = kory_router::planner_workflow::begin_work(&shared, &sid, "work-1")
            .await
            .unwrap();
        let state_sid = format!("{sid}::attempt-state");
        shared
            .state
            .lock()
            .unwrap()
            .upsert_checked(
                state_sid.clone(),
                kory_router::state::PersistedSession {
                    routing: Some(
                        serde_json::json!({"effort": {"resolved": "high", "confirmed": false}}),
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
        shared.planner_child_routes.lock().unwrap().insert(
            (
                kory_router::downstream::ProcessKey("test".into()),
                "downstream".into(),
            ),
            kory_router::planner_client::ChildRoute {
                parent_sid: sid.clone(),
                work_id: "work-1".into(),
                child_id: child.clone(),
                attempt_id: actor.attempt_id.clone(),
                candidate: "test/model".into(),
                state_sid: state_sid.clone(),
            },
        );
        let active = cx.send_request(request()).block_task().await?;
        assert_eq!(active["active"], true);
        assert_eq!(active["attempt_id"], actor.attempt_id);
        assert_eq!(active["child_id"], child);
        assert_eq!(active["work_id"], "work-1");
        assert_eq!(active["effort_confirmed"], false);
        assert!(active["effort"].is_null());
        assert_eq!(
            active["revision"],
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
                .revision
        );
        shared
            .state
            .lock()
            .unwrap()
            .patch_session_routing(
                &state_sid,
                &serde_json::json!({
                    "effort": {"resolved": "high", "confirmed": true}
                }),
            )
            .unwrap();
        let confirmed = cx.send_request(request()).block_task().await?;
        assert_eq!(confirmed["effort_confirmed"], true);
        assert_eq!(confirmed["effort"], "high");
        kory_router::planner_workflow::mutate(&shared, &sid, |run| {
            run.works
                .get_mut("work-1")
                .unwrap()
                .attempt
                .as_mut()
                .unwrap()
                .ended = true;
            Ok(())
        })
        .unwrap();
        let ended = cx.send_request(request()).block_task().await?;
        assert_eq!(ended["active"], false);
        assert_eq!(ended["effort_confirmed"], false);
        assert!(ended["effort"].is_null());
        kory_router::planner_workflow::mutate(&shared, &sid, |run| {
            let attempt = run
                .works
                .get_mut("work-1")
                .unwrap()
                .attempt
                .as_mut()
                .unwrap();
            attempt.ended = false;
            attempt.router_pid = 0;
            Ok(())
        })
        .unwrap();
        let stale = cx.send_request(request()).block_task().await?;
        assert_eq!(
            stale["active"], false,
            "a different router generation cannot claim the saved attempt"
        );
        assert_eq!(stale["effort_confirmed"], false);
        let wrong_child = agent_client_protocol::UntypedMessage::new(
            "router-acp/planner-child",
            serde_json::json!({
                "sessionId": sid, "child_id": "another-child", "action": "status"
            }),
        )
        .unwrap();
        assert!(cx.send_request(wrong_child).block_task().await.is_err());
        Ok(())
    })
    .await;
}

// ----------------------------------------------------------------------
// MCP OAuth broker: project `.mcp.json` servers, one router sign-in
// ----------------------------------------------------------------------

/// One store root for every broker test in this process (the env var is
/// read when `Shared` is built); each test's fake upstream has its own port,
/// so its store key is its own.
fn mcp_store_root() -> &'static std::path::Path {
    static ROOT: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let root = ROOT.get_or_init(|| tempfile::tempdir().unwrap()).path();
    // SAFETY: test-scoped env mutation; the value is identical everywhere.
    unsafe { std::env::set_var(kory_router::mcp_oauth::STORE_ENV, root) };
    root
}

/// A fake streamable-HTTP MCP upstream that records each Authorization header.
async fn fake_mcp_upstream() -> (String, Arc<Mutex<Vec<String>>>) {
    use axum::routing::post;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let app = axum::Router::new()
        .route(
            "/mcp",
            post(
                |axum::extract::State(seen): axum::extract::State<Arc<Mutex<Vec<String>>>>,
                 headers: axum::http::HeaderMap| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    seen.lock().unwrap().push(auth);
                    axum::Json(serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"tools":[]}}))
                },
            ),
        )
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/mcp"), seen)
}

/// A git project whose `.mcp.json` names `fake` (remote, brokerable) and
/// `local` (stdio, untouched), with the router already signed in to `fake`.
fn signed_in_project(upstream: &str) -> tempfile::TempDir {
    use kory_router::mcp_oauth::{ClientRecord, Endpoints, RemoteServer, Tokens};
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(
        dir.path().join(".mcp.json"),
        serde_json::json!({"mcpServers": {"fake": {"type": "http", "url": upstream},
            "local": {"command": "true"}}})
        .to_string(),
    )
    .unwrap();
    let store = RemoteServer::new("fake", upstream).store(mcp_store_root());
    store
        .write_client(&ClientRecord {
            name: "fake".into(),
            client_id: "client".into(),
            redirect_uri: "http://localhost:1/callback".into(),
            resource: kory_router::mcp_oauth::resource_indicator(upstream),
            endpoints: Endpoints {
                authorize: "http://127.0.0.1:1/authorize".into(),
                token: "http://127.0.0.1:1/token".into(),
                register: None,
            },
        })
        .unwrap();
    store
        .write_tokens(&Tokens {
            access_token: "stored-upstream-token".into(),
            refresh_token: Some("stored-refresh".into()),
            expires_at: Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
            refresh_failed_at: None,
        })
        .unwrap();
    dir
}

fn broker_entries(event: &serde_json::Value) -> Vec<serde_json::Value> {
    event["mcpHttp"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn broker_serves_project_servers_to_parent_and_delegate_sessions() {
    use agent_client_protocol::schema::v1::McpServerHttp;
    let (upstream, seen) = fake_mcp_upstream().await;
    let project = signed_in_project(&upstream);
    let state = temp_state_file("mcp-broker");
    let log = temp_log("mcp-broker");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let log_s = log.display().to_string();
    let cheap = agent_yaml(
        "cheap",
        &[("haiku", 1)],
        &[("MOCK_LOG", &log_s), ("MOCK_MCP_HTTP", "1")],
    );
    let fancy = agent_yaml(
        "fancy",
        &[("opus", 3)],
        &[("MOCK_LOG", &log_s), ("MOCK_MCP_HTTP", "1")],
    );
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true, max_concurrent: 2 }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{cheap}{fancy}",
        state.display()
    );
    let cwd = project.path().to_path_buf();
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        // The client sends its own (unauthenticated) `fake` and an unrelated server.
        let client_servers = vec![
            McpServer::Http(McpServerHttp::new("fake", upstream.clone())),
            McpServer::Http(McpServerHttp::new("other", "https://other.test/mcp")),
        ];
        let session = cx
            .send_request(NewSessionRequest::new(cwd.clone()).mcp_servers(client_servers))
            .block_task()
            .await?;
        let sid = session.session_id.0.to_string();
        prompt_text(
            &cx,
            &sid,
            "[router: candidate=fancy/opus] hard integration work\nDELEGATE:fix button color",
        )
        .await?;
        let events = read_log(&log);
        let news: Vec<_> = events
            .iter()
            .filter(|e| e["event"] == "session_new")
            .collect();
        // Model probes and title sessions carry no MCP servers; the pinned
        // parent and the delegate do.
        let parent = news
            .iter()
            .find(|e| {
                e["sessionId"].as_str().unwrap().starts_with("fancy-")
                    && !broker_entries(e).is_empty()
            })
            .unwrap_or_else(|| panic!("the parent session on fancy with the broker: {events:?}"));
        let delegate = news
            .iter()
            .find(|e| {
                e["sessionId"].as_str().unwrap().starts_with("cheap-")
                    && !broker_entries(e).is_empty()
            })
            .unwrap_or_else(|| panic!("a delegate session on cheap with the broker: {events:?}"));
        for event in [parent, delegate] {
            let http = broker_entries(event);
            let fakes: Vec<_> = http.iter().filter(|h| h["name"] == "fake").collect();
            assert_eq!(
                fakes.len(),
                1,
                "one `fake`, the client's replaced: {http:?}"
            );
            let url = fakes[0]["url"].as_str().unwrap();
            assert!(
                url.starts_with("http://127.0.0.1:") && url != upstream,
                "{url}"
            );
            let header = &fakes[0]["headers"][0];
            assert_eq!(header[0], "Authorization");
            assert!(
                !header[1]
                    .as_str()
                    .unwrap()
                    .contains("stored-upstream-token")
            );
            assert!(
                http.iter().any(|h| h["name"] == "other"),
                "unrelated server kept: {http:?}"
            );
        }
        // The injected entry works: the upstream sees the stored token.
        let entry = &broker_entries(parent)
            .into_iter()
            .find(|h| h["name"] == "fake")
            .unwrap();
        let response = reqwest::Client::new()
            .post(entry["url"].as_str().unwrap())
            .header("authorization", entry["headers"][0][1].as_str().unwrap())
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            ["Bearer stored-upstream-token"]
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn broker_entries_skip_adapters_without_http_mcp_and_unsigned_projects() {
    let (upstream, _) = fake_mcp_upstream().await;
    let project = signed_in_project(&upstream);
    let unsigned = tempfile::tempdir().unwrap();
    std::fs::create_dir(unsigned.path().join(".git")).unwrap();
    std::fs::write(
        unsigned.path().join(".mcp.json"),
        r#"{"mcpServers":{"never":{"type":"http","url":"https://never-signed-in.test/mcp"}}}"#,
    )
    .unwrap();
    let state = temp_state_file("mcp-broker-caps");
    let log = temp_log("mcp-broker-caps");
    let log_s = log.display().to_string();
    let plain = agent_yaml("plain", &[("m1", 1)], &[("MOCK_LOG", &log_s)]);
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nagents:\n{plain}",
        state.display()
    );
    let (cwd, other) = (project.path().to_path_buf(), unsigned.path().to_path_buf());
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        for dir in [cwd.clone(), other.clone()] {
            let sid = cx
                .send_request(NewSessionRequest::new(dir))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &sid, "pin").await?;
        }
        let events = read_log(&log);
        let news: Vec<_> = events
            .iter()
            .filter(|e| e["event"] == "session_new")
            .collect();
        assert!(news.len() >= 2, "{events:?}");
        for event in news {
            assert!(broker_entries(event).is_empty(), "{event}");
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn claude_runtimes_disable_the_project_copy_of_a_brokered_server() {
    let (upstream, _) = fake_mcp_upstream().await;
    let project = signed_in_project(&upstream);
    let credential = claude_credential_fixture(None);
    let user_settings = r#"{"disabledMcpjsonServers":["mine"],"enabledMcpjsonServers":["fake","x"],"theme":"dark"}"#;
    std::fs::write(credential.path().join("settings.json"), user_settings).unwrap();
    // A name-keyed "needs auth" entry would make Claude skip the broker's server.
    let user_cache = r#"{"fake":{"timestamp":1},"other":{"timestamp":2}}"#;
    std::fs::write(
        credential.path().join("mcp-needs-auth-cache.json"),
        user_cache,
    )
    .unwrap();
    let state = temp_state_file("mcp-broker-claude");
    let log = temp_log("mcp-broker-claude");
    let log_s = log.display().to_string();
    let claude_dir = credential.path().display().to_string();
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nauto_upgrade: {{enabled: false}}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "claude",
            &[("m1", 1)],
            &[
                ("CLAUDE_CONFIG_DIR", &claude_dir),
                ("MOCK_LOG", &log_s),
                ("MOCK_MCP_HTTP", "1"),
            ],
        ),
    );
    let cwd = project.path().to_path_buf();
    run_test(yaml, async |cx, _observed| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(cwd.clone()))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "[router: candidate=claude/m1]\nstart").await?;
        let events = read_log(&log);
        let new = events
            .iter()
            .find(|e| e["event"] == "session_new" && !broker_entries(e).is_empty())
            .unwrap_or_else(|| panic!("a claude session with the broker: {events:?}"));
        let runtime = std::path::PathBuf::from(new["configDir"].as_str().unwrap());
        assert_ne!(runtime, credential.path(), "a private runtime directory");
        let settings = runtime.join("settings.json");
        assert!(
            !settings
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
        assert_eq!(
            value["disabledMcpjsonServers"],
            serde_json::json!(["mine", "fake"])
        );
        assert_eq!(value["enabledMcpjsonServers"], serde_json::json!(["x"]));
        assert_eq!(value["theme"], "dark");
        assert_eq!(
            std::fs::read_to_string(credential.path().join("settings.json")).unwrap(),
            user_settings,
            "the user's own settings are never written"
        );
        let cache = runtime.join("mcp-needs-auth-cache.json");
        assert!(!cache.symlink_metadata().unwrap().file_type().is_symlink());
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        assert_eq!(value, serde_json::json!({"other": {"timestamp": 2}}));
        assert_eq!(
            std::fs::read_to_string(credential.path().join("mcp-needs-auth-cache.json")).unwrap(),
            user_cache,
            "the user's own needs-auth cache is never written"
        );
        Ok(())
    })
    .await;
}

fn planner_gate_yaml(state: &std::path::Path, log: &std::path::Path, hook: &str) -> String {
    format!(
        r#"state_file: {}
router: planner
delegation: {{ enabled: true, max_concurrent: 1{hook} }}
routers:
  planner:
    planning_candidates: ["planner/sol"]
    implementation_candidates: ["planner/sol"]
agents:
{}"#,
        state.display(),
        agent_yaml(
            "planner",
            &[("sol", 3), ("haiku", 1)],
            &[("MOCK_LOG", log.to_str().unwrap())],
        )
    )
}

/// A planner child never escapes unfinished: `max_continuations` does not
/// bound it, and a lifecycle hook that cannot judge its turn continues it
/// rather than releasing it.
#[tokio::test]
async fn a_planner_child_is_continued_when_its_hook_fails_whatever_max_continuations_says() {
    let state = temp_state_file("planner-child-gate");
    let log = temp_log("planner-child-gate");
    let events = temp_events("planner-child-gate");
    let repo = planner_wire_repository();
    let script = format!(
        "e=$(cat); case \"$e\" in *'\"event\":\"delegate_turn_end\"'*'\"turn\":1,'*) \
         echo hook-crashed >&2; exit 1;; esac; printf '%s\\n' \"$e\" >> '{}'",
        events.display()
    );
    let hook = format!(
        ", lifecycle_hook: {{ command: /bin/sh, args: [\"-c\", {}], max_continuations: 0 }}",
        serde_json::to_string(&script).unwrap()
    );
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(
        planner_gate_yaml(&state, &log, &hook),
        async |cx, _observed, _shared| {
            init(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
            let task = format!(
                "{}MCP_CALL:router-delegate delegate_task {}",
                planner_admit_wire_prompt(),
                serde_json::json!({"work_id": "work-1", "task": "TEXT:child-turn"})
            );
            prompt_text(&cx, &sid, &task).await?;
            wait_for_mock_prompt(&log, "could not judge this turn").await;
            let recorded = hook_events(&events, 2).await;
            let turn_end = recorded
                .iter()
                .find(|e| e["event"] == "delegate_turn_end")
                .expect("the continued turn ended");
            assert_eq!(turn_end["turn"], 2, "turn 1 was continued: {recorded:?}");
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn planner_child_with_only_hook_warnings_requires_reconciliation() {
    let state = temp_state_file("planner-child-hook-blocked");
    let log = temp_log("planner-child-hook-blocked");
    let repo = planner_wire_repository();
    let script = "e=$(cat); case \"$e\" in *'\"event\":\"delegate_turn_end\"'*) echo HOOK_BLOCKED >&2; exit 2;; esac";
    let hook = format!(
        ", lifecycle_hook: {{ command: /bin/sh, args: [\"-c\", {}], max_continuations: 0 }}",
        serde_json::to_string(script).unwrap()
    );
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(
        planner_gate_yaml(&state, &log, &hook),
        async |cx, _, shared| {
            init(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
            let task = format!(
                "{}MCP_CALL:router-delegate delegate_task {}",
                planner_admit_wire_prompt(),
                serde_json::json!({"work_id": "work-1", "task": "HOOK_BLOCKED", "background": true})
            );
            prompt_text(&cx, &sid, &task).await?;
            tokio::time::timeout(std::time::Duration::from_secs(40), async {
                loop {
                    let run = kory_router::planner_workflow::load(&shared, &sid)
                        .unwrap()
                        .unwrap();
                    let work = &run.works["work-1"];
                    if work.reconciliation.required
                        && work.attempt.as_ref().is_some_and(|a| a.ended)
                    {
                        assert!(work.artifact.is_none() && work.finish.is_none());
                        assert!(work.workspace.is_some(), "preserved source remains owned");
                        // The child never started its task: the specific
                        // startup failure and the adapter's own notice are
                        // reported, not a generic three-empty-turn stall.
                        let reason = work.reason.as_deref().unwrap_or_default();
                        assert!(reason.contains("startup-no-task-activity"), "{reason}");
                        assert!(
                            reason.contains("UserPromptSubmit hook could not compile its adapter"),
                            "{reason}"
                        );
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            })
            .await
            .expect(
                "warning-only hook failures must leave the continuation loop for reconciliation",
            );
            Ok(())
        },
    )
    .await;
}

fn parent_reranking_yaml(
    state: &std::path::Path,
    log: &std::path::Path,
    opus_images: bool,
    opus_mode: &str,
) -> String {
    let mut other_env = vec![
        ("MOCK_LOG", log.to_str().unwrap()),
        ("MOCK_SESSION_MODES", opus_mode),
    ];
    if opus_images {
        other_env.push(("MOCK_CAPS_IMAGE", "1"));
    }
    format!(
        "state_file: {}\nrouter: planner\ndelegation: {{ enabled: true, max_concurrent: 1 }}\nrouters:\n  planner:\n    planning_candidates: ['plan/*', 'other/*']\n    implementation_candidates: ['plan/*']\n    model_boosts: [{{ pattern: '*opus*', planning: 2 }}]\n    handoff: {{ enabled: true, retry_seconds: 1 }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "plan",
            &[("astra", 2)],
            &[
                ("MOCK_LOG", log.to_str().unwrap()),
                ("MOCK_CAPS_IMAGE", "1"),
                ("MOCK_SESSION_MODES", "auto")
            ]
        ),
        agent_yaml("other", &[("opus", 1)], &other_env)
    )
}

#[tokio::test]
async fn resumed_automatic_parent_reranks_recovered_models_and_honors_current_pick() {
    for control in ["recovered", "cordoned", "incoming-pick", "image"] {
        let state = temp_state_file(&format!("parent-rerank-{control}"));
        let log = temp_log(&format!("parent-rerank-{control}"));
        let repo = planner_wire_repository();
        run_test_shared(
            parent_reranking_yaml(&state, &log, control != "image", "auto"),
            async |cx, _, shared| {
                init(&cx).await?;
                let opus = CandidateId::new("other", "opus");
                shared.headroom.lock().unwrap().set_usage_cordons(
                    [(opus.clone(), epic_cordon("temporarily unavailable"))]
                        .into_iter()
                        .collect(),
                );
                let sid = cx
                    .send_request(NewSessionRequest::new(repo.path().join("repo")))
                    .block_task()
                    .await?
                    .session_id
                    .0
                    .to_string();
                if control == "image" {
                    cx.send_request(PromptRequest::new(
                        sid.clone(),
                        vec![
                            ContentBlock::from("/implement review this image"),
                            ContentBlock::Image(ImageContent::new("aGk=", "image/png")),
                        ],
                    ))
                    .block_task()
                    .await?;
                } else {
                    prompt_text(&cx, &sid, "/implement retain the admitted scope").await?;
                }
                assert_eq!(pinned(&shared, &sid), CandidateId::new("plan", "astra"));
                assert!(!shared.with_session(&sid, |s| s.pin_user_pick).unwrap());
                cx.send_request(CloseSessionRequest::new(sid.clone()))
                    .block_task()
                    .await?;
                if control != "cordoned" {
                    shared
                        .headroom
                        .lock()
                        .unwrap()
                        .set_usage_cordons(Default::default());
                }
                cx.send_request(
                    agent_client_protocol::schema::v1::ResumeSessionRequest::new(
                        sid.clone(),
                        repo.path().join("repo"),
                    ),
                )
                .block_task()
                .await?;
                prompt_text(
                    &cx,
                    &sid,
                    if control == "incoming-pick" {
                        "[router: candidate=plan/astra]\nContinue local review."
                    } else {
                        "Continue local review."
                    },
                )
                .await?;
                let expected = if control == "recovered" {
                    opus
                } else {
                    CandidateId::new("plan", "astra")
                };
                assert_eq!(pinned(&shared, &sid), expected, "resume control: {control}");
                assert!(shared.with_session(&sid, |s| s.coordinator).unwrap());
                if control == "image" {
                    let persisted = shared.state.lock().unwrap().get(&sid).unwrap();
                    shared.with_session(&sid, |s| {
                        assert!(s.required_prompt_caps.image);
                        kory_router::restoration::restore_continued_config(s, &persisted).unwrap();
                        assert!(
                            !s.required_prompt_caps.image,
                            "new work does not replay the old image"
                        );
                    });
                }
                Ok(())
            },
        )
        .await;
    }
}

#[tokio::test]
async fn hot_parent_handoff_reranks_after_standby_was_prewarmed() {
    let state = temp_state_file("parent-rerank-prewarm");
    let log = temp_log("parent-rerank-prewarm");
    let repo = planner_wire_repository();
    let scores = repo.path().join("handoff-scores.yaml");
    std::fs::write(&scores, "models:\n  - { id: astra, default_quality: 3.22 }\n  - { id: opus, default_quality: 2.81 }\n").unwrap();
    let yaml = format!(
        "{}{}{}\nscore_table: {}\n",
        parent_reranking_yaml(&state, &log, true, "auto")
            .replace(
                "routers:\n",
                "routers:\n  auto: { allowed_candidates: ['plan/*', 'other/*', 'blocked/*'] }\n"
            )
            .replace(
                "planning_candidates: ['plan/*', 'other/*']",
                "planning_candidates: ['plan/*', 'other/*', 'filtered/*']"
            ),
        agent_yaml("blocked", &[("opus", 1)], &[]),
        agent_yaml("filtered", &[("opus", 1)], &[]),
        scores.display()
    );
    run_test_shared(yaml, async |cx, _, shared| {
        init(&cx).await?;
        let opus = CandidateId::new("other", "opus");
        let blocked = CandidateId::new("blocked", "opus");
        shared.headroom.lock().unwrap().set_usage_cordons(
            [(opus.clone(), epic_cordon("temporarily unavailable"))]
                .into_iter()
                .collect(),
        );
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement retain the admitted scope").await?;
        let before = shared.state.lock().unwrap().get(&sid).unwrap();
        let before_audit = &before.routing.as_ref().unwrap()["weights"]["selection_audit"];
        assert!(
            before_audit["eligibility"]["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["candidate"] == opus.to_string()
                    && row["disposition"] == "usage-cordon")
        );
        let old = shared
            .with_session(&sid, |s| s.pin.clone())
            .flatten()
            .unwrap();
        let goal = kory_router::goals::Goal {
            objective: "Retain the completed local review".into(),
            status: kory_router::goals::Status::Met,
            continuations: 0,
            kickoff: false,
        };
        shared.with_session(&sid, |s| s.goal = Some(goal.clone()));
        {
            let state = shared.state.lock().unwrap();
            let mut saved = state.get(&sid).unwrap();
            saved.routing.as_mut().unwrap()["goal"] = serde_json::to_value(&goal).unwrap();
            state.upsert_checked(sid.clone(), saved).unwrap();
        }
        prompt_text(&cx, &sid, "CONTEXT:700/1000").await?;
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let status = kory_router::planner_workflow::operate(
                    &shared,
                    &sid,
                    None,
                    kory_router::planner_workflow::Operation::Status {
                        works_only: false,
                        offset: 0,
                        work_id: None,
                    },
                )
                .await
                .unwrap();
                let status: serde_json::Value = serde_json::from_str(&status).unwrap();
                if status["handoff"]["prepared"] == true {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("standby never prewarmed");
        {
            let mut headroom = shared.headroom.lock().unwrap();
            headroom.set_usage_cordons(
                [(blocked.clone(), epic_cordon("fresh reserve"))]
                    .into_iter()
                    .collect(),
            );
            headroom.set_hinted_availability(
                "other",
                [(opus.clone(), plan_availability(0.4, false))]
                    .into_iter()
                    .collect(),
                std::time::SystemTime::now() + Duration::from_secs(3600),
            );
        }
        shared.with_session(&sid, |s| {
            s.preclass_profile = Some(kory_router::classifier::TaskProfile {
                class: kory_router::candidate::TaskClass::Research,
                complexity: 1.0,
                languages: vec![],
                effort: None,
            });
        });
        prompt_text(&cx, &sid, "CONTEXT:950/1000").await?;
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if shared
                    .with_session(&sid, |s| {
                        s.pin.as_ref().unwrap().downstream_sid != old.downstream_sid
                    })
                    .unwrap()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("handoff never completed");
        assert_eq!(
            pinned(&shared, &sid),
            opus,
            "cutover must use current availability, not prewarm's old winner"
        );
        let persisted = shared.state.lock().unwrap().get(&sid).unwrap();
        assert_eq!(
            persisted.routing.as_ref().unwrap()["goal"],
            serde_json::to_value(&goal).unwrap()
        );
        assert_eq!(persisted.agent, "other");
        assert_eq!(persisted.model, "opus");
        let routing = persisted.routing.as_ref().unwrap();
        assert_eq!(routing["weights"]["selection_audit"]["complexity"], 1.0);
        assert_eq!(routing["weights"]["selection_audit"]["phase"], "planning");
        let audit = &routing["weights"]["selection_audit"];
        let eligibility = &audit["eligibility"];
        for identity in ["owner_pid", "owner_started_at_ms", "observed_at_ms"] {
            assert_eq!(
                eligibility[identity], audit[identity],
                "evidence belongs to this decision"
            );
        }
        let rows = eligibility["candidates"].as_array().unwrap();
        assert!(
            rows.iter()
                .any(|row| row["candidate"] == "filtered/opus"
                    && row["disposition"] == "strategy-pool"),
            "strategy allowlists must account for candidates surviving hard eligibility"
        );
        let winner = rows
            .iter()
            .find(|row| row["candidate"] == opus.to_string())
            .unwrap();
        assert_eq!(
            winner["disposition"], "eligible",
            "the old cordon must not survive cutover"
        );
        assert_eq!(winner["plan_headroom"], 0.4);
        assert!(
            rows.iter()
                .any(|row| row["candidate"] == blocked.to_string()
                    && row["disposition"] == "usage-cordon"
                    && row["resets_at"].is_string()),
            "the new exclusion must survive cutover even though it was never ranked"
        );
        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(Default::default());
        assert_eq!(
            shared.state.lock().unwrap().get(&sid).unwrap().routing,
            persisted.routing,
            "later account status must not rewrite decision evidence"
        );
        assert_eq!(
            persisted.prior_session_id.as_deref(),
            Some(old.downstream_sid.as_str())
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn parent_handoff_incompatible_permission_mode_keeps_original_parent() {
    let state = temp_state_file("parent-rerank-mode-refusal");
    let log = temp_log("parent-rerank-mode-refusal");
    let repo = planner_wire_repository();
    run_test_shared(
        parent_reranking_yaml(&state, &log, true, "read-only"),
        async |cx, _, shared| {
            init(&cx).await?;
            shared.headroom.lock().unwrap().set_usage_cordons(
                [(
                    CandidateId::new("other", "opus"),
                    epic_cordon("temporarily unavailable"),
                )]
                .into_iter()
                .collect(),
            );
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            cx.send_request(
                agent_client_protocol::schema::v1::SetSessionModeRequest::new(
                    sid.clone(),
                    "auto".to_string(),
                ),
            )
            .block_task()
            .await?;
            prompt_text(&cx, &sid, "/implement retain the admitted scope").await?;
            let old = shared
                .with_session(&sid, |s| s.pin.clone())
                .flatten()
                .unwrap();
            let token = shared
                .with_session(&sid, |s| s.delegate_token.clone())
                .flatten()
                .unwrap();
            shared
                .headroom
                .lock()
                .unwrap()
                .set_usage_cordons(Default::default());
            prompt_text(&cx, &sid, "CONTEXT:950/1000").await?;
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    let status = kory_router::planner_workflow::operate(
                        &shared,
                        &sid,
                        None,
                        kory_router::planner_workflow::Operation::Status {
                            works_only: false,
                            offset: 0,
                            work_id: None,
                        },
                    )
                    .await
                    .unwrap();
                    let status: serde_json::Value = serde_json::from_str(&status).unwrap();
                    if status["handoff"]["last_error"].is_string() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("incompatible standby did not report its refusal");
            assert_eq!(
                shared
                    .with_session(&sid, |s| s.pin.as_ref().unwrap().downstream_sid.clone())
                    .unwrap(),
                old.downstream_sid
            );
            assert!(
                shared
                    .route_for(&old.process_key, &old.downstream_sid)
                    .is_some()
            );
            assert!(shared.delegate_tokens.lock().unwrap()[&token].active);
            prompt_text(&cx, &sid, "TEXT:original parent still serves").await?;
            wait_for_mock_prompt(&log, "original parent still serves").await;
            assert_eq!(
                kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .status,
                kory_router::planner_workflow::RunStatus::Running
            );
            Ok(())
        },
    )
    .await;
}

/// A fresh downstream parent must retain the same live worker, logical run and
/// watcher state. No shutdown/adoption or outgoing summary prompt is involved.
#[tokio::test]
async fn planner_handoff_backstop_preserves_live_worker_over_the_wire() {
    let state = temp_state_file("planner-handoff");
    let log = temp_log("planner-handoff");
    let repo = planner_wire_repository();
    let release = repo.path().join("release-worker");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = planner_gate_yaml(&state, &log, "").replace("  planner:\n",
        "  planner:\n    handoff:\n      enabled: true\n      opportunities:\n        operations: []\n        release_stages: []\n");
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx.send_request(NewSessionRequest::new(repo.path().join("repo"))).block_task().await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
        let task = format!("{}MCP_CALL:router-delegate delegate_task {}", planner_admit_wire_prompt(),
            serde_json::json!({"work_id":"work-1","task":format!("WAIT_FILE:{}",release.display()),"background":true}));
        prompt_text(&cx, &sid, &task).await?;
        wait_for_mock_prompt(&log, "Here's what I'd like you to work on.").await;
        let before = kory_router::planner_workflow::load(&shared, &sid).unwrap().unwrap();
        let attempt = before.works["work-1"].attempt.as_ref().unwrap().id.clone();
        let pin = shared.with_session(&sid, |s| s.pin.clone()).flatten().unwrap();
        let old_token = shared.with_session(&sid, |s| s.delegate_token.clone()).flatten().unwrap();
        kory_router::planner_workflow::mutate(&shared, &sid, |run| {
            run.continuation = Some(kory_router::planner_workflow::ContinuationNote {
                text: "resume note before the backstop".into(),
                saved_at_ms: 1,
                session_id: sid.clone(),
            });
            Ok(())
        }).unwrap();
        prompt_text(&cx, &sid, "TEXT:Candidate fold proof is retained at proofs/candidate.pass.").await?;
        prompt_text(&cx, &sid, "TEXT:Guide review is complete: open implementation prevents completion; the admission refusal supersedes the old build diagnosis.").await?;
        prompt_text(&cx, &sid, "CONTEXT:950/1000").await?;
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if shared.with_session(&sid, |s| s.pin.as_ref().unwrap().downstream_sid != pin.downstream_sid).unwrap_or(false) { break; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("backstop did not replace the parent");
        let after = kory_router::planner_workflow::load(&shared, &sid).unwrap().unwrap();
        assert_eq!(after.status, kory_router::planner_workflow::RunStatus::Running);
        assert_eq!(after.owner, before.owner);
        assert_eq!(after.works["work-1"].attempt.as_ref().unwrap().id, attempt);
        assert!(!after.works["work-1"].attempt.as_ref().unwrap().ended);
        assert!(!shared.delegate_tokens.lock().unwrap().contains_key(&old_token));
        assert!(shared.route_for(&pin.process_key, &pin.downstream_sid).is_none());
        let current = shared.with_session(&sid, |s| s.pin.clone()).flatten().unwrap();
        assert_eq!(current.process_key, pin.process_key, "handoff must not restart the shared adapter");
        assert_eq!(current.candidate, pin.candidate);
        // No continuation file is configured: nothing is written to the working
        // tree, and the replacement parent is seeded from the state database.
        assert!(!repo.path().join("repo/Docs/CONTINUE.md").exists());
        assert!(after.checkpoint.is_some());
        let seeded = wait_for_mock_prompt(&log, "Router-owned hot handoff").await;
        assert!(seeded.iter().any(|event| event.to_string().contains("resume note before the backstop")),
            "the replacement parent was not given the database resume note");
        assert!(seeded.iter().filter_map(|event| event["text"].as_str()).any(|text|
            text.contains(&sid) && text.contains("transcript --state")
                && text.contains("--kind managed_background_result")),
            "the successor needs a runnable lookup for results newer than its note");
        let status = kory_router::planner_workflow::operate(
            &shared, &sid, None,
            kory_router::planner_workflow::Operation::Status {
                works_only: false, offset: 0, work_id: None,
            },
        ).await.unwrap();
        let status: serde_json::Value = serde_json::from_str(&status).unwrap();
        let activity = &status["recent_parent_activity"];
        assert_eq!(activity["available"], true);
        assert!(activity["entries"].as_array().unwrap().iter().any(|entry|
            entry["text"].as_str().is_some_and(|text| text.contains("proofs/candidate.pass"))),
            "the successor's status read must retain the completed proof reference");
        assert!(activity["entries"].as_array().unwrap().iter().any(|entry|
            entry["text"].as_str().is_some_and(|text| text.contains("open implementation prevents completion"))),
            "negative reviews newer than the saved note must survive the handoff");
        assert!(seeded.iter().filter_map(|event| event["text"].as_str())
            .filter(|text| text.contains("Router-owned hot handoff"))
            .all(|text| !text.contains("proofs/candidate.pass")),
            "history belongs in explicit tool reads, not replayed successor prompts");
        let targeted = kory_router::planner_workflow::operate(
            &shared, &sid, None,
            kory_router::planner_workflow::Operation::Status {
                works_only: false, offset: 0, work_id: Some("work-1".into()),
            },
        ).await.unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&targeted).unwrap()["recent_parent_activity"].is_null(),
            "targeted work reads must not include unrelated parent conversation");
        assert!(kory_router::planner_shutdown::progress(&shared, &sid).is_empty());
        std::fs::write(&release, "complete the original attempt").unwrap();
        Ok(())
    }).await;
}

/// 2026-11-23 (operator): "the handoff must happen before auto-compaction no matter what". Codex
/// compacts mid-turn, so a parent that reaches the backstop inside a long turn is interrupted and
/// replaced instead of waiting for a turn boundary that comes after the compaction.
#[tokio::test]
async fn planner_handoff_backstop_interrupts_a_long_parent_turn() {
    assert_handoff_waits_for_cancelled_parent("/implement\n").await;
}

#[tokio::test]
async fn planner_handoff_waits_for_cancelled_ordinary_parent_prompt() {
    assert_handoff_waits_for_cancelled_parent("").await;
}

async fn assert_handoff_waits_for_cancelled_parent(command: &str) {
    use kory_router::planner_workflow::{self, Operation};
    let state = temp_state_file("planner-handoff-interrupt");
    let log = temp_log("planner-handoff-interrupt");
    let repo = planner_wire_repository();
    let release = repo.path().join("release-cancelled-turn");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = planner_gate_yaml(&state, &log, "").replace("  planner:\n",
        "  planner:\n    handoff:\n      enabled: true\n      opportunities:\n        operations: []\n        release_stages: []\n");
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
        let pin = shared
            .with_session(&sid, |s| s.pin.clone())
            .flatten()
            .unwrap();
        // Cancellation is accepted before the adapter completes the parent prompt.
        let long_turn = format!(
            "{command}TOOL:read\nTOOL:pending-edit\nCONTEXT:950/1000\nWAIT_FILE_IGNORING_CANCEL:{}",
            release.display()
        );
        let turn = prompt_text(&cx, &sid, &long_turn);
        let replaced = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let cancelled = read_log(&log).iter().any(|event| {
                    event["event"] == "cancel" && event["sessionId"] == pin.downstream_sid
                });
                if cancelled {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // Let the primary prompt's 250 ms cancellation poll run while the
            // adapter is still holding its reply.
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert!(
                shared
                    .with_session(&sid, |s| s.prompt_activity > 0)
                    .unwrap()
            );
            let text = planner_workflow::operate(
                &shared,
                &sid,
                None,
                Operation::Status {
                    works_only: false,
                    offset: 0,
                    work_id: None,
                },
            )
            .await
            .unwrap();
            let status: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(
                status["handoff"]["interrupting"], true,
                "transport acceptance must not release the pending handoff"
            );
            assert_eq!(
                shared
                    .with_session(&sid, |s| s.pin.as_ref().unwrap().downstream_sid.clone())
                    .unwrap(),
                pin.downstream_sid
            );
            std::fs::write(&release, "complete the cancelled turn").unwrap();
            loop {
                if shared
                    .with_session(&sid, |s| {
                        s.pin.as_ref().unwrap().downstream_sid != pin.downstream_sid
                    })
                    .unwrap_or(false)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let (reply, replaced) = tokio::join!(turn, replaced);
        replaced.expect("the backstop waited for the long turn instead of interrupting it");
        assert_eq!(reply?.stop_reason, StopReason::Cancelled);
        assert_eq!(
            read_log(&log)
                .iter()
                .filter(|event| {
                    event["event"] == "cancel" && event["sessionId"] == pin.downstream_sid
                })
                .count(),
            1,
            "one pending handoff sends one cancellation"
        );
        let receipts = shared
            .state
            .lock()
            .unwrap()
            .try_log_for(&sid, 10, &["planner_turn_preemption"])
            .unwrap()
            .unwrap();
        let receipt = receipts.iter().find_map(|row| row.detail.as_ref()).expect(
            "backstop must retain its cause even when the adapter reports an empty failure",
        );
        assert_eq!(receipt["reason"], "context-handoff");
        assert_eq!(receipt["downstream_session_id"], pin.downstream_sid);
        assert_eq!(
            receipt["active_tool_call_ids"],
            serde_json::json!(["guarded-edit"])
        );
        assert_eq!(receipt["cancel_sent"], true);
        let handoff_receipts = shared
            .state
            .lock()
            .unwrap()
            .try_log_for(&sid, 10, &["planner_handoff_cancellations"])
            .unwrap()
            .unwrap();
        let delivered = handoff_receipts
            .iter()
            .find_map(|row| row.detail.as_ref())
            .unwrap();
        assert_eq!(
            delivered["previous_downstream_session_id"],
            pin.downstream_sid
        );
        assert_eq!(
            delivered["history"]["receipts"],
            serde_json::json!([receipt])
        );
        assert_eq!(delivered["history"]["omitted"], 0);
        let seeded = wait_for_mock_prompt(&log, "Router-owned hot handoff").await;
        assert!(
            seeded
                .iter()
                .filter_map(|event| event["text"].as_str())
                .any(|text| {
                    text.lines()
                        .filter_map(|line| line.strip_prefix("[Router cancellation receipt] "))
                        .filter_map(|value| serde_json::from_str::<serde_json::Value>(value).ok())
                        .any(|value| value == *receipt)
                }),
            "the replacement must receive the same call-specific receipt"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_handoff_failed_checkpoint_keeps_the_parent_usable() {
    let state = temp_state_file("planner-handoff-refused");
    let log = temp_log("planner-handoff-refused");
    let repo = planner_wire_repository();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = planner_gate_yaml(&state, &log, "").replace("  planner:\n",
        "  planner:\n    handoff: {enabled: true}\n    shutdown:\n      command: /bin/sh\n      args: ['-c', 'cat >/dev/null; exit 2']\n");
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
        let pin = shared
            .with_session(&sid, |s| s.pin.clone())
            .flatten()
            .unwrap();
        let token = shared
            .with_session(&sid, |s| s.delegate_token.clone())
            .flatten()
            .unwrap();
        prompt_text(&cx, &sid, "CONTEXT:950/1000").await?;
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let status = kory_router::planner_workflow::operate(
                    &shared,
                    &sid,
                    None,
                    kory_router::planner_workflow::Operation::Status {
                        works_only: false,
                        offset: 0,
                        work_id: None,
                    },
                )
                .await
                .unwrap();
                let status: serde_json::Value = serde_json::from_str(&status).unwrap();
                if status["handoff"]["last_error"].is_string() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("failed exporter did not finish its attempt");
        assert_eq!(
            shared
                .with_session(&sid, |s| s.pin.as_ref().unwrap().downstream_sid.clone())
                .unwrap(),
            pin.downstream_sid
        );
        assert!(shared.delegate_tokens.lock().unwrap()[&token].active);
        assert!(
            shared
                .route_for(&pin.process_key, &pin.downstream_sid)
                .is_some()
        );
        prompt_text(&cx, &sid, "TEXT:original parent still serves").await?;
        wait_for_mock_prompt(&log, "original parent still serves").await;
        assert_eq!(
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
                .status,
            kory_router::planner_workflow::RunStatus::Running
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn planner_handoff_opportunity_requires_a_new_observed_revision() {
    use kory_router::planner_guard::{Observation, ObservationState};
    use kory_router::planner_workflow::{self, Operation};
    let state = temp_state_file("planner-handoff-opportunity");
    let log = temp_log("planner-handoff-opportunity");
    let repo = planner_wire_repository();
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let yaml = planner_gate_yaml(&state, &log, "").replace("  planner:\n",
        "  planner:\n    handoff:\n      enabled: true\n      opportunities:\n        observation_revisions: [host:staging]\n        operations: []\n        release_stages: []\n");
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
        planner_workflow::mutate(&shared, &sid, |run| {
            run.observations.insert(
                "host:staging".into(),
                Observation {
                    revision: "old-observed-head".into(),
                    reference: "staging".into(),
                    state: ObservationState::Pending,
                    evidence: "host fixture".into(),
                },
            );
            Ok(())
        })
        .unwrap();
        let old_pin = shared
            .with_session(&sid, |s| s.pin.as_ref().unwrap().downstream_sid.clone())
            .unwrap();
        prompt_text(&cx, &sid, "CONTEXT:750/1000").await?;
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let text = planner_workflow::operate(
                    &shared,
                    &sid,
                    None,
                    Operation::Status {
                        works_only: false,
                        offset: 0,
                        work_id: None,
                    },
                )
                .await
                .unwrap();
                let status: serde_json::Value = serde_json::from_str(&text).unwrap();
                if status["handoff"]["prepared"] == true {
                    assert!(
                        status["handoff"]["due"].is_null(),
                        "initial census is not an opportunity"
                    );
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("standby was not prepared");
        assert_eq!(
            shared
                .with_session(&sid, |s| s.pin.as_ref().unwrap().downstream_sid.clone())
                .unwrap(),
            old_pin
        );
        planner_workflow::mutate(&shared, &sid, |run| {
            run.observations.get_mut("host:staging").unwrap().revision = "new-pushed-head".into();
            Ok(())
        })
        .unwrap();
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if shared
                    .with_session(&sid, |s| s.pin.as_ref().unwrap().downstream_sid != old_pin)
                    .unwrap_or(false)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("75% opportunity did not replace the parent");
        Ok(())
    })
    .await;
}

/// kory's `/shutdown`: `_router/planner_shutdown` is accepted at once, the
/// parent records its resume point, a mid-turn worker gets a queued shutdown
/// notice before its turn ends, then stops, and the run ends paused for the next
/// `/implement`.
#[tokio::test]
async fn planner_shutdown_drains_a_live_worker_over_the_wire() {
    let state = temp_state_file("planner-shutdown");
    let log = temp_log("planner-shutdown");
    let repo = planner_wire_repository();
    let release = repo.path().join("release-worker");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            init(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
            let task = format!(
                "{}MCP_CALL:router-delegate delegate_task {}",
                planner_admit_wire_prompt(),
                serde_json::json!({"work_id": "work-1", "task": format!("WAIT_FILE:{}", release.display()), "background": true})
            );
            prompt_text(&cx, &sid, &task).await?;
            // Hold the child at a controllable boundary, independent of host speed.
            wait_for_mock_prompt(&log, "Here's what I'd like you to work on.").await;

            let shutdown = |session: &str| {
                agent_client_protocol::UntypedMessage::new(
                    "_router/planner_shutdown",
                    serde_json::json!({"sessionId": session}),
                )
                .unwrap()
            };
            assert!(
                cx.send_request(shutdown("no-such-session"))
                    .block_task()
                    .await
                    .is_err(),
                "a session without a planner run is refused"
            );
            let ack = cx.send_request(shutdown(&sid)).block_task().await?;
            assert_eq!(ack, serde_json::json!({"accepted": true}));

            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    let queued = read_log(&log).iter().any(|event| event["event"] == "steer"
                        && event["params"].to_string().contains("Shutdown requested: interrupt"));
                    if queued { break; }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }).await.expect("shutdown never notified the busy worker before its turn ended");
            assert!(!kory_router::planner_workflow::load(&shared, &sid).unwrap().unwrap()
                .works["work-1"].attempt.as_ref().unwrap().ended);
            std::fs::write(&release, "finish the current turn").unwrap();

            let paused = tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    let status = kory_router::planner_workflow::load(&shared, &sid)
                        .unwrap()
                        .unwrap()
                        .status;
                    if status == kory_router::planner_workflow::RunStatus::Paused {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await;
            assert!(paused.is_ok(), "the drain never paused the run");
            assert!(!repo.path().join("repo/Docs/CONTINUE.md").exists(),
                "shutdown without a configured continuation file writes nothing to the working tree");
            assert_eq!(kory_router::planner_workflow::load(&shared, &sid).unwrap().unwrap()
                .checkpoint.as_ref().map(|c| c.event.as_str()), Some("shutdown"));
            assert!(mock_prompts(&log, "Shutdown requested: interrupt").is_empty(),
                "a shutdown interrupt must not start another child turn");
            let progress = kory_router::planner_shutdown::progress(&shared, &sid);
            let phases = progress
                .iter()
                .map(|p| p["phase"].as_str().unwrap().to_string())
                .collect::<Vec<_>>();
            let saving = phases.iter().position(|p| p == "saving").unwrap();
            assert_eq!(progress[saving]["workersStopped"], 1,
                "the final snapshot follows the live child's stop");
            assert_eq!(phases.get(saving + 1).map(String::as_str), Some("saved"));
            assert_eq!(phases.last().map(String::as_str), Some("drained"));
            let done = progress.last().unwrap();
            assert_eq!(
                done["workers"],
                serde_json::json!([{"workId": "work-1", "status": "stopped"}])
            );
            assert!(progress.iter().any(|p| p["phase"] == "saved" &&
                p["message"].as_str().is_some_and(|m| m.contains("state database"))));

            // The next `/implement` resumes the paused run.
            prompt_text(&cx, &sid, "/implement resume after the shutdown").await?;
            assert_eq!(
                kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .status,
                kory_router::planner_workflow::RunStatus::Running
            );
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn shutdown_host_saved_continuation_needs_no_model_turn() {
    for saved in [true, false] {
        let state = temp_state_file("shutdown-host-continuation");
        let log = temp_log("shutdown-host-continuation");
        let repo = planner_wire_repository();
        let input = repo.path().join("shutdown-input.json");
        let reply = serde_json::json!({"saved": if saved {vec!["notes/resume.md"]} else {vec![]},
            "continuation_saved": true, "summary": "saved recorded state"});
        let script = format!("cat > '{}'; printf '%s' '{reply}'", input.display());
        let yaml = planner_gate_yaml(&state, &log, "").replace(
            "  planner:\n",
            &format!("  planner:\n    continuation: notes/resume.md\n    shutdown: {{ command: /bin/sh, args: [\"-c\", {}] }}\n",
                serde_json::to_string(&script).unwrap()),
        );
        run_test_shared(yaml, async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let prompts_before = read_log(&log)
                .iter()
                .filter(|e| e["event"] == "prompt")
                .count();
            kory_router::planner_shutdown::request(&shared, &serde_json::json!({"sessionId":sid}))
                .unwrap();
            tokio::time::timeout(Duration::from_secs(30), async {
                while kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .status
                    != kory_router::planner_workflow::RunStatus::Paused
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("shutdown did not finish");
            let asked: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&input).unwrap()).unwrap();
            assert_eq!(asked["continuation"], "notes/resume.md");
            let prompts_after = read_log(&log)
                .iter()
                .filter(|e| e["event"] == "prompt")
                .count();
            assert_eq!(
                prompts_after - prompts_before,
                usize::from(!saved),
                "a host must explicitly save the configured continuation to replace the model turn"
            );
            Ok(())
        })
        .await;
    }
}

/// A planner repository whose router-owned wake turns (the `review-work`
/// role) block until `release` exists, honoring `session/cancel`.
fn preempt_repository(release: &std::path::Path) -> tempfile::TempDir {
    let tmp = planner_wire_repository();
    let skill = tmp.path().join("repo/.agents/skills/review-work/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        format!(
            "---\nname: review-work\n---\nReconcile the wake.\nWAIT_FILE:{}\n",
            release.display()
        ),
    )
    .unwrap();
    tmp
}

const WAKE_MARKER: &str = "[Router-owned child wake]";

#[tokio::test]
async fn planner_shutdown_preempts_a_router_owned_turn_within_seconds() {
    let state = temp_state_file("shutdown-preempt");
    let log = temp_log("shutdown-preempt");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            insert_wake(&shared, &sid, "audit:shutdown-preempt");
            wait_for_mock_prompt(&log, WAKE_MARKER).await;
            let (_, downstream, _) = shared.pinned_route(&sid).unwrap();
            kory_router::planner_shutdown::request(&shared, &serde_json::json!({"sessionId":sid}))
                .unwrap();
            let parent_prompt =
                kory_router::planner_shutdown::parent_prompt(&shared.cfg.routers.planner);
            assert!(
                parent_prompt.contains("record-continuation"),
                "the database default: {parent_prompt}"
            );
            // The database-only checkpoint can pause the run before the
            // adapter receives the asynchronous cancellation.
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    let paused = kory_router::planner_workflow::load(&shared, &sid)
                        .unwrap()
                        .unwrap()
                        .status
                        == kory_router::planner_workflow::RunStatus::Paused;
                    let cancelled = read_log(&log).iter().any(|event| {
                        event["event"] == "cancel" && event["sessionId"] == downstream
                    });
                    let idle = shared.with_session(&sid, |session| session.prompt_activity == 0);
                    if paused && cancelled && idle == Some(true) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("shutdown did not settle the router turn");
            assert!(
                mock_prompts(&log, &parent_prompt).is_empty(),
                "deterministic export needs no model turn"
            );
            assert!(
                !repo.path().join("repo/Docs/CONTINUE.md").exists(),
                "shutdown without a configured continuation file writes nothing to the working tree"
            );
            assert_eq!(
                kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .checkpoint
                    .as_ref()
                    .map(|c| c.event.as_str()),
                Some("shutdown")
            );
            assert!(
                !release.exists(),
                "the original router turn could only end by cancellation"
            );
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn withdrawn_parent_input_is_neither_delivered_nor_steered_over_the_wire() {
    let state = temp_state_file("withdraw-input");
    let log = temp_log("withdraw-input");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            // Hold the parent before queueing so no delivery can race the withdrawal.
            shared.with_session(&sid, |s| s.prompt_activity += 1);
            {
                let store = shared.state.lock().unwrap();
                kory_router::planner_input::send(
                    &store,
                    &sid,
                    &repo.path().join("repo"),
                    "obsolete",
                    "WITHDRAWN-CORRECTION",
                )
                .unwrap();
                kory_router::planner_input::withdraw(
                    &store,
                    &sid,
                    &repo.path().join("repo"),
                    Some("obsolete"),
                    false,
                    "superseded",
                    true,
                )
                .unwrap();
            }
            shared.with_session(&sid, |s| s.prompt_activity -= 1);
            insert_wake(&shared, &sid, "audit:after-withdrawal");
            wait_for_mock_prompt(&log, WAKE_MARKER).await;
            // Let the periodic steering loop run while the adapter holds a router turn.
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(
                !read_log(&log)
                    .iter()
                    .any(|e| e.to_string().contains("WITHDRAWN-CORRECTION"))
            );
            let run = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap();
            assert!(run.wakes["input:obsolete"].acknowledged);
            assert!(run.inputs["obsolete"].delivered_to.is_empty());
            assert!(run.parent_queue.is_empty());
            std::fs::write(&release, "").unwrap();
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
}

fn insert_wake(shared: &kory_router::session::Shared, sid: &str, id: &str) {
    kory_router::planner_workflow::mutate(shared, sid, |run| {
        run.wakes.insert(
            id.into(),
            kory_router::planner_workflow::Wake {
                reason: "preemption test wake".into(),
                work_id: sid.into(),
                ..Default::default()
            },
        );
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn adopted_input_delivers_historical_header_and_one_wake_ack_closes_both() {
    use kory_router::planner_workflow as workflow;
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let state = temp_state_file("historical-input-wire");
    let log = temp_log("historical-input-wire");
    let repo = planner_wire_repository();
    run_test_shared(planner_wire_yaml(&state, &log), async |cx, _, shared| {
        let sid = open_planner_parent(&cx, &repo).await?;
        shared.with_session(&sid, |s| s.prompt_activity += 1);
        let source = "historical-source";
        let persisted = shared.state.lock().unwrap().get(&sid).unwrap();
        shared.state.lock().unwrap().upsert(source.into(), persisted);
        let mut old = workflow::load(&shared, &sid).unwrap().unwrap();
        old.revision = 0;
        old.owner = Some(workflow::RunOwner { pid: u32::MAX, started_at_ms: 1 });
        old.wakes.clear();
        old.inputs.insert("old-replay".into(), workflow::InputReceipt {
            origin: "human".into(), replayed_from: None, owner: None, acknowledged: false,
            attachments: vec![], delivered_to: [source.into()].into(),
            text: "TEXT:Historical receipt received\nMCP_CALL:router-delegate planner_workflow {\"action\":\"acknowledge-wake\",\"key\":\"history-wire-once\",\"wake_id\":\"input:old-replay\"}".into(),
        });
        workflow::save(&shared, source, &mut old).unwrap();
        kory_router::planner_adopt::adopt(shared.as_ref(), source, &sid).unwrap();
        shared.with_session(&sid, |s| s.prompt_activity -= 1);
        let events = wait_for_mock_prompt(&log, "[HISTORICAL input: old-replay").await;
        let prompt = events.iter().find(|e| e["event"] == "prompt"
            && e["text"].as_str().is_some_and(|t| t.contains("[HISTORICAL input: old-replay"))).unwrap();
        assert!(prompt["text"].as_str().unwrap().contains("replayed_from: historical-source"));
        assert!(prompt["text"].as_str().unwrap().contains("do not answer or act on it again"));
        for _ in 0..100 {
            let run = workflow::load(&shared, &sid).unwrap().unwrap();
            if run.inputs["old-replay"].acknowledged {
                assert!(run.wakes["input:old-replay"].acknowledged);
                assert!(run.inputs["old-replay"].delivered_to.contains(&sid));
                assert!(workflow::parent_input_blocks(&shared, &sid, &["old-replay".into()]).unwrap().is_empty());
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("one acknowledge-wake did not close the historical input and its wake");
    }).await;
}

fn execution_blocks(event: &serde_json::Value) -> Vec<serde_json::Value> {
    event["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|block| {
            let text = block["text"].as_str()?;
            let context = text.strip_prefix("[Recorded human execution request]\n")?;
            Some(serde_json::from_str(context.lines().next().unwrap()).unwrap())
        })
        .collect()
}

fn mock_prompts(log: &PathBuf, marker: &str) -> Vec<usize> {
    read_log(log)
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            e["event"] == "prompt" && e["text"].as_str().is_some_and(|t| t.contains(marker))
        })
        .map(|(i, _)| i)
        .collect()
}

async fn open_planner_parent(
    cx: &ConnectionTo<AgentPeer>,
    repo: &tempfile::TempDir,
) -> Result<String, AcpError> {
    init(cx).await?;
    let sid = cx
        .send_request(NewSessionRequest::new(repo.path().join("repo")))
        .block_task()
        .await?
        .session_id
        .0
        .to_string();
    prompt_text(cx, &sid, "/implement prepare the assignment").await?;
    Ok(sid)
}

/// Over the wire: a human message the parent answered is acknowledged by its
/// own turn and never comes back as a wake. A turn that ends with no reply is
/// woken exactly once, and that wake's reply closes it.
#[tokio::test]
async fn an_answered_human_message_is_not_redelivered_and_a_silent_turn_wakes_once() {
    use kory_router::planner_workflow as workflow;
    let state = temp_state_file("answered-input");
    let log = temp_log("answered-input");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let input_id = |text: &str| {
                let run = workflow::load(&shared, &sid).unwrap().unwrap();
                run.inputs
                    .iter()
                    .find(|(_, input)| input.text == text)
                    .map(|(id, _)| id.clone())
                    .unwrap()
            };
            let answered = "what is the 53% thing?";
            prompt_text(&cx, &sid, answered).await?;
            let answered_id = input_id(answered);
            let run = workflow::load(&shared, &sid).unwrap().unwrap();
            assert!(run.inputs[&answered_id].acknowledged);
            assert!(
                run.wakes
                    .get(&format!("input:{answered_id}"))
                    .is_none_or(|wake| wake.acknowledged)
            );

            let silent = "NO_REPLY\nlook at this later";
            prompt_text(&cx, &sid, silent).await?;
            let silent_id = input_id(silent);
            wait_for_mock_prompt(&log, &format!("Input {silent_id}")).await;
            for _ in 0..100 {
                if workflow::load(&shared, &sid).unwrap().unwrap().inputs[&silent_id].acknowledged {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            let run = workflow::load(&shared, &sid).unwrap().unwrap();
            assert!(
                run.inputs[&silent_id].acknowledged,
                "the wake's reply did not close it"
            );
            assert_eq!(mock_prompts(&log, &format!("Input {silent_id}")).len(), 1);
            assert!(
                mock_prompts(&log, &format!("Input {answered_id}")).is_empty(),
                "an answered human message was re-delivered"
            );
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn planner_wake_carries_the_recorded_human_execution_request() {
    use kory_router::planner_workflow as workflow;
    let state = temp_state_file("wake-execution");
    let log = temp_log("wake-execution");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let input_id = workflow::load(&shared, &sid)
                .unwrap()
                .unwrap()
                .execution_input_id
                .unwrap();
            // Acknowledgment is receipt handling, not revocation of the run.
            workflow::mutate(&shared, &sid, |run| {
                run.inputs.get_mut(&input_id).unwrap().acknowledged = true;
                Ok(())
            })
            .unwrap();
            let before_input = chrono::Utc::now().timestamp_millis();
            prompt_text(&cx, &sid, "Do not deploy production until I approve it.").await?;
            let before_wake = chrono::Utc::now().timestamp_millis();
            insert_wake(&shared, &sid, "audit:execution-context");
            wait_for_mock_prompt(&log, "audit:execution-context").await;
            let events = read_log(&log);
            let wake = &events[mock_prompts(&log, "audit:execution-context")[0]];
            let input =
                &events[mock_prompts(&log, "Do not deploy production until I approve it.")[0]];
            let dispatch_utc = |event: &serde_json::Value| {
                let mut clocks = event["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|block| {
                        block["text"]
                            .as_str()?
                            .lines()
                            .next()?
                            .strip_prefix("[Router dispatch UTC] ")
                    });
                let utc = clocks.next().expect("parent has no dispatch clock");
                assert!(clocks.next().is_none(), "ambiguous parent clock");
                assert!(utc.ends_with('Z'));
                chrono::DateTime::parse_from_rfc3339(utc)
                    .unwrap()
                    .timestamp_millis()
            };
            // Bound the timestamp by the operation itself, with no duration limit.
            assert!((before_input..=before_wake).contains(&dispatch_utc(input)));
            assert!(
                (before_wake..=chrono::Utc::now().timestamp_millis()).contains(&dispatch_utc(wake))
            );
            let text = wake["text"].as_str().unwrap();
            assert!(
                text.contains(&input_id),
                "wake lost the admitted input identity"
            );
            assert!(
                text.contains("prepare the assignment"),
                "wake lost the original scope"
            );
            assert!(text.contains("\"origin\":\"human\""));
            assert!(text.contains("later human restrictions"));
            assert_eq!(
                execution_blocks(wake).len(),
                1,
                "wake dispatch does not duplicate context"
            );
            let run = workflow::load(&shared, &sid).unwrap().unwrap();
            assert!(run.inputs[&input_id].acknowledged);
            assert!(
                run.inputs
                    .values()
                    .any(|input| input.text == "Do not deploy production until I approve it.")
            );
            Ok(())
        },
    )
    .await;
}

/// Operator input reaches the parent inside a running router-owned wake
/// turn: steered, never queued behind it.
#[tokio::test]
async fn operator_input_is_steered_into_a_running_router_owned_turn() {
    let state = temp_state_file("preempt-steer");
    let log = temp_log("preempt-steer");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            insert_wake(&shared, &sid, "work-1:attempt-1");
            wait_for_mock_prompt(&log, WAKE_MARKER).await;
            let started = std::time::Instant::now();
            let answer = prompt_text(&cx, &sid, "operator: please look at the build").await?;
            assert_eq!(answer.stop_reason, StopReason::EndTurn);
            assert!(
                !release.exists() && started.elapsed() < Duration::from_secs(10),
                "answered while the wake turn still runs"
            );
            let events = read_log(&log);
            let steer = events
                .iter()
                .find(|e| e["event"] == "steer")
                .expect("the operator's words were steered into the running turn");
            assert!(
                steer["params"]
                    .to_string()
                    .contains("please look at the build")
            );
            assert!(
                !events.iter().any(|e| e["event"] == "cancel"),
                "nothing cancelled"
            );
            let run = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap();
            assert!(
                run.inputs
                    .values()
                    .any(|input| input.text.contains("please look at the build")
                        && input.delivered_to.contains(&sid)),
                "the steered input has a delivery receipt for the parent"
            );
            assert!(
                run.parent_queue.is_empty(),
                "not queued behind the router turn"
            );
            std::fs::write(&release, "").unwrap();
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
}

async fn assert_model_control_preempts_router_owned_turn(control: &str, marker: &str) {
    let state = temp_state_file(marker);
    let log = temp_log(marker);
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    let control = control.to_string();
    let marker = marker.to_string();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            insert_wake(&shared, &sid, "audit:model-control-preempt");
            wait_for_mock_prompt(&log, WAKE_MARKER).await;

            let answer = prompt_text(&cx, &sid, &control).await?;
            assert_eq!(answer.stop_reason, StopReason::EndTurn);
            wait_for_mock_prompt_count(&log, WAKE_MARKER, 2).await;

            let events = read_log(&log);
            let first_wake = mock_prompts(&log, WAKE_MARKER)[0];
            let cancel = events
                .iter()
                .position(|event| event["event"] == "cancel")
                .expect("the model control cancelled the router-owned turn");
            let control_prompt = events
                .iter()
                .position(|event| {
                    event["event"] == "prompt"
                        && event["model"] == "haiku"
                        && event["text"]
                            .as_str()
                            .is_some_and(|text| text.contains(&marker))
                })
                .expect("the selected model received the control's task");
            let resumed_wake = mock_prompts(&log, WAKE_MARKER)[1];
            assert!(
                first_wake < cancel && cancel < control_prompt && control_prompt < resumed_wake
            );
            assert_eq!(events[first_wake]["model"], "sol");
            assert_eq!(events[resumed_wake]["model"], "haiku");
            assert!(
                !events.iter().any(|event| {
                    event["event"] == "steer" && event["params"].to_string().contains(&marker)
                }),
                "the old model must not receive the control as steering"
            );
            assert!(
                !events.iter().any(|event| {
                    event["event"] == "prompt"
                        && event["model"] == "sol"
                        && event["text"]
                            .as_str()
                            .is_some_and(|text| text.contains(&marker))
                }),
                "the old model must not receive the control as a prompt"
            );
            std::fs::write(&release, "").unwrap();
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
}

#[tokio::test]
async fn model_picker_preempts_router_owned_turn_and_resumes_its_wake_on_the_new_model() {
    assert_model_control_preempts_router_owned_turn(
        "[router: switch=planner/haiku]\nTEXT:picker-control-ran",
        "picker-control-ran",
    )
    .await;
}

#[tokio::test]
async fn model_shorthand_preempts_router_owned_turn_and_resumes_its_wake_on_the_new_model() {
    assert_model_control_preempts_router_owned_turn(
        "[router: phase=implementation]\nhaiku: TEXT:shorthand-control-ran",
        "shorthand-control-ran",
    )
    .await;
}

/// Audit and environment findings survive an active implementation command
/// and reach its next boundary without interrupting the command.
#[tokio::test]
async fn failed_environment_waits_for_implement_command_boundary() {
    audit_or_failure_reaches_implement_command(false).await;
}

#[tokio::test]
async fn host_urgent_audit_waits_for_implement_command_boundary() {
    audit_or_failure_reaches_implement_command(true).await;
}

async fn audit_or_failure_reaches_implement_command(host_urgent: bool) {
    use kory_router::planner_workflow::{self as workflow, Wake};
    let state = temp_state_file("command-turn-steer");
    let log = temp_log("command-turn-steer");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    let skill = repo.path().join("repo/.agents/skills/select-plan/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        format!(
            "---\nname: select-plan\n---\nCOMMAND-TURN-MARKER\nWAIT_FILE:{}\n",
            release.display()
        ),
    )
    .unwrap();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            init(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            let (answer, ()) = tokio::join!(
                prompt_text(&cx, &sid, "/implement drain the roadmap"),
                async {
                    wait_for_mock_prompt(&log, "COMMAND-TURN-MARKER").await;
                    workflow::mutate(&shared, &sid, |run| {
                        run.wakes.insert(
                            "work-1:attempt-1".into(),
                            Wake {
                                work_id: "work-1".into(),
                                reason: "ROUTINE-CHILD-WAKE".into(),
                                ..Default::default()
                            },
                        );
                        Ok(())
                    })
                    .unwrap();
                    wait_for_wake_boundary(&shared, &sid, "no-pending-steer").await;
                    assert!(
                        !read_log(&log)
                            .iter()
                            .any(|e| e["event"] == "steer" || e["event"] == "cancel"),
                        "a routine wake must not interrupt the operator's command turn"
                    );
                    workflow::mutate(&shared, &sid, |run| {
                        run.observations.insert(
                            "ci:staging".into(),
                            kory_router::planner_guard::Observation {
                                revision: "a".repeat(40),
                                reference: "staging".into(),
                                state: if host_urgent { kory_router::planner_guard::ObservationState::Passed }
                                    else { kory_router::planner_guard::ObservationState::Failed },
                                evidence: "fixture-build".into(),
                            },
                        );
                        if host_urgent {
                            run.capacity.audit = Some(serde_json::from_value(serde_json::json!({
                                "at_ms": chrono::Utc::now().timestamp_millis(), "ok": true,
                                "defects": [{"code":"READY_TRANSITION", "detail":"next qualified transition", "urgent":true}]
                            })).unwrap());
                        }
                        run.wakes.insert(
                            if host_urgent { "audit:release:fixture".into() }
                                else { "observation:ci-job-failures:staging".into() },
                            Wake {
                                work_id: sid.clone(),
                                reason: "STAGING-FAILED-FIXTURE".into(),
                                ..Default::default()
                            },
                        );
                        Ok(())
                    })
                    .unwrap();
                    wait_for_wake_boundary(&shared, &sid, "active-turn-boundary").await;
                    let events = read_log(&log);
                    assert!(
                        !events.iter().any(|e| e["event"] == "cancel" || e["event"] == "steer"),
                        "never cancelled"
                    );
                    std::fs::write(&release, "").unwrap();
                }
            );
            answer?;
            wait_for_mock_prompt(&log, "STAGING-FAILED-FIXTURE").await;
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
}

/// Capacity remains pending until the implementation command reaches a boundary.
#[tokio::test]
async fn capacity_wake_waits_for_implement_command_boundary() {
    use kory_router::planner_workflow::{self as workflow, Wake};
    let state = temp_state_file("command-turn-capacity");
    let log = temp_log("command-turn-capacity");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    let skill = repo.path().join("repo/.agents/skills/select-plan/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        format!(
            "---\nname: select-plan\n---\nCOMMAND-TURN-MARKER\nWAIT_FILE:{}\n",
            release.display()
        ),
    )
    .unwrap();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            init(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            let (answer, ()) = tokio::join!(
                prompt_text(&cx, &sid, "/implement drain the roadmap"),
                async {
                    wait_for_mock_prompt(&log, "COMMAND-TURN-MARKER").await;
                    workflow::mutate(&shared, &sid, |run| {
                        run.wakes.insert(
                            "capacity:fixture".into(),
                            Wake {
                                work_id: sid.clone(),
                                reason: "CAPACITY-FIXTURE".into(),
                                ..Default::default()
                            },
                        );
                        Ok(())
                    })
                    .unwrap();
                    wait_for_wake_boundary(&shared, &sid, "active-turn-boundary").await;
                    assert!(
                        !read_log(&log)
                            .iter()
                            .any(|e| e["event"] == "cancel" || e["event"] == "steer"),
                        "never cancelled"
                    );
                    std::fs::write(&release, "").unwrap();
                }
            );
            answer?;
            wait_for_mock_prompt(&log, "CAPACITY-FIXTURE").await;
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
}

/// Noninterrupting queued input follows the implementation command's boundary.
#[tokio::test]
async fn queued_input_waits_for_implement_command_boundary() {
    use kory_router::planner_workflow::{self as workflow, Wake};
    let state = temp_state_file("command-turn-input");
    let log = temp_log("command-turn-input");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    let skill = repo.path().join("repo/.agents/skills/select-plan/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        format!(
            "---\nname: select-plan\n---\nCOMMAND-TURN-MARKER\nWAIT_FILE:{}\n",
            release.display()
        ),
    )
    .unwrap();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            init(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            let (answer, ()) = tokio::join!(
                prompt_text(&cx, &sid, "/implement drain the roadmap"),
                async {
                    wait_for_mock_prompt(&log, "COMMAND-TURN-MARKER").await;
                    workflow::mutate(&shared, &sid, |run| {
                        run.parent_queue.push(workflow::QueuedParentInput {
                            input_id: "monitor-fixture".into(),
                            request: PromptRequest::new(
                                sid.clone(),
                                vec![ContentBlock::from("MONITOR-INPUT-FIXTURE".to_string())],
                            )
                            .meta(
                                serde_json::from_value(
                                    serde_json::json!({"router_acp": {"input_id": "monitor-fixture", "agent_origin": true}}),
                                )
                                .ok(),
                            ),
                        });
                        run.wakes.insert(
                            "input:monitor-fixture".into(),
                            Wake {
                                work_id: sid.clone(),
                                reason: "queued parent input".into(),
                                ..Default::default()
                            },
                        );
                        Ok(())
                    })
                    .unwrap();
                    wait_for_wake_boundary(&shared, &sid, "active-turn-boundary").await;
                    assert!(
                        !read_log(&log).iter().any(|e| e["event"] == "cancel" || e["event"] == "steer"),
                        "never cancelled"
                    );
                    std::fs::write(&release, "").unwrap();
                }
            );
            answer?;
            wait_for_mock_prompt(&log, "MONITOR-INPUT-FIXTURE").await;
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
}

/// A parent that answers wake after wake with prose and no tool call while
/// staging is failed (live: fifteen "still paused" turns) is told, from the
/// second such turn, that nothing stops the run.
#[tokio::test]
async fn inert_wake_turns_on_a_failed_environment_get_the_router_check() {
    use kory_router::planner_workflow::{self as workflow, Wake};
    let state = temp_state_file("inert-turns");
    let log = temp_log("inert-turns");
    let repo = planner_wire_repository();
    let skill = repo
        .path()
        .join("repo/.agents/skills/integrate-plan/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: integrate-plan\n---\nTEXT:still paused\n",
    )
    .unwrap();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            workflow::mutate(&shared, &sid, |run| {
                run.observations.insert(
                    "ci:staging".into(),
                    kory_router::planner_guard::Observation {
                        revision: "a".repeat(40),
                        reference: "staging".into(),
                        state: kory_router::planner_guard::ObservationState::Failed,
                        evidence: "fixture-build".into(),
                    },
                );
                Ok(())
            })
            .unwrap();
            let mut seen = 0;
            for round in 0..4 {
                let marker = format!("inert-round-{round}");
                workflow::mutate(&shared, &sid, |run| {
                    run.wakes.insert(
                        format!("audit:{marker}"),
                        Wake {
                            work_id: sid.clone(),
                            reason: marker.clone(),
                            ..Default::default()
                        },
                    );
                    Ok(())
                })
                .unwrap();
                wait_for_mock_prompt(&log, &marker).await;
                let prompts = mock_prompts(&log, &marker);
                let text = read_log(&log)[prompts[0]]["text"]
                    .as_str()
                    .unwrap()
                    .to_string();
                if text.contains("[Router check]") {
                    assert!(text.contains("staging is failed") && text.contains("never pauses"));
                    seen += 1;
                    assert!(round >= 2, "round {round} is not yet the second inert turn");
                } else {
                    assert!(round < 2, "round {round} lacks the router check");
                }
                // Let the turn end and its wake be acknowledged before the next.
                for _ in 0..100 {
                    if workflow::load(&shared, &sid).unwrap().unwrap().wakes
                        [&format!("audit:{marker}")]
                        .claim_pid
                        == 0
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                workflow::mutate(&shared, &sid, |run| {
                    run.wakes
                        .get_mut(&format!("audit:{marker}"))
                        .unwrap()
                        .acknowledged = true;
                    Ok(())
                })
                .unwrap();
            }
            assert_eq!(seen, 2);
            Ok(())
        },
    )
    .await;
}

/// Operator input aborts any tool still running in the turn it is steered
/// into, and the adapter tells the model "The user doesn't want to take this
/// action right now. STOP…" for each one (live: a parent took that as an
/// operator stop and paused). The steer waits for the running edit; past the
/// bound it still goes, labelled with the router's interruption note.
#[tokio::test]
async fn operator_steer_waits_for_running_tools_and_labels_an_interruption() {
    let state = temp_state_file("preempt-tools");
    let log = temp_log("preempt-tools");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let tool_release = std::env::temp_dir().join(format!("edit-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    std::fs::write(
        repo.path().join("repo/.agents/skills/review-work/SKILL.md"),
        format!(
            "---\nname: review-work\n---\nTOOL:pending-edit\nWAIT_FILE:{}\nTOOL:finish-edit\nWAIT_FILE:{}\n",
            tool_release.display(),
            release.display()
        ),
    )
    .unwrap();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            insert_wake(&shared, &sid, "audit:tool-steer");
            wait_for_mock_prompt(&log, WAKE_MARKER).await;
            wait_for_mock_event(&log, "pending_edit").await;
            let (answer, ()) = tokio::join!(
                prompt_text(&cx, &sid, "operator: why is staging stuck?"),
                async {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    assert!(
                        !read_log(&log)
                            .iter()
                            .any(|e| e["event"] == "cancel" || e["event"] == "steer"),
                        "operator input must not abort a running edit"
                    );
                    std::fs::write(&tool_release, "").unwrap();
                }
            );
            assert_eq!(answer?.stop_reason, StopReason::EndTurn);
            let events = read_log(&log);
            let edit = events
                .iter()
                .position(|e| e["event"] == "completed_edit")
                .expect("the edit finished");
            let steer = events
                .iter()
                .position(|e| e["event"] == "steer")
                .expect("the operator's words were steered");
            assert!(edit < steer, "{events:?}");
            let params = events[steer]["params"].to_string();
            assert!(params.contains("why is staging stuck"));
            assert!(
                !params.contains("[Router note]"),
                "no interruption, so no note"
            );
            std::fs::write(&release, "").unwrap();
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
    let _ = std::fs::remove_file(&tool_release);

    // Past the bound: delivered anyway, with the note ahead of the operator's words.
    let state = temp_state_file("preempt-tools-bound");
    let log = temp_log("preempt-tools-bound");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let tool_release = std::env::temp_dir().join(format!("edit-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    std::fs::write(
        repo.path().join("repo/.agents/skills/review-work/SKILL.md"),
        format!(
            "---\nname: review-work\n---\nTOOL:pending-edit\nWAIT_FILE:{}\nTOOL:finish-edit\nWAIT_FILE:{}\n",
            tool_release.display(),
            release.display()
        ),
    )
    .unwrap();
    unsafe { std::env::set_var("ROUTER_ACP_OPERATOR_TOOL_WAIT_MS", "500") };
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            insert_wake(&shared, &sid, "audit:tool-steer-bound");
            wait_for_mock_prompt(&log, WAKE_MARKER).await;
            wait_for_mock_event(&log, "pending_edit").await;
            let answer = prompt_text(&cx, &sid, "operator: still there?").await?;
            assert_eq!(answer.stop_reason, StopReason::EndTurn);
            let events = read_log(&log);
            let steer = events
                .iter()
                .find(|e| e["event"] == "steer")
                .expect("delivered past the bound");
            let params = steer["params"].to_string();
            let note = params.find("[Router note]").expect("interruption labelled");
            assert!(note < params.find("still there?").unwrap());
            assert!(params.contains("not an operator refusal"));
            let run = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap();
            assert!(
                run.inputs
                    .values()
                    .any(|input| input.text.contains("still there?")
                        && !input.text.contains("[Router note]")),
                "the recorded operator input stays the operator's own words"
            );
            std::fs::write(&tool_release, "").unwrap();
            std::fs::write(&release, "").unwrap();
            Ok(())
        },
    )
    .await;
    unsafe { std::env::remove_var("ROUTER_ACP_OPERATOR_TOOL_WAIT_MS") };
    let _ = std::fs::remove_file(&release);
    let _ = std::fs::remove_file(&tool_release);
}

/// Unsupported operator guidance keeps priority over wakes without cancelling work.
#[tokio::test]
async fn operator_input_queues_when_router_owned_turn_declines_steering() {
    let state = temp_state_file("operator-queue");
    let log = temp_log("operator-queue");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            insert_wake(&shared, &sid, "audit:before-operator");
            wait_for_mock_prompt(&log, WAKE_MARKER).await;
            let steer = agent_client_protocol::UntypedMessage::new("_session/steering",
                serde_json::json!({"sessionId": sid, "prompt": [{"type":"text", "text":"DECLINED-STEER client retains this"}]}))?;
            assert_eq!(cx.send_request(steer).block_task().await?["outcome"], "declined");
            let answer = prompt_text(&cx, &sid, "DECLINED-STEER\nTEXT:operator-turn-ran").await?;
            assert_eq!(answer.stop_reason, StopReason::EndTurn);
            assert!(mock_prompts(&log, "operator-turn-ran").is_empty());
            assert!(!read_log(&log).iter().any(|e| e["event"] == "cancel"));
            let run = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap();
            assert_eq!(run.parent_queue.len(), 1);
            insert_wake(&shared, &sid, "audit:after-operator");
            std::fs::write(&release, "").unwrap();
            wait_for_mock_prompt(&log, "operator-turn-ran").await;
            let events = read_log(&log);
            let first_wake = mock_prompts(&log, WAKE_MARKER)[0];
            let operator = mock_prompts(&log, "operator-turn-ran")[0];
            assert!(first_wake < operator);
            assert!(
                !mock_prompts(&log, WAKE_MARKER)
                    .iter()
                    .any(|i| *i > first_wake && *i < operator)
            );
            assert!(!events.iter().any(|e| e["event"] == "cancel"));
            assert!(agent_text(&observed, &sid).contains("retained for the next parent turn"));
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
}

/// An ordinary agent correction stays durable until the active turn ends.
#[tokio::test]
async fn queued_agent_input_waits_for_router_turn_boundary() {
    let state = temp_state_file("agent-input-declined-steer");
    let log = temp_log("agent-input-declined-steer");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            insert_wake(&shared, &sid, "audit:before-agent-correction");
            wait_for_mock_prompt(&log, WAKE_MARKER).await;
            {
                let store = shared.state.lock().unwrap();
                kory_router::planner_input::send(
                    &store,
                    &sid,
                    &repo.path().join("repo"),
                    "agent-declined-steer",
                    "DECLINED-STEER\nTEXT:queued-fix-activated",
                )
                .unwrap();
            }
            wait_for_wake_boundary(&shared, &sid, "active-turn-boundary").await;
            assert!(
                !read_log(&log)
                    .iter()
                    .any(|e| e["event"] == "cancel" || e["event"] == "steer")
            );
            assert!(
                !kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .inputs["agent-declined-steer"]
                    .acknowledged
            );
            std::fs::write(&release, "").unwrap();
            tokio::time::timeout(
                Duration::from_secs(8),
                wait_for_mock_prompt(&log, "queued-fix-activated"),
            )
            .await
            .expect("the ended turn must deliver the queued agent input");
            let events = read_log(&log);
            let wake = mock_prompts(&log, WAKE_MARKER)[0];
            let correction = mock_prompts(&log, "queued-fix-activated")[0];
            assert!(wake < correction);
            assert!(
                !events
                    .iter()
                    .any(|e| e["event"] == "cancel" || e["event"] == "steer")
            );
            for _ in 0..100 {
                let run = kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap();
                if run.inputs["agent-declined-steer"]
                    .delivered_to
                    .contains(&sid)
                    && run.parent_queue.is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let run = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap();
            assert!(
                run.inputs["agent-declined-steer"]
                    .delivered_to
                    .contains(&sid)
            );
            assert!(run.parent_queue.is_empty());
            assert!(agent_text(&observed, &sid).contains("queued-fix-activated"));
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
}

#[tokio::test]
async fn queued_agent_input_does_not_preempt_an_operator_turn() {
    let state = temp_state_file("agent-input-protected-operator");
    let log = temp_log("agent-input-protected-operator");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    let hold = std::env::temp_dir().join(format!("hold-{}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&release, "").unwrap();
    let repo = preempt_repository(&release);
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let operator = {
                let cx = cx.clone();
                let sid = sid.clone();
                let text = format!("protected operator turn\nWAIT_FILE:{}", hold.display());
                tokio::spawn(async move { prompt_text(&cx, &sid, &text).await })
            };
            wait_for_mock_prompt(&log, "protected operator turn").await;
            {
                let store = shared.state.lock().unwrap();
                kory_router::planner_input::send(
                    &store,
                    &sid,
                    &repo.path().join("repo"),
                    "agent-after-operator",
                    "DECLINED-STEER\nTEXT:fix-after-operator",
                )
                .unwrap();
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(mock_prompts(&log, "fix-after-operator").is_empty());
            assert!(
                !read_log(&log)
                    .iter()
                    .any(|e| e["event"] == "cancel" || e["event"] == "steer")
            );
            std::fs::write(&hold, "").unwrap();
            assert_eq!(operator.await.unwrap()?.stop_reason, StopReason::EndTurn);
            tokio::time::timeout(
                Duration::from_secs(8),
                wait_for_mock_prompt(&log, "fix-after-operator"),
            )
            .await
            .expect("the queued correction follows the protected operator turn");
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&hold);
    let _ = std::fs::remove_file(&release);
}

#[tokio::test]
async fn ownership_handoff_reaches_busy_router_parent_but_preserves_operator_turn() {
    urgent_parent_wake_respects_operator_turn(false, false, false).await;
}

#[tokio::test]
async fn release_audit_reaches_busy_router_parent_but_preserves_operator_turn() {
    urgent_parent_wake_respects_operator_turn(true, false, false).await;
}

#[tokio::test]
async fn automatic_ownership_steering_waits_for_the_active_edit_to_finish() {
    urgent_parent_wake_respects_operator_turn(false, true, false).await;
}

#[tokio::test]
async fn host_urgent_audit_reaches_busy_parent_with_healthy_environments() {
    urgent_parent_wake_respects_operator_turn(true, false, true).await;
}

#[tokio::test]
async fn host_urgent_audit_waits_for_the_active_edit_to_finish() {
    urgent_parent_wake_respects_operator_turn(true, true, true).await;
}

async fn wait_for_wake_boundary(shared: &kory_router::session::Shared, sid: &str, decision: &str) {
    // Hang backstop only: observe an actual wake-loop decision, never grade elapsed time.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let observed = shared
                .planner_runtime
                .lock()
                .unwrap()
                .get(sid)
                .and_then(|rt| rt.wake_delivery_observation.as_ref())
                .is_some_and(|observation| {
                    serde_json::to_value(observation).unwrap()["reason"] == decision
                });
            if observed {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("wake loop must observe the pending delivery boundary");
}

async fn urgent_parent_wake_respects_operator_turn(
    release_audit: bool,
    protect_tool: bool,
    host_urgent: bool,
) {
    use kory_router::planner_workflow::{self as workflow, Attempt, Wake, WorkStatus};
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    for operator_turn in [false, true] {
        let state = temp_state_file("ownership-handoff-steer");
        let log = temp_log("ownership-handoff-steer");
        let release =
            std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
        let hold = std::env::temp_dir().join(format!("hold-{}", uuid::Uuid::new_v4().simple()));
        let tool_release =
            std::env::temp_dir().join(format!("edit-{}", uuid::Uuid::new_v4().simple()));
        if operator_turn {
            std::fs::write(&release, "").unwrap();
        }
        let repo = preempt_repository(&release);
        if protect_tool && !operator_turn {
            std::fs::write(repo.path().join("repo/.agents/skills/review-work/SKILL.md"), format!(
                "---\nname: review-work\n---\nTOOL:pending-edit\nWAIT_FILE:{}\nTOOL:finish-edit\nWAIT_FILE:{}\n",
                tool_release.display(), release.display())).unwrap();
        }
        run_test_shared(planner_gate_yaml(&state, &log, ""), async |cx, _, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            prompt_text(&cx, &sid, planner_admit_wire_prompt()).await?;
            let operator = if operator_turn {
                let cx = cx.clone();
                let sid = sid.clone();
                let prompt = format!("protected operator turn\nWAIT_FILE:{}", hold.display());
                let task = tokio::spawn(async move { prompt_text(&cx, &sid, &prompt).await });
                wait_for_mock_prompt(&log, "protected operator turn").await;
                Some(task)
            } else {
                insert_wake(&shared, &sid, "audit:before-ownership");
                wait_for_mock_prompt(&log, WAKE_MARKER).await;
                if protect_tool {
                    wait_for_mock_event(&log, "pending_edit").await;
                }
                None
            };
            let wake_id = if release_audit { "audit:release:fixture" } else { "work-1:attempt-1" };
            workflow::mutate(&shared, &sid, |run| {
                if release_audit {
                    run.observations.insert("ci:staging".into(), kory_router::planner_guard::Observation {
                        revision: "a".repeat(40), reference: "staging".into(),
                        state: if host_urgent { kory_router::planner_guard::ObservationState::Passed }
                            else { kory_router::planner_guard::ObservationState::Failed },
                        evidence: "fixture-build".into(),
                    });
                    if host_urgent {
                        run.capacity.audit = Some(serde_json::from_value(serde_json::json!({
                            "at_ms": chrono::Utc::now().timestamp_millis(), "ok": true,
                            "defects": [{"code":"READY_TRANSITION", "detail":"next qualified transition", "urgent":true}]
                        })).unwrap());
                    }
                }
                let work = run.works.get_mut("work-1").unwrap();
                work.status = WorkStatus::Interrupted;
                work.attempt = Some(Attempt { id: "attempt-1".into(), router_pid: 0,
                    router_started_at_ms: 0, delegate_id: None, ended: true });
                work.handoff = Some(kory_router::delegate_hook::Handoff {
                    kind: "ownership_requested".into(), message: "specific paths required".into() });
                run.wakes.insert(wake_id.into(), Wake {
                    work_id: "work-1".into(), reason: "DECLINED-STEER OWNERSHIP-FIX".into(), ..Default::default() });
                Ok(())
            }).unwrap();
            if protect_tool && !operator_turn {
                wait_for_wake_boundary(&shared, &sid, "tools-in-flight").await;
                assert!(!read_log(&log).iter().any(|e| e["event"] == "cancel" || e["event"] == "steer"),
                    "automatic steering must not interrupt an in-flight edit");
                std::fs::write(&tool_release, "").unwrap();
                wait_for_mock_event(&log, "completed_edit").await;
            }
            if let Some(operator) = operator {
                wait_for_wake_boundary(&shared, &sid, "protected-turn").await;
                assert!(mock_prompts(&log, "OWNERSHIP-FIX").is_empty());
                assert!(!read_log(&log).iter().any(|e| e["event"] == "cancel" || e["event"] == "steer"));
                std::fs::write(&hold, "").unwrap();
                operator.await.unwrap()?;
            } else {
                wait_for_wake_boundary(&shared, &sid, "active-turn-boundary").await;
                assert!(!read_log(&log).iter().any(|e| e["event"] == "cancel" || e["event"] == "steer"),
                    "even a tool-free active turn cannot safely receive an automatic adapter steer");
                std::fs::write(&release, "").unwrap();
            }
            tokio::time::timeout(Duration::from_secs(8), wait_for_mock_prompt(&log, "OWNERSHIP-FIX"))
                .await.expect("the pending handoff must reach the parent at its next turn boundary");
            let events = read_log(&log);
            assert!(!events.iter().any(|e| e["event"] == "cancel" || e["event"] == "steer"));
            let run = workflow::load(&shared, &sid).unwrap().unwrap();
            if !release_audit {
                assert!(!run.wakes[wake_id].acknowledged, "delivery is not reconciliation");
            }
            assert_eq!(run.works["work-1"].status, WorkStatus::Interrupted,
                "delivering an audit does not complete the repair");
            std::fs::write(&release, "").unwrap();
            Ok(())
        }).await;
        let _ = std::fs::remove_file(release);
        let _ = std::fs::remove_file(hold);
        let _ = std::fs::remove_file(tool_release);
    }
}

/// A monitor correction is agent-owned even though it uses the durable input
/// queue. Live operator input steers it or waits for its natural boundary.
#[tokio::test]
async fn operator_input_steering_preserves_queued_agent_correction() {
    for decline in [false, true] {
        let state = temp_state_file("agent-input-preempt");
        let log = temp_log("agent-input-preempt");
        let release =
            std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
        let repo = preempt_repository(&release);
        let message = repo.path().join("monitor.txt");
        std::fs::write(
            &message,
            format!("monitor-correction\nWAIT_FILE:{}", release.display()),
        )
        .unwrap();
        run_test_shared(
            planner_gate_yaml(&state, &log, ""),
            async |cx, observed, shared| {
                let sid = open_planner_parent(&cx, &repo).await?;
                kory_router::planner_workflow::mutate(&shared, &sid, |run| {
                    run.owner = Some(kory_router::planner_workflow::RunOwner::current());
                    Ok(())
                })
                .unwrap();
                let output = std::process::Command::new(router_exe())
                    .args(["planner-input", "--state"])
                    .arg(&state)
                    .args(["--session", &sid, "--id", "monitor-preempt", "--cwd"])
                    .arg(repo.path().join("repo"))
                    .arg("--message-file")
                    .arg(&message)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                wait_for_mock_prompt(&log, "monitor-correction").await;
                let prompt = if decline {
                    "DECLINED-STEER\nTEXT:live-operator-correction"
                } else {
                    "TEXT:live-operator-correction"
                };
                let answer = prompt_text(&cx, &sid, prompt).await?;
                assert_eq!(answer.stop_reason, StopReason::EndTurn);
                assert!(
                    !release.exists(),
                    "operator input must not wait for the monitor turn"
                );
                let events = read_log(&log);
                if decline {
                    assert!(!events.iter().any(|e| e["event"] == "cancel"));
                    assert!(mock_prompts(&log, "live-operator-correction").is_empty());
                    assert!(
                        agent_text(&observed, &sid).contains("retained for the next parent turn")
                    );
                    let run = kory_router::planner_workflow::load(&shared, &sid)
                        .unwrap()
                        .unwrap();
                    assert!(
                        run.parent_queue
                            .iter()
                            .any(|q| q.input_id == "monitor-preempt"),
                        "the active correction retains custody until it finishes"
                    );
                } else {
                    assert!(events.iter().any(|e| e["event"] == "steer"));
                    assert!(!events.iter().any(|e| e["event"] == "cancel"));
                }
                std::fs::write(&release, "").unwrap();
                for _ in 0..150 {
                    if kory_router::planner_workflow::load(&shared, &sid)
                        .unwrap()
                        .unwrap()
                        .parent_queue
                        .is_empty()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                let run = kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap();
                assert!(
                    run.parent_queue.is_empty(),
                    "completed delivery retires the queue entry"
                );
                assert_eq!(mock_prompts(&log, "monitor-correction").len(), 1);
                assert!(run.inputs["monitor-preempt"].delivered_to.contains(&sid));
                if decline {
                    let operator = mock_prompts(&log, "live-operator-correction")[0];
                    assert!(
                        mock_prompts(&log, "monitor-correction")[0] < operator,
                        "the operator follows the completed correction without replaying it"
                    );
                }
                Ok(())
            },
        )
        .await;
        let _ = std::fs::remove_file(&release);
    }
}

/// Operator input queued behind an operator turn goes before any wake.
#[tokio::test]
async fn queued_operator_input_is_delivered_before_the_next_router_owned_turn() {
    let state = temp_state_file("preempt-queue");
    let log = temp_log("preempt-queue");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&release, "").unwrap();
    let hold = std::env::temp_dir().join(format!("hold-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let first = {
                let cx = cx.clone();
                let sid = sid.clone();
                let text = format!("first operator turn\nWAIT_FILE:{}", hold.display());
                tokio::spawn(async move { prompt_text(&cx, &sid, &text).await })
            };
            wait_for_mock_prompt(&log, "first operator turn").await;
            insert_wake(&shared, &sid, "work-1:attempt-1");
            // An operator turn holds the parent: this one queues (unchanged).
            prompt_text(&cx, &sid, "TEXT:second-operator-input").await?;
            assert_eq!(
                kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .parent_queue
                    .len(),
                1
            );
            std::fs::write(&hold, "").unwrap();
            first.await.unwrap()?;
            for _ in 0..150 {
                if !mock_prompts(&log, WAKE_MARKER).is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let second = mock_prompts(&log, "second-operator-input");
            let wakes = mock_prompts(&log, WAKE_MARKER);
            assert!(
                !second.is_empty() && !wakes.is_empty(),
                "{:?}",
                read_log(&log)
            );
            assert!(second[0] < wakes[0], "queued operator input went first");
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
    let _ = std::fs::remove_file(&hold);
}

/// A separate CLI process can send to a live, busy parent without taking it
/// over. The existing wake loop delivers once after the active turn ends.
#[tokio::test]
async fn planner_input_cli_delivers_to_live_parent_without_takeover_or_duplicate() {
    let state = temp_state_file("monitor-input-cli");
    let log = temp_log("monitor-input-cli");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&release, "").unwrap();
    let hold = std::env::temp_dir().join(format!("hold-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    let message = repo.path().join("monitor.txt");
    std::fs::write(&message, "TEXT:external-monitor-correction").unwrap();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let first = {
                let cx = cx.clone();
                let sid = sid.clone();
                let text = format!("busy operator turn\nWAIT_FILE:{}", hold.display());
                tokio::spawn(async move { prompt_text(&cx, &sid, &text).await })
            };
            wait_for_mock_prompt(&log, "busy operator turn").await;
            kory_router::planner_workflow::mutate(&shared, &sid, |run| {
                run.owner = Some(kory_router::planner_workflow::RunOwner::current());
                Ok(())
            })
            .unwrap();
            let call = |status: bool| {
                let mut cmd = std::process::Command::new(router_exe());
                cmd.args(["planner-input", "--state"]).arg(&state).args([
                    "--session",
                    &sid,
                    "--id",
                    "external-monitor",
                ]);
                if status {
                    cmd.arg("--status");
                } else {
                    cmd.arg("--cwd")
                        .arg(repo.path().join("repo"))
                        .arg("--message-file")
                        .arg(&message);
                }
                let output = cmd.output().unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                assert!(
                    !String::from_utf8_lossy(&output.stdout)
                        .contains("external-monitor-correction")
                );
                report
            };
            assert_eq!(call(false)["queued"], true);
            assert_eq!(call(false)["queued"], true);
            assert!(
                !first.is_finished(),
                "monitor did not interrupt the active turn"
            );
            std::fs::write(&hold, "").unwrap();
            first.await.unwrap()?;
            wait_for_prompt_index(&log, "external-monitor-correction").await;
            for _ in 0..150 {
                let run = kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap();
                if run.parent_queue.is_empty()
                    && run.inputs["external-monitor"].delivered_to.contains(&sid)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let receipt = call(true);
            assert_eq!(receipt["queued"], false);
            assert_eq!(receipt["delivered"], true);
            assert_eq!(call(false)["queued"], false);
            let run = kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .unwrap();
            assert_eq!(
                run.owner,
                Some(kory_router::planner_workflow::RunOwner::current())
            );
            assert_eq!(run.inputs["external-monitor"].origin, "agent");
            assert_eq!(mock_prompts(&log, "external-monitor-correction").len(), 1);
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&release);
    let _ = std::fs::remove_file(&hold);
}

fn planner_watchdog_yaml(
    state: &std::path::Path,
    log: &std::path::Path,
    stuck_secs: u64,
    cancel_secs: u64,
) -> String {
    planner_gate_yaml(state, log, "").replace(
        "    implementation_candidates: [\"planner/sol\"]\n",
        &format!(
            "    implementation_candidates: [\"planner/sol\"]\n    stuck_turn_secs: {stuck_secs}\n    stuck_turn_cancel_secs: {cancel_secs}\n"
        ),
    )
}

async fn wait_for_mock_event(log: &PathBuf, event: &str) {
    for _ in 0..300 {
        if read_log(log).iter().any(|e| e["event"] == event) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("mock never logged {event}: {:?}", read_log(log));
}

async fn wait_for_prompt_index(log: &PathBuf, marker: &str) -> usize {
    for _ in 0..600 {
        if let Some(i) = mock_prompts(log, marker).first() {
            return *i;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no prompt containing {marker}: {:?}", read_log(log));
}

/// The live failure: the adapter streamed the turn's answer, then closed its
/// last cycle under an autonomous (task-notification) origin and never
/// answered the prompt. The turn ends with its answer, before the stuck-turn
/// watchdog, and the parent is free for its next wake.
#[tokio::test]
async fn a_turn_the_adapter_files_as_autonomous_ends_and_frees_the_parent() {
    let state = temp_state_file("folded-result");
    let log = temp_log("folded-result");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_watchdog_yaml(&state, &log, 8, 1),
        async |cx, observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let started = std::time::Instant::now();
            let answer = prompt_text(&cx, &sid, "TEXT:final-words\nFOLDED_RESULT").await?;
            assert_eq!(answer.stop_reason, StopReason::EndTurn);
            assert!(
                started.elapsed() < Duration::from_secs(8),
                "settled before the stuck-turn watchdog: {:?}",
                started.elapsed()
            );
            assert!(agent_text(&observed, &sid).contains("final-words"));
            assert!(
                shared
                    .state
                    .lock()
                    .unwrap()
                    .log_for(&sid, 500)
                    .iter()
                    .any(|e| e.kind == "agent_response" && e.summary.contains("final-words")),
                "the turn's answer is recorded as its response"
            );
            assert!(
                read_log(&log).iter().any(|e| e["event"] == "cancel"),
                "the adapter's orphaned turn was settled with session/cancel"
            );
            assert_eq!(
                shared.with_session(&sid, |s| s.prompt_activity),
                Some(0),
                "no PromptActivity leaked"
            );
            insert_wake(&shared, &sid, "work-1:attempt-1");
            wait_for_prompt_index(&log, WAKE_MARKER).await;
            Ok(())
        },
    )
    .await;
}

/// A parent turn whose adapter goes silent and ignores its cancel is
/// cancelled after `stuck_turn_secs`, released `stuck_turn_cancel_secs`
/// later (the client's prompt answers `cancelled`), its adapter is restarted,
/// and the operator input queued behind it runs next, before the wake.
#[tokio::test]
async fn quota_wait_is_not_a_stalled_planner_turn() {
    let state = temp_state_file("quota-wait-watchdog");
    let log = temp_log("quota-wait-watchdog");
    let repo = planner_wire_repository();
    let yaml = planner_watchdog_yaml(&state, &log, 1, 1).replacen("      env:\n",
        "      env:\n        - { name: MOCK_FAIL_PROMPT_MSG, value: 'usage limit' }\n        - { name: MOCK_FAIL_PROMPT_TIMES, value: '1' }\n        - { name: MOCK_FAIL_PROMPT_AFTER, value: '1' }\n", 1);
    let yaml = format!("headroom: {{ cordon_default_secs: 4 }}\n{yaml}");
    run_test_shared(yaml, async |cx, observed, _shared| {
        let sid = open_planner_parent(&cx, &repo).await?;
        let result = tokio::time::timeout(
            Duration::from_secs(8),
            prompt_text(&cx, &sid, "resume after the quota reset"),
        )
        .await
        .expect("bounded quota wait must finish")?;
        assert_eq!(result.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("no other model can serve"), "{text}");
        assert!(
            !text.contains("parent turn stalled"),
            "intentional wait is router progress: {text}"
        );
        Ok(())
    })
    .await;
}

/// Live 2026-12-11: an Antigravity parent's foreground fold test streamed
/// nothing for 10 minutes and the watchdog cancelled it and restarted the
/// adapter, killing the test. A silent tool call whose command still runs
/// under the adapter outlasts the stuck limit and finishes normally.
#[tokio::test]
async fn a_running_foreground_command_is_not_a_stalled_parent_turn() {
    let state = temp_state_file("silent-command");
    let log = temp_log("silent-command");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_watchdog_yaml(&state, &log, 1, 1),
        async |cx, observed, _shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let resp = tokio::time::timeout(
                Duration::from_secs(20),
                prompt_text(&cx, &sid, "RUN_SILENT:3"),
            )
            .await
            .expect("the command's turn finishes")?;
            assert_eq!(resp.stop_reason, StopReason::EndTurn);
            let text = agent_text(&observed, &sid);
            assert!(text.contains("ran-silent"), "{text}");
            assert!(
                !text.contains("parent turn stalled"),
                "a running command is not a stall: {text}"
            );
            assert!(
                !read_log(&log).iter().any(|e| e["event"] == "cancel"),
                "the running command was not cancelled"
            );
            Ok(())
        },
    )
    .await;
}

/// An open tool call with no command behind it is still silence: the stuck
/// limit cancels it, releases the turn and restarts the adapter.
#[tokio::test]
async fn an_open_tool_call_without_a_command_still_stalls() {
    let state = temp_state_file("open-tool-stall");
    let log = temp_log("open-tool-stall");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_watchdog_yaml(&state, &log, 1, 1),
        async |cx, observed, _shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let resp = tokio::time::timeout(
                Duration::from_secs(20),
                prompt_text(&cx, &sid, "TOOL:pending-edit\nHANG_IGNORING_CANCEL"),
            )
            .await
            .expect("the stalled turn was released")?;
            assert_eq!(resp.stop_reason, StopReason::Cancelled);
            let text = agent_text(&observed, &sid);
            assert!(
                text.contains("parent turn stalled") && text.contains("restarting its adapter"),
                "{text}"
            );
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn a_silent_parent_turn_is_cancelled_released_and_queued_input_runs_next() {
    let state = temp_state_file("stuck-parent");
    let log = temp_log("stuck-parent");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_watchdog_yaml(&state, &log, 2, 1),
        async |cx, observed, shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let initializes = read_log(&log)
                .iter()
                .filter(|e| e["event"] == "initialize")
                .count();
            let wedged = {
                let cx = cx.clone();
                let sid = sid.clone();
                tokio::spawn(async move {
                    prompt_text(&cx, &sid, "operator: wedge\nHANG_IGNORING_CANCEL").await
                })
            };
            wait_for_mock_event(&log, "hang").await;
            // An operator turn holds the parent, so this input queues.
            prompt_text(&cx, &sid, "TEXT:queued-after-stall").await?;
            // Its notice comes with its own answer, not with the next turn's text.
            assert!(
                agent_text(&observed, &sid).contains("retained for the next parent turn"),
                "{}",
                agent_text(&observed, &sid)
            );
            assert_eq!(
                kory_router::planner_workflow::load(&shared, &sid)
                    .unwrap()
                    .unwrap()
                    .parent_queue
                    .len(),
                1
            );
            insert_wake(&shared, &sid, "work-1:attempt-1");
            let released = tokio::time::timeout(Duration::from_secs(20), wedged)
                .await
                .expect("the stalled turn was released")
                .unwrap()?;
            assert_eq!(released.stop_reason, StopReason::Cancelled);
            assert!(
                read_log(&log).iter().any(|e| e["event"] == "cancel"),
                "the stalled turn was cancelled first"
            );
            let text = agent_text(&observed, &sid);
            assert!(
                text.contains("parent turn stalled") && text.contains("restarting its adapter"),
                "the operator was told: {text}"
            );
            let queued = wait_for_prompt_index(&log, "queued-after-stall").await;
            let wake = wait_for_prompt_index(&log, WAKE_MARKER).await;
            assert!(queued < wake, "queued operator input ran before the wake");
            assert!(
                read_log(&log)
                    .iter()
                    .filter(|e| e["event"] == "initialize")
                    .count()
                    > initializes,
                "the adapter process was restarted"
            );
            Ok(())
        },
    )
    .await;
}

fn goal_yaml(tag: &str) -> (String, PathBuf) {
    let state = temp_state_file(tag);
    let log = temp_log(tag);
    let yaml = format!(
        "state_file: {}\ndelegation: {{enabled: false}}\nauto_upgrade: {{enabled: false}}\nfailover: {{enabled: false}}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "mock",
            &[("m1", 50)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        )
    );
    (yaml, log)
}

fn prompts_logged(log: &PathBuf) -> usize {
    read_log(log)
        .iter()
        .filter(|event| event["event"] == "prompt")
        .count()
}

/// An agent that never affirms its goal does not end the client's turn: the router sends it
/// back to work until the limit, then says the goal stalled.
#[tokio::test]
async fn an_unaffirmed_goal_keeps_the_turn_working_until_it_stalls() {
    let (yaml, log) = goal_yaml("goal-stalls");
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let done = prompt_text(&cx, &sid, "/goal finish the work").await?;
        assert_eq!(done.stop_reason, StopReason::EndTurn);
        assert_eq!(
            prompts_logged(&log),
            1 + kory_router::goals::MAX_CONTINUATIONS as usize,
            "the first turn and every continuation"
        );
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("Start working toward this goal now"),
            "{text}"
        );
        assert!(text.contains("continuation 12 of 12"), "{text}");
        // A stalled goal rests until the person speaks, and their words resume it.
        prompt_text(&cx, &sid, "/goal clear").await?;
        let before = prompts_logged(&log);
        prompt_text(&cx, &sid, "something else").await?;
        assert_eq!(prompts_logged(&log), before + 1, "no goal, no continuation");
        Ok(())
    })
    .await;
}

/// An affirmation with its proof ends the goal, and later turns run normally.
#[tokio::test]
async fn an_affirmed_goal_ends_and_later_turns_are_ordinary() {
    let (yaml, log) = goal_yaml("goal-met");
    run_test(yaml, async |cx, observed| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        // The mock echoes its prompt, so the objective carries the reply it must give.
        prompt_text(
            &cx,
            &sid,
            "/goal finish\nGOAL: MET\nProof: the suite ran green on build 7650 and production rolled out.\nend",
        )
        .await?;
        let affirmed = prompts_logged(&log);
        prompt_text(&cx, &sid, "/goal").await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("Current goal (met)"), "{text}");
        prompt_text(&cx, &sid, "an ordinary question").await?;
        assert_eq!(prompts_logged(&log), affirmed + 1, "one prompt, no continuation");
        Ok(())
    })
    .await;
}

/// The live failure: a parent parked on a router-managed watcher for longer
/// than `stuck_turn_secs`. The park exempted it, but the quiet clock kept
/// counting from the last frame before the park, so the tick after the
/// watcher exited cancelled the turn that was just resuming. Time parked is
/// not silence: the resumed turn gets a fresh window and runs to its end.
#[tokio::test]
async fn a_turn_resuming_from_a_long_background_wait_is_not_a_stall() {
    let state = temp_state_file("park-not-stall");
    let log = temp_log("park-not-stall");
    let repo = planner_wire_repository();
    // SAFETY: every helper-enabled test uses the same executable.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    run_test_shared(
        planner_watchdog_yaml(&state, &log, 1, 1),
        async |cx, observed, _shared| {
            init_with_terminals(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
            // Parked three times the stuck limit.
            // Like a real adapter, the resumed turn's first frame comes a
            // moment after its prompt: here 600 ms, inside the 1 s limit.
            {
                let mut observed = observed.lock().unwrap();
                observed.terminal_exit_after = Some(Duration::from_secs(3));
                observed.terminal_output = Some("SLEEP:600\nTEXT:resumed-after-park".into());
            }
            let resp = tokio::time::timeout(
                Duration::from_secs(20),
                prompt_text(&cx, &sid, "BACKGROUND_START:sleep 3"),
            )
            .await
            .expect("the parked turn finishes")?;
            assert_eq!(resp.stop_reason, StopReason::EndTurn);
            let text = agent_text(&observed, &sid);
            assert!(
                text.contains("resumed-after-park"),
                "the turn resumed with the watcher's result: {text}"
            );
            assert!(
                !text.contains("parent turn stalled"),
                "a background wait is not a stall: {text}"
            );
            assert!(
                !read_log(&log).iter().any(|e| e["event"] == "cancel"),
                "the resumed turn was never cancelled"
            );
            Ok(())
        },
    )
    .await;
}

/// An adapter that answers the stall cancel and then keeps streaming runs a
/// turn no client prompt carries (live: a child worked for hours that way,
/// and every later prompt only queued). The router treats it as ignoring the
/// cancel: it restarts the adapter, and the next client prompt runs a real
/// turn on the fresh one.
#[tokio::test]
async fn a_stalled_turn_that_keeps_running_after_its_cancel_restarts_its_adapter() {
    let state = temp_state_file("stall-detached");
    let log = temp_log("stall-detached");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_watchdog_yaml(&state, &log, 1, 3),
        async |cx, observed, _shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            let initializes = read_log(&log)
                .iter()
                .filter(|e| e["event"] == "initialize")
                .count();
            let resp = tokio::time::timeout(
                Duration::from_secs(20),
                prompt_text(&cx, &sid, "operator: work\nDETACH_ON_CANCEL:300"),
            )
            .await
            .expect("the stalled turn ends")?;
            assert_eq!(resp.stop_reason, StopReason::Cancelled);
            assert!(
                read_log(&log)
                    .iter()
                    .any(|e| e["event"] == "detached_output"),
                "the adapter kept streaming after it answered the cancel"
            );
            let text = agent_text(&observed, &sid);
            assert!(
                text.contains("kept running after its cancel: restarting its adapter"),
                "{text}"
            );
            assert!(
                read_log(&log)
                    .iter()
                    .filter(|e| e["event"] == "initialize")
                    .count()
                    > initializes,
                "the adapter process was restarted"
            );
            let next = prompt_text(&cx, &sid, "TEXT:a-real-turn").await?;
            assert_eq!(next.stop_reason, StopReason::EndTurn);
            assert!(agent_text(&observed, &sid).contains("a-real-turn"));
            wait_for_prompt_index(&log, "a-real-turn").await;
            Ok(())
        },
    )
    .await;
}

/// The live crash's trigger: the stall watchdog cancelled a quiet parent
/// turn, and within the cancel grace the turn came back and asked the person
/// a question. The watchdog restarted the adapter under the open question
/// anyway. A turn that revives during the grace is watched afresh, and an
/// open question is the operator's wait, not a stall.
#[tokio::test]
async fn a_stalled_turn_that_asks_a_question_during_its_cancel_grace_is_not_restarted() {
    let state = temp_state_file("stall-revived");
    let log = temp_log("stall-revived");
    let repo = planner_wire_repository();
    let gate = std::env::temp_dir().join(format!("stall-revived-{}", uuid::Uuid::new_v4()));
    let gate_for_test = gate.clone();
    run_test_shared(
        planner_watchdog_yaml(&state, &log, 1, 3),
        async |cx, observed, _shared| {
            let sid = open_planner_parent(&cx, &repo).await?;
            observed.lock().unwrap().elicitation_gate = Some(gate_for_test.clone());
            let asking = {
                let cx = cx.clone();
                let sid = sid.clone();
                tokio::spawn(async move {
                    prompt_text(
                        &cx,
                        &sid,
                        "operator: ask\nSTALL_IGNORING_CANCEL:2000\nELICIT:Merge it?",
                    )
                    .await
                })
            };
            // Past the stall limit plus the whole cancel grace.
            tokio::time::sleep(Duration::from_secs(6)).await;
            std::fs::write(&gate_for_test, "").unwrap();
            let answered = tokio::time::timeout(Duration::from_secs(20), asking)
                .await
                .expect("the turn ends once the person answers")
                .unwrap()?;
            assert_eq!(answered.stop_reason, StopReason::EndTurn);
            let text = agent_text(&observed, &sid);
            assert!(text.contains("elicit:accept"), "{text}");
            assert!(text.contains("parent turn stalled"), "{text}");
            assert!(!text.contains("restarting its adapter"), "{text}");
            Ok(())
        },
    )
    .await;
    let _ = std::fs::remove_file(&gate);
}

async fn init_with_elicitation(
    cx: &ConnectionTo<AgentPeer>,
) -> Result<InitializeResponse, AcpError> {
    cx.send_request(
        InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
            ClientCapabilities::new().elicitation(
                ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
            ),
        ),
    )
    .block_task()
    .await
}

/// A Kory coordinator runs on the planner pool with a person watching it. Its
/// question reaches the client and its prompts carry the normal question
/// instruction, also after it becomes a run's durable parent.
#[tokio::test]
async fn a_coordinator_planner_session_asks_its_questions() {
    use kory_router::planner_workflow as workflow;
    let state = temp_state_file("coordinator-asks");
    let log = temp_log("coordinator-asks");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, observed, shared| {
            init_with_elicitation(&cx).await?;
            let sid = cx
                .send_request(
                    NewSessionRequest::new(repo.path().join("repo")).meta(coordinator_meta()),
                )
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            session_manager_prompt(&cx, &sid, "ELICIT:Approve the change set?", true).await?;
            session_manager_prompt(&cx, &sid, EPIC_COMMAND, true).await?;
            assert!(
                workflow::load(&shared, &sid).unwrap().is_some(),
                "the coordinator parents a run"
            );
            session_manager_prompt(&cx, &sid, "ELICIT:Merge it?", true).await?;
            let text = agent_text(&observed, &sid);
            assert_eq!(
                text.matches(r#"elicit:accept:"yes""#).count(),
                2,
                "both questions reached the client: {text}"
            );
            assert!(!text.contains("elicit-error"), "{text}");
            assert!(!mock_prompts(&log, "structured question-asking tool").is_empty());
            Ok(())
        },
    )
    .await;
}

/// By default (`routers.planner.questions` unset) an `/implement` run's question reaches the client,
/// and its prompts carry the ordinary question instruction with no blockers path in them (operator,
/// 2026-11-09: a hardcoded planner-run refusal naming `Docs/BLOCKED.md` hid every question for every host).
#[tokio::test]
async fn a_planner_run_asks_its_questions_with_no_project_policy() {
    let state = temp_state_file("planner-asks");
    let log = temp_log("planner-asks");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, observed, _shared| {
            init_with_elicitation(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
            prompt_text(&cx, &sid, "ELICIT:Merge it?").await?;
            let text = agent_text(&observed, &sid);
            assert!(
                text.contains(r#"elicit:accept:"yes""#),
                "the question reached the client: {text}"
            );
            assert!(!text.contains("elicit-error"), "{text}");
            assert!(!observed.lock().unwrap().elicitation_session_ids.is_empty());
            assert!(!mock_prompts(&log, "structured question-asking tool").is_empty());
            assert!(
                mock_prompts(&log, "Docs/BLOCKED.md").is_empty(),
                "a prompt named a blockers path"
            );
            assert!(mock_prompts(&log, "no one answers questions").is_empty());
            Ok(())
        },
    )
    .await;
}

/// A project that opts out (`questions: false` in its overlay) refuses questions only inside an
/// implementation run, and records human-only actions through its plugged `blockers` mechanism,
/// never a fixed path. A `/plan` session on the same configuration still asks.
#[tokio::test]
async fn questions_false_refuses_only_implementation_runs_and_uses_the_plugged_blockers() {
    let state = temp_state_file("planner-no-questions");
    let log = temp_log("planner-no-questions");
    let repo = planner_wire_repository();
    let yaml = planner_gate_yaml(&state, &log, "").replacen(
        "  planner:\n",
        "  planner:\n    questions: false\n    blockers: \"the ops tracker\"\n",
        1,
    );
    run_test_shared(yaml, async |cx, observed, _shared| {
        init_with_elicitation(&cx).await?;
        let open = async || -> Result<String, AcpError> {
            Ok(cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string())
        };
        let implementing = open().await?;
        prompt_text(&cx, &implementing, "/implement prepare the assignment").await?;
        prompt_text(&cx, &implementing, "ELICIT:Merge it?").await?;
        let text = agent_text(&observed, &implementing);
        assert!(
            !text.contains("elicit:accept"),
            "the operator was asked: {text}"
        );
        assert!(
            text.contains("elicit-error") && text.contains("the ops tracker"),
            "the refusal names the plugged blockers: {text}"
        );
        assert!(!text.contains("Docs/BLOCKED.md"), "{text}");
        assert!(!mock_prompts(&log, "the ops tracker").is_empty());
        assert!(mock_prompts(&log, "Docs/BLOCKED.md").is_empty());

        let planning = open().await?;
        prompt_text(&cx, &planning, "/plan a local Markdown change").await?;
        prompt_text(&cx, &planning, "ELICIT:Approve the plan?").await?;
        let text = agent_text(&observed, &planning);
        assert!(
            text.contains(r#"elicit:accept:"yes""#),
            "a planning session still asks: {text}"
        );
        assert!(!text.contains("elicit-error"), "{text}");
        Ok(())
    })
    .await;
}

/// With `questions: false` and no `blockers`, the Markdown layout's `Docs/BLOCKED.md` is the
/// default. With no `continuation` file, the resume point lives in the state database.
#[test]
fn the_default_blockers_are_markdown_and_the_continuation_is_the_database() {
    let planner = kory_router::config::PlannerRouterConfig::default();
    assert!(
        planner.questions,
        "every session asks unless a project opts out"
    );
    assert!(kory_router::session::no_questions_instruction(&planner).contains("Docs/BLOCKED.md"));
    assert!(planner.continuation.is_none());
    let prompt = kory_router::planner_shutdown::parent_prompt(&planner);
    assert!(prompt.contains("record-continuation") && !prompt.contains("Docs/CONTINUE.md"));
}

fn dead_router() -> kory_router::planner_workflow::RunOwner {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    child.wait().unwrap();
    kory_router::planner_workflow::RunOwner {
        pid: child.id(),
        started_at_ms: 0,
    }
}

/// Leave `sid`'s run as a dead router leaves it: not loaded, owner gone,
/// with a work and an operator input still queued for the parent.
fn orphan_run(shared: &Shared, sid: &str, input_text: &str) {
    shared.sessions.lock().unwrap().remove(sid);
    let input_id = uuid::Uuid::new_v4().to_string();
    kory_router::planner_workflow::mutate(shared, sid, |run| {
        run.owner = Some(dead_router());
        run.works.insert(
            "work-old".into(),
            serde_json::from_value(serde_json::json!({
                "spec": {"work_id": "work-old", "plan_id": "plan-old", "scope": "old scope",
                    "external_id": null},
                "child_id": "child-old", "status": "review-pending", "workspace": null,
                "attempt": null, "artifact": null, "review": null, "finish": null,
                "integration": null, "reason": null, "last_output": null
            }))
            .unwrap(),
        );
        run.inputs.insert(
            input_id.clone(),
            kory_router::planner_workflow::InputReceipt {
                origin: "human".into(),
                replayed_from: None,
                text: input_text.into(),
                attachments: vec![],
                owner: None,
                acknowledged: false,
                delivered_to: Default::default(),
            },
        );
        run.parent_queue
            .push(kory_router::planner_workflow::QueuedParentInput {
                input_id: input_id.clone(),
                request: PromptRequest::new(
                    sid.to_string(),
                    vec![ContentBlock::from(input_text.to_string())],
                )
                .meta(
                    serde_json::from_value(
                        serde_json::json!({"router_acp": {"input_id": input_id}}),
                    )
                    .ok(),
                ),
            });
        run.wakes.insert(
            format!("input:{input_id}"),
            kory_router::planner_workflow::Wake {
                reason: "Original parent input awaits its own turn".into(),
                work_id: sid.into(),
                ..Default::default()
            },
        );
        Ok(())
    })
    .unwrap();
}

/// A restarted client's `/implement` resumes the checkout's ownerless run:
/// its works move over, its queued operator input runs first, and the old
/// run is marked superseded.
#[tokio::test]
async fn implement_resumes_an_ownerless_running_run_with_its_works_and_inputs() {
    let state = temp_state_file("adopt-implement");
    let log = temp_log("adopt-implement");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let old = open_planner_parent(&cx, &repo).await?;
            orphan_run(&shared, &old, "TEXT:old-operator-input");
            kory_router::planner_workflow::mutate(&shared, &old, |run| {
                run.observations.insert(
                    "ci:production".into(),
                    kory_router::planner_guard::Observation {
                        revision: "a".repeat(40),
                        reference: "production".into(),
                        state: kory_router::planner_guard::ObservationState::Failed,
                        evidence: "required deployment gate failed before restart".into(),
                    },
                );
                Ok(())
            })
            .unwrap();
            let new = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &new, "/implement continue after the restart").await?;
            let resumed = wait_for_prompt_index(&log, "continue after the restart").await;
            let resumed_text = read_log(&log)[resumed]["text"]
                .as_str()
                .unwrap()
                .to_string();
            assert!(
                resumed_text.contains("[kory planner role: integrate-plan]"),
                "the first real ACP prompt selected its role before adopting the failed deployment"
            );
            assert!(!resumed_text.contains("[kory planner role: select-plan]"));
            assert!(
                read_log(&log)[resumed]["text"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("resumed planner run {old}")),
                "the /implement turn names the resumed run"
            );
            let run = kory_router::planner_workflow::load(&shared, &new)
                .unwrap()
                .unwrap();
            assert!(run.works.contains_key("work-old"), "the work moved over");
            let resume_inputs = run
                .inputs
                .iter()
                .filter(|(_, input)| input.text == "/implement continue after the restart")
                .collect::<Vec<_>>();
            assert_eq!(
                resume_inputs.len(),
                1,
                "role refresh duplicated the operator command"
            );
            assert_eq!(run.execution_input_id.as_ref(), Some(resume_inputs[0].0));
            assert!(resumed_text.contains("Arguments: continue after the restart"));
            let previous = kory_router::planner_workflow::load(&shared, &old)
                .unwrap()
                .unwrap();
            assert_eq!(
                previous.status,
                kory_router::planner_workflow::RunStatus::Superseded
            );
            assert_eq!(previous.superseded_by.as_deref(), Some(new.as_str()));
            assert!(previous.works.is_empty() && previous.parent_queue.is_empty());
            let input = wait_for_prompt_index(&log, "old-operator-input").await;
            assert!(resumed < input, "{:?}", read_log(&log));
            Ok(())
        },
    )
    .await;
}

/// `router-acp adopt-run` moves an ownerless run into a running router's
/// session from outside it, and refuses while the old run's owner lives.
#[tokio::test]
async fn closing_a_planner_parent_releases_its_run_for_adoption() {
    use kory_router::planner_workflow as workflow;
    let state = temp_state_file("close-releases-owner");
    let log = temp_log("close-releases-owner");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let old = open_planner_parent(&cx, &repo).await?;
            let run = workflow::load(&shared, &old).unwrap().unwrap();
            // Loaded here: this router stamped and renewed its lease.
            assert_eq!(run.owner, Some(workflow::RunOwner::current()));
            assert!(run.owner_heartbeat_at > 0);
            assert!(
                kory_router::planner_adopt::live_owner(
                    shared.as_ref(),
                    &old,
                    &run,
                    chrono::Utc::now().timestamp()
                )
                .is_some_and(|reason| reason.contains("loaded in this router"))
            );
            // The operator closes the coordinator pane: the surviving router
            // process no longer owns the run.
            cx.send_request(CloseSessionRequest::new(old.clone()))
                .block_task()
                .await?;
            let run = workflow::load(&shared, &old).unwrap().unwrap();
            assert_eq!(run.owner, None, "session/close releases the lease");
            assert_eq!(run.owner_heartbeat_at, 0);
            // Only the legacy quiet period remains, because the session was
            // active moments ago; it is no longer this host's pid that blocks.
            let now = chrono::Utc::now().timestamp();
            let reason = kory_router::planner_adopt::live_owner(shared.as_ref(), &old, &run, now);
            assert!(
                reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("legacy quiet period")),
                "{reason:?}"
            );
            assert_eq!(
                kory_router::planner_adopt::live_owner(shared.as_ref(), &old, &run, now + 601),
                None
            );
            Ok(())
        },
    )
    .await;
}

#[tokio::test]
async fn adopt_run_moves_an_ownerless_run_into_a_live_session() {
    let state = temp_state_file("adopt-run-cli");
    let log = temp_log("adopt-run-cli");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_gate_yaml(&state, &log, ""),
        async |cx, _observed, shared| {
            let old = open_planner_parent(&cx, &repo).await?;
            let new = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &new, "/implement the new session").await?;
            let adopt = || {
                std::process::Command::new(router_exe())
                    .args(["adopt-run", "--state"])
                    .arg(&state)
                    .args(["--from", &old, "--into", &new])
                    .output()
                    .unwrap()
            };
            let refused = adopt();
            assert!(!refused.status.success());
            assert!(
                String::from_utf8_lossy(&refused.stderr).contains("live owner"),
                "{}",
                String::from_utf8_lossy(&refused.stderr)
            );
            orphan_run(&shared, &old, "TEXT:cli-operator-input");
            let adopted = adopt();
            assert!(
                adopted.status.success(),
                "{}",
                String::from_utf8_lossy(&adopted.stderr)
            );
            let report: serde_json::Value = serde_json::from_slice(&adopted.stdout).unwrap();
            assert_eq!(report["works"][0][0], "work-old");
            assert_eq!(report["operator_inputs"].as_array().unwrap().len(), 1);
            let run = kory_router::planner_workflow::load(&shared, &new)
                .unwrap()
                .unwrap();
            assert!(run.works.contains_key("work-old"));
            assert_eq!(
                kory_router::planner_workflow::load(&shared, &old)
                    .unwrap()
                    .unwrap()
                    .status,
                kory_router::planner_workflow::RunStatus::Superseded
            );
            // The live router delivers the adopted operator input.
            wait_for_prompt_index(&log, "cli-operator-input").await;
            Ok(())
        },
    )
    .await;
}

/// `send-input` reaches a session that has no planner run. A busy turn is
/// left alone until its boundary unless the sender explicitly interrupts it.
#[tokio::test]
async fn session_input_cli_reaches_a_session_without_a_planner_run() {
    let state = temp_state_file("send-input-cli");
    let log = temp_log("send-input-cli");
    let release = std::env::temp_dir().join(format!("release-{}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&release, "").unwrap();
    let hold = std::env::temp_dir().join(format!("hold-{}", uuid::Uuid::new_v4().simple()));
    let repo = preempt_repository(&release);
    let declined = repo.path().join("declined.txt");
    std::fs::write(&declined, "TEXT:send-input-boundary").unwrap();
    let steered = repo.path().join("steered.txt");
    std::fs::write(&steered, "TEXT:send-input-steered").unwrap();
    let cancelled = repo.path().join("cancelled.txt");
    std::fs::write(&cancelled, "TEXT:send-input-interrupted DECLINED-STEER").unwrap();
    // An ordinary routed session: no `router: planner`, so no planner run is
    // ever created for it.
    let yaml = format!(
        "state_file: {}\nrouters:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}",
        state.display(),
        agent_yaml(
            "plain",
            &[("sol", 3)],
            &[("MOCK_LOG", log.to_str().unwrap())]
        ),
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "TEXT:plain-session-first-turn").await?;
        assert!(
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .is_none()
        );
        let busy = {
            let cx = cx.clone();
            let sid = sid.clone();
            let text = format!("busy operator turn\nWAIT_FILE:{}", hold.display());
            tokio::spawn(async move { prompt_text(&cx, &sid, &text).await })
        };
        wait_for_mock_prompt(&log, "busy operator turn").await;
        let call = |id: &str, message: Option<&std::path::Path>, interrupt: bool| {
            let mut cmd = std::process::Command::new(router_exe());
            cmd.args(["send-input", "--state"])
                .arg(&state)
                .args(["--session", &sid, "--id", id]);
            if interrupt {
                cmd.arg("--interrupt");
            }
            match message {
                Some(file) => {
                    cmd.arg("--cwd")
                        .arg(repo.path().join("repo"))
                        .arg("--message-file")
                        .arg(file);
                }
                None => {
                    cmd.arg("--status");
                }
            }
            let output = cmd.output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            assert!(
                !stdout.contains("send-input-boundary") && !stdout.contains("send-input-steered")
            );
            serde_json::from_str::<serde_json::Value>(&stdout).unwrap()
        };
        // Even an adapter that accepts steering must not receive it without authority.
        let first = call("boundary", Some(&declined), false);
        assert_eq!(first["planner"], false);
        assert_eq!(first["queued"], true);
        assert_eq!(call("boundary", Some(&declined), false)["queued"], true);
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if shared
                    .state
                    .lock()
                    .unwrap()
                    .log_for_all(&sid)
                    .unwrap()
                    .iter()
                    .any(|e| e.kind == "session_input_steer")
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("input delivery decision");
        assert!(
            !read_log(&log)
                .iter()
                .any(|e| e["event"] == "steer" || e["event"] == "cancel"),
            "ordinary input must not invoke cancelling adapter transports"
        );
        assert!(
            !busy.is_finished(),
            "send-input did not interrupt the active turn"
        );
        assert!(mock_prompts(&log, "send-input-boundary").is_empty());
        // Explicit interrupt: delivered inside the running turn, no new turn.
        assert_eq!(call("steered", Some(&steered), true)["queued"], true);
        for _ in 0..100 {
            if call("steered", None, false)["acknowledged"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let receipt = call("steered", None, false);
        assert_eq!(receipt["delivered"], true);
        assert_eq!(receipt["acknowledged"], true);
        assert_eq!(receipt["delivery"], "steered");
        assert!(!busy.is_finished());
        assert_eq!(call("cancelled", Some(&cancelled), true)["queued"], true);
        assert_eq!(busy.await.unwrap()?.stop_reason, StopReason::Cancelled);
        assert!(read_log(&log).iter().any(|e| e["event"] == "cancel"));
        wait_for_prompt_index(&log, "send-input-boundary").await;
        wait_for_prompt_index(&log, "send-input-interrupted").await;
        for _ in 0..150 {
            if call("boundary", None, false)["acknowledged"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let receipt = call("boundary", None, false);
        assert_eq!(receipt["queued"], false);
        assert_eq!(receipt["delivered"], true);
        assert_eq!(receipt["acknowledged"], true);
        assert_eq!(receipt["delivery"], "turn");
        assert_eq!(mock_prompts(&log, "send-input-boundary").len(), 1);
        assert!(mock_prompts(&log, "send-input-steered").is_empty());
        assert!(
            kory_router::planner_workflow::load(&shared, &sid)
                .unwrap()
                .is_none()
        );
        Ok(())
    })
    .await;
    let _ = std::fs::remove_file(&release);
    let _ = std::fs::remove_file(&hold);
}

#[tokio::test]
async fn session_input_preserves_parked_work_unless_explicitly_interrupting() {
    // SAFETY: every helper-enabled test uses the same executable.
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    for interrupt in [false, true] {
        let state = temp_state_file("session-input-parked");
        let log = temp_log("session-input-parked");
        let yaml = format!(
            "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
            state.display(),
            agent_yaml("mock", &[("m1", 1)], &[("MOCK_LOG", log.to_str().unwrap())])
        );
        run_test_shared(yaml, async |cx, observed, shared| {
            init_with_terminals(&cx).await?;
            let sid = new_session(&cx).await?.session_id.0.to_string();
            prompt_text(&cx, &sid, "ready").await?;
            let pending = park_on_managed_background(&cx, &observed, &sid).await?;
            kory_router::session_input::send_from(
                &shared.state.lock().unwrap(),
                &sid,
                &std::env::temp_dir(),
                "parked-input",
                "TEXT:parked-input-message",
                None,
                interrupt,
            )
            .unwrap();
            wait_for_mock_prompt(&log, "parked-input-message").await;
            if !interrupt {
                assert!(!pending.is_finished());
                assert!(observed.lock().unwrap().terminal_kills.is_empty());
                assert!(observed.lock().unwrap().terminal_releases.is_empty());
                observed.lock().unwrap().hang_terminal_waits = false;
            }
            let response = pending.await.expect("parked prompt")?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            let text = agent_text(&observed, &sid);
            assert!(text.contains("parked-input-message"));
            if interrupt {
                assert_eq!(observed.lock().unwrap().terminal_kills.len(), 1);
                assert!(text.contains("managed background interrupted"));
            } else {
                assert!(observed.lock().unwrap().terminal_kills.is_empty());
                assert!(text.contains("watch-fired"));
            }
            Ok(())
        })
        .await;
    }
}

/// `/shutdown` gives the router 15 seconds to answer, so the answer may never wait for the
/// drain: not for its save host, nor for a parent turn that is still running.
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_is_answered_over_the_wire_while_its_drain_runs() {
    let state = temp_state_file("shutdown-wire-answer");
    let log = temp_log("shutdown-wire-answer");
    let repo = planner_wire_repository();
    // Dropping the fixture also releases the host after a panic. A fixed sleep
    // leaves its child alive after the test runtime cancels the host shell.
    let gate = tempfile::tempdir().unwrap();
    let hold = gate.path().join("hold");
    std::fs::write(&hold, "").unwrap();
    let host_args = serde_json::to_string(&[
        "-c",
        "while [ -e \"$1\" ]; do sleep 0.01; done; printf '{}'",
        "shutdown-test",
        hold.to_str().unwrap(),
    ])
    .unwrap();
    let yaml = planner_wire_yaml(&state, &log).replacen(
        "routers:\n  planner:\n",
        &format!("routers:\n  planner:\n    shutdown: {{ command: /bin/sh, args: {host_args}, timeout_ms: 60000 }}\n"),
        1,
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(repo.path().join("repo")))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "/implement prepare the assignment").await?;
        let turn = tokio::spawn(
            cx.send_request(PromptRequest::new(
                sid.clone(),
                vec![ContentBlock::from("SLEEP:40000".to_string())],
            ))
            .block_task(),
        );
        wait_for_mock_prompt(&log, "SLEEP:40000").await;
        for _ in 0..2 {
            let request = agent_client_protocol::UntypedMessage::new(
                "_router/planner_shutdown",
                serde_json::json!({"sessionId": sid}),
            )
            .unwrap();
            let answer = tokio::time::timeout(
                Duration::from_secs(10),
                cx.send_request(request).block_task(),
            )
            .await
            .expect("the router answers while the drain runs")?;
            assert_eq!(answer["accepted"], serde_json::json!(true));
            assert!(kory_router::planner_shutdown::draining(&shared, &sid));
            tokio::time::timeout(Duration::from_secs(10), async {
                while !kory_router::planner_shutdown::progress(&shared, &sid)
                    .iter()
                    .any(|event| event["phase"] == "saving")
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("shutdown reaches the held save host");
            assert!(
                kory_router::planner_shutdown::progress(&shared, &sid)
                    .iter()
                    .all(|event| event["phase"] != "saved")
            );
        }
        std::fs::remove_file(&hold).unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while !kory_router::planner_shutdown::progress(&shared, &sid)
                .iter()
                .any(|event| event["phase"] == "drained")
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("released save host completes the drain");
        turn.await.unwrap()?;
        Ok(())
    })
    .await;
}

/// These requests read the whole planner document under the state lock. That wait must not
/// sit on the client connection's task, which also reads and answers everything else.
#[tokio::test(flavor = "multi_thread")]
async fn a_planner_request_waiting_on_state_leaves_the_connection_responsive() {
    let state = temp_state_file("shutdown-state-wait");
    let log = temp_log("shutdown-state-wait");
    let repo = planner_wire_repository();
    run_test_shared(
        planner_wire_yaml(&state, &log),
        async |cx, _observed, shared| {
            init(&cx).await?;
            let sid = cx
                .send_request(NewSessionRequest::new(repo.path().join("repo")))
                .block_task()
                .await?
                .session_id
                .0
                .to_string();
            prompt_text(&cx, &sid, "/implement prepare the assignment").await?;

            let locked = Arc::new(std::sync::Barrier::new(2));
            let holder = {
                let shared = shared.clone();
                let locked = locked.clone();
                std::thread::spawn(move || {
                    let _state = shared.state.lock().unwrap();
                    locked.wait();
                    std::thread::sleep(Duration::from_secs(3));
                })
            };
            locked.wait();

            let request = |method: &str, params: serde_json::Value| {
                cx.send_request(agent_client_protocol::UntypedMessage::new(method, params).unwrap())
                    .block_task()
            };
            let waiting = tokio::spawn(request(
                "_router/planner_shutdown",
                serde_json::json!({"sessionId": sid}),
            ));
            tokio::time::sleep(Duration::from_millis(100)).await;
            let other = tokio::time::timeout(
                Duration::from_secs(1),
                request("_router/no_such_method", serde_json::json!({})),
            )
            .await;
            assert!(
                other.is_ok(),
                "the connection answered nothing while a planner request waited on state"
            );
            assert!(!waiting.is_finished(), "the lock holder is still running");

            holder.join().unwrap();
            let answer = waiting.await.unwrap()?;
            assert_eq!(answer["accepted"], serde_json::json!(true));
            Ok(())
        },
    )
    .await;
}

/// The `paused` labels published for `sid`, in order (`None` is the resume).
fn paused_labels(observed: &ObservedHandle, sid: &str) -> Vec<Option<String>> {
    let mut labels: Vec<Option<String>> = Vec::new();
    for notification in &observed.lock().unwrap().updates {
        if notification.session_id.0.as_ref() != sid {
            continue;
        }
        let SessionUpdate::SessionInfoUpdate(update) = &notification.update else {
            continue;
        };
        let Some(router) = update.meta.as_ref().and_then(|meta| meta.get("routerAcp")) else {
            continue;
        };
        let paused = router.get("paused").expect("every activity names paused");
        let label = paused["label"].as_str().map(str::to_string);
        if label.is_some() {
            assert_eq!(router["busy"], true, "a held turn is busy");
            assert!(paused["since"].as_str().is_some_and(|at| at.contains('T')));
        }
        if labels.last() != Some(&label) {
            labels.push(label);
        }
    }
    labels
}

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn far_cordon() -> kory_router::headroom::UsageCordon {
    kory_router::headroom::UsageCordon {
        reason: "weekly limit reached".into(),
        resets_at: std::time::SystemTime::now() + Duration::from_secs(86_400),
        resets_at_rfc3339: "2099-01-01T00:00:00Z".into(),
        soft: false,
    }
}

#[tokio::test]
async fn a_turn_waits_while_every_model_is_capped_and_continues_when_one_returns() {
    let state = temp_state_file("pause-capped");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons([(CandidateId::new("a", "m1"), far_cordon())].into());
        let turn = prompt_text(&cx, &sid, "resume me");
        tokio::pin!(turn);
        tokio::select! {
            early = &mut turn => panic!("the turn ended instead of waiting: {early:?}"),
            _ = until("paused", || shared.pause.is_held(&sid)) => {}
        }
        tokio::select! {
            early = &mut turn => panic!("the wait ended by itself: {early:?}"),
            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
        }
        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons(Default::default());
        let result = tokio::time::timeout(Duration::from_secs(20), turn)
            .await
            .expect("the turn continues once a model is back")?;
        assert_eq!(result.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("echo:m1:"), "{text}");
        assert!(text.contains("paused: usage cap"), "{text}");
        assert!(!shared.pause.is_held(&sid));
        assert_eq!(paused_labels(&observed, &sid).last(), Some(&None));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_cap_reached_mid_session_pauses_under_its_name_and_cancel_ends_it() {
    let state = temp_state_file("pause-cancel");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "first").await?;
        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons([(CandidateId::new("a", "m1"), far_cordon())].into());
        let turn = prompt_text(&cx, &sid, "second");
        tokio::pin!(turn);
        tokio::select! {
            early = &mut turn => panic!("the turn ended instead of waiting: {early:?}"),
            _ = until("published", || {
                paused_labels(&observed, &sid).last() == Some(&Some("usage cap".into()))
            }) => {}
        }
        cx.send_notification(CancelNotification::new(sid.clone()))?;
        let result = tokio::time::timeout(Duration::from_secs(10), turn)
            .await
            .expect("cancel ends a hold")?;
        assert_eq!(result.stop_reason, StopReason::Cancelled);
        assert!(!shared.pause.is_held(&sid));
        assert_eq!(paused_labels(&observed, &sid).last(), Some(&None));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn with_pausing_off_an_unroutable_turn_fails_at_once() {
    let state = temp_state_file("pause-off");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nfailover: {{ pause: false }}\n\
         agents:\n{}",
        state.display(),
        agent_yaml("a", &[("m1", 1)], &[]),
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        shared
            .headroom
            .lock()
            .unwrap()
            .set_usage_cordons([(CandidateId::new("a", "m1"), far_cordon())].into());
        assert!(prompt_text(&cx, &sid, "go").await.is_err());
        assert!(!shared.pause.is_held(&sid));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_request_the_network_refuses_is_held_and_sent_again() {
    use axum::{Router, http::StatusCode, routing::any};
    use std::sync::atomic::{AtomicUsize, Ordering};

    // The address is reserved, then closed: the provider is unreachable.
    let address = {
        let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        reserved.local_addr().unwrap()
    };
    let requests = std::sync::Arc::new(AtomicUsize::new(0));
    let state = temp_state_file("pause-offline");
    let log = temp_log("pause-offline");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nauto_upgrade: {{ enabled: false }}\n\
         failover: {{ connectivity_probes: ['{address}'] }}\n\
         llm_proxy: {{ enabled: true, listen: '127.0.0.1:0' }}\nagents:\n{}\
         \x20   llm_proxy:\n      base_url_env: OPENAI_BASE_URL\n\
         \x20     upstream_base_url: 'http://{address}'\n      protocol: openai\n",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[
                ("MOCK_PROXY_REPLY", "1"),
                ("MOCK_LOG", &log.display().to_string()),
            ]
        ),
    );
    let served = requests.clone();
    let log_for_test = log.clone();
    run_test_shared(yaml, async move |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let turn = prompt_text(&cx, &sid, "publish the artifact");
        tokio::pin!(turn);
        tokio::select! {
            early = &mut turn => panic!("the turn ended instead of waiting: {early:?}"),
            _ = until("published", || {
                paused_labels(&observed, &sid).last() == Some(&Some("offline".into()))
            }) => {}
        }
        assert!(
            shared
                .headroom
                .lock()
                .unwrap()
                .model_outage("a", "m1")
                .is_none(),
            "a lost network says nothing about the model"
        );
        let app = Router::new().fallback(any(move || {
            let served = served.clone();
            async move {
                served.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, "{}")
            }
        }));
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result = tokio::time::timeout(Duration::from_secs(30), turn)
            .await
            .expect("the held request is sent once the network is back")?;
        assert_eq!(result.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("echo:m1:"), "{text}");
        assert!(!text.contains("unavailable"), "nothing failed: {text}");
        assert_eq!(requests.load(Ordering::SeqCst), 1, "sent once");
        let prompts = read_log(&log_for_test)
            .into_iter()
            .filter(|e| e["event"] == "prompt")
            .count();
        assert_eq!(prompts, 1, "the adapter never saw the interruption");
        assert!(!shared.pause.is_offline());
        assert_eq!(paused_labels(&observed, &sid).last(), Some(&None));
        server.abort();
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_turn_that_ended_at_a_network_error_continues_on_its_own_pin() {
    // The adapter reports the failure itself (no proxy): the turn is held and
    // prompted again on the same model, spending no failover attempt.
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    let state = temp_state_file("pause-adapter");
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\nauto_upgrade: {{ enabled: false }}\n\
         failover: {{ max_attempts: 1, connectivity_probes: ['{address}'] }}\nagents:\n{}{}",
        state.display(),
        agent_yaml(
            "a",
            &[("m1", 1)],
            &[
                ("MOCK_FAIL_PROMPT_MSG", "503 Service Unavailable"),
                ("MOCK_FAIL_PROMPT_TIMES", "1"),
            ]
        ),
        agent_yaml("b", &[("m2", 2)], &[]),
    );
    run_test_shared(yaml, async move |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let turn = prompt_text(&cx, &sid, "[router: candidate=a/m1]\nkeep going");
        tokio::pin!(turn);
        tokio::select! {
            early = &mut turn => panic!("the turn ended instead of waiting: {early:?}"),
            _ = until("offline", || shared.pause.is_held(&sid)) => {}
        }
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(30), turn)
            .await
            .expect("continues when a provider answers")?;
        drop(listener);
        assert_eq!(result.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(text.contains("paused: offline"), "{text}");
        assert!(text.contains("resumed after"), "{text}");
        assert!(text.contains("echo:m1:"), "same model: {text}");
        assert!(!text.contains("echo:m2:"), "nothing moved: {text}");
        assert!(
            shared
                .headroom
                .lock()
                .unwrap()
                .model_outage("a", "m1")
                .is_none()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_worker_the_network_interrupted_continues_in_its_own_session() {
    // The cheap worker's first prompt fails like a lost network; no provider
    // answers. The worker is held, then prompted again in the same sub-session
    // with a continuation, and the delegation succeeds on the same model.
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    let state = temp_state_file("pause-worker");
    let log = temp_log("pause-worker");
    unsafe { std::env::set_var("ROUTER_ACP_HELPER_EXE", router_exe()) };
    let cheap = agent_yaml(
        "cheap",
        &[("haiku", 1)],
        &[
            ("MOCK_LOG", &log.display().to_string()),
            ("MOCK_SESSION_MODES", "default,bypassPermissions"),
            (
                "MOCK_FAIL_PROMPT_MSG",
                "503 Service Unavailable: connection failed",
            ),
            ("MOCK_FAIL_PROMPT_TIMES", "1"),
        ],
    )
    .replace(
        "    models:\n",
        "    mode_map: { auto: bypassPermissions }\n    models:\n",
    );
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: true, max_concurrent: 2 }}\n\
         failover: {{ connectivity_probes: ['{address}'] }}\n\
         routers:\n  auto: {{ cost_quality_tradeoff: 0 }}\nagents:\n{}{}",
        state.display(),
        cheap,
        agent_yaml("fancy", &[("opus", 3)], &[])
    );
    let log_for_test = log.clone();
    run_test_shared(yaml, async move |cx, observed, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let turn = prompt_text(
            &cx,
            &sid,
            "hard integration work\nDELEGATE:fix button color",
        );
        tokio::pin!(turn);
        tokio::select! {
            early = &mut turn => panic!("the delegation ended instead of waiting: {early:?}"),
            _ = until("offline", || shared.pause.is_offline()) => {}
        }
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(30), turn)
            .await
            .expect("the worker continues once a provider answers")?;
        drop(listener);
        assert_eq!(result.stop_reason, StopReason::EndTurn);
        let text = agent_text(&observed, &sid);
        assert!(
            text.contains("delegate:[delegated to cheap/haiku]"),
            "the delegation succeeded on the same model: {text}"
        );
        assert!(!text.contains("failed"), "{text}");
        let events = read_log(&log_for_test);
        // The first session is the router's startup probe; the delegate is the next one.
        let opened: Vec<_> = events
            .iter()
            .filter(|e| e["event"] == "session_new")
            .collect();
        assert_eq!(opened.len(), 2, "no second delegate session: {opened:?}");
        let delegate = &opened[1]["sessionId"];
        let prompts: Vec<_> = events
            .iter()
            .filter(|e| e["event"] == "prompt" && &e["sessionId"] == delegate)
            .collect();
        assert_eq!(
            prompts.len(),
            2,
            "the same sub-session continued: {prompts:?}"
        );
        assert!(
            prompts[1]["text"]
                .as_str()
                .is_some_and(|t| t.contains("network connection was lost")),
            "{prompts:?}"
        );
        assert!(
            shared
                .headroom
                .lock()
                .unwrap()
                .model_outage("cheap", "haiku")
                .is_none()
        );
        Ok(())
    })
    .await;
}

/// A Kory Source agent network as far as a polling router sees it: the MCP
/// tools, and no receive stream (its handshake is refused), so messages arrive
/// through `receive_agent_messages`.
#[derive(Clone, Default)]
struct FakeAgentNetwork {
    calls: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    messages: Arc<Mutex<Vec<FakeAgentMessage>>>,
}

/// (id, to, body, mode, status)
type FakeAgentMessage = (String, String, String, String, String);

impl FakeAgentNetwork {
    async fn serve(&self) -> String {
        use axum::extract::State;
        async fn mcp(
            State(fake): State<FakeAgentNetwork>,
            body: String,
        ) -> axum::response::Response {
            use axum::response::IntoResponse;
            let message: serde_json::Value = serde_json::from_str(&body).unwrap();
            let id = message["id"].clone();
            let ok = |payload: serde_json::Value| {
                serde_json::json!({"content": [{"type": "text", "text": payload.to_string()}],
                    "structuredContent": payload, "isError": false})
            };
            let result = match message["method"].as_str().unwrap_or_default() {
                "initialize" => serde_json::json!({"protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {}}, "serverInfo": {"name": "fake", "version": "1"}}),
                "tools/call" => {
                    let name = message["params"]["name"].as_str().unwrap_or_default();
                    let args = message["params"]["arguments"].clone();
                    fake.calls
                        .lock()
                        .unwrap()
                        .push((name.to_string(), args.clone()));
                    let registered = fake
                        .calls
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(n, _)| n == "register_agent_session")
                        .count();
                    let mut messages = fake.messages.lock().unwrap();
                    match name {
                        "register_agent_session" => {
                            let address = match args["session_id"].as_str() {
                                Some(held) => held.to_string(),
                                None => format!("s-{registered}"),
                            };
                            ok(serde_json::json!({"session_id": address,
                                "lease": format!("lease-{registered}"), "epoch": 1}))
                        }
                        "receive_agent_messages" => ok(serde_json::json!({"items": messages
                            .iter()
                            .filter(|m| m.1 == args["session_id"] && m.4 == "queued")
                            .map(|m| serde_json::json!({"id": m.0, "to": m.1, "body": m.2,
                                "mode": m.3, "status": m.4, "sender": {"kind": "agent",
                                "sub": "agent-9", "owner": "pat@example.org",
                                "session": "s-peer"}}))
                            .collect::<Vec<_>>()})),
                        "ack_agent_message" => {
                            for m in messages.iter_mut() {
                                if m.0 == args["message_id"] && m.4 == "queued" {
                                    m.4 = args["outcome"].as_str().unwrap().to_string();
                                }
                            }
                            ok(serde_json::json!({}))
                        }
                        _ => ok(serde_json::json!({})),
                    }
                }
                _ => return axum::http::StatusCode::ACCEPTED.into_response(),
            };
            axum::Json(serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}))
                .into_response()
        }
        let app = axum::Router::new()
            .route("/mcp", axum::routing::post(mcp))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}/mcp")
    }

    fn calls(&self, tool: &str) -> Vec<serde_json::Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == tool)
            .map(|(_, args)| args.clone())
            .collect()
    }

    fn status(&self, id: &str) -> String {
        self.messages
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.0 == id)
            .map(|m| m.4.clone())
            .unwrap_or_default()
    }
}

fn checkout_with(origin: &str, mcp_url: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for args in [vec!["init", "-q"], vec!["remote", "add", "origin", origin]] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(&args)
            .status()
            .unwrap();
        assert!(status.success());
    }
    std::fs::write(
        dir.path().join(".mcp.json"),
        serde_json::json!({"mcpServers": {"source": {"type": "http", "url": mcp_url}}}).to_string(),
    )
    .unwrap();
    dir
}

/// A delegate in a participating checkout registers its own address, names
/// its parent's, and closes with the delegate.
#[tokio::test]
async fn a_delegate_registers_under_its_parent_and_closes_with_it() {
    use kory_router::delegate_mcp::{
        DelegateCloseArgs, DelegateTaskArgs, run_delegate_close, run_delegate_task,
    };
    let fake = FakeAgentNetwork::default();
    let url = fake.serve().await;
    let joined = checkout_with("git@github.com:example/app.git", &url);
    let state = temp_state_file("agent-network-delegate");
    let delegate_log = temp_log("agent-network-delegate");
    let helper =
        serde_json::to_string(&["-c", "cat >/dev/null; printf '{\"token\":\"t-1\"}'"]).unwrap();
    let yaml = format!(
        "state_file: {}\ncordon: {{enabled: false}}\nauto_upgrade: {{enabled: false}}\n\
         delegation: {{enabled: true, max_concurrent: 2}}\n\
         mcp_credential_command: {{ command: /bin/sh, args: {helper}, servers: [source] }}\n\
         agent_networks:\n  - server: source\n    repositories: [example/*]\n    \
         workstation: box-1\nagents:\n{}{}",
        state.display(),
        agent_yaml("parent", &[("opus", 4)], &[]),
        agent_yaml(
            "a",
            &[("haiku", 1)],
            &[("MOCK_LOG", delegate_log.to_str().unwrap())]
        ),
    );
    let observer = fake.clone();
    run_test_shared(yaml, async move |cx, _observed, shared| {
        init(&cx).await?;
        let sid = cx
            .send_request(NewSessionRequest::new(joined.path().to_path_buf()))
            .block_task()
            .await?
            .session_id
            .0
            .to_string();
        prompt_text(&cx, &sid, "[router: candidate=parent/opus]\nprepare").await?;
        for _ in 0..300 {
            if !observer.calls("register_agent_session").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(observer.calls("register_agent_session").len(), 1);

        let args = serde_json::from_value::<DelegateTaskArgs>(serde_json::json!({
            "task": "check the build", "keep_open": true, "hints": {"candidate": "a/haiku"}
        }))
        .unwrap();
        run_delegate_task(&shared, &sid, args).await.unwrap();
        let (delegate_id, sub_sid) = {
            let live = shared.live_delegates.lock().unwrap();
            let (id, delegate) = live.iter().next().unwrap();
            (id.clone(), delegate.sub_sid.clone())
        };
        for _ in 0..300 {
            if observer.calls("register_agent_session").len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let registered = observer.calls("register_agent_session");
        assert_eq!(
            registered.len(),
            2,
            "the delegate registers: {registered:?}"
        );
        assert_eq!(registered[1]["parent_session"], "s-1");
        assert_eq!(registered[1]["repo"], "example/app");
        assert!(registered[1].get("session_id").is_none());
        let mut joined_now = kory_router::agent_network::joined_sessions(&shared);
        joined_now.sort();
        let mut expected = vec![sid.clone(), sub_sid.clone()];
        expected.sort();
        assert_eq!(joined_now, expected);

        observer.messages.lock().unwrap().push((
            "m-d".into(),
            "s-2".into(),
            "TEXT:delegate-hello".into(),
            "queue".into(),
            "queued".into(),
        ));
        wait_for_mock_prompt(&delegate_log, "delegate-hello").await;
        for _ in 0..100 {
            if observer.status("m-d") == "accepted" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(observer.status("m-d"), "accepted");

        run_delegate_close(&shared, &sid, DelegateCloseArgs { delegate_id }).unwrap();
        for _ in 0..200 {
            if !observer.calls("close_agent_session").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let closed = observer.calls("close_agent_session");
        assert_eq!(closed.len(), 1, "only the delegate's registration closes");
        assert_eq!(closed[0]["session_id"], "s-2");
        assert_eq!(
            kory_router::agent_network::joined_sessions(&shared),
            vec![sid.clone()]
        );
        Ok(())
    })
    .await;
}

/// A session in a participating checkout registers, takes a message from
/// another workstation while idle as its own turn, acknowledges it, and ends
/// its registration with the router. A session elsewhere never joins.
#[tokio::test]
async fn an_idle_session_receives_a_message_from_another_workstation() {
    let fake = FakeAgentNetwork::default();
    let url = fake.serve().await;
    let joined = checkout_with("git@github.com:example/app.git", &url);
    let elsewhere = checkout_with("git@github.com:unrelated/app.git", &url);
    let state = temp_state_file("agent-network");
    let log = temp_log("agent-network");
    let helper =
        serde_json::to_string(&["-c", "cat >/dev/null; printf '{\"token\":\"t-1\"}'"]).unwrap();
    let yaml = format!(
        "state_file: {}\ndelegation: {{ enabled: false }}\n\
         mcp_credential_command: {{ command: /bin/sh, args: {helper}, servers: [source] }}\n\
         agent_networks:\n  - server: source\n    repositories: [example/*]\n    \
         workstation: box-1\nagents:\n{}",
        state.display(),
        agent_yaml("mock", &[("m1", 1)], &[("MOCK_LOG", log.to_str().unwrap())])
    );
    let observer = fake.clone();
    run_test_shared(yaml, async move |cx, _observed, shared| {
        init(&cx).await?;
        let open = async |dir: &std::path::Path| {
            cx.send_request(NewSessionRequest::new(dir.to_path_buf()))
                .block_task()
                .await
                .map(|r| r.session_id.0.to_string())
        };
        let sid = open(joined.path()).await?;
        let other = open(elsewhere.path()).await?;
        prompt_text(&cx, &sid, "ready").await?;
        prompt_text(&cx, &other, "ready").await?;
        for _ in 0..300 {
            if !observer.calls("receive_agent_messages").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let registered = observer.calls("register_agent_session");
        assert_eq!(registered.len(), 1, "only the participating checkout joins");
        assert_eq!(registered[0]["repo"], "example/app");
        assert_eq!(registered[0]["workstation"], "box-1");
        assert_eq!(registered[0]["client"], "kory");
        assert_eq!(
            kory_router::agent_network::joined_sessions(&shared),
            vec![sid.clone()]
        );

        observer.messages.lock().unwrap().push((
            "m-1".into(),
            "s-1".into(),
            "TEXT:remote-hello".into(),
            "queue".into(),
            "queued".into(),
        ));
        let events = wait_for_mock_prompt(&log, "remote-hello").await;
        let text = events
            .iter()
            .filter(|e| e["event"] == "prompt")
            .filter_map(|e| e["text"].as_str())
            .find(|t| t.contains("remote-hello"))
            .unwrap()
            .to_string();
        assert!(text.contains("Agent network message from pat@example.org"));
        assert!(text.contains(&format!("--session {sid} --to-agent s-peer")));
        for _ in 0..100 {
            if observer.status("m-1") == "accepted" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(observer.status("m-1"), "accepted");

        cx.send_request(CloseSessionRequest::new(sid.clone()))
            .block_task()
            .await?;
        for _ in 0..200 {
            if !observer.calls("close_agent_session").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let closed = observer.calls("close_agent_session");
        assert_eq!(closed.len(), 1, "closing the session ends its registration");
        assert_eq!(closed[0]["session_id"], "s-1");
        assert_eq!(closed[0]["lease"], "lease-1");
        Ok(())
    })
    .await;
}

/// A provider binary that offers a newer version of a catalogued family routes it in the same
/// process: the probe adds it on the predecessor's settings, it takes the automatic pool, its
/// first pin says so, and the discovery cache keeps it for the next start.
#[tokio::test]
async fn a_probe_offering_a_new_family_version_makes_it_routeable_at_once() {
    let state = temp_state_file("discovered-version");
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("data/providers/codex.yaml")
            .display(),
        agent_yaml("codex", &[("gpt-6.2-sol", 5)], &[]).replace(
            "MOCK_MODELS, value: \"gpt-6.2-sol\"",
            "MOCK_MODELS, value: \"gpt-6.2-sol,gpt-6.3-sol,gpt-6.3-sol-preview\""
        )
        .replace(
            "{ id: \"gpt-6.2-sol\", cost_rank: 5 }",
            "{ id: \"gpt-6.2-sol\", family: sol, version: 6.2, display_name: GPT-6.2 Sol, cost_rank: 5 }"
        )
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let new = CandidateId::new("codex", "gpt-6.3-sol");
        let old = CandidateId::new("codex", "gpt-6.2-sol");
        let status = |id: &CandidateId| {
            shared
                .candidates
                .lock()
                .unwrap()
                .iter()
                .find(|c| &c.id == id)
                .map(|c| (c.status.clone(), c.auto_eligible))
        };
        for _ in 0..100 {
            if status(&new).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            status(&new),
            Some((kory_router::session::CandidateStatus::Routeable, true)),
            "the offered newer version is routeable and automatic"
        );
        assert_eq!(
            status(&old).map(|(_, auto)| auto),
            Some(false),
            "its predecessor leaves the automatic pool"
        );
        assert!(
            status(&CandidateId::new("codex", "gpt-6.3-sol-preview")).is_none(),
            "a preview id is ignored"
        );
        let row = shared.scores().row(&new).cloned().expect("scored");
        assert_eq!(
            row.provisional.as_ref().map(|p| p.inherited_from.as_str()),
            Some("gpt-6.2-sol")
        );
        let cache = std::fs::read_to_string(state.parent().unwrap().join("discovered-models.json"))
            .expect("discovery cache written");
        assert!(cache.contains("gpt-6.3-sol"), "{cache}");

        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        prompt_text(&cx, &sid, "[router: candidate=codex/gpt-6.3-sol] hello").await?;
        let text = agent_text(&observed, &sid);
        assert!(text.contains("echo:gpt-6.3-sol:hello"), "got: {text}");
        assert!(
            text.contains(
                "GPT-6.3 Sol is new. The router uses GPT-6.2 Sol's settings until kory-cli learns its own."
            ),
            "got: {text}"
        );
        Ok(())
    })
    .await;
}

/// A discovered spawn-config model the provider stops offering is unregistered: its process
/// target is gone, its score row is dropped, it cannot be pinned, and its predecessor is
/// automatic again.
#[tokio::test]
async fn a_withdrawn_discovered_model_is_unregistered() {
    let state = temp_state_file("withdrawn-version");
    let yaml = format!(
        r#"state_file: {}
score_table: {}
delegation: {{ enabled: false }}
agents:
  - name: kimi
    command:
      type: stdio
      command: {}
      env:
        - {{ name: MOCK_NAME, value: kimi }}
        - {{ name: KIMI_API_KEY, value: test }}
    model_selection:
      type: spawn-config
      process_template:
        env:
          MOCK_MODELS: "${{model_id}}"
    models:
      - {{ id: kimi-k2, family: kimi, version: 2, display_name: Kimi K2, cost_rank: 2 }}
"#,
        state.display(),
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("data/providers/kimi.yaml")
            .display(),
        mock_agent_exe()
    );
    run_test_shared(yaml, async |cx, observed, shared| {
        init(&cx).await?;
        let new = CandidateId::new("kimi", "kimi-k3");
        let old = CandidateId::new("kimi", "kimi-k2");
        let candidate = |id: &CandidateId| {
            shared
                .candidates
                .lock()
                .unwrap()
                .iter()
                .find(|c| &c.id == id)
                .map(|c| (c.status.clone(), c.auto_eligible))
        };
        let target = || {
            shared
                .targets
                .lock()
                .unwrap()
                .contains_key(&kory_router::downstream::ProcessKey("kimi#kimi-k3".into()))
        };
        for _ in 0..200 {
            if matches!(
                candidate(&old),
                Some((kory_router::session::CandidateStatus::Routeable, _))
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        kory_router::model_discovery::observe(
            &shared,
            "kimi",
            &["kimi-k2".to_string(), "kimi-k3".to_string()],
        );
        assert!(target(), "the new version gets its own process target");
        assert_eq!(candidate(&old).map(|(_, auto)| auto), Some(false));
        assert!(shared.scores().row(&new).is_some());

        kory_router::model_discovery::observe(&shared, "kimi", &["kimi-k2".to_string()]);
        assert!(!target(), "the withdrawn model's process target is removed");
        assert!(
            shared.scores().row(&new).is_none(),
            "its score row is dropped"
        );
        assert!(matches!(
            candidate(&new),
            Some((kory_router::session::CandidateStatus::Invalid(_), _))
        ));
        assert_eq!(
            candidate(&old).map(|(_, auto)| auto),
            Some(true),
            "the predecessor is automatic again"
        );
        assert!(shared.runtime_config().model_config(&new).is_none());
        let cache = std::fs::read_to_string(state.parent().unwrap().join("discovered-models.json"))
            .unwrap_or_default();
        assert!(!cache.contains("kimi-k3"), "{cache}");

        let session = new_session(&cx).await?;
        let sid = session.session_id.0.to_string();
        let refused = prompt_text(&cx, &sid, "[router: candidate=kimi/kimi-k3] hello")
            .await
            .expect_err("an explicit pin to a withdrawn model is refused, not redirected");
        assert!(
            format!("{refused:?}").contains("No longer offered by its provider"),
            "{refused:?}"
        );
        let text = agent_text(&observed, &sid);
        assert!(
            !text.contains("echo:"),
            "nothing answered the refused pin: {text}"
        );
        Ok(())
    })
    .await;
}

/// Two accounts' listings and a runtime config reload, applied at the same time, keep both
/// accounts' discoveries everywhere.
#[tokio::test]
async fn concurrent_discoveries_and_a_config_reload_keep_every_model() {
    let state = temp_state_file("concurrent-discovery");
    let model = |name: &str| {
        agent_yaml(name, &[("gpt-6.2-sol", 5)], &[]).replace(
            "{ id: \"gpt-6.2-sol\", cost_rank: 5 }",
            "{ id: \"gpt-6.2-sol\", family: sol, version: 6.2, display_name: GPT-6.2 Sol, cost_rank: 5 }",
        )
    };
    let yaml = format!(
        "state_file: {}\nscore_table: {}\ndelegation: {{ enabled: false }}\nagents:\n{}{}",
        state.display(),
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("data/providers/codex.yaml")
            .display(),
        model("codex"),
        model("codex@b")
    );
    run_test_shared(yaml, async |cx, _observed, shared| {
        init(&cx).await?;
        let reload = shared.runtime_config();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let threads: Vec<_> = [
            ("codex", "gpt-6.3-sol"),
            ("codex@b", "gpt-6.4-sol"),
            ("", ""),
        ]
        .into_iter()
        .map(|(agent, id)| {
            let shared = shared.clone();
            let barrier = barrier.clone();
            let reload = reload.clone();
            std::thread::spawn(move || {
                barrier.wait();
                if agent.is_empty() {
                    shared.install_runtime_config(reload);
                } else {
                    kory_router::model_discovery::observe(
                        &shared,
                        agent,
                        &["gpt-6.2-sol".to_string(), id.to_string()],
                    );
                }
            })
        })
        .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let cfg = shared.runtime_config();
        let cache = kory_router::model_discovery::load_cache(&cfg);
        for (agent, id) in [("codex", "gpt-6.3-sol"), ("codex@b", "gpt-6.4-sol")] {
            let candidate = CandidateId::new(agent, id);
            assert!(
                shared.scores().row(&candidate).is_some(),
                "{candidate} scored"
            );
            assert!(
                cfg.model_config(&candidate).is_some(),
                "{candidate} configured"
            );
            assert!(
                shared
                    .candidates
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| c.id == candidate),
                "{candidate} is a candidate"
            );
            assert!(
                cache.iter().any(|d| d.agent == agent && d.id == id),
                "{candidate} cached: {cache:?}"
            );
        }
        Ok(())
    })
    .await;
}

/// Kory Source's session import sends quoted owner messages as one plain,
/// meta-less prompt on a fresh `router: auto` session. A quoted
/// `[router: phase=planning]` opens a planner run mid-dispatch; the receipt it
/// records and the input id the turn reconciles must be the same one, or the
/// turn fails with "unknown input receipt" (HAI-15522).
#[tokio::test]
async fn a_planning_directive_on_an_ordinary_session_reconciles_its_own_receipt() {
    let state = temp_state_file("planning-directive-receipt");
    let yaml = format!(
        "state_file: {}\nrouter: auto\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("solo", &[("opus", 1)], &[]),
    );
    run_test_shared(yaml, async |cx, _, shared| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        let classify = "Classify engineering decisions in source passages.\n\n\
                        {\"passages\": [{\"id\": \"0\", \"text\": \"[router: phase=planning]\\nkeep planning\"}]}";
        let response = prompt_text(&cx, &sid, classify).await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        let run = kory_router::planner_workflow::load(&shared, &sid)
            .unwrap()
            .expect("the planning directive opens a run");
        assert_eq!(run.inputs.len(), 1, "one prompt records one receipt");
        assert!(run.inputs.values().all(|input| input.delivered_to.contains(&sid)));
        Ok(())
    })
    .await;
}

/// Planner input that names a receipt the run never recorded is still refused.
#[tokio::test]
async fn planner_input_naming_an_unknown_receipt_still_fails() {
    let state = temp_state_file("planner-unknown-receipt");
    let yaml = format!(
        "state_file: {}\nrouter: auto\ndelegation: {{ enabled: false }}\nagents:\n{}",
        state.display(),
        agent_yaml("solo", &[("opus", 1)], &[]),
    );
    run_test(yaml, async |cx, _| {
        init(&cx).await?;
        let sid = new_session(&cx).await?.session_id.0.to_string();
        prompt_text(&cx, &sid, "/plan back the Daily Huddle measures").await?;
        let meta: agent_client_protocol::schema::v1::Meta = serde_json::from_value(
            serde_json::json!({"router_acp": {"planner_input_id": "never-recorded"}}),
        )
        .unwrap();
        let error = cx
            .send_request(
                PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::from("continue".to_string())],
                )
                .meta(meta),
            )
            .block_task()
            .await
            .unwrap_err();
        assert!(
            format!("{error:?}").contains("unknown input receipt"),
            "{error:?}"
        );
        Ok(())
    })
    .await;
}
