use crate::action_required_manager::{ActionRequiredManager, ElicitationOutcome};
use crate::mcp::{ToolCallNotificationEmitter, TraceContextInjector};

pub const SESSION_ID_HEADER: &str = "agent-session-id";
pub const TOOL_CALL_REQUEST_ID_HEADER: &str = "agent-tool-call-request-id";
pub const WORKING_DIR_HEADER: &str = "agent-working-dir";

#[expect(deprecated)]
use rmcp::model::{
    ElicitRequestParams, ElicitResult, ListRootsResult, LoggingMessageNotification, Root,
};
use rmcp::model::{
    ElicitationAction, ElicitationCapability, ErrorCode, ExtensionCapabilities, Extensions,
    FormElicitationCapability, JsonObject, MetaObject,
};
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResult, CancelledNotificationParam, ClientCapabilities,
        ClientConfig, ClientRequest, GetPromptRequestParams, GetPromptResult, GetSkillRequest,
        GetSkillRequestParams, GetSkillResult, Implementation, InitializeRequestParams,
        InitializeResult, ListPromptsResult, ListResourcesResult, ListSkillsResult,
        ListToolsResult, Notification, PaginatedRequestParams, ProtocolVersion,
        ReadResourceRequestParams, ReadResourceResult, Request, RequestId, RequestOptionalParam,
        ServerNotification, ServerResult,
    },
    service::{
        ClientInitializeError, ClientLifecycleMode, ClientServiceExt, PeerRequestOptions,
        RequestContext, RequestHandle, RunningService, ServiceRole,
    },
    transport::IntoTransport,
    ClientHandler, ErrorData, Peer, RoleClient, ServiceError,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};
use tokio::sync::{
    mpsc::{self, Sender},
    Mutex,
};
use tokio_util::sync::CancellationToken;

pub type BoxError = Box<dyn std::error::Error + Sync + Send>;

pub type Error = rmcp::ServiceError;

const MCP_APPS_UI_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";
const MCP_APPS_UI_MIME_TYPE: &str = "text/html;profile=mcp-app";

