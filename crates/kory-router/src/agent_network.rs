//! Cross-workstation agent messaging through a Kory Source agent network
//! (Kory Source `docs/agent-network.md`).
//!
//! Every session this router has loaded whose checkout is a participating
//! repository (`agent_networks[].repositories`, matched against `origin`) and
//! whose project `.mcp.json` names the network's `server` joins that network:
//!
//! - **Registration.** `register_agent_session` with the session's metadata
//!   (title, repository, workstation, ticket, PR, client). The owner is never
//!   sent: Kory Source takes it from the token. The address Source issued is
//!   kept per network and router session (`AddressBook`), so a restarted
//!   router re-registers the same address; Source then fences every older
//!   lease.
//! - **Receive stream.** One outbound WebSocket per session (`stream_url`).
//!   Its token is the server's own bearer (only on the server's origin) or
//!   the answer of `stream_token_tool`. A dropped connection reconnects with
//!   bounded backoff; `4401` reconnects with a fresh token, `4410` registers
//!   the same address again, `4409`/`4403` end the link (a newer registration
//!   owns the address). While the stream is down the link renews and polls
//!   `receive_agent_messages` instead, so a session behind a refused handshake
//!   still receives messages.
//! - **Delivery.** A message becomes durable `send-input` for the session
//!   (`queue_message`): `queue` waits for the next idle boundary, `interrupt`
//!   steers into (or cancels) the running turn, exactly as `send-input
//!   --interrupt` does. The input id is the Source message id, so a message
//!   Source delivers again after a reconnect is applied once. Only after the
//!   input is durable is the message acknowledged.
//! - **Shutdown.** A session that closes, or a router that exits, closes its
//!   registration.
//!
//! Nothing here is organization-specific: the server, the repositories and
//! the stream come from config, the identity from the server's sign-in. Each
//! session owns its link; links share no lock beyond the supervisor's map.
//! A session without a network, or whose Source is unreachable, runs as
//! before.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest};

use crate::config::{AgentNetworkConfig, Config, TicketRule};
use crate::mcp_broker::Broker;
use crate::mcp_oauth::RemoteServer;
use crate::session::Shared;
use crate::state::StateStore;

/// The `client` every registration reports.
pub const CLIENT: &str = "kory";
/// Prefix of the `send-input` id a received message is queued under.
pub const INPUT_PREFIX: &str = "agent-network:";
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const SUPERVISE_EVERY: Duration = Duration::from_secs(2);
/// Source refuses a metadata field longer than this many characters.
const MAX_FIELD: usize = 300;
/// How often the pull request is looked up again while the branch is unchanged.
const PR_EVERY: Duration = Duration::from_secs(60);

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The link's clocks. Tests shorten them.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub tick: Duration,
    pub metadata_every: Duration,
    /// Renewal while the stream is down (Source's window is 30 s).
    pub renew_every: Duration,
    /// `receive_agent_messages` while the stream is down.
    pub poll_every: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// A refused stream handshake is tried again after this long.
    pub refused_retry: Duration,
    /// No frame (Source sends a heartbeat every 15 s) for this long: dropped.
    pub silence: Duration,
    pub close: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(1),
            metadata_every: Duration::from_secs(10),
            renew_every: Duration::from_secs(20),
            poll_every: Duration::from_secs(5),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
            refused_retry: Duration::from_secs(300),
            silence: Duration::from_secs(45),
            close: Duration::from_secs(5),
        }
    }
}

// ----------------------------------------------------------------------
// Which network a checkout joins
// ----------------------------------------------------------------------

/// `owner/name` of a git remote URL (`git@host:owner/name.git`,
/// `https://host/owner/name`, `ssh://git@host/owner/name.git`).
pub fn repo_slug(remote: &str) -> Option<String> {
    let path = remote.trim().trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let path = match path.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?.1,
        None => path.rsplit_once(':').map_or(path, |(_, p)| p),
    };
    let mut parts = path.rsplit('/');
    let name = parts.next().filter(|s| !s.is_empty())?;
    let owner = parts.next().filter(|s| !s.is_empty())?;
    Some(format!("{owner}/{name}"))
}

/// Case-insensitive glob with `*` matching any run of characters.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    let text = text.to_ascii_lowercase();
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

pub fn participates(network: &AgentNetworkConfig, repo: &str) -> bool {
    network.repositories.iter().any(|p| glob_match(p, repo))
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// The network a checkout joins, its server and its repository.
pub fn resolve(
    networks: &[AgentNetworkConfig],
    cwd: &Path,
) -> Option<(AgentNetworkConfig, RemoteServer, String)> {
    if networks.is_empty() {
        return None;
    }
    let repo = repo_slug(&git(cwd, &["remote", "get-url", "origin"])?)?;
    let servers = crate::mcp_oauth::project_servers(cwd);
    networks.iter().find_map(|network| {
        if !participates(network, &repo) {
            return None;
        }
        let server = servers
            .iter()
            .find(|s| s.name == network.server)?
            .remote()?;
        Some((network.clone(), server, repo.clone()))
    })
}

/// The receive stream beside an MCP endpoint: `<…>/mcp` → `<…>/mcp/agent-stream`.
pub fn default_stream_url(mcp_url: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(mcp_url).ok()?;
    let scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        _ => return None,
    };
    url.set_scheme(scheme).ok()?;
    url.set_query(None);
    let path = url.path().trim_end_matches('/').to_string();
    if !path.ends_with("/mcp") {
        return None;
    }
    url.set_path(&format!("{path}/agent-stream"));
    Some(url.to_string())
}

