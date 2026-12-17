//! A consumer of oi-kit-agent running a turn against a real stdio MCP server.
//!
//! The test binary can also serve MCP over stdio for the integration tests.

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::{
    action_required_manager::ActionRequiredManager,
    extension::ExtensionConfig,
    inference::{InferenceEffect, InferenceRunner},
    machine::{EffectHandler, MachineSession, SessionLoader, StateMachine, Step},
    mcp::{
        ClientContext, ExtensionHost, ExtensionLease, ExtensionManager, ExtensionOperation,
        ExtensionSet, ExtensionSource,
    },
    operation::{Emitter, MachineEffect},
    unhandled_tool_calls::UnhandledToolCallsOperation,
};
use oi_kit_provider_types::{
    base::{MessageStream, Provider},
    conversation::{
        message::{Message, MessageContent},
        token_usage::{ProviderUsage, Usage},
        Conversation,
    },
    errors::ProviderError,
    model::ModelConfig,
};
use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolRequestParams, CallToolResult, ContentBlock, DiscoverResult, Implementation,
        InitializeResult, ProtocolVersion, ServerCapabilities, ServerConfig, Tool,
    },
    schemars, tool, tool_handler, tool_router, ErrorData, ServerHandler, ServiceExt,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const SERVER_FLAG: &str = "--mcp-server";
const HANDSHAKE_SERVER_FLAG: &str = "--handshake-server";
#[cfg(all(windows, feature = "mcp-connection-test"))]
const PROBE_LAUNCHER_FLAG: &str = "--probe-launcher";
#[cfg(all(windows, feature = "mcp-connection-test"))]
const PROBE_SERVER_FLAG: &str = "--probe-server";

#[derive(Deserialize, schemars::JsonSchema)]
struct AddParams {
    left: i64,
    right: i64,
}

