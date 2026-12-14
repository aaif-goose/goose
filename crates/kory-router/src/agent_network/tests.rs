//! Against a fake of Kory Source's agent network: its MCP tools over
//! streamable HTTP and its `/mcp/agent-stream` WebSocket, with the merged
//! contract's leases, epochs, redelivery and close codes.

use super::*;
use crate::mcp_oauth::tests::{serve, server, signed_in, token_endpoint, tokens};
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone)]
struct FakeSession {
    lease: String,
    epoch: u64,
    live: bool,
    meta: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone)]
struct FakeMessage {
    id: String,
    to: String,
    body: String,
    mode: String,
    status: String,
}

#[derive(Default)]
struct FakeState {
    sessions: HashMap<String, FakeSession>,
    allocations: usize,
    gateway_replies: bool,
    /// Replace the next successful registration payload after the address is issued.
    registration_payload: Option<Value>,
    messages: Vec<FakeMessage>,
    calls: Vec<(String, Value)>,
    counter: usize,
    stream_opens: usize,
    /// The Authorization header of each stream handshake.
    stream_auth: Vec<String>,
    /// Refuse every stream handshake (403): the link must poll.
    refuse_stream: bool,
    /// Drop acknowledgements on the floor, as a connection lost right
    /// after the router accepted would.
    ignore_acks: bool,
    /// Stream acknowledgements received, applied or not.
    stream_acks: usize,
    /// Close every open stream with this code (0 drops it without a frame).
    kill: Option<u16>,
    kill_generation: usize,
    /// Refuse the next registrations with these texts, in order.
    register_refusals: Vec<String>,
}

#[derive(Clone, Default)]
struct Fake {
    state: Arc<Mutex<FakeState>>,
}

impl Fake {
    fn calls(&self, tool: &str) -> Vec<Value> {
        self.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(name, _)| name == tool)
            .map(|(_, args)| args.clone())
            .collect()
    }

    fn push(&self, to: &str, body: &str, mode: &str) -> String {
        let mut state = self.state.lock().unwrap();
        state.counter += 1;
        let id = format!("m-{}", state.counter);
        state.messages.push(FakeMessage {
            id: id.clone(),
            to: to.into(),
            body: body.into(),
            mode: mode.into(),
            status: "queued".into(),
        });
        id
    }

    fn status(&self, id: &str) -> String {
        let state = self.state.lock().unwrap();
        state
            .messages
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.status.clone())
            .unwrap_or_default()
    }

    fn session(&self, address: &str) -> Option<FakeSession> {
        self.state.lock().unwrap().sessions.get(address).cloned()
    }

    fn kill_streams(&self, code: u16) {
        let mut state = self.state.lock().unwrap();
        state.kill = Some(code);
        state.kill_generation += 1;
    }

    fn opens(&self) -> usize {
        self.state.lock().unwrap().stream_opens
    }
}

fn public(message: &FakeMessage) -> Value {
    json!({"id": message.id, "client_message_id": message.id, "to": message.to,
        "mode": message.mode, "body": message.body, "status": message.status,
        "status_reason": "",
        "sender": {"kind": "agent", "sub": "agent-7", "owner": "pat@example.org",
            "model": "model-x", "session": "s-sender", "client": "kory"}})
}

fn tool_error(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": true})
}

fn tool_ok(payload: Value) -> Value {
    json!({"content": [{"type": "text", "text": payload.to_string()}],
        "structuredContent": payload, "isError": false})
}

/// The address a session tool names, when the lease is current and live.
fn bound(state: &FakeState, args: &Value) -> Result<String, Value> {
    let address = args["session_id"].as_str().unwrap_or_default();
    let Some(session) = state.sessions.get(address) else {
        return Err(tool_error("not found"));
    };
    if args["lease"].as_str() != Some(session.lease.as_str()) {
        return Err(tool_error(
            "this session was replaced by a newer registration",
        ));
    }
    if !session.live {
        return Err(tool_error(
            "this session ended; register the same address again",
        ));
    }
    Ok(address.to_string())
}