/// Whether a stream URL is on the MCP server's own origin (`ws`≙`http`,
/// `wss`≙`https`): only there may it carry the server's bearer.
fn same_origin(stream: &str, server: &str) -> bool {
    let (Ok(stream), Ok(server)) = (reqwest::Url::parse(stream), reqwest::Url::parse(server))
    else {
        return false;
    };
    let scheme = match stream.scheme() {
        "wss" => "https",
        "ws" => "http",
        _ => return false,
    };
    scheme == server.scheme()
        && stream.host_str() == server.host_str()
        && stream.port_or_known_default() == server.port_or_known_default()
}

/// The first configured ticket id in any of `texts` (branch names are
/// matched case-insensitively).
pub fn ticket_in(rules: &[TicketRule], texts: &[&str]) -> String {
    texts
        .iter()
        .find_map(|text| {
            crate::tickets::find_ticket_refs(rules, text)
                .into_iter()
                .next()
                .or_else(|| {
                    crate::tickets::find_ticket_refs(rules, &text.to_uppercase())
                        .into_iter()
                        .next()
                })
                .map(|(_, id)| id)
        })
        .unwrap_or_default()
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its length; gethostname NUL-terminates
    // within it on success.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    if ok {
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        String::new()
    }
}

// ----------------------------------------------------------------------
// Addresses
// ----------------------------------------------------------------------

/// The address and lease of each registration this process currently
/// holds, by address-book file.
static LIVE_ADDRESSES: std::sync::LazyLock<Mutex<HashMap<PathBuf, (String, String)>>> =
    std::sync::LazyLock::new(Mutex::default);

/// The address each router session holds on one network, beside the state
/// file. Keyed by the server's sign-in key, so two networks never share one.
pub struct AddressBook {
    dir: PathBuf,
}

impl AddressBook {
    pub fn new(state_file: &Path, network_key: &str) -> Self {
        let base = state_file.parent().unwrap_or(Path::new("."));
        Self {
            dir: base.join("agent-network").join(network_key),
        }
    }

    /// A file-safe id keeps its name. Any other id (a delegate's carries
    /// its opaque downstream session id) is named `=` and the hex SHA-256 of
    /// the whole id: no file-safe id contains `=`, distinct ids never share
    /// a file, and the name stays within filesystem limits however long the
    /// id is.
    fn file(&self, sid: &str) -> PathBuf {
        let safe = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if sid.chars().all(safe) {
            return self.dir.join(sid);
        }
        let digest = Sha256::digest(sid.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        self.dir.join(format!("={hex}"))
    }

    /// The address of a lease a link in this process holds now, saved or
    /// not. A file left by an earlier process or an ended lease does not
    /// count until the session registers again.
    pub fn live(&self, sid: &str) -> Option<String> {
        LIVE_ADDRESSES
            .lock()
            .unwrap()
            .get(&self.file(sid))
            .map(|(address, _)| address.clone())
    }

    fn publish(&self, sid: &str, lease: &Lease) {
        LIVE_ADDRESSES.lock().unwrap().insert(
            self.file(sid),
            (lease.session_id.clone(), lease.lease.clone()),
        );
    }

    /// The lease ended: its address is no longer live, unless a newer
    /// lease already replaced it. The saved address stays for registering
    /// again.
    fn retire(&self, sid: &str, lease: &Lease) {
        let mut live = LIVE_ADDRESSES.lock().unwrap();
        let path = self.file(sid);
        if live
            .get(&path)
            .is_some_and(|(_, held)| *held == lease.lease)
        {
            live.remove(&path);
        }
    }

    pub fn get(&self, sid: &str) -> Option<String> {
        if let Some(address) = self.live(sid) {
            return Some(address);
        }
        let text = std::fs::read_to_string(self.file(sid)).ok()?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }

    pub fn put(&self, sid: &str, address: &str) {
        let path = self.file(sid);
        let saved = std::fs::read_to_string(&path).ok();
        if saved.as_deref().map(str::trim) == Some(address) {
            return;
        }
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        let written = std::fs::create_dir_all(&self.dir)
            .and_then(|()| std::fs::write(&tmp, address))
            .and_then(|()| std::fs::rename(&tmp, &path));
        if let Err(err) = written {
            tracing::warn!(%err, "agent network address not saved; a restart gets a new one");
        }
    }

    pub fn forget(&self, sid: &str) {
        let path = self.file(sid);
        LIVE_ADDRESSES.lock().unwrap().remove(&path);
        let _ = std::fs::remove_file(path);
    }
}

// ----------------------------------------------------------------------
// Source
// ----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceError {
    /// A newer registration owns the address, or the token cannot act for it.
    Replaced,
    /// The session ended: register the same address again.
    Ended,
    /// Source refused the call.
    Refused(String),
    /// The tool reported success, but the router could not use its answer.
    InvalidPayload(String),
    /// Unreachable, signed out or timed out: try again later.
    Unavailable(String),
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Replaced => f.write_str("this session was replaced by a newer registration"),
            Self::Ended => f.write_str("this session ended"),
            Self::Refused(why) | Self::InvalidPayload(why) | Self::Unavailable(why) => {
                f.write_str(why)
            }
        }
    }
}