fn default_mcp_apps_ui_extensions() -> ExtensionCapabilities {
    let mut extensions = ExtensionCapabilities::new();
    let mut ui_extension_settings = JsonObject::new();
    ui_extension_settings.insert(
        "mimeTypes".to_string(),
        serde_json::json!([MCP_APPS_UI_MIME_TYPE]),
    );
    extensions.insert(MCP_APPS_UI_EXTENSION_ID.to_string(), ui_extension_settings);
    extensions
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GooseMcpHostInfo {
    pub explicit_extensions: bool,
    pub extensions: ExtensionCapabilities,
    pub client_name: Option<String>,
    pub client_version: Option<String>,
}

impl GooseMcpHostInfo {
    pub fn mcpui_enabled(&self) -> bool {
        self.extensions.contains_key(MCP_APPS_UI_EXTENSION_ID)
    }
}

#[derive(Clone)]
pub struct McpCallContext {
    pub session_id: String,
    pub working_dir: Option<PathBuf>,
    pub tool_call_request_id: Option<String>,
    notification_emitter: Option<ToolCallNotificationEmitter>,
}

impl McpCallContext {
    pub fn new(
        session_id: String,
        working_dir: Option<PathBuf>,
        tool_call_request_id: Option<String>,
    ) -> Self {
        Self {
            session_id,
            working_dir,
            tool_call_request_id,
            notification_emitter: None,
        }
    }
    pub fn working_dir_str(&self) -> Option<&str> {
        self.working_dir.as_ref().and_then(|path| path.to_str())
    }
    pub fn with_notification_emitter(mut self, emitter: ToolCallNotificationEmitter) -> Self {
        self.notification_emitter = Some(emitter);
        self
    }
    pub fn notification_emitter(&self) -> Option<&ToolCallNotificationEmitter> {
        self.notification_emitter.as_ref()
    }
}

#[async_trait::async_trait]
pub trait McpClientTrait: Send + Sync {
    async fn list_tools(
        &self,
        session_id: &str,
        next_cursor: Option<String>,
        cancel_token: CancellationToken,
    ) -> Result<ListToolsResult, Error>;

    async fn call_tool(
        &self,
        ctx: &McpCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error>;

    fn get_info(&self) -> Option<&InitializeResult>;

    #[cfg(feature = "mcp-connection-test")]
    /// Close the transport and allow a stateful server to release its session.
    async fn shutdown(&self) {}

    async fn list_resources(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListResourcesResult, Error> {
        Err(Error::TransportClosed)
    }

    async fn read_resource(
        &self,
        _session_id: &str,
        _uri: &str,
        _cancel_token: CancellationToken,
    ) -> Result<ReadResourceResult, Error> {
        Err(Error::TransportClosed)
    }

    async fn list_prompts(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListPromptsResult, Error> {
        Err(Error::TransportClosed)
    }

    async fn get_prompt(
        &self,
        _session_id: &str,
        _name: &str,
        _arguments: Value,
        _cancel_token: CancellationToken,
    ) -> Result<GetPromptResult, Error> {
        Err(Error::TransportClosed)
    }

    async fn list_skills(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListSkillsResult, Error> {
        Err(Error::TransportClosed)
    }

    async fn get_skill(
        &self,
        _session_id: &str,
        _uri: &str,
        _cancel_token: CancellationToken,
    ) -> Result<GetSkillResult, Error> {
        Err(Error::TransportClosed)
    }

    /// Skill files are served over `resources/read`, so a server that declares
    /// the skills extension without resources cannot serve any skill.
    fn supports_skills(&self) -> bool {
        self.get_info().is_some_and(|info| {
            info.capabilities.resources.is_some() && info.capabilities.supports_skills()
        })
    }

    async fn subscribe(&self) -> mpsc::Receiver<ServerNotification> {
        mpsc::channel(1).1
    }
}

struct ActiveToolCallGuard {
    active_tool_calls: Arc<StdMutex<HashMap<String, Vec<String>>>>,
    session_id: String,
    tool_call_request_id: String,
}

impl Drop for ActiveToolCallGuard {
    fn drop(&mut self) {
        let mut active_tool_calls = self
            .active_tool_calls
            .lock()
            .expect("active_tool_calls mutex poisoned");
        if let Some(calls) = active_tool_calls.get_mut(&self.session_id) {
            if let Some(pos) = calls.iter().position(|id| id == &self.tool_call_request_id) {
                calls.remove(pos);
            }
            if calls.is_empty() {
                active_tool_calls.remove(&self.session_id);
            }
        }
    }
}

pub struct GooseClient {
    notification_handlers: Arc<Mutex<Vec<Sender<ServerNotification>>>>,
    session_id: Mutex<Option<String>>,
    active_tool_calls: Arc<StdMutex<HashMap<String, Vec<String>>>>,
    client_name: String,
    client_version: String,
    capabilities: GooseMcpClientCapabilities,
    working_dir: PathBuf,
    action_required: Arc<ActionRequiredManager>,
    tools_version: Arc<AtomicU64>,
}

impl GooseClient {
    fn new(
        handlers: Arc<Mutex<Vec<Sender<ServerNotification>>>>,
        client_name: String,
        client_version: String,
        capabilities: GooseMcpClientCapabilities,
        working_dir: PathBuf,
        action_required: Arc<ActionRequiredManager>,
        tools_version: Arc<AtomicU64>,
    ) -> Self {
        GooseClient {
            notification_handlers: handlers,
            session_id: Mutex::new(None),
            active_tool_calls: Arc::new(StdMutex::new(HashMap::new())),
            client_name,
            client_version,
            capabilities,
            working_dir,
            action_required,
            tools_version,
        }
    }

    async fn set_session_id(&self, session_id: &str) {
        let mut slot = self.session_id.lock().await;
        assert!(
            slot.as_deref().is_none_or(|s| s == session_id),
            "McpClient received requests from different sessions"
        );
        *slot = Some(session_id.to_string());
    }

    fn handle_tool_list_changed(&self) {
        self.tools_version.fetch_add(1, Ordering::SeqCst);
    }

    async fn current_session_id(&self) -> Option<String> {
        self.session_id.lock().await.clone()
    }

    fn register_active_tool_call(
        &self,
        session_id: &str,
        tool_call_request_id: &str,
    ) -> ActiveToolCallGuard {
        self.active_tool_calls
            .lock()
            .expect("active_tool_calls mutex poisoned")
            .entry(session_id.to_string())
            .or_default()
            .push(tool_call_request_id.to_string());
        ActiveToolCallGuard {
            active_tool_calls: self.active_tool_calls.clone(),
            session_id: session_id.to_string(),
            tool_call_request_id: tool_call_request_id.to_string(),
        }
    }

    fn resolve_tool_call_request_id(
        &self,
        session_id: &str,
        meta: &MetaObject,
    ) -> Result<String, ErrorData> {
        let active_tool_calls = self
            .active_tool_calls
            .lock()
            .expect("active_tool_calls mutex poisoned");
        let calls = active_tool_calls.get(session_id).map(Vec::as_slice);
        // An echoed ID can only select a call on this MCP connection.
        if let Some(tool_call_request_id) = meta_value(meta, TOOL_CALL_REQUEST_ID_HEADER) {
            return if calls.is_some_and(|calls| calls.contains(&tool_call_request_id)) {
                Ok(tool_call_request_id)
            } else {
                Err(ErrorData::new(
                    ErrorCode::INTERNAL_ERROR,
                    "Elicitation tool call is not active on this MCP connection",
                    None,
                ))
            };
        }

        match calls {
            Some([tool_call_request_id]) => Ok(tool_call_request_id.clone()),
            Some(calls) if calls.len() > 1 => Err(ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                "Cannot correlate elicitation request: multiple tool calls are active and the \
                 server did not echo the tool call request id",
                None,
            )),
            _ => Err(ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                "Could not resolve tool call request id for elicitation request",
                None,
            )),
        }
    }

    fn resolved_extensions(&self) -> ExtensionCapabilities {
        if let Some(host_info) = &self.capabilities.host_info {
            if host_info.explicit_extensions {
                return host_info.extensions.clone();
            }
        }

        if self.capabilities.mcpui {
            return default_mcp_apps_ui_extensions();
        }

        ExtensionCapabilities::new()
    }

    fn resolved_client_info(&self) -> Implementation {
        let name = self
            .capabilities
            .host_info
            .as_ref()
            .and_then(|host_info| host_info.client_name.clone())
            .unwrap_or_else(|| self.client_name.clone());
        let version = self
            .capabilities
            .host_info
            .as_ref()
            .and_then(|host_info| host_info.client_version.clone())
            .unwrap_or_else(|| self.client_version.clone());

        Implementation::new(name, version)
    }
}

fn meta_value(meta: &MetaObject, key: &str) -> Option<String> {
    meta.0
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .and_then(|(_, value)| value.as_str())
        .map(str::to_string)
}

#[expect(deprecated)]
fn working_dir_roots(dir: &std::path::Path) -> ListRootsResult {
    let uri = url::Url::from_file_path(dir)
        .map(|u| u.to_string())
        .unwrap_or_else(|()| format!("file://{}", dir.display()));
    ListRootsResult::new(vec![Root::new(uri).with_name("working_directory")])
}

/// Fan out a notification to all subscribers, dropping senders whose receivers are gone.
fn fan_out_notification(
    handlers: &mut Vec<Sender<ServerNotification>>,
    notification: ServerNotification,
) {
    handlers.retain(|handler| match handler.try_send(notification.clone()) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(_)) => true,
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    });
}

impl ClientHandler for GooseClient {
    #[expect(deprecated)]
    async fn list_roots(
        &self,
        _context: RequestContext<RoleClient>,
    ) -> Result<ListRootsResult, ErrorData> {
        Ok(working_dir_roots(&self.working_dir))
    }

    async fn on_progress(
        &self,
        params: rmcp::model::ProgressNotificationParam,
        context: rmcp::service::NotificationContext<rmcp::RoleClient>,
    ) {
        let mut not = Notification::new(params);
        not.extensions = context.extensions;
        fan_out_notification(
            &mut *self.notification_handlers.lock().await,
            ServerNotification::ProgressNotification(not),
        );
    }

    async fn on_tool_list_changed(&self, _context: rmcp::service::NotificationContext<RoleClient>) {
        self.handle_tool_list_changed();
    }

    #[expect(deprecated)]
    async fn on_logging_message(
        &self,
        params: rmcp::model::LoggingMessageNotificationParam,
        context: rmcp::service::NotificationContext<rmcp::RoleClient>,
    ) {
        let mut notification = LoggingMessageNotification::new(params);
        notification.extensions = context.extensions;
        fan_out_notification(
            &mut *self.notification_handlers.lock().await,
            ServerNotification::LoggingMessageNotification(notification),
        );
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        if let Some(handler) = &self.capabilities.elicitation_handler {
            return Ok(handler(&request));
        }

        let session_id = self.current_session_id().await.ok_or_else(|| {
            ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                "Could not resolve session id for elicitation request",
                None,
            )
        })?;
        let tool_call_request_id = self.resolve_tool_call_request_id(&session_id, &context.meta)?;

        let (message, schema_value) = match &request {
            ElicitRequestParams::FormElicitationParams {
                message,
                requested_schema,
                ..
            } => {
                let schema_value = serde_json::to_value(requested_schema).map_err(|e| {
                    ErrorData::new(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to serialize elicitation schema: {}", e),
                        None,
                    )
                })?;
                (message.clone(), schema_value)
            }
            ElicitRequestParams::UrlElicitationParams { message, url, .. } => {
                (message.clone(), serde_json::json!({ "url": url }))
            }
            _ => (String::new(), serde_json::json!({})),
        };

        self.action_required
            .request_and_wait_with_cancellation(
                session_id,
                tool_call_request_id,
                message,
                schema_value,
                Duration::from_secs(300),
                context.ct,
            )
            .await
            .map(|response| match response {
                ElicitationOutcome::Accept(user_data) => {
                    ElicitResult::new(ElicitationAction::Accept).with_content(user_data)
                }
                ElicitationOutcome::Decline => ElicitResult::new(ElicitationAction::Decline),
                ElicitationOutcome::Cancel => ElicitResult::new(ElicitationAction::Cancel),
            })
            .map_err(|e| {
                ErrorData::new(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Elicitation request timed out or failed: {}", e),
                    None,
                )
            })
    }

    fn get_info(&self) -> ClientConfig {
        let extensions = self.resolved_extensions();

        InitializeRequestParams::new(
            #[expect(deprecated)]
            ClientCapabilities::builder()
                .enable_roots()
                .enable_extensions_with(extensions)
                .enable_elicitation_with(
                    ElicitationCapability::new().with_form(FormElicitationCapability::new()),
                )
                .build(),
            self.resolved_client_info(),
        )
        .with_protocol_version(
            self.capabilities
                .protocol_version
                .clone()
                .unwrap_or_default(),
        )
    }
}