fn call(state: &mut FakeState, name: &str, args: &Value) -> Value {
    state.calls.push((name.to_string(), args.clone()));
    let meta = |args: &Value| {
        let mut meta = serde_json::Map::new();
        for key in [
            "task",
            "repo",
            "workstation",
            "ticket",
            "pr",
            "client",
            "parent_session",
        ] {
            if let Some(v) = args.get(key) {
                meta.insert(key.into(), v.clone());
            }
        }
        meta
    };
    match name {
        "register_agent_session" => {
            if !state.register_refusals.is_empty() {
                return tool_error(&state.register_refusals.remove(0));
            }
            for (key, value) in meta(args) {
                if value.as_str().is_some_and(|v| v.chars().count() > 300) {
                    return tool_error(&format!("{key} is longer than 300 characters"));
                }
            }
            state.counter += 1;
            let lease = format!("lease-{}", state.counter);
            let address = match args["session_id"].as_str() {
                Some(a) if !a.is_empty() => a.to_string(),
                _ => {
                    state.allocations += 1;
                    format!("s-{}", state.counter)
                }
            };
            let epoch = state.sessions.get(&address).map_or(1, |s| s.epoch + 1);
            state.sessions.insert(
                address.clone(),
                FakeSession {
                    lease: lease.clone(),
                    epoch,
                    live: true,
                    meta: meta(args),
                },
            );
            tool_ok(state.registration_payload.take().unwrap_or_else(|| {
                json!({"session_id": address, "lease": lease, "epoch": epoch,
                "expires_at": 0, "renew_within_seconds": 30, "session_ttl_seconds": 90})
            }))
        }
        "renew_agent_session" => match bound(state, args) {
            Ok(address) => {
                let session = state.sessions.get_mut(&address).unwrap();
                session.meta.extend(meta(args));
                tool_ok(json!({"ok": true}))
            }
            Err(e) => e,
        },
        "close_agent_session" => match bound(state, args) {
            Ok(address) => {
                state.sessions.get_mut(&address).unwrap().live = false;
                tool_ok(json!({"ok": true}))
            }
            Err(e) => e,
        },
        "receive_agent_messages" => match bound(state, args) {
            Ok(address) => {
                let items: Vec<Value> = state
                    .messages
                    .iter()
                    .filter(|m| m.to == address && m.status == "queued")
                    .map(public)
                    .collect();
                tool_ok(json!({"session_id": address, "items": items, "queued": items.len()}))
            }
            Err(e) => e,
        },
        "ack_agent_message" => match bound(state, args) {
            Ok(_) => {
                let id = args["message_id"].as_str().unwrap_or_default();
                let outcome = args["outcome"].as_str().unwrap_or("accepted").to_string();
                let message = state.messages.iter_mut().find(|m| m.id == id).unwrap();
                if message.status == "queued" {
                    message.status = outcome;
                }
                tool_ok(public(message))
            }
            Err(e) => e,
        },
        "send_agent_message" => {
            state.counter += 1;
            let message = FakeMessage {
                id: format!("m-{}", state.counter),
                to: args["to"].as_str().unwrap_or_default().into(),
                body: args["body"].as_str().unwrap_or_default().into(),
                mode: args["mode"].as_str().unwrap_or("queue").into(),
                status: "queued".into(),
            };
            let reply = public(&message);
            state.messages.push(message);
            tool_ok(reply)
        }
        "get_agent_message_status" => {
            let ids: Vec<&str> = args["message_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let items: Vec<Value> = state
                .messages
                .iter()
                .filter(|m| ids.contains(&m.id.as_str()))
                .map(public)
                .collect();
            tool_ok(json!({"items": items}))
        }
        _ => tool_error("unknown tool"),
    }
}

async fn mcp(State(fake): State<Fake>, body: String) -> Response {
    let message: Value = serde_json::from_str(&body).unwrap();
    let id = message["id"].clone();
    match message["method"].as_str().unwrap_or_default() {
        "initialize" => axum::Json(json!({"jsonrpc": "2.0", "id": id, "result": {
            "protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake-source", "version": "1"}}}))
        .into_response(),
        "tools/call" => {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            let mut state = fake.state.lock().unwrap();
            let mut result = call(&mut state, name, &message["params"]["arguments"]);
            if state.gateway_replies && result["isError"] == false {
                // FastMCP 3.4.10 serializes the gateway's string-returning tools this way.
                result["_meta"] = json!({"fastmcp": {"wrap_result": true}});
                result["structuredContent"] = json!({"result": result["content"][0]["text"]});
            }
            axum::Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
        }
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

async fn stream(
    State(fake): State<Fake>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    let address = header("x-kory-agent-session");
    let lease = header("x-kory-agent-lease");
    {
        let mut state = fake.state.lock().unwrap();
        if state.refuse_stream || !header("authorization").starts_with("Bearer ") {
            return StatusCode::FORBIDDEN.into_response();
        }
        state.stream_opens += 1;
        state.stream_auth.push(header("authorization"));
    }
    upgrade.on_upgrade(move |socket| serve_stream(fake, socket, address, lease))
}

async fn serve_stream(fake: Fake, mut socket: WebSocket, address: String, lease: String) {
    let generation = fake.state.lock().unwrap().kill_generation;
    let _ = socket
        .send(WsMessage::Text(
            json!({"type": "ready", "session_id": address})
                .to_string()
                .into(),
        ))
        .await;
    let mut sent: HashSet<String> = HashSet::new();
    loop {
        let (close, outgoing) = {
            let state = fake.state.lock().unwrap();
            let close = match state.sessions.get(&address) {
                Some(s) if s.lease != lease => Some(4409),
                Some(s) if !s.live => Some(4410),
                None => Some(4410),
                _ if state.kill_generation != generation => state.kill,
                _ => None,
            };
            let outgoing: Vec<Value> = state
                .messages
                .iter()
                .filter(|m| m.to == address && m.status == "queued" && !sent.contains(&m.id))
                .map(public)
                .collect();
            (close, outgoing)
        };
        if let Some(code) = close {
            if code != 0 {
                let _ = socket
                    .send(WsMessage::Close(Some(CloseFrame {
                        code,
                        reason: "closed".into(),
                    })))
                    .await;
            }
            return;
        }
        for message in outgoing {
            sent.insert(message["id"].as_str().unwrap().to_string());
            let frame = json!({"type": "message", "message": message});
            if socket
                .send(WsMessage::Text(frame.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
        }
        match tokio::time::timeout(Duration::from_millis(20), socket.recv()).await {
            Ok(Some(Ok(WsMessage::Text(text)))) => {
                let frame: Value = serde_json::from_str(text.as_str()).unwrap();
                if frame["type"] == "ack" {
                    let mut state = fake.state.lock().unwrap();
                    state.stream_acks += 1;
                    if !state.ignore_acks {
                        let id = frame["message_id"].as_str().unwrap_or_default();
                        if let Some(m) = state.messages.iter_mut().find(|m| m.id == id)
                            && m.status == "queued"
                        {
                            m.status = frame["outcome"].as_str().unwrap_or("accepted").into();
                        }
                    }
                }
            }
            Ok(Some(Ok(_))) | Err(_) => {}
            Ok(Some(Err(_)) | None) => return,
        }
    }
}

/// A fake Source and the router-side `Source` signed in to it.
async fn fake_source(root: &Path, name: &str) -> (Fake, Arc<Source>) {
    let fake = Fake::default();
    let app = Router::new()
        .route("/mcp", post(mcp))
        .route("/mcp/agent-stream", get(stream))
        .with_state(fake.clone());
    let base = serve(app).await;
    let remote = server(name, &format!("{base}/mcp"));
    let (token_url, _) = token_endpoint((
        200,
        json!({"access_token": "bearer-2", "refresh_token": "refresh-2", "expires_in": 3600}),
    ))
    .await;
    signed_in(root, &remote, &token_url, &tokens("bearer-1", 3_600_000));
    let broker = Broker::new(root.to_path_buf(), None, None);
    let network = AgentNetworkConfig {
        server: name.into(),
        repositories: vec!["example/*".into()],
        stream_url: None,
        stream_token_tool: None,
        pr_command: Vec::new(),
        workstation: None,
    };
    (fake, Arc::new(Source::new(broker, remote, &network)))
}

/// A router session in a real state store: messages go through the same
/// `send-input` queue a live session's wake loop delivers.
struct TestInbox {
    store: Arc<Mutex<StateStore>>,
    sid: String,
    meta: Arc<Mutex<Option<Metadata>>>,
    accepted: Arc<AtomicUsize>,
}

impl Inbox for TestInbox {
    async fn metadata(&self) -> Option<Metadata> {
        self.meta.lock().unwrap().clone()
    }

    fn accept(&self, message: &Value) -> Result<(), Refusal> {
        self.accepted.fetch_add(1, Ordering::SeqCst);
        queue_message(&self.store.lock().unwrap(), &self.sid, message)
    }
}

struct Session {
    dir: tempfile::TempDir,
    store: Arc<Mutex<StateStore>>,
    sid: String,
    meta: Arc<Mutex<Option<Metadata>>>,
    accepted: Arc<AtomicUsize>,
}

impl Session {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("checkout");
        std::fs::create_dir_all(&cwd).unwrap();
        let store = StateStore::load(&dir.path().join("state.db"), Default::default());
        let sid = store.new_session_id(&cwd).unwrap();
        store.upsert(
            sid.clone(),
            crate::state::PersistedSession {
                cwd,
                ..Default::default()
            },
        );
        Self {
            dir,
            store: Arc::new(Mutex::new(store)),
            sid,
            meta: Arc::new(Mutex::new(Some(Metadata {
                task: "first task".into(),
                repo: "example/app".into(),
                workstation: "box-1".into(),
                ticket: "EX-1".into(),
                pr: "12".into(),
                client: CLIENT.into(),
                ..Default::default()
            }))),
            accepted: Arc::default(),
        }
    }

    fn book(&self, source: &Source) -> AddressBook {
        AddressBook::new(&self.dir.path().join("state.db"), &source.key())
    }

    fn start(&self, source: &Arc<Source>) -> (watch::Sender<bool>, tokio::task::JoinHandle<()>) {
        let inbox = TestInbox {
            store: self.store.clone(),
            sid: self.sid.clone(),
            meta: self.meta.clone(),
            accepted: self.accepted.clone(),
        };
        self.start_with(source, inbox)
    }

    fn start_with(
        &self,
        source: &Arc<Source>,
        inbox: impl Inbox,
    ) -> (watch::Sender<bool>, tokio::task::JoinHandle<()>) {
        let link = Link::new(source.clone(), self.book(source), self.sid.clone(), inbox)
            .with_timing(fast());
        let (stop, stopped) = watch::channel(false);
        (stop, tokio::spawn(link.run(stopped)))
    }

    /// The `send-input` documents queued for this session.
    fn inputs(&self) -> Vec<(String, Value)> {
        self.store
            .lock()
            .unwrap()
            .session_inputs(&self.sid)
            .unwrap()
            .into_iter()
            .map(|(id, _, value)| (id, value))
            .collect()
    }
}

fn fast() -> Timing {
    Timing {
        tick: Duration::from_millis(20),
        metadata_every: Duration::from_millis(50),
        renew_every: Duration::from_millis(200),
        poll_every: Duration::from_millis(50),
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(200),
        refused_retry: Duration::from_secs(30),
        silence: Duration::from_secs(30),
        close: Duration::from_secs(2),
    }
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn tool_payload_reads_native_and_gateway_results() {
    let payload = json!({"session_id": "s-1", "lease": "lease-1"});
    let content = json!([{"type": "text", "text": payload.to_string()}]);
    assert_eq!(
        tool_payload(&json!({"structuredContent": payload, "content": []})),
        Some(payload.clone())
    );
    assert_eq!(
        tool_payload(&json!({"structuredContent": {"result": payload.to_string()}, "content": []})),
        Some(payload.clone())
    );
    assert_eq!(
        tool_payload(&json!({"structuredContent": {"result": "invalid JSON"}, "content": content})),
        Some(payload.clone())
    );
    assert_eq!(tool_payload(&json!({"content": content})), Some(payload));
}

#[tokio::test]
async fn gateway_registration_persists_one_address_for_renewal_and_reconnection() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    fake.state.lock().unwrap().gateway_replies = true;
    let session = Session::new();
    let book = session.book(&source);
    let (stop, link) = session.start(&source);

    until("first gateway stream or duplicate allocation", || {
        let state = fake.state.lock().unwrap();
        state.stream_opens == 1 || state.allocations > 1
    })
    .await;
    assert_eq!(fake.state.lock().unwrap().allocations, 1);
    let address = book.live(&session.sid).unwrap();
    let before = fake.push(&address, "before reconnect", "queue");
    until("first delivery", || fake.status(&before) == "accepted").await;
    session.meta.lock().unwrap().as_mut().unwrap().task = "renamed task".into();
    until("metadata renewal", || {
        fake.session(&address).unwrap().meta["task"] == "renamed task"
    })
    .await;
    assert_eq!(fake.calls("renew_agent_session")[0]["session_id"], address);

    fake.kill_streams(0);
    until("gateway stream reconnect", || fake.opens() >= 2).await;
    let after = fake.push(&address, "after reconnect", "queue");
    until("delivery after reconnect", || {
        fake.status(&after) == "accepted"
    })
    .await;
    assert_eq!(fake.calls("register_agent_session").len(), 1);
    stop.send(true).unwrap();
    link.await.unwrap();

    assert!(book.live(&session.sid).is_none());
    assert_eq!(
        std::fs::read_to_string(book.file(&session.sid)).unwrap(),
        address
    );
    let (stop, link) = session.start(&source);
    until("restart with saved address", || {
        fake.session(&address).unwrap().epoch == 2
    })
    .await;
    let restarted = fake.push(&address, "after restart", "queue");
    until("delivery after restart", || {
        fake.status(&restarted) == "accepted"
    })
    .await;
    assert_eq!(session.inputs().len(), 3);
    assert_eq!(
        fake.calls("register_agent_session")[1]["session_id"],
        address
    );
    assert_eq!(fake.state.lock().unwrap().allocations, 1);
    stop.send(true).unwrap();
    link.await.unwrap();
}

#[tokio::test]
async fn a_successful_registration_without_an_address_does_not_allocate_again() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    {
        let mut state = fake.state.lock().unwrap();
        state.gateway_replies = true;
        state.registration_payload = Some(json!({"lease": "lease-1"}));
    }
    let session = Session::new();
    let (_stop, link) = session.start(&source);

    tokio::time::timeout(Duration::from_secs(2), link)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fake.calls("register_agent_session").len(), 1);
    assert_eq!(fake.state.lock().unwrap().allocations, 1);
    assert!(session.book(&source).get(&session.sid).is_none());
}

#[tokio::test]
async fn a_successful_registration_without_a_lease_reuses_the_returned_address() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    {
        let mut state = fake.state.lock().unwrap();
        state.gateway_replies = true;
        state.registration_payload = Some(json!({"session_id": "s-1"}));
    }
    let session = Session::new();
    let (stop, link) = session.start(&source);

    until("stream after retrying with the address", || {
        fake.opens() == 1
    })
    .await;
    assert_eq!(fake.calls("register_agent_session")[1]["session_id"], "s-1");
    assert_eq!(fake.state.lock().unwrap().allocations, 1);
    assert_eq!(
        session.book(&source).live(&session.sid).as_deref(),
        Some("s-1")
    );
    stop.send(true).unwrap();
    link.await.unwrap();
}