#[derive(Clone)]
struct Calculator {
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl Calculator {
    #[tool(description = "Add two integers")]
    fn add(&self, Parameters(params): Parameters<AddParams>) -> Result<CallToolResult, ErrorData> {
        Ok(CallToolResult::success(vec![ContentBlock::text(
            (params.left + params.right).to_string(),
        )]))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Calculator {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

async fn serve() -> Result<()> {
    let server = Calculator {
        tool_router: Calculator::tool_router(),
    };
    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

/// The host oi-kit-agent needs for stdio and HTTP extensions: nothing.
struct Host;

impl ExtensionHost<ExtensionConfig> for Host {}

struct Extensions {
    manager: Arc<ExtensionManager<ExtensionConfig>>,
    server: ExtensionConfig,
}

#[async_trait]
impl ExtensionSource<Session, ExtensionConfig> for Extensions {
    async fn advertise(&self, session: &Session) -> Result<ExtensionLease<ExtensionConfig>> {
        let set = ExtensionSet::new(session.id.clone(), None, vec![self.server.clone()])?;
        Ok(self.manager.resolve(&set).await)
    }
}

/// Calls `calculator__add` if the model was offered it, then answers with text.
struct ScriptedProvider {
    advertised: Mutex<Vec<Vec<String>>>,
}

#[async_trait]
impl Provider for ScriptedProvider {
    fn get_name(&self) -> &str {
        "scripted"
    }

    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        self.advertised
            .lock()
            .unwrap()
            .push(tools.iter().map(|tool| tool.name.to_string()).collect());
        let reply = if messages.last().is_some_and(Message::is_tool_response) {
            Message::assistant().with_text("done")
        } else {
            Message::assistant().with_tool_request(
                "call-1",
                Ok(CallToolRequestParams::new("calculator__add")
                    .with_arguments(json!({"left": 2, "right": 3}).as_object().unwrap().clone())),
            )
        };
        let usage = ProviderUsage::new("scripted-model".to_string(), Usage::default());
        Ok(Box::pin(futures::stream::once(async move {
            Ok((Some(reply), Some(usage)))
        })))
    }
}

enum Effect {
    Message(Box<Message>),
    Usage,
}

impl From<Message> for Effect {
    fn from(message: Message) -> Self {
        Effect::Message(Box::new(message))
    }
}

impl InferenceEffect for Effect {
    fn record_usage(_usage: ProviderUsage) -> Self {
        Effect::Usage
    }
}

impl MachineEffect for Effect {
    fn ensure_message_ids(&mut self) {
        if let Effect::Message(message) = self {
            if message.id.is_none() {
                **message = message.as_ref().clone().with_generated_id_if_missing();
            }
        }
    }
}

#[derive(Clone)]
struct Session {
    id: String,
    conversation: Conversation,
}

impl MachineSession for Session {
    fn id(&self) -> &str {
        &self.id
    }

    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.conversation)
    }
}

struct Store {
    session: Mutex<Session>,
}

#[async_trait]
impl SessionLoader<Session> for Store {
    async fn load(&self, _session_id: &str) -> Result<Session> {
        Ok(self.session.lock().unwrap().clone())
    }
}

#[async_trait]
impl EffectHandler<Session, Effect> for Store {
    async fn apply_effects(
        &self,
        _session: &Session,
        effects: &mut [Effect],
        _emit: &Emitter,
    ) -> Result<()> {
        let mut session = self.session.lock().unwrap();
        for effect in effects {
            if let Effect::Message(message) = effect {
                session.conversation.push(message.as_ref().clone());
            }
        }
        Ok(())
    }
}

async fn runs_a_turn_against_a_stdio_server() -> Result<()> {
    let server = ExtensionConfig::stdio(
        "calculator".to_string(),
        std::env::current_exe()?.to_string_lossy().into_owned(),
        String::new(),
        30u64,
    )
    .with_args([SERVER_FLAG]);
    let manager = Arc::new(ExtensionManager::new(
        Arc::new(Host),
        Arc::new(ActionRequiredManager::new()),
        ClientContext::new("oi-kit-agent-test", "1.0.0"),
    ));
    let provider = Arc::new(ScriptedProvider {
        advertised: Mutex::default(),
    });
    let cancel = CancellationToken::new();
    let machine = StateMachine::<Session, Effect>::new(
        vec![
            Step::Operation(Arc::new(ExtensionOperation::new(Arc::new(Extensions {
                manager: Arc::clone(&manager),
                server,
            })))),
            Step::Operation(Arc::new(UnhandledToolCallsOperation::new())),
            Step::Inference(Arc::new(InferenceRunner::new(
                provider.clone(),
                ModelConfig::new("scripted-model"),
            ))),
        ],
        cancel.clone(),
    );
    let store = Store {
        session: Mutex::new(Session {
            id: "consumer".to_string(),
            conversation: Conversation::new_unvalidated([Message::user().with_text("add 2 and 3")]),
        }),
    };
    let (tx, _rx) = mpsc::unbounded_channel();

    let session = machine
        .run(&store, "consumer", &Emitter::new(tx, cancel))
        .await?;
    manager.release("consumer").await;

    assert_eq!(
        *provider.advertised.lock().unwrap(),
        vec![vec!["calculator__add".to_string()]; 2]
    );
    let messages = session.conversation.messages();
    let response = messages
        .iter()
        .flat_map(|message| &message.content)
        .find_map(MessageContent::as_tool_response)
        .expect("the call was answered");
    assert_eq!(response.id, "call-1");
    let result = response.tool_result.as_ref().expect("the call succeeded");
    assert_eq!(result.is_error, Some(false));
    assert_eq!(
        result.content[0].as_text().map(|text| text.text.as_str()),
        Some("5")
    );
    let MessageContent::Text(reply) = &messages.last().unwrap().content[0] else {
        panic!("the turn ends with the model's reply");
    };
    assert_eq!(reply.text, "done");
    Ok(())
}

fn serve_handshake(mode: &str, trace_path: &Path) -> Result<()> {
    let mut trace = OpenOptions::new()
        .create(true)
        .append(true)
        .open(trace_path)?;
    let mut output = io::stdout().lock();
    let capabilities = ServerCapabilities::builder().enable_tools().build();
    for line in io::stdin().lock().lines() {
        let request: serde_json::Value = serde_json::from_str(&line?)?;
        let id = &request["id"];
        if id.is_null() {
            continue;
        }
        let method = request["method"].as_str().unwrap();
        writeln!(trace, "{} {method}", std::process::id())?;

        let response = match method {
            "server/discover" => match mode {
                "exit" | "failed-restart" => return Ok(()),
                "timeout" => continue,
                "modern" => json!({"result": DiscoverResult::new(
                    vec![ProtocolVersion::V_2026_07_28], capabilities.clone()
                )}),
                "method-not-found" => json!({"error": {"code": -32601, "message": "unsupported"}}),
                "invalid-params" | "reply-then-exit" => {
                    json!({"error": {"code": -32602, "message": "expected initialize"}})
                }
                _ => anyhow::bail!("unexpected handshake fixture mode {mode}"),
            },
            "initialize" if mode == "failed-restart" => {
                json!({"error": {"code": -32602, "message": "fixture rejected initialize"}})
            }
            "initialize" => {
                assert_eq!(request["params"]["protocolVersion"], "2025-11-25");
                json!({"result": InitializeResult::new(capabilities.clone())
                    .with_protocol_version(ProtocolVersion::V_2025_11_25)
                    .with_server_info(Implementation::new("handshake-fixture", "1.0.0"))})
            }
            "tools/list" => {
                json!({"result": {"tools": [{"name": "fixture", "inputSchema": {"type": "object"}}]}})
            }
            _ => anyhow::bail!("unexpected fixture request {method}"),
        };
        let mut response = response;
        response["jsonrpc"] = json!("2.0");
        response["id"] = id.clone();
        writeln!(output, "{response}")?;
        output.flush()?;
        if method == "server/discover" && mode == "reply-then-exit" {
            return Ok(());
        }
    }
    Ok(())
}

async fn checks_stdio_handshake(mode: &str, expected: &[&str], restarts: bool) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let trace_path = scratch.path().join("requests.txt");
    let config = ExtensionConfig::stdio(
        "fixture".to_owned(),
        std::env::current_exe()?.to_string_lossy().into_owned(),
        String::new(),
        15u64,
    )
    .with_args([HANDSHAKE_SERVER_FLAG, mode, trace_path.to_str().unwrap()]);
    let manager = Arc::new(ExtensionManager::new(
        Arc::new(Host),
        Arc::new(ActionRequiredManager::new()),
        ClientContext::new("oi-kit-agent-test", "1.0.0"),
    ));
    let started = manager
        .enable(mode, config.clone(), scratch.path(), None, async { Ok(()) })
        .await;
    if mode == "failed-restart" {
        let error = started
            .expect_err("the fresh child refuses initialize")
            .to_string();
        assert!(
            error.contains("Restart with legacy initialize failed"),
            "{error}"
        );
        assert!(error.contains("fixture rejected initialize"), "{error}");
    } else {
        started?;
        let set = ExtensionSet::new(mode, Some(scratch.path().to_path_buf()), vec![config])?;
        let tools = manager
            .resolve(&set)
            .await
            .list_tools_from_extension("fixture", CancellationToken::new())
            .await?;
        assert_eq!(tools.tools[0].name.as_ref(), "fixture");
    }
    manager.release(mode).await;

    let trace_text = fs::read_to_string(trace_path)?;
    let (pids, methods): (Vec<_>, Vec<_>) = trace_text
        .lines()
        .map(|line| line.split_once(' ').unwrap())
        .unzip();
    assert_eq!(methods, expected, "{mode}");
    assert_eq!(pids[0] != pids[1], restarts, "{mode} process IDs: {pids:?}");
    assert!(
        pids[1..].iter().all(|pid| *pid == pids[1]),
        "{mode}: {pids:?}"
    );
    Ok(())
}

#[cfg(feature = "mcp-connection-test")]
async fn retries_legacy_stdio_handshake_in_probe() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let trace_path = scratch.path().join("requests.txt");
    let config = ExtensionConfig::stdio(
        "fixture".to_owned(),
        std::env::current_exe()?.to_string_lossy().into_owned(),
        String::new(),
        15u64,
    )
    .with_args([HANDSHAKE_SERVER_FLAG, "exit", trace_path.to_str().unwrap()]);
    let client = ClientContext::new("oi-kit-agent-test", "1.0.0");
    let manager = Arc::new(ExtensionManager::new(
        Arc::new(Host),
        Arc::new(ActionRequiredManager::new()),
        client.clone(),
    ));