pub type ElicitationHandler = Arc<dyn Fn(&ElicitRequestParams) -> ElicitResult + Send + Sync>;

#[derive(Clone, Default)]
pub struct GooseMcpClientCapabilities {
    pub mcpui: bool,
    pub host_info: Option<GooseMcpHostInfo>,
    pub elicitation_handler: Option<ElicitationHandler>,
    pub protocol_version: Option<ProtocolVersion>,
}

impl std::fmt::Debug for GooseMcpClientCapabilities {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GooseMcpClientCapabilities")
            .field("mcpui", &self.mcpui)
            .field("host_info", &self.host_info)
            .field("elicitation_handler", &self.elicitation_handler.is_some())
            .field("protocol_version", &self.protocol_version)
            .finish()
    }
}

#[derive(Clone)]
pub struct ConnectContext {
    pub timeout: Duration,
    pub client_name: String,
    pub client_version: String,
    pub capabilities: GooseMcpClientCapabilities,
    pub working_dir: PathBuf,
    pub docker_container: Option<String>,
    pub action_required: Arc<ActionRequiredManager>,
    pub tools_version: Arc<AtomicU64>,
    pub trace_context: Option<TraceContextInjector>,
}

/// The MCP client is the interface for MCP operations.
pub struct McpClient {
    client: Mutex<Arc<RunningService<RoleClient, GooseClient>>>,
    notification_subscribers: Arc<Mutex<Vec<mpsc::Sender<ServerNotification>>>>,
    server_info: Option<InitializeResult>,
    timeout: std::time::Duration,
    docker_container: Option<String>,
    trace_context: Option<TraceContextInjector>,
}

impl McpClient {
    pub async fn connect<T, E, A>(
        transport: T,
        ctx: ConnectContext,
    ) -> Result<Self, Box<ClientInitializeError>>
    where
        T: IntoTransport<RoleClient, E, A>,
        E: std::error::Error + From<std::io::Error> + Send + Sync + 'static,
    {
        let ConnectContext {
            timeout,
            client_name,
            client_version,
            capabilities,
            working_dir,
            docker_container,
            action_required,
            tools_version,
            trace_context,
        } = ctx;
        let notification_subscribers =
            Arc::new(Mutex::new(Vec::<mpsc::Sender<ServerNotification>>::new()));

        let client = GooseClient::new(
            notification_subscribers.clone(),
            client_name.clone(),
            client_version,
            capabilities.clone(),
            working_dir,
            action_required,
            tools_version,
        );
        let client: rmcp::service::RunningService<rmcp::RoleClient, GooseClient> =
            if let Some(protocol_version) = capabilities.protocol_version {
                let lifecycle = if protocol_version >= ProtocolVersion::STANDARD_HEADERS {
                    ClientLifecycleMode::Discover {
                        preferred_versions: vec![protocol_version],
                    }
                } else {
                    ClientLifecycleMode::Initialize
                };
                client.serve_with_lifecycle(transport, lifecycle).await?
            } else {
                client
                    .serve_with_lifecycle(
                        transport,
                        ClientLifecycleMode::Auto {
                            preferred_versions: vec![
                                ProtocolVersion::V_2026_07_28,
                                ProtocolVersion::V_2025_11_25,
                            ],
                            legacy_version: Some(ProtocolVersion::V_2025_11_25),
                        },
                    )
                    .await?
            };
        let server_info = client.peer_info().map(|info| {
            let mut initialize_result = InitializeResult::new(info.capabilities.clone())
                .with_protocol_version(info.protocol_version.clone());
            if let Some(server_info) = &info.server_info {
                initialize_result = initialize_result.with_server_info(server_info.clone());
            }
            initialize_result.instructions = info.instructions.clone();
            initialize_result.meta = info.meta.clone();
            initialize_result
        });

        Ok(Self {
            client: Mutex::new(Arc::new(client)),
            notification_subscribers,
            server_info,
            timeout,
            docker_container,
            trace_context,
        })
    }