#[tokio::test]
async fn a_session_registers_its_metadata_renews_changes_and_closes_on_stop() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    let (stop, task) = session.start(&source);

    until("registration", || {
        !fake.calls("register_agent_session").is_empty()
    })
    .await;
    let register = &fake.calls("register_agent_session")[0];
    assert_eq!(register["task"], "first task");
    assert_eq!(register["repo"], "example/app");
    assert_eq!(register["workstation"], "box-1");
    assert_eq!(register["ticket"], "EX-1");
    assert_eq!(register["pr"], "12");
    assert_eq!(register["client"], CLIENT);
    assert!(
        register.get("owner").is_none(),
        "the owner comes from the token"
    );
    assert!(
        register.get("session_id").is_none(),
        "Source issues a new address"
    );
    let address = session.book(&source).get(&session.sid).unwrap();
    assert!(fake.session(&address).unwrap().live);

    session.meta.lock().unwrap().as_mut().unwrap().task = "second task".into();
    until("metadata renewal", || {
        fake.calls("renew_agent_session")
            .iter()
            .any(|a| a["task"] == "second task")
    })
    .await;
    assert_eq!(fake.session(&address).unwrap().meta["task"], "second task");

    stop.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(fake.calls("close_agent_session").len(), 1);
    assert!(!fake.session(&address).unwrap().live);
}