fn classify(text: &str) -> SourceError {
    if text.contains("replaced by a newer registration")
        || text.contains("may only act for its own session")
    {
        SourceError::Replaced
    } else if text.contains("session ended") {
        SourceError::Ended
    } else {
        SourceError::Refused(text.to_string())
    }
}

/// Whether a refused registration is about the held address itself: another
/// caller holds it, or it is no longer registrable (Source retired it).
fn refuses_address(why: &str) -> bool {
    why.contains("held by another caller")
        || why.contains("are issued by the server")
        || why.starts_with("session_id must be")
}

/// A metadata field as Source accepts it: trimmed and cut to `MAX_FIELD`
/// characters on a character boundary.
fn field(text: &str) -> String {
    text.trim().chars().take(MAX_FIELD).collect()
}

fn tool_text(result: &Value) -> String {
    result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_payload(result: &Value) -> Option<Value> {
    if let Some(structured) = result.get("structuredContent").and_then(Value::as_object) {
        // FastMCP wraps the gateway's string returns in a single result field.
        match structured.get("result").and_then(Value::as_str) {
            Some(text) if structured.len() == 1 => {
                if let Ok(payload @ Value::Object(_)) = serde_json::from_str(text) {
                    return Some(payload);
                }
            }
            _ => return result.get("structuredContent").cloned(),
        }
    }
    serde_json::from_str(&tool_text(result)).ok()
}

/// One network's server, through the router's MCP sign-in.
pub struct Source {
    broker: Arc<Broker>,
    server: RemoteServer,
    stream_url: Option<String>,
    token_tool: Option<String>,
}

enum StreamError {
    /// The handshake was refused, or there is no stream to open.
    Refused {
        token: Option<String>,
    },
    Unavailable,
}

impl Source {
    pub fn new(broker: Arc<Broker>, server: RemoteServer, network: &AgentNetworkConfig) -> Self {
        let stream_url = network
            .stream_url
            .clone()
            .or_else(|| default_stream_url(&server.url));
        Self {
            broker,
            server,
            stream_url,
            token_tool: network.stream_token_tool.clone(),
        }
    }

    /// The key that isolates this network's addresses.
    pub fn key(&self) -> String {
        self.server.store_key()
    }

    pub async fn call(&self, tool: &str, arguments: Value) -> Result<Value, SourceError> {
        match self
            .broker
            .call_server(&self.server, tool, &arguments, CALL_TIMEOUT)
            .await
        {
            Ok(call) if call.is_error => Err(classify(&tool_text(&call.result))),
            Ok(call) => tool_payload(&call.result)
                .ok_or_else(|| SourceError::InvalidPayload(format!("{tool} answered no payload"))),
            Err(failure) => Err(SourceError::Unavailable(failure.message().to_string())),
        }
    }

    /// The stream URL and its bearer. `rejected` is a bearer the stream
    /// refused, to refresh.
    async fn stream_credential(
        &self,
        rejected: Option<&str>,
    ) -> Result<(String, String), StreamError> {
        if let Some(tool) = &self.token_tool {
            let answer = self.call(tool, json!({})).await.map_err(|e| match e {
                SourceError::Unavailable(_) | SourceError::InvalidPayload(_) => {
                    StreamError::Unavailable
                }
                _ => StreamError::Refused { token: None },
            })?;
            let token = answer.get("token").and_then(Value::as_str);
            let url = answer
                .get("stream_url")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| self.stream_url.clone());
            return match (url, token) {
                (Some(url), Some(token)) => Ok((url, token.to_string())),
                _ => Err(StreamError::Refused { token: None }),
            };
        }
        let url = self
            .stream_url
            .clone()
            .filter(|url| same_origin(url, &self.server.url))
            .ok_or(StreamError::Refused { token: None })?;
        let token = self
            .broker
            .bearer_for(&self.server, rejected)
            .await
            .map_err(|_| StreamError::Unavailable)?;
        Ok((url, token))
    }
}

// ----------------------------------------------------------------------
// Delivery into a session
// ----------------------------------------------------------------------

/// Why a message was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Never deliverable: acknowledged as rejected.
    Rejected(String),
    /// Not now: left unacknowledged, so Source delivers it again.
    Later(String),
}

/// What a session reports to the directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Metadata {
    pub task: String,
    pub repo: String,
    pub workstation: String,
    pub ticket: String,
    pub pr: String,
    pub client: String,
    /// The address of the session that spawned this one (a delegate's parent).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub parent_session: String,
}

/// The session a link serves.
pub trait Inbox: Send + Sync + 'static {
    /// Current metadata; none once the session is gone.
    fn metadata(&self) -> impl Future<Output = Option<Metadata>> + Send;
    /// Take one received message, durably. Must be idempotent by message id.
    fn accept(&self, message: &Value) -> Result<(), Refusal>;
    /// Hold the first registration: a delegate waits for its parent's
    /// address on the same network, so it registers with `parent_session`.
    fn awaiting_parent(&self) -> bool {
        false
    }
}

