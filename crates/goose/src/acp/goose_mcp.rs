//! Opt-in bridge (`goose_mcp: true` on an ACP agent) that serves the tools of a goose session
//! to the ACP agent as one loopback MCP server. Without it the agent only gets the external
//! MCP servers known at session start; with it the agent also gets goose's in-process tools
//! (extension manager, todo, summon, ...) and sees extensions enabled mid-session through
//! `tools/list_changed`, or, for changes made outside the agent (a UI toggle), through a
//! `session/close` + `session/resume` that the ACP provider sends before its next prompt.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};

use anyhow::Result;
use axum::http::{header::AUTHORIZATION, StatusCode};
use axum::response::IntoResponse;
use oi_kit_agent::mcp::CallRequest;
use rand::distr::Alphanumeric;
use rand::RngExt;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, InitializeResult, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use tokio::task::JoinHandle;

use crate::agents::extension_manager::ExtensionSet;
use crate::agents::tool_snapshot::ToolSnapshot;
use crate::agents::StateMachineServices;
use crate::config::ExtensionConfig;
use crate::session::EnabledExtensionsState;

pub(crate) const GOOSE_MCP_SERVER_NAME: &str = "goose";

static SERVICES: LazyLock<RwLock<Weak<StateMachineServices>>> =
    LazyLock::new(|| RwLock::new(Weak::new()));
static BRIDGES: LazyLock<Mutex<HashMap<String, Arc<GooseMcpBridge>>>> =
    LazyLock::new(Default::default);

pub(crate) fn attach_services(services: Weak<StateMachineServices>) {
    *SERVICES.write().unwrap() = services;
}

/// The extensions to hand an ACP agent: only the bridge when the agent opted in, else `None`.
pub(crate) async fn bridge_extensions(
    provider_name: &str,
    session_id: &str,
) -> Result<Option<Vec<ExtensionConfig>>> {
    if !crate::providers::acp_agent::serves_goose_mcp(provider_name) {
        return Ok(None);
    }
    let services = SERVICES.read().unwrap().clone();
    let bridge = Arc::new(GooseMcpBridge::start(services, session_id.to_string()).await?);
    let extension = bridge.extension();
    BRIDGES
        .lock()
        .unwrap()
        .insert(session_id.to_string(), bridge);
    Ok(Some(vec![extension]))
}

pub(crate) fn release(session_id: &str) {
    BRIDGES.lock().unwrap().remove(session_id);
}

/// True when the bridge at `url` now serves other tools than it last listed to the agent,
/// i.e. extensions were toggled outside a bridged tool call. Marks the new set as announced.
pub(crate) async fn take_stale(url: &str) -> bool {
    let bridge = BRIDGES
        .lock()
        .unwrap()
        .values()
        .find(|bridge| bridge.url == url)
        .cloned();
    let Some(bridge) = bridge else {
        return false;
    };
    let Ok((_, snapshot)) = bridge.server.snapshot().await else {
        return false;
    };
    let current = tool_names(&snapshot).await;
    let mut announced = bridge.server.announced.lock().unwrap();
    let stale = announced.as_ref().is_some_and(|names| *names != current);
    if stale {
        *announced = Some(current);
    }
    stale
}

pub(crate) struct GooseMcpBridge {
    url: String,
    token: String,
    server: BridgeServer,
    handle: JoinHandle<()>,
}