#[tokio::test]
async fn a_closed_session_ends_its_registration() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    let (_stop, task) = session.start(&source);
    until("registration", || {
        !fake.calls("register_agent_session").is_empty()
    })
    .await;
    *session.meta.lock().unwrap() = None;
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
    let address = session.book(&source).get(&session.sid).unwrap();
    assert!(!fake.session(&address).unwrap().live);
}

#[tokio::test]
async fn an_idle_session_receives_over_the_stream_and_acks_once_queued() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    let (stop, task) = session.start(&source);
    until("stream", || fake.opens() == 1).await;
    let address = session.book(&source).get(&session.sid).unwrap();

    let id = fake.push(&address, "please rebase onto main", "queue");
    until("acknowledgement", || fake.status(&id) == "accepted").await;
    let inputs = session.inputs();
    assert_eq!(inputs.len(), 1);
    let (input_id, input) = &inputs[0];
    assert_eq!(input_id, &format!("{INPUT_PREFIX}{id}"));
    let text = input["text"].as_str().unwrap();
    assert!(text.starts_with("Agent network message from pat@example.org (session s-sender"));
    assert!(text.ends_with("\n\nplease rebase onto main"));
    assert_eq!(input["sender"], "pat at example.org");
    assert_eq!(input["origin"], "agent");
    assert!(input.get("interrupt").is_none());
    assert!(
        fake.calls("receive_agent_messages").is_empty(),
        "the stream delivered it"
    );

    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn a_dropped_stream_reconnects_and_a_redelivered_interrupt_applies_once() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    let (stop, task) = session.start(&source);
    until("stream", || fake.opens() == 1).await;
    let address = session.book(&source).get(&session.sid).unwrap();

    // The router takes the interrupt, but its acknowledgement never lands.
    fake.state.lock().unwrap().ignore_acks = true;
    let id = fake.push(&address, "stop and re-run the tests", "interrupt");
    until("the lost acknowledgement", || {
        fake.state.lock().unwrap().stream_acks == 1
    })
    .await;
    assert_eq!(fake.status(&id), "queued");
    fake.state.lock().unwrap().ignore_acks = false;
    fake.kill_streams(0);

    until("reconnect and acknowledgement", || {
        fake.opens() >= 2 && fake.status(&id) == "accepted"
    })
    .await;
    assert!(
        session.accepted.load(Ordering::SeqCst) >= 2,
        "Source delivered it again"
    );
    let inputs = session.inputs();
    assert_eq!(inputs.len(), 1, "the redelivered interrupt is applied once");
    assert_eq!(inputs[0].1["interrupt"], true);
    assert_eq!(
        fake.calls("register_agent_session").len(),
        1,
        "a dropped connection keeps its lease"
    );

    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn an_expired_token_reconnects_on_the_same_lease() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    let (stop, task) = session.start(&source);
    until("stream", || fake.opens() == 1).await;
    fake.kill_streams(4401);
    until("reconnect", || fake.opens() >= 2).await;
    assert_eq!(fake.calls("register_agent_session").len(), 1);
    let auth = fake.state.lock().unwrap().stream_auth.clone();
    assert_eq!(auth[0], "Bearer bearer-1");
    assert_eq!(
        auth[1], "Bearer bearer-2",
        "the expired token was refreshed"
    );
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn an_ended_session_registers_the_same_address_again() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    let (stop, task) = session.start(&source);
    until("stream", || fake.opens() == 1).await;
    let address = session.book(&source).get(&session.sid).unwrap();

    fake.state
        .lock()
        .unwrap()
        .sessions
        .get_mut(&address)
        .unwrap()
        .live = false;
    until("re-registration", || {
        fake.calls("register_agent_session").len() == 2
    })
    .await;
    assert_eq!(
        fake.calls("register_agent_session")[1]["session_id"],
        address
    );
    until("stream again", || fake.opens() >= 2).await;
    let id = fake.push(&address, "still there?", "queue");
    until("acknowledgement", || fake.status(&id) == "accepted").await;
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn a_restarted_session_keeps_its_address_and_fences_the_old_lease() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    let (_old_stop, old) = session.start(&source);
    until("stream", || fake.opens() == 1).await;
    let address = session.book(&source).get(&session.sid).unwrap();
    let old_lease = fake.session(&address).unwrap().lease;

    // The router restarts and loads the same session while the old link is
    // still connected (a crashed process whose socket lingers).
    let (stop, restarted) = session.start(&source);
    until("re-registration", || {
        fake.calls("register_agent_session").len() == 2
    })
    .await;
    assert_eq!(
        fake.calls("register_agent_session")[1]["session_id"],
        address
    );
    let current = fake.session(&address).unwrap();
    assert_eq!(current.epoch, 2);
    assert_ne!(current.lease, old_lease);

    // The old stream is closed 4409 and its link stops for good.
    tokio::time::timeout(Duration::from_secs(10), old)
        .await
        .expect("the replaced link stops")
        .unwrap();
    let stale = call(
        &mut fake.state.lock().unwrap(),
        "renew_agent_session",
        &json!({"session_id": address, "lease": old_lease}),
    );
    assert_eq!(classify(&tool_text(&stale)), SourceError::Replaced);

    let id = fake.push(&address, "after the restart", "interrupt");
    until("acknowledgement", || fake.status(&id) == "accepted").await;
    assert_eq!(session.inputs().len(), 1);
    assert!(!restarted.is_finished());
    stop.send(true).unwrap();
    restarted.await.unwrap();
    assert!(!fake.session(&address).unwrap().live);
}