    pub fn docker_container(&self) -> Option<&str> {
        self.docker_container.as_deref()
    }

    async fn send_request_with_context(
        &self,
        session_id: &str,
        working_dir: Option<&str>,
        tool_call_request_id: Option<&str>,
        request: ClientRequest,
        cancel_token: CancellationToken,
    ) -> Result<ServerResult, Error> {
        let request = inject_call_trace_context(
            inject_session_context_into_request(
                request,
                Some(session_id),
                working_dir,
                tool_call_request_id,
            ),
            self.trace_context,
        );
        let active_tool_call = tool_call_request_id.filter(|id| !id.is_empty());
        // The inner mutex is held only for the send; the actual response wait
        // happens outside the lock so concurrent calls can overlap. The guard
        // unregisters the active tool call on drop, covering cancellation and
        // dropped reply streams as well as normal completion.
        let (handle, _active_tool_call_guard) = {
            let client = self.client.lock().await;
            client.service().set_session_id(session_id).await;
            let guard = active_tool_call.map(|tool_call_request_id| {
                client
                    .service()
                    .register_active_tool_call(session_id, tool_call_request_id)
            });
            let handle = client
                .send_cancellable_request(request, PeerRequestOptions::no_options())
                .await?;
            (handle, guard)
        };

        await_response(handle, self.timeout, &cancel_token).await
    }
}

async fn await_response(
    handle: RequestHandle<RoleClient>,
    timeout: Duration,
    cancel_token: &CancellationToken,
) -> Result<<RoleClient as ServiceRole>::PeerResp, ServiceError> {
    let receiver = handle.rx;
    let peer = handle.peer;
    let request_id = handle.id;
    tokio::select! {
        result = receiver => {
            result.map_err(|_e| ServiceError::TransportClosed)?
        }
        _ = tokio::time::sleep(timeout) => {
            send_cancel_message(&peer, request_id, Some("timed out".to_owned())).await?;
            Err(ServiceError::Timeout{timeout})
        }
        _ = cancel_token.cancelled() => {
            send_cancel_message(&peer, request_id, Some("operation cancelled".to_owned())).await?;
            Err(ServiceError::Cancelled { reason: None })
        }
    }
}

async fn send_cancel_message(
    peer: &Peer<RoleClient>,
    request_id: RequestId,
    reason: Option<String>,
) -> Result<(), ServiceError> {
    peer.send_notification(
        Notification::new(CancelledNotificationParam::new(Some(request_id), reason)).into(),
    )
    .await
}

#[async_trait::async_trait]
impl McpClientTrait for McpClient {
    #[cfg(feature = "mcp-connection-test")]
    async fn shutdown(&self) {
        let mut client = self.client.lock().await;
        if let Some(service) = Arc::get_mut(&mut *client) {
            let _ = service.close().await;
        } else {
            client.cancellation_token().cancel();
        }
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        self.server_info.as_ref()
    }

    async fn list_resources(
        &self,
        session_id: &str,
        cursor: Option<String>,
        cancel_token: CancellationToken,
    ) -> Result<ListResourcesResult, Error> {
        let res = self
            .send_request_with_context(
                session_id,
                None,
                None,
                ClientRequest::ListResourcesRequest(RequestOptionalParam::with_param(
                    PaginatedRequestParams::default().with_cursor(cursor),
                )),
                cancel_token,
            )
            .await?;

        match res {
            ServerResult::ListResourcesResult(result) => Ok(result),
            _ => Err(ServiceError::UnexpectedResponse),
        }
    }

    async fn read_resource(
        &self,
        session_id: &str,
        uri: &str,
        cancel_token: CancellationToken,
    ) -> Result<ReadResourceResult, Error> {
        let params = ReadResourceRequestParams::new(uri.to_string());
        let client = self.client.lock().await.clone();
        if client
            .peer_info()
            .is_some_and(|info| info.protocol_version == ProtocolVersion::V_2026_07_28)
        {
            client.service().set_session_id(session_id).await;
            return tokio::select! {
                result = client.read_resource(params) => result,
                _ = tokio::time::sleep(self.timeout) => Err(ServiceError::Timeout { timeout: self.timeout }),
                _ = cancel_token.cancelled() => Err(ServiceError::Cancelled { reason: None }),
            };
        }
        drop(client);

        let res = self
            .send_request_with_context(
                session_id,
                None,
                None,
                ClientRequest::ReadResourceRequest(Request::new(params)),
                cancel_token,
            )
            .await?;

        match res {
            ServerResult::ReadResourceResult(result) => Ok(result),
            _ => Err(ServiceError::UnexpectedResponse),
        }
    }

    async fn list_tools(
        &self,
        session_id: &str,
        cursor: Option<String>,
        cancel_token: CancellationToken,
    ) -> Result<ListToolsResult, Error> {
        let res = self
            .send_request_with_context(
                session_id,
                None,
                None,
                ClientRequest::ListToolsRequest(RequestOptionalParam::with_param(
                    PaginatedRequestParams::default().with_cursor(cursor),
                )),
                cancel_token,
            )
            .await?;

        match res {
            ServerResult::ListToolsResult(result) => Ok(result),
            _ => Err(ServiceError::UnexpectedResponse),
        }
    }