    let version = manager.test_connection(&config, &client, false).await?;
    assert_eq!(version, ProtocolVersion::V_2025_11_25);

    let trace = fs::read_to_string(trace_path)?;
    let (pids, methods): (Vec<_>, Vec<_>) = trace
        .lines()
        .map(|line| line.split_once(' ').unwrap())
        .unzip();
    assert_eq!(methods, ["server/discover", "initialize"]);
    assert_ne!(pids[0], pids[1]);
    Ok(())
}

#[cfg(all(windows, feature = "mcp-connection-test"))]
async fn stops_windows_probe_tree_on_timeout() -> Result<()> {
    use anyhow::Context;
    use tokio::io::AsyncReadExt;

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = listener.local_addr()?.to_string();
    let config = ExtensionConfig::stdio(
        "fixture".to_owned(),
        std::env::current_exe()?.to_string_lossy().into_owned(),
        String::new(),
        3u64,
    )
    .with_args([PROBE_LAUNCHER_FLAG, &address]);
    let client = ClientContext::new("oi-kit-agent-test", "1.0.0");
    let manager = Arc::new(ExtensionManager::new(
        Arc::new(Host),
        Arc::new(ActionRequiredManager::new()),
        client.clone(),
    ));
    let probe = tokio::spawn(async move { manager.test_connection(&config, &client, false).await });

    // Only the descendant holds this connection. Its closure proves the
    // launcher did not leave it running after the probe timed out.
    let (mut server, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .context("probe descendant did not start")??;
    let error = probe.await?.expect_err("the probe must time out");
    assert!(error.to_string().contains("timed out"), "{error}");
    let closed = tokio::time::timeout(Duration::from_secs(3), server.read(&mut [0]))
        .await
        .context("probe descendant survived the timeout")?;
    match closed {
        Ok(0) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::ConnectionReset => Ok(()),
        _ => anyhow::bail!("expected the descendant's connection to close, got {closed:?}"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.first().map(String::as_str) {
        Some(SERVER_FLAG) => return serve().await,
        Some(HANDSHAKE_SERVER_FLAG) => return serve_handshake(&args[1], Path::new(&args[2])),
        #[cfg(all(windows, feature = "mcp-connection-test"))]
        Some(PROBE_LAUNCHER_FLAG) => {
            use std::process::{Command, Stdio};

            Command::new(std::env::current_exe()?)
                .args([PROBE_SERVER_FLAG, &args[1]])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            return Ok(());
        }
        #[cfg(all(windows, feature = "mcp-connection-test"))]
        Some(PROBE_SERVER_FLAG) => {
            use std::io::Read;

            let mut connection = std::net::TcpStream::connect(&args[1])?;
            connection.set_read_timeout(Some(Duration::from_secs(15)))?;
            connection.read(&mut [0])?;
            return Ok(());
        }
        _ => {}
    }
    runs_a_turn_against_a_stdio_server().await?;
    println!("test runs_a_turn_against_a_stdio_server ... ok");
    let legacy = ["server/discover", "initialize", "tools/list"];
    tokio::time::timeout(Duration::from_secs(25), async {
        for (mode, restarts) in [
            ("exit", true),
            ("reply-then-exit", true),
            ("method-not-found", false),
            ("invalid-params", false),
            ("timeout", false),
        ] {
            checks_stdio_handshake(mode, &legacy, restarts).await?;
            println!("test stdio_handshake_{mode} ... ok");
        }
        checks_stdio_handshake("modern", &["server/discover", "tools/list"], false).await?;
        println!("test stdio_handshake_modern ... ok");
        checks_stdio_handshake("failed-restart", &["server/discover", "initialize"], true).await?;
        println!("test stdio_handshake_failed-restart ... ok");
        #[cfg(feature = "mcp-connection-test")]
        {
            retries_legacy_stdio_handshake_in_probe().await?;
            println!("test retries_legacy_stdio_handshake_in_probe ... ok");
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    #[cfg(all(windows, feature = "mcp-connection-test"))]
    {
        stops_windows_probe_tree_on_timeout().await?;
        println!("test stops_windows_probe_tree_on_timeout ... ok");
    }
    Ok(())
}