/// A session whose pull request comes from `pr_command` on an unchanged branch.
struct PrInbox {
    meta: Metadata,
    cwd: PathBuf,
    pr: PrLookup,
}

impl Inbox for PrInbox {
    async fn metadata(&self) -> Option<Metadata> {
        let pr = self.pr.number(Some("feature"), &self.cwd).await;
        Some(Metadata {
            pr,
            ..self.meta.clone()
        })
    }

    fn accept(&self, _: &Value) -> Result<(), Refusal> {
        Ok(())
    }
}

#[tokio::test]
async fn a_pull_request_opened_after_the_branch_reaches_the_registration() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    let cwd = session.dir.path().join("checkout");
    let mut meta = session.meta.lock().unwrap().clone().unwrap();
    meta.pr = String::new();
    let command = ["/bin/sh", "-c", "cat pr.txt 2>/dev/null || true"];
    let inbox = PrInbox {
        meta,
        cwd: cwd.clone(),
        pr: PrLookup::new(
            command.iter().map(|a| a.to_string()).collect(),
            Duration::from_millis(100),
        ),
    };
    let (stop, task) = session.start_with(&source, inbox);
    until("registration", || {
        !fake.calls("register_agent_session").is_empty()
    })
    .await;
    assert_eq!(fake.calls("register_agent_session")[0]["pr"], "");

    std::fs::write(cwd.join("pr.txt"), "#42\n").unwrap();
    until("renewal with the pull request", || {
        fake.calls("renew_agent_session")
            .iter()
            .any(|a| a["pr"] == "42")
    })
    .await;
    let address = session.book(&source).get(&session.sid).unwrap();
    assert_eq!(fake.session(&address).unwrap().meta["pr"], "42");
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn a_long_title_is_cut_to_what_source_accepts() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    session.meta.lock().unwrap().as_mut().unwrap().task = "é".repeat(400);
    let (stop, task) = session.start(&source);
    until("registration", || {
        session.book(&source).get(&session.sid).is_some()
    })
    .await;
    let register = &fake.calls("register_agent_session")[0];
    assert_eq!(register["task"].as_str().unwrap(), "é".repeat(300));
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn only_a_refusal_of_the_address_itself_forgets_it() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    session.book(&source).put(&session.sid, "s-kept");
    fake.state.lock().unwrap().register_refusals = vec![
        "this caller holds too many session addresses; register an address it already holds".into(),
    ];
    let (stop, task) = session.start(&source);
    until("registration after the refusal", || {
        fake.calls("register_agent_session").len() == 2
    })
    .await;
    let calls = fake.calls("register_agent_session");
    assert_eq!(calls[0]["session_id"], "s-kept");
    assert_eq!(calls[1]["session_id"], "s-kept", "the address is kept");
    assert!(fake.session("s-kept").unwrap().live);
    stop.send(true).unwrap();
    task.await.unwrap();

    let session = Session::new();
    session.book(&source).put(&session.sid, "s-taken");
    fake.state.lock().unwrap().register_refusals =
        vec!["that session address is held by another caller".into()];
    let (stop, task) = session.start(&source);
    until("a new address", || {
        session
            .book(&source)
            .get(&session.sid)
            .is_some_and(|a| a != "s-taken")
    })
    .await;
    let calls = fake.calls("register_agent_session");
    assert_eq!(calls[2]["session_id"], "s-taken");
    assert!(
        calls[3].get("session_id").is_none(),
        "Source issues another"
    );
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[test]
fn address_refusals_follow_the_contract_wording() {
    assert!(refuses_address(
        "that session address is held by another caller"
    ));
    assert!(refuses_address(
        "addresses starting with 'agent-' are issued by the server; omit session_id for a new one"
    ));
    assert!(refuses_address(
        "session_id must be 1-200 characters of letters, digits, '.', '_', ':' or '-'"
    ));
    assert!(!refuses_address("task is longer than 300 characters"));
    assert!(!refuses_address(
        "this caller holds too many session addresses; register an address it already holds"
    ));
}