/// The `--from` label of a message: its owner (else agent), reduced to the
/// characters a sender may use.
fn sender_label(message: &Value) -> String {
    let sender = &message["sender"];
    let who = ["owner", "sub"]
        .iter()
        .find_map(|k| {
            sender
                .get(*k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("unknown owner");
    let mut label = String::new();
    for c in who.replace('@', " at ").chars() {
        label.push(if c.is_ascii_alphanumeric() || " -_.".contains(c) {
            c
        } else {
            '-'
        });
    }
    let label: String = label.trim().chars().take(48).collect();
    let label = label.trim().to_string();
    if label.is_empty() {
        "agent network".into()
    } else {
        label
    }
}

/// The text the session's agent receives: who sent it, how to answer, then
/// the body.
fn agent_text(message: &Value, sid: &str, body: &str) -> String {
    let sender = &message["sender"];
    let field = |k: &str| {
        sender
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let who = field("owner").unwrap_or("an unknown owner");
    let mut head = format!("Agent network message from {who}");
    let mut details = Vec::new();
    if let Some(session) = field("session") {
        details.push(format!("session {session}"));
    }
    if let Some(model) = field("model") {
        details.push(format!("model {model}"));
    }
    if let Some(client) = field("client") {
        details.push(format!("client {client}"));
    }
    if !details.is_empty() {
        head.push_str(&format!(" ({})", details.join(", ")));
    }
    head.push('.');
    if let Some(session) = field("session") {
        head.push_str(&format!(
            " Reply with `kory send-input --session {sid} --to-agent {session} --cwd <checkout> \
             --id <new id> --message-file -`."
        ));
    }
    format!("{head}\n\n{body}")
}

/// Queue a received message as `send-input` for `sid`. The input id is the
/// message id, so a redelivery (another connection, a poll, a restarted
/// router) is a no-op: an interrupt is applied once.
pub fn queue_message(store: &StateStore, sid: &str, message: &Value) -> Result<(), Refusal> {
    let id = message
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::Rejected("the message has no id".into()))?;
    let body = message
        .get("body")
        .and_then(Value::as_str)
        .filter(|b| !b.trim().is_empty())
        .ok_or_else(|| Refusal::Rejected("the message has no body".into()))?;
    let input_id = format!("{INPUT_PREFIX}{id}");
    let interrupt = message.get("mode").and_then(Value::as_str) == Some("interrupt");
    let session = store
        .get(sid)
        .ok_or_else(|| Refusal::Later("the router session has no state".into()))?;
    let text = agent_text(message, sid, body);
    let sender = sender_label(message);
    let planner = crate::session_input::planner_session(store, sid).map_err(Refusal::Later)?;
    let queued = if planner {
        crate::planner_input::send_from(
            store,
            sid,
            &session.cwd,
            &input_id,
            &text,
            Some(&sender),
            interrupt,
        )
        .map(drop)
    } else {
        crate::session_input::send_from(
            store,
            sid,
            &session.cwd,
            &input_id,
            &text,
            Some(&sender),
            interrupt,
        )
        .map(drop)
    };
    queued.map_err(Refusal::Rejected)
}

// ----------------------------------------------------------------------
// One session's link
// ----------------------------------------------------------------------

struct Lease {
    session_id: String,
    lease: String,
}

enum Exit {
    /// The session or the router is done: close the registration.
    Stop,
    /// A newer registration owns the address: this lease may do nothing.
    Obsolete,
    /// The registration ended: register the same address again.
    Ended,
}

enum Frame {
    Json(Value),
    Closed(Option<u16>),
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    while !*stop.borrow() {
        if stop.changed().await.is_err() {
            return;
        }
    }
}

async fn next_frame(stream: &mut Option<Ws>) -> Frame {
    let Some(ws) = stream else {
        return std::future::pending().await;
    };
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                if let Ok(value) = serde_json::from_str(text.as_str()) {
                    return Frame::Json(value);
                }
            }
            Some(Ok(Message::Close(frame))) => {
                return Frame::Closed(frame.map(|f| u16::from(f.code)));
            }
            Some(Ok(_)) => {}
            Some(Err(_)) | None => return Frame::Closed(None),
        }
    }
}

fn install_crypto() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

pub struct Link<I> {
    source: Arc<Source>,
    book: AddressBook,
    sid: String,
    inbox: I,
    timing: Timing,
}