    async fn call_tool(
        &self,
        ctx: &McpCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        let mut params = CallToolRequestParams::new(name.to_string());
        if let Some(args) = arguments {
            params = params.with_arguments(args);
        }
        let protocol_version = {
            let client = self.client.lock().await;
            client.peer_info().map(|info| info.protocol_version.clone())
        };
        if protocol_version.as_ref() == Some(&ProtocolVersion::V_2026_07_28) {
            let extensions = inject_trace_context(
                inject_session_context_into_extensions(
                    Extensions::new(),
                    Some(&ctx.session_id),
                    ctx.working_dir_str(),
                    ctx.tool_call_request_id.as_deref(),
                ),
                self.trace_context,
            );
            if let Some(meta) = extensions.get::<MetaObject>() {
                params.meta.get_or_insert_default().0 .0.extend(
                    meta.0
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone())),
                );
            }
            let client = self.client.lock().await.clone();
            client.service().set_session_id(&ctx.session_id).await;
            let _active_tool_call_guard = ctx
                .tool_call_request_id
                .as_deref()
                .filter(|id| !id.is_empty())
                .map(|tool_call_request_id| {
                    client
                        .service()
                        .register_active_tool_call(&ctx.session_id, tool_call_request_id)
                });
            return tokio::select! {
                result = client.call_tool(params) => result,
                _ = tokio::time::sleep(self.timeout) => {
                    Err(ServiceError::Timeout { timeout: self.timeout })
                }
                _ = cancel_token.cancelled() => {
                    Err(ServiceError::Cancelled { reason: None })
                }
            };
        }

        let request = ClientRequest::CallToolRequest(Request::new(params));

        let result = self
            .send_request_with_context(
                &ctx.session_id,
                ctx.working_dir_str(),
                ctx.tool_call_request_id.as_deref(),
                request,
                cancel_token,
            )
            .await;

        match result? {
            ServerResult::CallToolResult(result) => Ok(result),
            _ => Err(ServiceError::UnexpectedResponse),
        }
    }

    async fn list_prompts(
        &self,
        session_id: &str,
        cursor: Option<String>,
        cancel_token: CancellationToken,
    ) -> Result<ListPromptsResult, Error> {
        let res = self
            .send_request_with_context(
                session_id,
                None,
                None,
                ClientRequest::ListPromptsRequest(RequestOptionalParam::with_param(
                    PaginatedRequestParams::default().with_cursor(cursor),
                )),
                cancel_token,
            )
            .await?;

        match res {
            ServerResult::ListPromptsResult(result) => Ok(result),
            _ => Err(ServiceError::UnexpectedResponse),
        }
    }

    async fn list_skills(
        &self,
        session_id: &str,
        cursor: Option<String>,
        cancel_token: CancellationToken,
    ) -> Result<ListSkillsResult, Error> {
        let params = PaginatedRequestParams::default().with_cursor(cursor);
        let client = self.client.lock().await.clone();
        if client
            .peer_info()
            .is_some_and(|info| info.protocol_version == ProtocolVersion::V_2026_07_28)
        {
            client.service().set_session_id(session_id).await;
            return tokio::select! {
                result = client.list_skills(Some(params)) => result,
                _ = tokio::time::sleep(self.timeout) => Err(ServiceError::Timeout { timeout: self.timeout }),
                _ = cancel_token.cancelled() => Err(ServiceError::Cancelled { reason: None }),
            };
        }
        drop(client);

        let res = self
            .send_request_with_context(
                session_id,
                None,
                None,
                ClientRequest::ListSkillsRequest(RequestOptionalParam::with_param(params)),
                cancel_token,
            )
            .await?;

        match res {
            ServerResult::ListSkillsResult(result) => Ok(result),
            _ => Err(ServiceError::UnexpectedResponse),
        }
    }

    async fn get_skill(
        &self,
        session_id: &str,
        uri: &str,
        cancel_token: CancellationToken,
    ) -> Result<GetSkillResult, Error> {
        let params = GetSkillRequestParams::new(uri);
        let client = self.client.lock().await.clone();
        if client
            .peer_info()
            .is_some_and(|info| info.protocol_version == ProtocolVersion::V_2026_07_28)
        {
            client.service().set_session_id(session_id).await;
            return tokio::select! {
                result = client.get_skill(params) => result,
                _ = tokio::time::sleep(self.timeout) => Err(ServiceError::Timeout { timeout: self.timeout }),
                _ = cancel_token.cancelled() => Err(ServiceError::Cancelled { reason: None }),
            };
        }
        drop(client);

        let res = self
            .send_request_with_context(
                session_id,
                None,
                None,
                ClientRequest::GetSkillRequest(GetSkillRequest::new(params)),
                cancel_token,
            )
            .await?;

        match res {
            ServerResult::GetSkillResult(result) => Ok(result),
            _ => Err(ServiceError::UnexpectedResponse),
        }
    }

    async fn get_prompt(
        &self,
        session_id: &str,
        name: &str,
        arguments: Value,
        cancel_token: CancellationToken,
    ) -> Result<GetPromptResult, Error> {
        let arguments = match arguments {
            Value::Object(map) => Some(map),
            _ => None,
        };
        let mut params = GetPromptRequestParams::new(name.to_string());
        if let Some(args) = arguments {
            params = params.with_arguments(args);
        }
        let client = self.client.lock().await.clone();
        if client
            .peer_info()
            .is_some_and(|info| info.protocol_version == ProtocolVersion::V_2026_07_28)
        {
            client.service().set_session_id(session_id).await;
            return tokio::select! {
                result = client.get_prompt(params) => result,
                _ = tokio::time::sleep(self.timeout) => Err(ServiceError::Timeout { timeout: self.timeout }),
                _ = cancel_token.cancelled() => Err(ServiceError::Cancelled { reason: None }),
            };
        }
        drop(client);

        let res = self
            .send_request_with_context(
                session_id,
                None,
                None,
                ClientRequest::GetPromptRequest(Request::new(params)),
                cancel_token,
            )
            .await?;

        match res {
            ServerResult::GetPromptResult(result) => Ok(result),
            _ => Err(ServiceError::UnexpectedResponse),
        }
    }

    async fn subscribe(&self) -> mpsc::Receiver<ServerNotification> {
        let (tx, rx) = mpsc::channel(16);
        self.notification_subscribers.lock().await.push(tx);
        rx
    }
}