#[tokio::test]
async fn a_refused_stream_falls_back_to_polling() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    fake.state.lock().unwrap().refuse_stream = true;
    let session = Session::new();
    let (stop, task) = session.start(&source);
    until("registration", || {
        !fake.calls("register_agent_session").is_empty()
    })
    .await;
    let address = session.book(&source).get(&session.sid).unwrap();
    let id = fake.push(&address, "polled", "queue");
    until("acknowledgement", || fake.status(&id) == "accepted").await;
    assert_eq!(fake.calls("ack_agent_message").len(), 1);
    until("heartbeat renewal", || {
        !fake.calls("renew_agent_session").is_empty()
    })
    .await;
    assert_eq!(fake.opens(), 0);
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn an_unreachable_source_leaves_the_session_alone() {
    let root = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://{}/mcp", listener.local_addr().unwrap());
    drop(listener);
    let remote = server("source", &dead);
    signed_in(
        root.path(),
        &remote,
        "http://127.0.0.1:1/token",
        &tokens("bearer-1", 3_600_000),
    );
    let network = AgentNetworkConfig {
        server: "source".into(),
        repositories: vec!["example/*".into()],
        stream_url: None,
        stream_token_tool: None,
        pr_command: Vec::new(),
        workstation: None,
    };
    let source = Arc::new(Source::new(
        Broker::new(root.path().into(), None, None),
        remote,
        &network,
    ));
    let session = Session::new();
    let (stop, task) = session.start(&source);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!task.is_finished(), "the link keeps retrying");
    assert!(session.book(&source).get(&session.sid).is_none());
    assert!(session.inputs().is_empty());
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("stop is prompt")
        .unwrap();
}

#[tokio::test]
async fn two_sources_stay_isolated() {
    let root = tempfile::tempdir().unwrap();
    let (first, first_source) = fake_source(root.path(), "source").await;
    let (second, second_source) = fake_source(root.path(), "source").await;
    assert_ne!(first_source.key(), second_source.key());

    // One router session per instance: each registers, streams and receives
    // only through its own.
    let a = Session::new();
    let b = Session::new();
    let (stop_a, task_a) = a.start(&first_source);
    let (stop_b, task_b) = b.start(&second_source);
    until("streams", || first.opens() == 1 && second.opens() == 1).await;
    let address_a = a.book(&first_source).get(&a.sid).unwrap();
    let address_b = b.book(&second_source).get(&b.sid).unwrap();
    assert!(b.book(&first_source).get(&b.sid).is_none());
    assert!(a.book(&second_source).get(&a.sid).is_none());
    assert_eq!(first.calls("register_agent_session").len(), 1);
    assert_eq!(second.calls("register_agent_session").len(), 1);

    let to_a = first.push(&address_a, "for a", "queue");
    until("a's acknowledgement", || first.status(&to_a) == "accepted").await;
    let to_b = second.push(&address_b, "for b", "queue");
    until("b's acknowledgement", || second.status(&to_b) == "accepted").await;
    assert_eq!(a.inputs().len(), 1);
    assert_eq!(b.inputs().len(), 1);
    assert!(a.inputs()[0].1["text"].as_str().unwrap().ends_with("for a"));
    assert!(b.inputs()[0].1["text"].as_str().unwrap().ends_with("for b"));

    // A send from a's network reaches only a's Source.
    let sent = send_via(
        &first_source,
        Some(&address_a),
        "s-elsewhere",
        "x-1",
        "hi",
        false,
    )
    .await
    .unwrap();
    assert_eq!(first.calls("send_agent_message").len(), 1);
    assert!(second.calls("send_agent_message").is_empty());
    assert_eq!(sent["status"], "queued");

    stop_a.send(true).unwrap();
    stop_b.send(true).unwrap();
    task_a.await.unwrap();
    task_b.await.unwrap();
}

#[tokio::test]
async fn a_remote_send_names_its_session_and_reports_delivery_status() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let sent = send_via(
        &source,
        Some("s-me"),
        "s-peer",
        "ask-1",
        "can you review?",
        true,
    )
    .await
    .unwrap();
    let args = &fake.calls("send_agent_message")[0];
    assert_eq!(args["to"], "s-peer");
    assert_eq!(args["from_session"], "s-me");
    assert_eq!(args["mode"], "interrupt");
    assert_eq!(args["message_id"], "ask-1");
    assert_eq!(sent["remote"], true);
    assert_eq!(sent["status"], "queued");
    let message_id = sent["message_id"].as_str().unwrap();

    let status = status_via(&source, "s-peer", message_id).await.unwrap();
    assert_eq!(status["status"], "queued");
    fake.state
        .lock()
        .unwrap()
        .messages
        .iter_mut()
        .for_each(|m| m.status = "accepted".into());
    let status = status_via(&source, "s-peer", message_id).await.unwrap();
    assert_eq!(status["status"], "accepted");
    assert!(status_via(&source, "s-peer", "m-unknown").await.is_err());
}

#[test]
fn a_rejected_message_is_one_the_session_can_never_take() {
    let session = Session::new();
    let store = session.store.lock().unwrap();
    let missing_body = json!({"id": "m-1", "mode": "queue", "sender": {}});
    assert!(matches!(
        queue_message(&store, &session.sid, &missing_body),
        Err(Refusal::Rejected(_))
    ));
    let bad_id = json!({"id": "m 1/../x", "body": "hi", "sender": {}});
    assert!(matches!(
        queue_message(&store, &session.sid, &bad_id),
        Err(Refusal::Rejected(_))
    ));
    let unknown = json!({"id": "m-2", "body": "hi", "sender": {}});
    assert!(matches!(
        queue_message(&store, "rtr-missing", &unknown),
        Err(Refusal::Later(_))
    ));
}

fn git_checkout(origin: &str, mcp: Option<Value>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    run(&["init", "-q"]);
    run(&["remote", "add", "origin", origin]);
    if let Some(mcp) = mcp {
        std::fs::write(dir.path().join(".mcp.json"), mcp.to_string()).unwrap();
    }
    dir
}

fn network(server: &str, repositories: &[&str]) -> AgentNetworkConfig {
    AgentNetworkConfig {
        server: server.into(),
        repositories: repositories.iter().map(|r| r.to_string()).collect(),
        stream_url: None,
        stream_token_tool: None,
        pr_command: Vec::new(),
        workstation: None,
    }
}