impl<I: Inbox> Link<I> {
    pub fn new(source: Arc<Source>, book: AddressBook, sid: String, inbox: I) -> Self {
        Self {
            source,
            book,
            sid,
            inbox,
            timing: Timing::default(),
        }
    }

    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    fn metadata_args(meta: &Metadata) -> serde_json::Map<String, Value> {
        let mut map = match serde_json::to_value(meta) {
            Ok(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        for value in map.values_mut() {
            if let Value::String(text) = value {
                *text = field(text);
            }
        }
        map
    }

    async fn register(&self, meta: &Metadata) -> Result<Lease, SourceError> {
        let mut args = Self::metadata_args(meta);
        let held = self.book.get(&self.sid);
        if let Some(address) = &held {
            args.insert("session_id".into(), json!(address));
        }
        let answer = match self
            .source
            .call("register_agent_session", args.into())
            .await
        {
            Err(SourceError::Refused(why)) if held.is_some() && refuses_address(&why) => {
                self.book.forget(&self.sid);
                let args = Self::metadata_args(meta);
                self.source
                    .call("register_agent_session", args.into())
                    .await?
            }
            other => other?,
        };
        let field = |k: &str| {
            answer
                .get(k)
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string)
        };
        let session_id = field("session_id");
        if let Some(address) = &session_id {
            self.book.put(&self.sid, address);
        }
        match (session_id, field("lease")) {
            (Some(session_id), Some(lease)) => {
                let lease = Lease { session_id, lease };
                self.book.publish(&self.sid, &lease);
                Ok(lease)
            }
            _ => Err(SourceError::InvalidPayload(
                "register_agent_session answered no session_id or lease".into(),
            )),
        }
    }

    async fn renew(&self, lease: &Lease, meta: &Metadata) -> Result<(), SourceError> {
        let mut args = Self::metadata_args(meta);
        args.insert("session_id".into(), json!(lease.session_id));
        args.insert("lease".into(), json!(lease.lease));
        self.source
            .call("renew_agent_session", args.into())
            .await
            .map(drop)
    }

    async fn close(&self, lease: &Lease) {
        let args = json!({"session_id": lease.session_id, "lease": lease.lease});
        let _ = tokio::time::timeout(
            self.timing.close,
            self.source.call("close_agent_session", args),
        )
        .await;
    }

    /// The outcome to acknowledge, or none to leave the message queued.
    fn deliver(&self, message: &Value) -> Option<(String, &'static str, String)> {
        let id = message.get("id").and_then(Value::as_str)?.to_string();
        match self.inbox.accept(message) {
            Ok(()) => Some((id, "accepted", String::new())),
            Err(Refusal::Rejected(why)) => Some((id, "rejected", why)),
            Err(Refusal::Later(why)) => {
                tracing::warn!(sid = self.sid, %why, "agent network message left queued");
                None
            }
        }
    }

    async fn poll(&self, lease: &Lease) -> Result<(), SourceError> {
        let args = json!({"session_id": lease.session_id, "lease": lease.lease});
        let answer = self.source.call("receive_agent_messages", args).await?;
        for message in answer
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some((id, outcome, reason)) = self.deliver(message) {
                let args = json!({"session_id": lease.session_id, "lease": lease.lease,
                    "message_id": id, "outcome": outcome, "reason": reason});
                self.source.call("ack_agent_message", args).await?;
            }
        }
        Ok(())
    }