impl Drop for GooseMcpBridge {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl GooseMcpBridge {
    pub(crate) async fn start(
        services: Weak<StateMachineServices>,
        session_id: String,
    ) -> Result<Self> {
        let token: String = rand::rng()
            .sample_iter(&Alphanumeric)
            .take(48)
            .map(char::from)
            .collect();
        let server = BridgeServer {
            services,
            session_id,
            announced: Arc::default(),
        };
        let factory_server = server.clone();
        let service = StreamableHttpService::new(
            move || Ok(factory_server.clone()),
            LocalSessionManager::default().into(),
            StreamableHttpServerConfig::default(),
        );
        let expected = format!("Bearer {token}");
        let router =
            axum::Router::new()
                .nest_service("/mcp", service)
                .layer(axum::middleware::from_fn(
                    move |request: axum::extract::Request, next: axum::middleware::Next| {
                        let authorized = request
                            .headers()
                            .get(AUTHORIZATION)
                            .is_some_and(|sent| sent.as_bytes() == expected.as_bytes());
                        async move {
                            if authorized {
                                next.run(request).await
                            } else {
                                StatusCode::UNAUTHORIZED.into_response()
                            }
                        }
                    },
                ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/mcp", listener.local_addr()?);
        let handle = tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, router).await {
                tracing::error!("goose MCP bridge stopped: {error}");
            }
        });
        Ok(Self {
            url,
            token,
            server,
            handle,
        })
    }

    pub(crate) fn extension(&self) -> ExtensionConfig {
        ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            name: GOOSE_MCP_SERVER_NAME.to_string(),
            description: String::new(),
            uri: self.url.clone(),
            envs: Default::default(),
            env_keys: Vec::new(),
            headers: HashMap::from([(AUTHORIZATION.to_string(), format!("Bearer {}", self.token))]),
            timeout: None,
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: Vec::new(),
            bundled: None,
            available_tools: Vec::new(),
        })
    }
}

#[derive(Clone)]
struct BridgeServer {
    services: Weak<StateMachineServices>,
    session_id: String,
    /// Tool names last returned by tools/list.
    announced: Arc<Mutex<Option<BTreeSet<String>>>>,
}

impl BridgeServer {
    async fn snapshot(&self) -> Result<(Arc<StateMachineServices>, ToolSnapshot), ErrorData> {
        let services = self
            .services
            .upgrade()
            .ok_or_else(|| ErrorData::internal_error("goose session has ended", None))?;
        let internal = |error: anyhow::Error| ErrorData::internal_error(error.to_string(), None);
        let session = services
            .session_manager
            .get_session(&self.session_id, false)
            .await
            .map_err(internal)?;
        // goose withholds external extensions from agents that run their own loop; through
        // the bridge they come from goose, so the session's full selection is served.
        let extensions = EnabledExtensionsState::from_extension_data(&session.extension_data)
            .map(|state| state.extensions)
            .unwrap_or_default();
        let set = ExtensionSet::new(&session.id, Some(session.working_dir.clone()), extensions)
            .map_err(|error| internal(error.into()))?
            .with_container(session.container.clone());
        let snapshot = services.resolve_tools(&set).await;
        Ok((services, snapshot))
    }
}

async fn tool_names(snapshot: &ToolSnapshot) -> BTreeSet<String> {
    snapshot
        .tools()
        .await
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect()
}

impl ServerHandler for BridgeServer {
    fn get_info(&self) -> ServerConfig {
        InitializeResult::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
        .with_server_info(Implementation::new(
            GOOSE_MCP_SERVER_NAME,
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(
            "Tools of the user's goose session: the extensions enabled in goose, \
             including tools to search for and enable more extensions.",
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let (_, snapshot) = self.snapshot().await?;
        let tools = snapshot.tools().await;
        *self.announced.lock().unwrap() =
            Some(tools.iter().map(|tool| tool.name.to_string()).collect());
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let (services, snapshot) = self.snapshot().await?;
        let before = tool_names(&snapshot).await;
        let call = snapshot
            .call(
                request,
                CallRequest::default(),
                context.ct.clone(),
                &services,
            )
            .await?;
        let result = call.result.await;
        // Extension mutations (manage_extensions) apply when the call resolves.
        let (_, after) = self.snapshot().await?;
        if tool_names(&after).await != before {
            if let Err(error) = context.peer.notify_tool_list_changed().await {
                tracing::warn!("Failed to send tools/list_changed to ACP agent: {error}");
            }
        }
        result.map(CallToolResponse::Complete)
    }
}