#[test]
fn a_checkout_joins_only_a_configured_network_its_project_names() {
    let mcp = |url: &str| json!({"mcpServers": {"source": {"type": "http", "url": url}}});
    let first = git_checkout(
        "git@github.com:first-org/app.git",
        Some(mcp("https://source.first.example/mcp")),
    );
    let second = git_checkout(
        "https://github.com/second-org/tool",
        Some(mcp("https://source.second.example/mcp")),
    );
    let networks = [
        network("source", &["first-org/*"]),
        network("source", &["second-org/tool"]),
    ];
    let (net, server, repo) = resolve(&networks, first.path()).unwrap();
    assert_eq!(repo, "first-org/app");
    assert_eq!(net.repositories, ["first-org/*"]);
    assert_eq!(server.url, "https://source.first.example/mcp");
    let (net, server, _) = resolve(&networks, second.path()).unwrap();
    assert_eq!(net.repositories, ["second-org/tool"]);
    assert_eq!(server.url, "https://source.second.example/mcp");

    // Not configured, not a participating repository, no such server, no
    // origin: the session runs without a network.
    assert!(resolve(&[], first.path()).is_none());
    assert!(resolve(&[network("source", &["other/*"])], first.path()).is_none());
    assert!(resolve(&[network("absent", &["first-org/*"])], first.path()).is_none());
    let bare = tempfile::tempdir().unwrap();
    assert!(resolve(&networks, bare.path()).is_none());
    let no_mcp = git_checkout("git@github.com:first-org/app.git", None);
    assert!(resolve(&networks, no_mcp.path()).is_none());
}

#[test]
fn repository_slugs_and_globs() {
    for (remote, slug) in [
        ("git@github.com:owner/name.git", "owner/name"),
        ("https://github.com/owner/name", "owner/name"),
        ("https://github.com/owner/name.git/", "owner/name"),
        ("ssh://git@host:22/owner/name.git", "owner/name"),
        ("https://gitlab.example/group/sub/name", "sub/name"),
    ] {
        assert_eq!(repo_slug(remote).as_deref(), Some(slug), "{remote}");
    }
    assert_eq!(repo_slug("name"), None);
    assert!(glob_match("owner/*", "Owner/Name"));
    assert!(glob_match("*/name", "owner/name"));
    assert!(glob_match("ow*r/n*e", "owner/name"));
    assert!(glob_match("owner/name", "OWNER/NAME"));
    assert!(!glob_match("owner/*", "other/name"));
    assert!(!glob_match("owner/n", "owner/name"));
    assert!(!glob_match("*/name", "owner/names"));
}

#[test]
fn the_stream_sits_beside_the_mcp_endpoint_and_takes_its_bearer_only_there() {
    assert_eq!(
        default_stream_url("https://source.example/mcp").as_deref(),
        Some("wss://source.example/mcp/agent-stream")
    );
    assert_eq!(
        default_stream_url("http://127.0.0.1:9/mcp/?x=1").as_deref(),
        Some("ws://127.0.0.1:9/mcp/agent-stream")
    );
    assert_eq!(default_stream_url("https://gateway.example/v1/tools"), None);
    assert!(same_origin(
        "wss://source.example/mcp/agent-stream",
        "https://source.example/mcp"
    ));
    assert!(!same_origin(
        "wss://elsewhere.example/mcp/agent-stream",
        "https://source.example/mcp"
    ));
    assert!(!same_origin(
        "ws://source.example/mcp/agent-stream",
        "https://source.example/mcp"
    ));
    assert!(!same_origin(
        "wss://source.example:444/s",
        "https://source.example/mcp"
    ));
}

#[test]
fn tickets_come_from_the_branch_or_title_and_senders_are_safe_labels() {
    let rules = vec![TicketRule {
        prefix: "EX-".into(),
        command: vec!["true".into()],
    }];
    assert_eq!(ticket_in(&rules, &["pat/ex-42-fix", "title"]), "EX-42");
    assert_eq!(ticket_in(&rules, &["main", "Fix EX-7 crash"]), "EX-7");
    assert_eq!(ticket_in(&rules, &["main", "no ticket"]), "");
    assert_eq!(ticket_in(&[], &["pat/ex-42"]), "");

    let label = |sender: Value| sender_label(&json!({"sender": sender}));
    assert_eq!(
        label(json!({"owner": "pat@example.org"})),
        "pat at example.org"
    );
    assert_eq!(label(json!({"owner": "", "sub": "agent:7"})), "agent-7");
    assert_eq!(label(json!({})), "unknown owner");
    assert_eq!(label(json!({"owner": "x".repeat(80)})).len(), 48);
    assert!(
        crate::external_message::validate_sender(&label(json!({"owner": "a\n> kory"}))).is_ok()
    );
}

#[test]
fn source_errors_follow_the_contract_wording() {
    assert_eq!(
        classify("this session was replaced by a newer registration"),
        SourceError::Replaced
    );
    assert_eq!(
        classify("this token may only act for its own session"),
        SourceError::Replaced
    );
    assert_eq!(
        classify("this session ended; register the same address again"),
        SourceError::Ended
    );
    assert!(matches!(classify("not found"), SourceError::Refused(_)));
}

#[test]
fn delegate_ids_differing_only_in_punctuation_keep_distinct_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let book = AddressBook::new(&dir.path().join("state.db"), "source");
    book.put("rtr-a-1", "s-primary");
    book.put("rtr-a-1::delegate-worker.1", "s-dot");
    book.put("rtr-a-1::delegate-worker_1", "s-underscore");

    let reopened = AddressBook::new(&dir.path().join("state.db"), "source");
    assert_eq!(reopened.get("rtr-a-1").as_deref(), Some("s-primary"));
    assert_eq!(
        reopened.get("rtr-a-1::delegate-worker.1").as_deref(),
        Some("s-dot")
    );
    assert_eq!(
        reopened.get("rtr-a-1::delegate-worker_1").as_deref(),
        Some("s-underscore")
    );
    assert!(
        dir.path().join("agent-network/source/rtr-a-1").exists(),
        "a primary session keeps its existing file"
    );
    let long = format!("rtr-a-1::delegate-{}", "w.".repeat(200));
    book.put(&long, "s-long");
    assert_eq!(
        AddressBook::new(&dir.path().join("state.db"), "source")
            .get(&long)
            .as_deref(),
        Some("s-long")
    );
    let name = book.file(&long);
    assert!(name.exists(), "a long id is saved");
    assert_eq!(name.file_name().unwrap().len(), 65);
}