    async fn open_stream(
        &self,
        lease: &Lease,
        rejected: Option<&str>,
    ) -> Result<(Ws, String), StreamError> {
        let (url, token) = self.source.stream_credential(rejected).await?;
        let refused = || StreamError::Refused {
            token: Some(token.clone()),
        };
        let mut request = url.as_str().into_client_request().map_err(|_| refused())?;
        let headers = request.headers_mut();
        for (name, value) in [
            ("authorization", format!("Bearer {token}")),
            ("x-kory-agent-session", lease.session_id.clone()),
            ("x-kory-agent-lease", lease.lease.clone()),
        ] {
            let value = value.parse().map_err(|_| refused())?;
            headers.insert(name, value);
        }
        install_crypto();
        match tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request)).await
        {
            Ok(Ok((ws, _))) => Ok((ws, token)),
            Ok(Err(tungstenite::Error::Http(response))) if response.status().is_client_error() => {
                Err(refused())
            }
            _ => Err(StreamError::Unavailable),
        }
    }

    /// Serve one lease until it ends, is replaced, or the session stops.
    async fn connected(
        &self,
        lease: &Lease,
        meta: &mut Metadata,
        stop: &mut watch::Receiver<bool>,
    ) -> Exit {
        let t = self.timing;
        let mut stream: Option<Ws> = None;
        let mut token: Option<String> = None;
        let mut rejected: Option<String> = None;
        let mut stream_due = Instant::now();
        let mut stream_backoff = t.backoff_min;
        let mut last_frame = Instant::now();
        let mut renew_due = Instant::now() + t.renew_every;
        let mut poll_due = Instant::now();
        let mut meta_due = Instant::now() + t.metadata_every;
        let mut ticker = tokio::time::interval(t.tick);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = stopped(stop) => return Exit::Stop,
                frame = next_frame(&mut stream) => {
                    last_frame = Instant::now();
                    match frame {
                        Frame::Json(value) => {
                            if value.get("type").and_then(Value::as_str) != Some("message") {
                                continue;
                            }
                            let Some((id, outcome, reason)) = self.deliver(&value["message"]) else {
                                continue;
                            };
                            let ack = json!({"type": "ack", "message_id": id,
                                "outcome": outcome, "reason": reason});
                            let sent = match stream.as_mut() {
                                Some(ws) => ws.send(Message::Text(ack.to_string().into())).await,
                                None => continue,
                            };
                            if sent.is_err() {
                                stream = None;
                                stream_due = Instant::now();
                            }
                        }
                        Frame::Closed(code) => {
                            stream = None;
                            match code {
                                Some(4401) => {
                                    rejected = token.take();
                                    stream_due = Instant::now();
                                }
                                Some(4403 | 4409) => return Exit::Obsolete,
                                Some(4410) => return Exit::Ended,
                                _ => {
                                    stream_due = Instant::now() + stream_backoff;
                                    stream_backoff = (stream_backoff * 2).min(t.backoff_max);
                                }
                            }
                        }
                    }
                }
                _ = ticker.tick() => {
                    let now = Instant::now();
                    if stream.is_some() && now.duration_since(last_frame) > t.silence {
                        stream = None;
                        stream_due = now;
                    }
                    if stream.is_none() && now >= stream_due {
                        match self.open_stream(lease, rejected.as_deref()).await {
                            Ok((ws, used)) => {
                                stream = Some(ws);
                                token = Some(used);
                                rejected = None;
                                last_frame = Instant::now();
                                stream_backoff = t.backoff_min;
                            }
                            // A refused bearer is refreshed once at once,
                            // then the handshake waits while the link polls.
                            Err(StreamError::Refused { token: Some(used) }) if rejected.is_none() => {
                                rejected = Some(used);
                            }
                            Err(StreamError::Refused { .. }) => {
                                rejected = None;
                                stream_due = Instant::now() + t.refused_retry;
                            }
                            Err(StreamError::Unavailable) => {
                                stream_due = Instant::now() + stream_backoff;
                                stream_backoff = (stream_backoff * 2).min(t.backoff_max);
                            }
                        }
                    }
                    if now >= meta_due {
                        meta_due = now + t.metadata_every;
                        let Some(current) = self.inbox.metadata().await else {
                            return Exit::Stop;
                        };
                        if current != *meta {
                            match self.renew(lease, &current).await {
                                Ok(()) => {
                                    *meta = current;
                                    renew_due = Instant::now() + t.renew_every;
                                }
                                Err(SourceError::Replaced) => return Exit::Obsolete,
                                Err(SourceError::Ended) => return Exit::Ended,
                                Err(_) => {}
                            }
                        }
                    }
                    if stream.is_none() {
                        let now = Instant::now();
                        if now >= renew_due {
                            renew_due = now + t.renew_every;
                            match self.renew(lease, meta).await {
                                Err(SourceError::Replaced) => return Exit::Obsolete,
                                Err(SourceError::Ended) => return Exit::Ended,
                                _ => {}
                            }
                        }
                        if now >= poll_due {
                            poll_due = now + t.poll_every;
                            match self.poll(lease).await {
                                Err(SourceError::Replaced) => return Exit::Obsolete,
                                Err(SourceError::Ended) => return Exit::Ended,
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }

    /// Register, stay connected, and close on stop. Returns when the session
    /// stops or a newer registration owns its address.
    pub async fn run(self, mut stop: watch::Receiver<bool>) {
        while self.inbox.awaiting_parent() {
            tokio::select! {
                _ = stopped(&mut stop) => return,
                _ = tokio::time::sleep(self.timing.backoff_min) => {}
            }
        }
        let Some(mut meta) = self.inbox.metadata().await else {
            return;
        };
        let mut backoff = self.timing.backoff_min;
        loop {
            let registered = tokio::select! {
                _ = stopped(&mut stop) => return,
                registered = self.register(&meta) => registered,
            };
            let lease = match registered {
                Ok(lease) => {
                    backoff = self.timing.backoff_min;
                    lease
                }
                Err(SourceError::InvalidPayload(why)) if self.book.get(&self.sid).is_none() => {
                    tracing::warn!(
                        sid = self.sid,
                        %why,
                        "agent network registration may have issued an address; stopping this link"
                    );
                    return;
                }
                Err(err) => {
                    tracing::debug!(sid = self.sid, %err, "agent network registration failed");
                    tokio::select! {
                        _ = stopped(&mut stop) => return,
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(self.timing.backoff_max);
                    continue;
                }
            };
            let exit = self.connected(&lease, &mut meta, &mut stop).await;
            self.book.retire(&self.sid, &lease);
            match exit {
                Exit::Stop => {
                    self.close(&lease).await;
                    return;
                }
                Exit::Obsolete => {
                    tracing::warn!(
                        sid = self.sid,
                        address = lease.session_id,
                        "agent network: a newer registration owns this session's address; \
                         this router stops serving it"
                    );
                    return;
                }
                Exit::Ended => {}
            }
        }
    }
}

// ----------------------------------------------------------------------
// The router's sessions
// ----------------------------------------------------------------------

/// A delegate's parent address, last seen live: kept while the parent is
/// between leases, so a registered delegate never loses its parent.
#[derive(Default)]
pub struct ParentAddress(Mutex<String>);

impl ParentAddress {
    pub fn current(&self, book: &AddressBook, parent: Option<&str>) -> String {
        let mut known = self.0.lock().unwrap();
        if let Some(live) = parent.and_then(|p| book.live(p)) {
            *known = live;
        }
        known.clone()
    }
}

struct SessionInbox {
    shared: Arc<Shared>,
    sid: String,
    /// A delegate's parent router session.
    parent: Option<String>,
    /// The addresses on this network, for the parent's.
    book: AddressBook,
    /// The parent's checkout joins this same network.
    parent_joins: bool,
    parent_address: ParentAddress,
    repo: String,
    workstation: String,
    pr: PrLookup,
}

/// The pull request of a checkout's branch: looked up again when the branch
/// changes, and every `every` while it does not, so a pull request opened,
/// closed or replaced later is followed.
pub struct PrLookup {
    command: Vec<String>,
    every: Duration,
    /// The branch last looked up, when, and its pull request.
    last: tokio::sync::Mutex<Option<(Option<String>, Instant, String)>>,
}

impl PrLookup {
    pub fn new(command: Vec<String>, every: Duration) -> Self {
        Self {
            command,
            every,
            last: tokio::sync::Mutex::new(None),
        }
    }

    pub async fn number(&self, branch: Option<&str>, cwd: &Path) -> String {
        let mut last = self.last.lock().await;
        if let Some((seen, at, pr)) = &*last
            && seen.as_deref() == branch
            && at.elapsed() < self.every
        {
            return pr.clone();
        }
        let known = last
            .take()
            .filter(|(seen, _, _)| seen.as_deref() == branch)
            .map(|(_, _, pr)| pr);
        // A failed lookup keeps the branch's last known pull request.
        let pr = match pr_number(&self.command, cwd).await {
            Some(pr) => pr,
            None => known.unwrap_or_default(),
        };
        *last = Some((branch.map(str::to_string), Instant::now(), pr.clone()));
        pr
    }
}

/// The pull request `command` reports (empty for none); `None` when it fails.
async fn pr_number(command: &[String], cwd: &Path) -> Option<String> {
    let (program, args) = command.split_first()?;
    let run = tokio::process::Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(COMMAND_TIMEOUT, run).await {
        Ok(Ok(output)) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            let digits: String = text
                .trim()
                .trim_start_matches('#')
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            Some(digits)
        }
        _ => None,
    }
}

impl Inbox for SessionInbox {
    async fn metadata(&self) -> Option<Metadata> {
        let live = match &self.parent {
            Some(parent) => crate::delegate_message::runs(&self.shared, parent, &self.sid),
            None => self.shared.sessions.lock().unwrap().contains_key(&self.sid),
        };
        if !live {
            return None;
        }
        let session = self.shared.state.lock().unwrap().get(&self.sid)?;
        let task = session.title.unwrap_or_default();
        let cwd = session.cwd;
        let branch = {
            let cwd = cwd.clone();
            tokio::task::spawn_blocking(move || git(&cwd, &["rev-parse", "--abbrev-ref", "HEAD"]))
                .await
                .ok()
                .flatten()
        };
        let pr = self.pr.number(branch.as_deref(), &cwd).await;
        let parent_session = self
            .parent_address
            .current(&self.book, self.parent.as_deref());
        let ticket = ticket_in(
            &self.shared.cfg.ticket_context,
            &[branch.as_deref().unwrap_or_default(), &task],
        );
        Some(Metadata {
            task,
            repo: self.repo.clone(),
            workstation: self.workstation.clone(),
            ticket,
            pr,
            client: CLIENT.into(),
            parent_session,
        })
    }

    fn accept(&self, message: &Value) -> Result<(), Refusal> {
        queue_message(&self.shared.state.lock().unwrap(), &self.sid, message)
    }

    fn awaiting_parent(&self) -> bool {
        self.parent_joins
            && self
                .parent
                .as_deref()
                .is_some_and(|parent| self.book.live(parent).is_none())
    }
}

enum Joined {
    /// The session joins no network.
    Skipped,
    Running {
        stop: watch::Sender<bool>,
        task: tokio::task::JoinHandle<()>,
    },
}

/// The links of this router's sessions, by router session id.
#[derive(Default)]
pub struct Links {
    joined: Mutex<HashMap<String, Joined>>,
    /// Links told to stop that may still be closing their registration.
    closing: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

fn start(
    shared: &Arc<Shared>,
    sid: &str,
    (network, server, repo): (AgentNetworkConfig, RemoteServer, String),
    parent_joins: bool,
) -> Joined {
    let source = Arc::new(Source::new(shared.mcp_broker.clone(), server, &network));
    let state_file = shared.state.lock().unwrap().path().to_path_buf();
    let book = AddressBook::new(&state_file, &source.key());
    let inbox = SessionInbox {
        shared: shared.clone(),
        sid: sid.to_string(),
        parent: crate::session_input::delegate_parent(sid).map(str::to_string),
        book: AddressBook::new(&state_file, &source.key()),
        parent_joins,
        parent_address: ParentAddress::default(),
        repo,
        workstation: network.workstation.clone().unwrap_or_else(hostname),
        pr: PrLookup::new(network.pr_command.clone(), PR_EVERY),
    };
    let (stop, stopped) = watch::channel(false);
    let link = Link::new(source, book, sid.to_string(), inbox);
    Joined::Running {
        stop,
        task: tokio::spawn(link.run(stopped)),
    }
}

async fn reconcile(shared: &Arc<Shared>) {
    let mut loaded: Vec<String> = shared
        .sessions
        .lock()
        .unwrap()
        .keys()
        .filter(|sid| crate::session_input::delegate_parent(sid).is_none())
        .cloned()
        .collect();
    loaded.extend(crate::delegate_message::children(shared));
    let fresh: Vec<String> = {
        let mut joined = shared.agent_network.joined.lock().unwrap();
        let mut closing = shared.agent_network.closing.lock().unwrap();
        closing.retain(|task| !task.is_finished());
        joined.retain(|sid, link| {
            if loaded.contains(sid) {
                return true;
            }
            if let Joined::Running { stop, task } = std::mem::replace(link, Joined::Skipped) {
                let _ = stop.send(true);
                closing.push(task);
            }
            false
        });
        let fresh = loaded
            .into_iter()
            .filter(|sid| !joined.contains_key(sid))
            .collect::<Vec<_>>();
        for sid in &fresh {
            joined.insert(sid.clone(), Joined::Skipped);
        }
        fresh
    };
    for sid in fresh {
        let Some(cwd) = shared.state.lock().unwrap().get(&sid).map(|s| s.cwd) else {
            continue;
        };
        let parent_cwd = crate::session_input::delegate_parent(&sid)
            .and_then(|parent| shared.state.lock().unwrap().get(parent))
            .map(|s| s.cwd);
        let networks = shared.cfg.agent_networks.clone();
        let resolved = tokio::task::spawn_blocking(move || {
            let own = resolve(&networks, &cwd)?;
            let parent_joins = parent_cwd
                .and_then(|cwd| resolve(&networks, &cwd))
                .is_some_and(|(_, server, _)| server.store_key() == own.1.store_key());
            Some((own, parent_joins))
        })
        .await
        .ok()
        .flatten();
        if let Some((resolved, parent_joins)) = resolved {
            let link = start(shared, &sid, resolved, parent_joins);
            let mut joined = shared.agent_network.joined.lock().unwrap();
            match joined.get_mut(&sid) {
                Some(slot) => *slot = link,
                // The session closed while its network was resolved.
                None => {
                    if let Joined::Running { stop, task } = link {
                        let _ = stop.send(true);
                        shared.agent_network.closing.lock().unwrap().push(task);
                    }
                }
            }
        }
    }
}

/// The supervisor `serve` runs: each loaded session gets its link, each
/// closed session's link closes. None without configured networks.
pub fn spawn(shared: &Arc<Shared>) -> Option<tokio::task::JoinHandle<()>> {
    if shared.cfg.agent_networks.is_empty() {
        return None;
    }
    let shared = shared.clone();
    Some(tokio::spawn(async move {
        loop {
            reconcile(&shared).await;
            tokio::time::sleep(SUPERVISE_EVERY).await;
        }
    }))
}

/// Close every registration this router holds, bounded by `within`.
pub async fn shutdown(shared: &Shared, within: Duration) {
    let mut tasks: Vec<_> = shared
        .agent_network
        .closing
        .lock()
        .unwrap()
        .drain(..)
        .collect();
    for (_, link) in shared.agent_network.joined.lock().unwrap().drain() {
        if let Joined::Running { stop, task } = link {
            let _ = stop.send(true);
            tasks.push(task);
        }
    }
    if tasks.is_empty() {
        return;
    }
    let _ = tokio::time::timeout(within, futures::future::join_all(tasks)).await;
}

/// The router sessions with a live link (tests and status).
pub fn joined_sessions(shared: &Shared) -> Vec<String> {
    shared
        .agent_network
        .joined
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, link)| matches!(link, Joined::Running { .. }))
        .map(|(sid, _)| sid.clone())
        .collect()
}

// ----------------------------------------------------------------------
// Sending (`send-input --to-agent`)
// ----------------------------------------------------------------------

fn remote_source(cfg: &Config, cwd: &Path) -> Result<Source, String> {
    let (network, server, _) = resolve(&cfg.agent_networks, cwd).ok_or(
        "this checkout joins no agent network: its repository is not in `agent_networks`, \
         or its .mcp.json does not name the network's server",
    )?;
    let broker = Broker::new(
        crate::mcp_oauth::store_root(),
        cfg.mcp_credential_command.clone(),
        None,
    );
    Ok(Source::new(broker, server, &network))
}

fn report(to: &str, message: &Value) -> Value {
    json!({
        "remote": true,
        "to": message.get("to").and_then(Value::as_str).unwrap_or(to),
        "message_id": message.get("id"),
        "client_message_id": message.get("client_message_id"),
        "mode": message.get("mode"),
        "status": message.get("status"),
        "status_reason": message.get("status_reason"),
    })
}

/// Send `message` to the agent at address `to` on the network of `cwd`,
/// from router session `sid` (its address, when it holds one, lets the
/// recipient answer). `id` makes a retry return the first message.
#[allow(clippy::too_many_arguments)]
pub async fn send_remote(
    cfg: &Config,
    state_file: &Path,
    sid: &str,
    cwd: &Path,
    to: &str,
    id: &str,
    message: &str,
    interrupt: bool,
) -> Result<Value, String> {
    let source = remote_source(cfg, cwd)?;
    let from = AddressBook::new(state_file, &source.key()).get(sid);
    send_via(&source, from.as_deref(), to, id, message, interrupt).await
}

pub async fn send_via(
    source: &Source,
    from: Option<&str>,
    to: &str,
    id: &str,
    message: &str,
    interrupt: bool,
) -> Result<Value, String> {
    let mut args = json!({
        "to": to,
        "body": message,
        "mode": if interrupt { "interrupt" } else { "queue" },
        "message_id": id,
    });
    if let Some(from) = from {
        args["from_session"] = json!(from);
    }
    let sent = source
        .call("send_agent_message", args)
        .await
        .map_err(|e| e.to_string())?;
    Ok(report(to, &sent))
}

/// The delivery status of a message this caller sent (`message_id` as
/// `send_remote` reported it).
pub async fn remote_status(
    cfg: &Config,
    cwd: &Path,
    to: &str,
    message_id: &str,
) -> Result<Value, String> {
    status_via(&remote_source(cfg, cwd)?, to, message_id).await
}

pub async fn status_via(source: &Source, to: &str, message_id: &str) -> Result<Value, String> {
    let answer = source
        .call(
            "get_agent_message_status",
            json!({"message_ids": [message_id]}),
        )
        .await
        .map_err(|e| e.to_string())?;
    answer
        .get("items")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .map(|message| report(to, message))
        .ok_or_else(|| format!("no message {message_id} sent by this caller"))
}

#[cfg(test)]
mod tests;