/// Injects the given session_id and working_dir into Extensions._meta.
/// None (or empty) removes any existing values.
fn inject_session_context_into_extensions(
    mut extensions: Extensions,
    session_id: Option<&str>,
    working_dir: Option<&str>,
    tool_call_request_id: Option<&str>,
) -> Extensions {
    let session_id = session_id.filter(|id| !id.is_empty());
    let working_dir = working_dir.filter(|dir| !dir.is_empty());
    let tool_call_request_id = tool_call_request_id.filter(|id| !id.is_empty());
    let mut meta_map = extensions
        .get::<MetaObject>()
        .map(|meta| meta.0.clone())
        .unwrap_or_default();

    // JsonObject is case-sensitive, so we use retain for case-insensitive removal
    meta_map.retain(|k, _| {
        !k.eq_ignore_ascii_case(SESSION_ID_HEADER)
            && !k.eq_ignore_ascii_case(WORKING_DIR_HEADER)
            && !k.eq_ignore_ascii_case(TOOL_CALL_REQUEST_ID_HEADER)
    });

    if let Some(session_id) = session_id {
        meta_map.insert(
            SESSION_ID_HEADER.to_string(),
            Value::String(session_id.to_string()),
        );
    }

    if let Some(working_dir) = working_dir {
        meta_map.insert(
            WORKING_DIR_HEADER.to_string(),
            Value::String(working_dir.to_string()),
        );
    }

    if let Some(tool_call_request_id) = tool_call_request_id {
        meta_map.insert(
            TOOL_CALL_REQUEST_ID_HEADER.to_string(),
            Value::String(tool_call_request_id.to_string()),
        );
    }

    extensions.insert(MetaObject(meta_map));
    extensions
}

fn inject_trace_context(
    mut extensions: Extensions,
    inject: Option<TraceContextInjector>,
) -> Extensions {
    let Some(inject) = inject else {
        return extensions;
    };
    let mut meta_map = extensions
        .get::<MetaObject>()
        .map(|meta| meta.0.clone())
        .unwrap_or_default();
    inject(&mut meta_map);
    extensions.insert(MetaObject(meta_map));
    extensions
}

/// Only tool calls carry the caller's trace, so a server's spans nest under the call.
fn inject_call_trace_context(
    request: ClientRequest,
    inject: Option<TraceContextInjector>,
) -> ClientRequest {
    match request {
        ClientRequest::CallToolRequest(mut req) => {
            req.extensions = inject_trace_context(req.extensions, inject);
            ClientRequest::CallToolRequest(req)
        }
        request => request,
    }
}