#[tokio::test]
async fn a_failed_pull_request_lookup_keeps_the_known_number() {
    let dir = tempfile::tempdir().unwrap();
    let script = "n=$(cat step 2>/dev/null || echo 0); echo $((n+1)) > step; \
                  case $n in 0) echo 42;; 1) exit 1;; *) true;; esac";
    let lookup = PrLookup::new(
        vec!["/bin/sh".into(), "-c".into(), script.into()],
        Duration::ZERO,
    );
    let mut seen = Vec::new();
    for _ in 0..3 {
        seen.push(lookup.number(Some("feature"), dir.path()).await);
    }
    assert_eq!(seen, ["42", "42", ""]);
    assert_eq!(
        lookup.number(Some("other"), dir.path()).await,
        "",
        "a known number belongs to its branch"
    );
}

/// A delegate whose parent joins the same network.
struct DelegateInbox {
    inner: TestInbox,
    parent: String,
    book: AddressBook,
}

impl Inbox for DelegateInbox {
    async fn metadata(&self) -> Option<Metadata> {
        let mut meta = self.inner.metadata().await?;
        meta.parent_session = self.book.live(&self.parent).unwrap_or_default();
        Some(meta)
    }

    fn accept(&self, message: &Value) -> Result<(), Refusal> {
        self.inner.accept(message)
    }

    fn awaiting_parent(&self) -> bool {
        self.book.live(&self.parent).is_none()
    }
}

#[tokio::test]
async fn a_delegate_registers_only_once_its_parent_has_an_address() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    let parent = "rtr-parent".to_string();
    let stale = session.book(&source).file(&parent);
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    std::fs::write(&stale, "s-stale").unwrap();
    let inbox = DelegateInbox {
        inner: TestInbox {
            store: session.store.clone(),
            sid: session.sid.clone(),
            meta: session.meta.clone(),
            accepted: session.accepted.clone(),
        },
        parent: parent.clone(),
        book: session.book(&source),
    };
    let (stop, task) = session.start_with(&source, inbox);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        fake.calls("register_agent_session").is_empty(),
        "a file from an earlier process is not the parent's address"
    );

    let parent_lease = Lease {
        session_id: "s-parent".into(),
        lease: "lease-1".into(),
    };
    session.book(&source).publish(&parent, &parent_lease);
    until("registration", || {
        !fake.calls("register_agent_session").is_empty()
    })
    .await;
    assert_eq!(
        fake.calls("register_agent_session")[0]["parent_session"],
        "s-parent"
    );
    stop.send(true).unwrap();
    task.await.unwrap();

    let waiting = Session::new();
    let inbox = DelegateInbox {
        inner: TestInbox {
            store: waiting.store.clone(),
            sid: waiting.sid.clone(),
            meta: waiting.meta.clone(),
            accepted: waiting.accepted.clone(),
        },
        parent: "rtr-never".into(),
        book: waiting.book(&source),
    };
    let (stop, task) = waiting.start_with(&source, inbox);
    tokio::time::sleep(Duration::from_millis(100)).await;
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("a waiting delegate stops when closed")
        .unwrap();
}

#[tokio::test]
async fn a_delegate_waits_again_once_its_parents_lease_ends() {
    let root = tempfile::tempdir().unwrap();
    let (fake, source) = fake_source(root.path(), "source").await;
    let session = Session::new();
    let book = session.book(&source);
    let parent = "rtr-parent-2";
    let first = Lease {
        session_id: "s-parent".into(),
        lease: "lease-1".into(),
    };
    let second = Lease {
        session_id: "s-parent".into(),
        lease: "lease-2".into(),
    };
    book.publish(parent, &first);
    book.publish(parent, &second);
    book.retire(parent, &first);
    assert_eq!(
        book.live(parent).as_deref(),
        Some("s-parent"),
        "an older lease leaves its successor live"
    );
    book.retire(parent, &second);
    assert_eq!(book.live(parent), None);

    let inbox = DelegateInbox {
        inner: TestInbox {
            store: session.store.clone(),
            sid: session.sid.clone(),
            meta: session.meta.clone(),
            accepted: session.accepted.clone(),
        },
        parent: parent.into(),
        book: session.book(&source),
    };
    let (stop, task) = session.start_with(&source, inbox);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        fake.calls("register_agent_session").is_empty(),
        "an ended parent lease is not an address to register under"
    );
    book.publish(
        parent,
        &Lease {
            session_id: "s-parent-again".into(),
            lease: "lease-3".into(),
        },
    );
    until("registration", || {
        !fake.calls("register_agent_session").is_empty()
    })
    .await;
    assert_eq!(
        fake.calls("register_agent_session")[0]["parent_session"],
        "s-parent-again"
    );
    until("the delegate's own address", || {
        book.live(&session.sid).is_some()
    })
    .await;
    stop.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(
        book.live(&session.sid),
        None,
        "a stopped link's address is no longer live"
    );
    assert!(book.get(&session.sid).is_some(), "but stays saved");
}

#[test]
fn a_registered_delegate_keeps_its_parent_while_the_parent_is_between_leases() {
    let dir = tempfile::tempdir().unwrap();
    let book = AddressBook::new(&dir.path().join("state.db"), "source");
    let parent = ParentAddress::default();
    assert_eq!(parent.current(&book, Some("rtr-p")), "");
    let first = Lease {
        session_id: "s-parent".into(),
        lease: "lease-1".into(),
    };
    book.publish("rtr-p", &first);
    assert_eq!(parent.current(&book, Some("rtr-p")), "s-parent");
    book.retire("rtr-p", &first);
    assert_eq!(
        parent.current(&book, Some("rtr-p")),
        "s-parent",
        "kept between leases"
    );
    book.publish(
        "rtr-p",
        &Lease {
            session_id: "s-parent-2".into(),
            lease: "lease-2".into(),
        },
    );
    assert_eq!(parent.current(&book, Some("rtr-p")), "s-parent-2");
    assert_eq!(ParentAddress::default().current(&book, None), "");
}