fn inject_session_context_into_request(
    request: ClientRequest,
    session_id: Option<&str>,
    working_dir: Option<&str>,
    tool_call_request_id: Option<&str>,
) -> ClientRequest {
    match request {
        ClientRequest::ListResourcesRequest(mut req) => {
            req.extensions = inject_session_context_into_extensions(
                req.extensions,
                session_id,
                working_dir,
                None,
            );
            ClientRequest::ListResourcesRequest(req)
        }
        ClientRequest::ReadResourceRequest(mut req) => {
            req.extensions = inject_session_context_into_extensions(
                req.extensions,
                session_id,
                working_dir,
                None,
            );
            ClientRequest::ReadResourceRequest(req)
        }
        ClientRequest::ListToolsRequest(mut req) => {
            req.extensions = inject_session_context_into_extensions(
                req.extensions,
                session_id,
                working_dir,
                None,
            );
            ClientRequest::ListToolsRequest(req)
        }
        ClientRequest::CallToolRequest(mut req) => {
            req.extensions = inject_session_context_into_extensions(
                req.extensions,
                session_id,
                working_dir,
                tool_call_request_id,
            );
            ClientRequest::CallToolRequest(req)
        }
        ClientRequest::ListPromptsRequest(mut req) => {
            req.extensions = inject_session_context_into_extensions(
                req.extensions,
                session_id,
                working_dir,
                None,
            );
            ClientRequest::ListPromptsRequest(req)
        }
        ClientRequest::GetPromptRequest(mut req) => {
            req.extensions = inject_session_context_into_extensions(
                req.extensions,
                session_id,
                working_dir,
                None,
            );
            ClientRequest::GetPromptRequest(req)
        }
        ClientRequest::ListSkillsRequest(mut req) => {
            req.extensions = inject_session_context_into_extensions(
                req.extensions,
                session_id,
                working_dir,
                None,
            );
            ClientRequest::ListSkillsRequest(req)
        }
        ClientRequest::GetSkillRequest(mut req) => {
            req.extensions = inject_session_context_into_extensions(
                req.extensions,
                session_id,
                working_dir,
                None,
            );
            ClientRequest::GetSkillRequest(req)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;
    use test_case::test_case;

    const DESKTOP: &str = "goose-desktop";
    const CLI: &str = "goose-cli";
    const VERSION: &str = "1.0.0";

    fn new_client(name: &str) -> GooseClient {
        let capabilities = GooseMcpClientCapabilities {
            mcpui: name == DESKTOP,
            host_info: None,
            elicitation_handler: None,
            protocol_version: None,
        };

        GooseClient::new(
            Arc::new(Mutex::new(Vec::new())),
            name.to_string(),
            VERSION.to_string(),
            capabilities,
            std::env::current_dir().unwrap_or_default(),
            Arc::new(ActionRequiredManager::new()),
            Arc::new(AtomicU64::new(0)),
        )
    }

    #[test]
    fn tool_list_changed_bumps_tools_version() {
        let client = new_client(CLI);
        let before = client.tools_version.load(Ordering::SeqCst);
        client.handle_tool_list_changed();
        assert_eq!(client.tools_version.load(Ordering::SeqCst), before + 1);
    }

    #[test]
    fn elicitation_uses_only_tool_calls_active_on_this_connection() {
        let client = new_client(DESKTOP);
        let _first = client.register_active_tool_call("session", "first");
        let _second = client.register_active_tool_call("session", "second");
        let foreign =
            MetaObject(rmcp::object!({ TOOL_CALL_REQUEST_ID_HEADER: "other-connection" }));
        let active = MetaObject(rmcp::object!({ TOOL_CALL_REQUEST_ID_HEADER: "second" }));

        assert!(client
            .resolve_tool_call_request_id("session", &foreign)
            .is_err());
        assert_eq!(
            client
                .resolve_tool_call_request_id("session", &active)
                .unwrap(),
            "second"
        );
    }

    fn request_extensions(request: &ClientRequest) -> Option<&Extensions> {
        match request {
            ClientRequest::ListResourcesRequest(req) => Some(&req.extensions),
            ClientRequest::ReadResourceRequest(req) => Some(&req.extensions),
            ClientRequest::ListToolsRequest(req) => Some(&req.extensions),
            ClientRequest::CallToolRequest(req) => Some(&req.extensions),
            ClientRequest::ListPromptsRequest(req) => Some(&req.extensions),
            ClientRequest::GetPromptRequest(req) => Some(&req.extensions),
            _ => None,
        }
    }

    fn list_resources_request(extensions: Extensions) -> ClientRequest {
        let mut req = RequestOptionalParam::with_param(PaginatedRequestParams::default());
        req.extensions = extensions;
        ClientRequest::ListResourcesRequest(req)
    }

    fn read_resource_request(extensions: Extensions) -> ClientRequest {
        let mut req = Request::new(ReadResourceRequestParams::new(
            "test://resource".to_string(),
        ));
        req.extensions = extensions;
        ClientRequest::ReadResourceRequest(req)
    }

    fn list_tools_request(extensions: Extensions) -> ClientRequest {
        let mut req = RequestOptionalParam::with_param(PaginatedRequestParams::default());
        req.extensions = extensions;
        ClientRequest::ListToolsRequest(req)
    }

    fn call_tool_request(extensions: Extensions) -> ClientRequest {
        let mut req = Request::new(CallToolRequestParams::new("tool".to_string()));
        req.extensions = extensions;
        ClientRequest::CallToolRequest(req)
    }

    fn list_prompts_request(extensions: Extensions) -> ClientRequest {
        let mut req = RequestOptionalParam::with_param(PaginatedRequestParams::default());
        req.extensions = extensions;
        ClientRequest::ListPromptsRequest(req)
    }

    fn get_prompt_request(extensions: Extensions) -> ClientRequest {
        let mut req = Request::new(GetPromptRequestParams::new("prompt".to_string()));
        req.extensions = extensions;
        ClientRequest::GetPromptRequest(req)
    }

    #[test_case(list_resources_request; "list_resources")]
    #[test_case(read_resource_request; "read_resource")]
    #[test_case(list_tools_request; "list_tools")]
    #[test_case(call_tool_request; "call_tool")]
    #[test_case(list_prompts_request; "list_prompts")]
    #[test_case(get_prompt_request; "get_prompt")]
    fn test_request_injects_session(request_builder: fn(Extensions) -> ClientRequest) {
        let session_id = "test-session-id";
        let mut extensions = Extensions::new();
        extensions.insert(
            serde_json::from_value::<MetaObject>(json!({
                "Goose-Session-Id": "old-session-id",
                "other-key": "preserve-me"
            }))
            .unwrap(),
        );

        let request = request_builder(extensions);
        let request = inject_session_context_into_request(request, Some(session_id), None, None);
        let extensions = request_extensions(&request).expect("request should have extensions");
        let meta = extensions
            .get::<MetaObject>()
            .expect("extensions should contain meta");

        assert_eq!(
            meta.0.get(SESSION_ID_HEADER),
            Some(&Value::String(session_id.to_string()))
        );
        assert_eq!(
            meta.0.get("other-key"),
            Some(&Value::String("preserve-me".to_string()))
        );
        if matches!(request, ClientRequest::CallToolRequest(_)) {
            assert!(!meta.0.contains_key(TOOL_CALL_REQUEST_ID_HEADER));
        }
    }

    #[test_case(
        Some("new-session-id"),
        json!({
            SESSION_ID_HEADER: "new-session-id",
            "other-key": "preserve-me"
        });
        "replace"
    )]
    #[test_case(
        None,
        json!({
            "other-key": "preserve-me"
        });
        "remove"
    )]
    #[test_case(
        Some(""),
        json!({
            "other-key": "preserve-me"
        });
        "empty removes"
    )]
    fn test_session_id_case_insensitive_replacement(
        session_id: Option<&str>,
        expected_meta: serde_json::Value,
    ) {
        use rmcp::model::Extensions;
        use serde_json::from_value;

        let mut extensions = Extensions::new();
        extensions.insert(
            from_value::<MetaObject>(json!({
                SESSION_ID_HEADER: "old-session-1",
                "Agent-Session-Id": "old-session-2",
                "other-key": "preserve-me"
            }))
            .unwrap(),
        );

        let extensions = inject_session_context_into_extensions(extensions, session_id, None, None);
        let mcp_meta = extensions.get::<MetaObject>().unwrap();

        assert_eq!(&mcp_meta.0, expected_meta.as_object().unwrap());
    }

    fn fake_trace_context(meta: &mut JsonObject) {
        meta.insert("traceparent".to_string(), json!("trace"));
        meta.insert("tracestate".to_string(), json!("vendor=value"));
    }

    #[test_case(list_resources_request, false; "list_resources")]
    #[test_case(read_resource_request, false; "read_resource")]
    #[test_case(list_tools_request, false; "list_tools")]
    #[test_case(call_tool_request, true; "call_tool")]
    #[test_case(list_prompts_request, false; "list_prompts")]
    #[test_case(get_prompt_request, false; "get_prompt")]
    fn test_request_injects_trace_context_only_on_call_tool(
        request_builder: fn(Extensions) -> ClientRequest,
        expect_trace_context: bool,
    ) {
        let request = inject_call_trace_context(
            inject_session_context_into_request(
                request_builder(Extensions::new()),
                Some("test-session-id"),
                None,
                None,
            ),
            Some(fake_trace_context),
        );
        let meta = request_extensions(&request)
            .and_then(|extensions| extensions.get::<MetaObject>())
            .expect("request should carry meta");

        assert_eq!(
            meta.0.get(SESSION_ID_HEADER),
            Some(&json!("test-session-id"))
        );
        if expect_trace_context {
            assert_eq!(meta.0.get("traceparent"), Some(&json!("trace")));
            assert_eq!(meta.0.get("tracestate"), Some(&json!("vendor=value")));
        } else {
            assert!(!meta.0.contains_key("traceparent"));
            assert!(!meta.0.contains_key("tracestate"));
        }
    }

    #[test]
    fn test_client_info_advertises_mcp_apps_ui_extension() {
        let client = new_client(DESKTOP);
        let info = ClientHandler::get_info(&client);

        // Verify the client advertises the MCP Apps UI extension capability
        let extensions = info
            .capabilities
            .extensions
            .expect("capabilities should have extensions");

        let ui_ext = extensions
            .get("io.modelcontextprotocol/ui")
            .expect("should have io.modelcontextprotocol/ui extension");

        let mime_types = ui_ext
            .get("mimeTypes")
            .expect("ui extension should have mimeTypes");

        assert_eq!(mime_types, &json!(["text/html;profile=mcp-app"]));
    }

    #[test]
    fn test_client_capabilities_advertise_roots() {
        let client = new_client(CLI);
        let info = ClientHandler::get_info(&client);
        assert!(
            info.capabilities.roots.is_some(),
            "client should advertise roots capability"
        );
    }

    #[test]
    fn test_client_capabilities_advertise_form_elicitation() {
        let client = new_client(CLI);
        let info = ClientHandler::get_info(&client);
        let capabilities = serde_json::to_value(info.capabilities).unwrap();
        assert_eq!(
            capabilities.get("elicitation"),
            Some(&json!({ "form": {} }))
        );
    }

    #[test]
    fn test_client_capabilities_do_not_advertise_sampling() {
        let client = new_client(CLI);
        let info = ClientHandler::get_info(&client);
        let capabilities = serde_json::to_value(info.capabilities).unwrap();
        assert!(capabilities.get("sampling").is_none());
    }

    #[test]
    fn test_explicit_host_info_passes_through_client_identity() {
        let client = GooseClient::new(
            Arc::new(Mutex::new(Vec::new())),
            DESKTOP.to_string(),
            VERSION.to_string(),
            GooseMcpClientCapabilities {
                mcpui: true,
                host_info: Some(GooseMcpHostInfo {
                    explicit_extensions: true,
                    extensions: ExtensionCapabilities::new(),
                    client_name: Some("goose2".to_string()),
                    client_version: Some("0.1.0".to_string()),
                }),
                elicitation_handler: None,
                protocol_version: None,
            },
            std::env::current_dir().unwrap_or_default(),
            Arc::new(ActionRequiredManager::new()),
            Arc::new(AtomicU64::new(0)),
        );

        let info = ClientHandler::get_info(&client);
        assert_eq!(info.client_info.name, "goose2");
        assert_eq!(info.client_info.version, "0.1.0");
        let extensions = info
            .capabilities
            .extensions
            .expect("client should still serialize an extensions object");
        assert!(
            !extensions.contains_key(MCP_APPS_UI_EXTENSION_ID),
            "explicit empty host extensions should disable platform fallback"
        );
    }

    #[test]
    fn test_explicit_host_extensions_override_platform_fallback() {
        let client = GooseClient::new(
            Arc::new(Mutex::new(Vec::new())),
            CLI.to_string(),
            VERSION.to_string(),
            GooseMcpClientCapabilities {
                mcpui: false,
                host_info: Some(GooseMcpHostInfo {
                    explicit_extensions: true,
                    extensions: default_mcp_apps_ui_extensions(),
                    client_name: Some("goose2".to_string()),
                    client_version: Some("0.1.0".to_string()),
                }),
                elicitation_handler: None,
                protocol_version: None,
            },
            std::env::current_dir().unwrap_or_default(),
            Arc::new(ActionRequiredManager::new()),
            Arc::new(AtomicU64::new(0)),
        );

        let info = ClientHandler::get_info(&client);
        let extensions = info
            .capabilities
            .extensions
            .expect("capabilities should have explicit host extensions");

        assert!(extensions.contains_key(MCP_APPS_UI_EXTENSION_ID));
        assert_eq!(info.client_info.name, "goose2");
    }

    #[test]
    fn test_host_identity_does_not_disable_platform_fallback_without_explicit_extensions() {
        let client = GooseClient::new(
            Arc::new(Mutex::new(Vec::new())),
            DESKTOP.to_string(),
            VERSION.to_string(),
            GooseMcpClientCapabilities {
                mcpui: true,
                host_info: Some(GooseMcpHostInfo {
                    explicit_extensions: false,
                    extensions: ExtensionCapabilities::new(),
                    client_name: Some("goose2".to_string()),
                    client_version: Some("0.1.0".to_string()),
                }),
                elicitation_handler: None,
                protocol_version: None,
            },
            std::env::current_dir().unwrap_or_default(),
            Arc::new(ActionRequiredManager::new()),
            Arc::new(AtomicU64::new(0)),
        );

        let info = ClientHandler::get_info(&client);
        let extensions = info
            .capabilities
            .extensions
            .expect("platform fallback should still advertise MCP Apps UI");

        assert!(extensions.contains_key(MCP_APPS_UI_EXTENSION_ID));
        assert_eq!(info.client_info.name, "goose2");
    }

    #[tokio::test]
    async fn fan_out_notification_prunes_closed_subscribers() {
        use rmcp::model::{NumberOrString, ProgressNotificationParam, ProgressToken};

        let handlers = Arc::new(Mutex::new(Vec::new()));
        let mut receivers = Vec::new();
        for _ in 0..5 {
            let (tx, rx) = mpsc::channel(16);
            handlers.lock().await.push(tx);
            receivers.push(rx);
        }
        assert_eq!(handlers.lock().await.len(), 5);

        // Drop all receivers, simulating tool-call completion.
        drop(receivers);

        let notification = ServerNotification::ProgressNotification(Notification::new(
            ProgressNotificationParam::new(
                ProgressToken(NumberOrString::String(Arc::from("token"))),
                1.0,
            ),
        ));
        fan_out_notification(&mut *handlers.lock().await, notification);
        assert!(
            handlers.lock().await.is_empty(),
            "closed subscribers must be pruned on fan-out"
        );

        // A live subscriber survives fan-out; subsequent closed ones still prune.
        let mut live_rx = {
            let (tx, rx) = mpsc::channel(16);
            handlers.lock().await.push(tx);
            rx
        };
        for _ in 0..3 {
            let (tx, rx) = mpsc::channel(16);
            handlers.lock().await.push(tx);
            drop(rx);
        }
        assert_eq!(handlers.lock().await.len(), 4);

        let notification = ServerNotification::ProgressNotification(Notification::new(
            ProgressNotificationParam::new(
                ProgressToken(NumberOrString::String(Arc::from("token-2"))),
                2.0,
            ),
        ));
        fan_out_notification(&mut *handlers.lock().await, notification.clone());
        assert_eq!(handlers.lock().await.len(), 1);
        let received = live_rx
            .recv()
            .await
            .expect("live subscriber should receive");
        assert!(matches!(
            received,
            ServerNotification::ProgressNotification(_)
        ));
    }
}
