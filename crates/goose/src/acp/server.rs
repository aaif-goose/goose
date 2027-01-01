use crate::acp::agent_session::effort_support;
use crate::acp::custom_notifications::*;
use crate::acp::custom_requests::*;
pub(super) use crate::acp::response_builder::{
    active_run_meta, agent_thinking_effort_support, build_config_options, build_mode_state,
    build_model_state, build_provider_options, build_session_info,
    build_session_info_with_active_run, build_session_setup_config,
    send_session_setup_notifications, session_meta, session_provider_selection,
    session_response_meta, should_refresh_inventory_for_session_init,
};
use crate::acp::tool_call_notifier::ToolCallNotifier;
use crate::acp::PermissionDecision;
use crate::agents::extension::{Envs, PLATFORM_EXTENSIONS};
use crate::agents::extension_config::hold_client_secret;
use crate::agents::extension_manager::client_context;
use crate::agents::provider_manager::Backend;
use crate::agents::state_machine::{
    has_unapplied_tool_confirmation_response, pending_tool_confirmations,
};
use crate::agents::{
    Attachment, ExtensionConfig, ExtensionLoadResult, GoosePlatform, SessionAttachments,
    SessionConfig, StateMachineServices, StateMachineServicesConfig,
};
use crate::config::base::CONFIG_YAML_NAME;
use crate::config::extensions::{configured_enabled_state, get_enabled_extensions_with_config};
use crate::config::paths::Paths;
use crate::config::permission::PermissionManager;
use crate::config::{Config, GooseMode};
use crate::conversation::message::{
    ActionRequiredData, Message, MessageContent, SystemNotificationContent, SystemNotificationType,
    ToolConfirmationRequest, ToolRequest, ToolResponse,
};
use crate::conversation::Conversation;
use crate::output_token_limit::OutputTokenLimitTracker;
use crate::permission::permission_confirmation::PrincipalType;
use crate::permission::{Permission, PermissionConfirmation};
use crate::providers::base::Provider;
use crate::providers::inventory::{
    ProviderInventoryEntry, ProviderInventoryService, RefreshJobPlan, RefreshPlan,
    RefreshSkipReason,
};
use crate::session::session_manager::SessionUsageTotals;
use crate::session::{
    EnabledExtensionsState, ExtensionData, ExtensionState, Session, SessionManager, SessionType,
};
use crate::source_roots::SourceRoot;
use crate::utils::sanitize_unicode_tags;
use agent_client_protocol::schema::v1::{
    AgentCapabilities, Annotations, AuthMethod, AuthMethodAgent, AuthenticateRequest,
    AuthenticateResponse, CancelNotification, CloseSessionRequest, CloseSessionResponse,
    ConfigOptionUpdate, ContentBlock, Cost, CurrentModeUpdate, DeleteSessionRequest,
    DeleteSessionResponse, EmbeddedResourceResource, ForkSessionRequest, ForkSessionResponse,
    HttpHeader, ImageContent, Implementation, InitializeRequest, InitializeResponse,
    ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse,
    McpCapabilities, McpServer, Meta, NewSessionRequest, NewSessionResponse, PermissionOption,
    PermissionOptionKind, PromptCapabilities, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, ResourceLink, SessionCapabilities,
    SessionCloseCapabilities, SessionConfigOption, SessionDeleteCapabilities, SessionId,
    SessionInfoUpdate, SessionListCapabilities, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest,
    SetSessionModeResponse, StopReason, TextContent, ToolCallId, ToolCallUpdate, Usage,
    UsageUpdate,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::util::MatchDispatchFrom;
use agent_client_protocol::{
    Agent as SacpAgent, ByteStreams, Client, ConnectionTo, Dispatch, HandleDispatchFrom, Handled,
    Responder,
};
use anyhow::Result;
use fs_err as fs;
use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream, StreamExt};
use oi_kit_agent::mcp::client::GooseMcpHostInfo;
use oi_kit_providers::errors::ProviderError;
use rmcp::model::{
    Annotations as RmcpAnnotations, ImageContent as RmcpImageContent, Role,
    TextContent as RmcpTextContent,
};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex, OnceCell};
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};
use url::Url;
use uuid::Uuid;

use self::message_meta::{
    content_chunk_for_message, live_transcript_chunk, message_meta_without_steer,
    populate_output_token_limit_content,
};
use self::tool_calls::chain::{breaks_consecutive_tool_calls, ReadyToolChain, ToolChainTracker};
use self::tool_calls::conversion::{
    build_initial_tool_call_with_message_meta, build_permission_tool_call_update,
    tool_call_update_fields_from_response, tool_response_meta,
};
use self::tool_calls::enrichment::{spawn_chain_summary_enrichment, spawn_tool_title_enrichment};

mod agent_requests;
pub use agent_requests::agent_request_schemas;
mod agent_mentions;
use crate::agents::{ActiveRunRegistry, StartRunError};
mod apps;
mod config;
mod context_report;
mod custom_dispatch;
mod diagnostics;
mod dictation;
mod dispatch;
mod elicitation;
mod extensions;
mod fork_session;
mod list_sessions;
mod live_voice;
mod load_session;
mod local_inference;
pub use crate::live_voice::LiveVoiceService;
mod manage_sessions;
mod message_meta;
mod new_session;
mod onboarding;
mod prompts;
mod providers;
mod recipe;
mod resources;
mod schedule;
mod slash_commands;
mod sources;
mod tool_calls;
mod tool_notifications;
mod tools;

pub type AcpProviderFactory =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<Backend>> + Send + Sync>;

const ACP_VISIBLE_SESSION_TYPES: [SessionType; 3] =
    [SessionType::User, SessionType::Scheduled, SessionType::Acp];

fn is_acp_visible_session_type(session_type: &SessionType) -> bool {
    ACP_VISIBLE_SESSION_TYPES.contains(session_type)
}

/// Convenience conversions from any `Display` error into an `agent_client_protocol::Error`.
///
/// Replaces the repetitive `.internal_err()`
/// pattern. Use `.internal_err()?` for server-side failures and `.invalid_params_err()?`
/// for bad client input. For custom messages use `.internal_err_ctx("context")?`.
#[allow(dead_code)]
trait ResultExt<T> {
    fn internal_err(self) -> Result<T, agent_client_protocol::Error>;
    fn invalid_params_err(self) -> Result<T, agent_client_protocol::Error>;
    fn internal_err_ctx(self, context: &str) -> Result<T, agent_client_protocol::Error>;
    fn invalid_params_err_ctx(self, context: &str) -> Result<T, agent_client_protocol::Error>;
}

impl<T, E: std::fmt::Display> ResultExt<T> for Result<T, E> {
    fn internal_err(self) -> Result<T, agent_client_protocol::Error> {
        self.map_err(|e| agent_client_protocol::Error::internal_error().data(e.to_string()))
    }
    fn invalid_params_err(self) -> Result<T, agent_client_protocol::Error> {
        self.map_err(|e| agent_client_protocol::Error::invalid_params().data(e.to_string()))
    }
    fn internal_err_ctx(self, context: &str) -> Result<T, agent_client_protocol::Error> {
        self.map_err(|e| {
            agent_client_protocol::Error::internal_error().data(format!("{context}: {e}"))
        })
    }
    fn invalid_params_err_ctx(self, context: &str) -> Result<T, agent_client_protocol::Error> {
        self.map_err(|e| {
            agent_client_protocol::Error::invalid_params().data(format!("{context}: {e}"))
        })
    }
}

/// Only a value the client could usefully change is `invalid_params`; everything
/// else (a dead agent subprocess, a failed persist, a failed provider respawn) is
/// an operational failure the client cannot fix by picking differently.
fn thinking_effort_error(error: anyhow::Error) -> agent_client_protocol::Error {
    let base = match error.downcast_ref::<ProviderError>() {
        Some(ProviderError::InvalidValue(_)) => agent_client_protocol::Error::invalid_params(),
        _ => agent_client_protocol::Error::internal_error(),
    };
    // `{error:#}` rather than `{error}`: context layering hides the cause chain,
    // including the variant this mapping branched on.
    base.data(format!("Failed to update thinking effort: {error:#}"))
}

async fn resume_saved_provider_session(
    provider: &Arc<dyn Provider>,
    conversation: Option<&Conversation>,
) {
    let Some(conversation) = conversation else {
        return;
    };
    let provider_name = provider.get_name();
    let Some(session_id) =
        crate::agents::latest_provider_session_id(conversation.messages(), provider_name)
    else {
        return;
    };
    if let Err(error) = provider.resume(session_id).await {
        warn!(
            provider = provider_name,
            %error,
            "Could not resume provider session during ACP session setup"
        );
    }
}

pub(super) const UNSET_MODEL_ID: &str = "unset";
pub(super) const DEFAULT_PROVIDER_ID: &str = "goose";
pub(super) const DEFAULT_PROVIDER_LABEL: &str = "Goose (Default)";
const PROVIDER_CONFIG_STATUS_CHECK_CONCURRENCY: usize = 16;

/// In-memory state for an active ACP session.
///
/// ## Terminology (temporary, until all clients migrate to ACP)
///
/// The ACP protocol uses "session" to mean the conversation as the human sees it —
/// a durable, append-only exchange of messages. Internally, goose also has a concept
/// called "Session" (the `sessions` DB table) which represents the agent's working
/// state: the message list the LLM sees, compaction state, provider binding, etc.
///
/// The ACP session ID maps directly to a `sessions` row. The `sessions` HashMap
/// below is keyed by session ID.
struct AgentStreamOutcome {
    was_cancelled: bool,
    output_token_limit_reached: bool,
}

/// Releases a registry entry if the task consuming an agent stream is dropped
/// without reaching its explicit `clear_active_run` — e.g. a roaming
/// connection is revoked or lost mid-turn. Without this, the shared registry
/// retains the run forever and every later connection gets "session already
/// has active run".
///
/// The explicit clear still runs on normal paths; this drop is then a no-op
/// because the entry (matched by run id) is already gone.
struct ActiveRunDropGuard {
    services: Arc<StateMachineServices>,
    session_id: String,
    run_id: String,
    cancel_token: CancellationToken,
}

impl Drop for ActiveRunDropGuard {
    fn drop(&mut self) {
        self.cancel_token.cancel();
        let runs = &self.services.runtime.runs;
        if runs.remove_agent_run(&self.session_id, &self.run_id) {
            self.services.discard_pending_steers(&self.session_id);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct AcpBuiltinSelection {
    pub defaults: Vec<String>,
    pub explicit: Vec<String>,
}

impl AcpBuiltinSelection {
    pub fn from_requested(builtins: Vec<String>) -> Self {
        if builtins.is_empty() {
            Self {
                defaults: vec!["developer".to_string()],
                explicit: Vec::new(),
            }
        } else {
            Self {
                defaults: Vec::new(),
                explicit: builtins,
            }
        }
    }
}

pub struct AcpConnectionOptions {
    pub provider_factory: AcpProviderFactory,
    pub builtin_selection: AcpBuiltinSelection,
    pub config_dir: std::path::PathBuf,
    /// One per server, shared by every connection.
    pub services: Arc<StateMachineServices>,
    pub additional_source_roots: Vec<SourceRoot>,
    /// When set, new sessions use this host-controlled working directory instead
    /// of the `cwd` the connecting client sends (see `AcpServerFactoryConfig`).
    pub session_cwd: Option<std::path::PathBuf>,
    pub live_voice: Arc<LiveVoiceService>,
}

/// What a `goose serve` process's services run with; one is shared by every connection.
pub fn acp_services_config(
    session_manager: Arc<SessionManager>,
    config_dir: std::path::PathBuf,
    disable_session_naming: bool,
    goose_platform: GoosePlatform,
) -> StateMachineServicesConfig {
    // Eagerly initialize the SQLite pool so it's ready when providers/sessions need it.
    let storage = session_manager.storage().clone();
    tokio::spawn(async move {
        let _ = storage.pool().await;
    });
    StateMachineServicesConfig::new(
        session_manager,
        Arc::new(PermissionManager::new(config_dir)),
        None,
        disable_session_naming,
        goose_platform,
    )
}

static NEXT_CONNECTION_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub struct AcpConnection {
    live_voice: Arc<LiveVoiceService>,
    closed_session_ids: Arc<Mutex<HashSet<String>>>,
    pending_providers: Mutex<HashMap<String, String>>,
    config_locks: Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
    services: Arc<StateMachineServices>,
    provider_factory: AcpProviderFactory,
    builtin_selection: AcpBuiltinSelection,
    client_mcp_host_info: OnceCell<GooseMcpHostInfo>,
    connection_id: u64,
    client_supports_acp_elicitation: OnceCell<bool>,
    client_supports_goose_custom_notifications: OnceCell<bool>,
    client_supports_recipe_param_requests: OnceCell<bool>,
    client_requests_tool_call_label_enrichment: OnceCell<bool>,
    client_cx: OnceCell<ConnectionTo<Client>>,
    session_name_update_tx:
        std::sync::OnceLock<mpsc::UnboundedSender<crate::session::SessionNameUpdate>>,
    thinking_effort_update_tx: mpsc::UnboundedSender<String>,
    thinking_effort_update_rx: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
    config_dir: std::path::PathBuf,
    provider_inventory: ProviderInventoryService,
    additional_source_roots: Vec<SourceRoot>,
    session_cwd: Option<PathBuf>,
    recipe_path_cache: Arc<Mutex<HashMap<String, PathBuf>>>,
}

impl Drop for AcpConnection {
    fn drop(&mut self) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let services = Arc::clone(&self.services);
            let connection_id = self.connection_id;
            handle.spawn(async move { services.detach_connection(connection_id).await });
        }
    }
}

fn meta_string(
    meta: Option<&Meta>,
    key: &str,
) -> Result<Option<String>, agent_client_protocol::Error> {
    let Some(value) = meta.and_then(|m| m.get(key)) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(value) = value.as_str() else {
        return Err(
            agent_client_protocol::Error::invalid_params().data(format!("{key} must be a string"))
        );
    };
    Ok(Some(value.to_string()))
}

const MAX_SESSION_TAGS: usize = 16;
const MAX_SESSION_TAG_KEY_BYTES: usize = 128;
const MAX_SESSION_TAG_VALUE_BYTES: usize = 1024;

/// Client-owned `key -> value` string labels from `_meta.tags`, sorted by key.
fn meta_tags(meta: Option<&Meta>) -> Result<Vec<(String, String)>, agent_client_protocol::Error> {
    let invalid = |message: String| agent_client_protocol::Error::invalid_params().data(message);
    let Some(value) = meta.and_then(|m| m.get("tags")) else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(tags) = value.as_object() else {
        return Err(invalid("tags must be an object".to_string()));
    };
    if tags.len() > MAX_SESSION_TAGS {
        return Err(invalid(format!(
            "tags may have at most {MAX_SESSION_TAGS} entries"
        )));
    }
    let mut parsed = tags
        .iter()
        .map(|(key, value)| {
            if key.is_empty() || key.len() > MAX_SESSION_TAG_KEY_BYTES {
                return Err(invalid(format!(
                    "tag keys must be 1-{MAX_SESSION_TAG_KEY_BYTES} bytes"
                )));
            }
            let Some(value) = value.as_str() else {
                return Err(invalid(format!("tag {key} must be a string")));
            };
            if value.len() > MAX_SESSION_TAG_VALUE_BYTES {
                return Err(invalid(format!(
                    "tag {key} must be at most {MAX_SESSION_TAG_VALUE_BYTES} bytes"
                )));
            }
            Ok((key.clone(), value.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    parsed.sort();
    Ok(parsed)
}

fn agent_capabilities_meta() -> Option<Meta> {
    let mut goose = serde_json::Map::new();
    goose.insert("recipeParameterScopes".to_string(), serde_json::json!({}));
    if cfg!(feature = "local-inference") {
        goose.insert("localInference".to_string(), serde_json::json!({}));
    }

    let mut meta = serde_json::Map::new();
    meta.insert("goose".to_string(), serde_json::Value::Object(goose));
    Some(meta)
}

fn spawn_session_name_update_notifier(
    cx: ConnectionTo<Client>,
) -> tokio::sync::mpsc::UnboundedSender<crate::session::SessionNameUpdate> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<crate::session::SessionNameUpdate>();
    tokio::spawn(async move {
        while let Some(update) = rx.recv().await {
            let mut meta = serde_json::Map::new();
            meta.insert(
                "messageCount".to_string(),
                serde_json::Value::Number(update.message_count.into()),
            );
            meta.insert(
                "userSetName".to_string(),
                serde_json::Value::Bool(update.user_set_name),
            );
            let notification = SessionNotification::new(
                SessionId::new(update.session_id.clone()),
                SessionUpdate::SessionInfoUpdate(
                    SessionInfoUpdate::new()
                        .title(update.name)
                        .updated_at(update.updated_at.to_rfc3339())
                        .meta(meta),
                ),
            );
            if let Err(error) = cx.send_notification(notification) {
                warn!(
                    session_id = %update.session_id,
                    error = %error,
                    "Failed to send generated session name update"
                );
            }
        }
    });
    tx
}

fn extract_timeout_from_meta(meta: &Option<Meta>) -> Option<u64> {
    meta.as_ref()
        .and_then(|m| m.get("timeout"))
        .and_then(|v| v.as_u64())
}

#[derive(Debug, Default, Deserialize)]
struct ClientCapabilitiesMeta {
    #[serde(default)]
    goose: Option<GooseClientCapabilities>,
}

#[derive(Debug, Default, Deserialize)]
struct GooseClientCapabilities {
    #[serde(rename = "mcpHostCapabilities", default)]
    mcp_host_capabilities: Option<GooseMcpHostCapabilities>,
    #[serde(rename = "customNotifications", default)]
    custom_notifications: Option<bool>,
    #[serde(rename = "recipeParameterRequests", default)]
    recipe_parameter_requests: Option<bool>,
    #[serde(rename = "toolCallLabelEnrichment", default)]
    tool_call_label_enrichment: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct GooseMcpHostCapabilities {
    #[serde(default)]
    extensions: Option<rmcp::model::ExtensionCapabilities>,
}

fn extract_client_capabilities_meta(args: &InitializeRequest) -> Option<ClientCapabilitiesMeta> {
    args.client_capabilities
        .meta
        .as_ref()
        .and_then(|meta| serde_json::from_value(serde_json::Value::Object(meta.clone())).ok())
}

fn extract_client_mcp_host_info(
    args: &InitializeRequest,
    goose_client_capabilities: Option<&GooseClientCapabilities>,
) -> GooseMcpHostInfo {
    let host_capabilities =
        goose_client_capabilities.and_then(|goose| goose.mcp_host_capabilities.as_ref());
    let explicit_extensions = host_capabilities
        .as_ref()
        .and_then(|capabilities| capabilities.extensions.as_ref())
        .is_some();
    let extensions = host_capabilities
        .and_then(|capabilities| capabilities.extensions.clone())
        .unwrap_or_default();

    GooseMcpHostInfo {
        explicit_extensions,
        extensions,
        client_name: args.client_info.as_ref().map(|info| info.name.clone()),
        client_version: args.client_info.as_ref().map(|info| info.version.clone()),
    }
}

fn mcp_server_to_extension_config(mcp_server: McpServer) -> Result<ExtensionConfig, String> {
    match mcp_server {
        McpServer::Stdio(stdio) => {
            let timeout = extract_timeout_from_meta(&stdio.meta);
            Ok(ExtensionConfig::External(
                oi_kit_agent::extension::ExtensionConfig::Stdio {
                    name: stdio.name,
                    description: String::new(),
                    cmd: stdio.command.to_string_lossy().to_string(),
                    args: stdio.args,
                    envs: Envs::new(stdio.env.into_iter().map(|e| (e.name, e.value)).collect()),
                    env_keys: vec![],
                    timeout,
                    cwd: None,
                    bundled: Some(false),
                    available_tools: vec![],
                },
            ))
        }
        McpServer::Http(http) => {
            let timeout = extract_timeout_from_meta(&http.meta);
            let mut env_keys = vec![];
            let headers = client_http_headers(http.headers, &mut env_keys);
            Ok(ExtensionConfig::External(
                oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                    name: http.name,
                    description: String::new(),
                    uri: http.url,
                    envs: Envs::default(),
                    env_keys,
                    headers,
                    timeout,
                    socket: None,
                    client_id: None,
                    client_secret_key: None,
                    scopes: vec![],
                    bundled: Some(false),
                    available_tools: vec![],
                },
            ))
        }
        McpServer::Sse(_) => Err("SSE is unsupported, migrate to streamable_http".to_string()),
        _ => Err("Unknown MCP server type".to_string()),
    }
}

/// Turns the HTTP headers an ACP client sent with an MCP server into config
/// headers. Effectively treats all headers sent over MCP as sensitive. ACP
/// spec requires re-sending on resumption, so they need not be persisted
fn client_http_headers(
    headers: Vec<HttpHeader>,
    env_keys: &mut Vec<String>,
) -> HashMap<String, String> {
    headers
        .into_iter()
        .map(|header| {
            let key = hold_client_secret(header.value);
            let placeholder = format!("${{{key}}}");
            if !env_keys.contains(&key) {
                env_keys.push(key);
            }
            (header.name, placeholder)
        })
        .collect()
}

fn mcp_server_configs(
    mcp_servers: Vec<McpServer>,
) -> Result<Vec<ExtensionConfig>, agent_client_protocol::Error> {
    mcp_servers
        .into_iter()
        .map(mcp_server_to_extension_config)
        .collect::<Result<_, _>>()
        .map_err(|message| agent_client_protocol::Error::invalid_params().data(message))
}

fn add_mcp_servers(
    extensions: &mut Vec<ExtensionConfig>,
    mcp_servers: Vec<McpServer>,
) -> Result<(), agent_client_protocol::Error> {
    for extension in mcp_server_configs(mcp_servers)? {
        push_or_replace_extension(extensions, extension);
    }
    Ok(())
}

fn enabled_extensions_data(
    session: &Session,
    extensions: Vec<ExtensionConfig>,
) -> Result<ExtensionData, agent_client_protocol::Error> {
    let mut extension_data = session.extension_data.clone();
    EnabledExtensionsState::new(extensions)
        .to_extension_data(&mut extension_data)
        .internal_err_ctx("Failed to initialize session extensions")?;
    Ok(extension_data)
}

fn selected_builtin_extensions(
    config: &Config,
    builtin_selection: &AcpBuiltinSelection,
) -> Vec<ExtensionConfig> {
    let mut extensions = Vec::new();

    for builtin in &builtin_selection.defaults {
        if configured_enabled_state(config, builtin) != Some(false) {
            push_or_replace_extension(&mut extensions, builtin_to_extension_config(builtin));
        }
    }

    for builtin in &builtin_selection.explicit {
        push_or_replace_extension(&mut extensions, builtin_to_extension_config(builtin));
    }

    extensions
}

fn initial_session_extensions(
    config: &Config,
    builtin_selection: &AcpBuiltinSelection,
    project_root: &Path,
    mcp_servers: Vec<McpServer>,
    goose_extensions: Option<Vec<GooseExtension>>,
    recipe_extensions: Option<&[ExtensionConfig]>,
) -> Result<Vec<ExtensionConfig>, agent_client_protocol::Error> {
    // A selection the client sends is the whole session: an empty list starts no
    // extensions, and `[memory]` starts Memory without the default built-ins.
    if let (None, Some(goose_extensions)) = (recipe_extensions, goose_extensions) {
        let mut selected = Vec::new();
        for extension in extensions::goose_extensions_to_configs(goose_extensions)? {
            push_or_replace_extension(&mut selected, extension);
        }
        return Ok(selected);
    }

    let mut extensions = selected_builtin_extensions(config, builtin_selection);

    if let Some(recipe_extensions) = recipe_extensions {
        for extension in recipe_extensions {
            push_or_replace_extension(&mut extensions, extension.clone());
        }
    } else {
        for extension in get_enabled_extensions_with_config(config) {
            push_or_replace_extension(&mut extensions, extension);
        }
        for extension in crate::plugins::mcp_servers::enabled_plugin_mcp_servers(Some(project_root))
        {
            push_or_replace_extension(&mut extensions, extension);
        }
        add_mcp_servers(&mut extensions, mcp_servers)?;
    }

    Ok(extensions)
}

fn push_or_replace_extension(extensions: &mut Vec<ExtensionConfig>, extension: ExtensionConfig) {
    let name = extension.name().to_string();
    if let Some(index) = extensions
        .iter()
        .position(|existing| existing.name() == name)
    {
        extensions.remove(index);
    }
    extensions.push(extension);
}

fn resolve_default_provider_model_config(
    config: &Config,
) -> Result<(String, oi_kit_providers::model::ModelConfig), agent_client_protocol::Error> {
    let resolved_provider = config.get_goose_provider().map_err(|error| {
        agent_client_protocol::Error::internal_error()
            .data(format!("Failed to resolve provider: {}", error))
    })?;
    let resolved_model = crate::config::configured_model_for_provider(config, &resolved_provider)
        .ok_or_else(|| {
        agent_client_protocol::Error::internal_error().data(format!(
            "No model configured for provider '{resolved_provider}'; select a model in settings"
        ))
    })?;
    let resolved_model_config =
        crate::model_config::model_config_from_user_config(&resolved_provider, &resolved_model)
            .map_err(|error| {
                agent_client_protocol::Error::internal_error()
                    .data(format!("Failed to resolve model: {}", error))
            })?;
    Ok((resolved_provider, resolved_model_config))
}

const ATTACHMENT_META_KEY: &str = "attachment";
const GOOSE_META_KEY: &str = "goose";

#[derive(Debug, Clone)]
pub(crate) enum PromptAttachment {
    Attached {
        id: String,
        name: String,
        path: PathBuf,
    },
    Unavailable {
        name: String,
        reason: String,
    },
}

fn is_attachment_resource_link(link: &ResourceLink) -> bool {
    link.meta
        .as_ref()
        .and_then(|meta| meta.get(GOOSE_META_KEY))
        .and_then(|goose| goose.get(ATTACHMENT_META_KEY))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

pub(crate) fn register_prompt_attachments(
    attachments: &SessionAttachments,
    session_id: &str,
    prompt: &[ContentBlock],
    cancel: Option<&CancellationToken>,
) -> Vec<Option<PromptAttachment>> {
    prompt
        .iter()
        .map(|block| match block {
            ContentBlock::ResourceLink(link) if is_attachment_resource_link(link) => Some(
                register_prompt_attachment(attachments, session_id, link, cancel),
            ),
            _ => None,
        })
        .collect()
}

fn register_prompt_attachment(
    attachments: &SessionAttachments,
    session_id: &str,
    link: &ResourceLink,
    cancel: Option<&CancellationToken>,
) -> PromptAttachment {
    let path = Url::parse(&link.uri)
        .ok()
        .filter(|url| url.scheme() == "file")
        .and_then(|url| url.to_file_path().ok());
    let Some(path) = path else {
        return PromptAttachment::Unavailable {
            name: link.name.clone(),
            reason: "only local file:// attachments are supported".to_string(),
        };
    };
    let attached = match cancel {
        Some(token) => {
            attachments.attach_cancellable(session_id, &link.name, &path, &|| token.is_cancelled())
        }
        None => attachments.attach(session_id, &link.name, &path),
    };
    match attached {
        Ok(grant) => PromptAttachment::Attached {
            id: grant.id.clone(),
            name: grant.name.clone(),
            path: grant.path.clone(),
        },
        Err(error) => PromptAttachment::Unavailable {
            name: link.name.clone(),
            reason: error.to_string(),
        },
    }
}

fn quoted(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn render_prompt_attachment(attachment: &PromptAttachment) -> String {
    match attachment {
        PromptAttachment::Attached { id, name, path } => format!(
            "\n\n[Attached file {} (attachment_id: {id}, path: {}). Use the read_attachment tool with this attachment_id to read it.]\n\n",
            quoted(name),
            quoted(&path.to_string_lossy())
        ),
        PromptAttachment::Unavailable { name, reason } => format!(
            "\n\n[Attached file {} could not be attached: {reason}.]\n\n",
            quoted(name)
        ),
    }
}

fn render_resource_link(link: &ResourceLink) -> String {
    let inlined_file = Url::parse(&link.uri)
        .ok()
        .filter(|url| url.scheme() == "file")
        .and_then(|url| url.to_file_path().ok())
        .and_then(|path| {
            let contents = fs::read_to_string(&path).ok()?;
            Some(format!(
                "\n\n# {}\n```\n{}\n```",
                path.to_string_lossy(),
                contents
            ))
        });

    inlined_file.unwrap_or_else(|| {
        let metadata = serde_json::json!({
            "name": link.name.as_str(),
            "uri": link.uri.as_str(),
        });
        format!("\n\n--- Resource link (not inlined) ---\n{metadata}\n---")
    })
}

fn rmcp_audience_annotations(annotations: Option<&Annotations>) -> Option<RmcpAnnotations> {
    let audience = annotations?
        .audience
        .as_ref()?
        .iter()
        .filter_map(|role| match role {
            agent_client_protocol::schema::v1::Role::Assistant => Some(Role::Assistant),
            agent_client_protocol::schema::v1::Role::User => Some(Role::User),
            _ => None,
        })
        .collect::<Vec<_>>();

    Some(RmcpAnnotations::default().with_audience(audience))
}

fn annotated_prompt_text(text: &str, annotations: Option<&Annotations>) -> RmcpTextContent {
    let content = RmcpTextContent::new(sanitize_unicode_tags(text));
    match rmcp_audience_annotations(annotations) {
        Some(annotations) => content.with_annotations(annotations),
        None => content,
    }
}

fn builtin_to_extension_config(name: &str) -> ExtensionConfig {
    if let Some(def) = PLATFORM_EXTENSIONS.get(name) {
        ExtensionConfig::Platform {
            name: def.name.into(),
            description: def.description.into(),
            display_name: Some(def.display_name.into()),
            bundled: Some(true),
            available_tools: vec![],
        }
    } else {
        ExtensionConfig::Builtin {
            name: name.into(),
            display_name: None,
            timeout: None,
            bundled: Some(true),
            description: name.into(),
            available_tools: vec![],
        }
    }
}

fn to_nonnegative_u64(value: Option<i64>) -> Option<u64> {
    value.and_then(|v| u64::try_from(v).ok())
}

fn build_prompt_usage(session: &Session) -> Option<Usage> {
    let total = to_nonnegative_u64(session.usage.total_tokens)?;
    let input = to_nonnegative_u64(session.usage.input_tokens).unwrap_or(0);
    let output = to_nonnegative_u64(session.usage.output_tokens).unwrap_or(0);
    Some(Usage::new(total, input, output))
}

fn prompt_stop_reason(was_cancelled: bool, output_token_limit_reached: bool) -> StopReason {
    if was_cancelled {
        StopReason::Cancelled
    } else if output_token_limit_reached {
        StopReason::MaxTokens
    } else {
        StopReason::EndTurn
    }
}

#[derive(Clone)]
struct SessionTarget {
    session_id: String,
    cancel_token: Option<CancellationToken>,
}

struct PendingToolPermission {
    request_id: String,
    tool_name: String,
    arguments: serde_json::Map<String, serde_json::Value>,
    prompt: Option<String>,
}

fn update_output_token_limit_reached(output_token_limit_reached: &mut bool, message: &Message) {
    if message.role == Role::Assistant {
        *output_token_limit_reached = message.metadata.output_token_limit_reached;
    }
}

pub(super) struct UsageUpdates {
    pub(super) custom: GooseSessionNotification,
    pub(super) standard: UsageUpdate,
}

pub(super) fn build_usage_updates(
    session: &Session,
    totals: &SessionUsageTotals,
    context_limit: usize,
) -> UsageUpdates {
    let used = session.usage.total_tokens.unwrap_or(0).max(0) as u64;
    let ctx_limit = context_limit as u64;
    let accumulated_input_tokens =
        to_nonnegative_u64(totals.accumulated_usage.input_tokens).unwrap_or(0);
    let accumulated_output_tokens =
        to_nonnegative_u64(totals.accumulated_usage.output_tokens).unwrap_or(0);
    UsageUpdates {
        custom: GooseSessionNotification {
            session_id: session.id.clone(),
            update: GooseSessionUpdate::UsageUpdate(SessionUsageUpdate {
                used,
                context_limit: ctx_limit,
                accumulated_input_tokens,
                accumulated_output_tokens,
                accumulated_cost: totals.accumulated_cost,
            }),
        },
        standard: {
            let mut standard = UsageUpdate::new(used, ctx_limit);
            if let Some(amount) = totals.accumulated_cost {
                standard = standard.cost(Cost::new(amount, "USD"));
            }
            standard
        },
    }
}

/// Resolve the cwd an existing session should be activated with: a
/// host-imposed cwd (roaming) wins, otherwise the client-requested cwd is
/// honored as-is, preserving standard ACP semantics.
pub(super) fn effective_session_cwd(host_cwd: Option<&Path>, requested: &Path) -> PathBuf {
    host_cwd.unwrap_or(requested).to_path_buf()
}

pub(super) fn validate_absolute_cwd(cwd: &Path) -> Result<(), agent_client_protocol::Error> {
    if !cwd.is_absolute() {
        return Err(
            agent_client_protocol::Error::invalid_params().data("cwd must be an absolute path")
        );
    }

    if !cwd.exists() || !cwd.is_dir() {
        return Err(agent_client_protocol::Error::invalid_params().data("invalid directory path"));
    }

    Ok(())
}

impl AcpConnection {
    fn runs(&self) -> &ActiveRunRegistry {
        &self.services.runtime.runs
    }

    #[cfg(all(test, feature = "scheduler"))]
    pub(crate) fn services(&self) -> &Arc<StateMachineServices> {
        &self.services
    }

    #[cfg(all(test, feature = "scheduler"))]
    pub(crate) async fn test_start_active_run(
        &self,
        session_id: &str,
        run_id: String,
    ) -> Result<(), agent_client_protocol::Error> {
        self.services
            .start_prompt_run(
                session_id,
                self.connection_id,
                Attachment {
                    client: client_context(&self.services.goose_platform, None),
                    session_names: None,
                },
                run_id,
                CancellationToken::new(),
            )
            .await
            .map_err(|_| agent_client_protocol::Error::invalid_params())
    }

    #[cfg(all(test, feature = "scheduler"))]
    pub(crate) fn test_drop_active_run_guard(&self, session_id: &str, run_id: &str) {
        drop(ActiveRunDropGuard {
            services: Arc::clone(&self.services),
            session_id: session_id.to_string(),
            run_id: run_id.to_string(),
            cancel_token: CancellationToken::new(),
        });
    }

    #[cfg(all(test, feature = "scheduler"))]
    pub(crate) async fn test_require_active_run(
        &self,
        session_id: &str,
        expected_run_id: &str,
    ) -> Result<String, agent_client_protocol::Error> {
        self.require_active_run(session_id, expected_run_id).await
    }

    pub fn permission_manager(&self) -> Arc<PermissionManager> {
        Arc::clone(&self.services.permission_manager)
    }

    pub(super) fn supports_goose_custom_notifications(&self) -> bool {
        self.client_supports_goose_custom_notifications
            .get()
            .copied()
            .unwrap_or(false)
    }

    pub(super) async fn prepare_session_setup_by_id(
        &self,
        session_id: &str,
    ) -> Result<(Session, SessionUsageTotals, usize), agent_client_protocol::Error> {
        loop {
            let session = self
                .services
                .session_manager
                .get_session(session_id, false)
                .await
                .internal_err_ctx("Failed to load session for setup notifications")?;
            let model_name = session
                .model_config
                .as_ref()
                .map(|model| model.model_name.clone())
                .ok_or_else(|| {
                    agent_client_protocol::Error::internal_error().data("Session has no model")
                })?;
            let provider_name = session.provider_name.clone();
            self.open_session(session_id).await?;
            let backend = self
                .services
                .backend(session_id)
                .await
                .internal_err_ctx("Failed to resolve session provider")?;
            let context_limit = backend
                .context_limit(&model_name)
                .await
                .internal_err_ctx("Failed to resolve context limit")?;
            let session = self
                .services
                .session_manager
                .get_session(session_id, false)
                .await
                .internal_err_ctx("Failed to refresh session for setup notifications")?;
            let current_backend = self
                .services
                .backend(session_id)
                .await
                .internal_err_ctx("Failed to refresh session provider")?;
            let refreshed_model_name = session
                .model_config
                .as_ref()
                .map(|model| model.model_name.as_str());
            if provider_name.as_deref() != Some(backend.name())
                || !backend.ptr_eq(&current_backend)
                || session.provider_name != provider_name
                || refreshed_model_name != Some(model_name.as_str())
            {
                continue;
            }
            let totals = self
                .services
                .session_manager
                .get_session_usage_totals(session_id)
                .await
                .unwrap_or_default();
            return Ok((session, totals, context_limit));
        }
    }

    pub(super) fn supports_recipe_param_requests(&self) -> bool {
        self.client_supports_recipe_param_requests
            .get()
            .copied()
            .unwrap_or(false)
    }

    fn requests_tool_call_label_enrichment(&self) -> bool {
        self.client_requests_tool_call_label_enrichment
            .get()
            .copied()
            .unwrap_or(false)
    }

    fn supports_acp_elicitation(&self) -> bool {
        self.client_supports_acp_elicitation
            .get()
            .copied()
            .unwrap_or(false)
    }

    pub async fn new(options: AcpConnectionOptions) -> Result<Self> {
        let services = options.services;
        let provider_inventory =
            ProviderInventoryService::new(services.session_manager.storage().clone());
        let (thinking_effort_update_tx, thinking_effort_update_rx) = mpsc::unbounded_channel();

        Ok(Self {
            live_voice: options.live_voice,
            closed_session_ids: Arc::new(Mutex::new(HashSet::new())),
            pending_providers: Mutex::new(HashMap::new()),
            config_locks: Mutex::default(),
            services,
            provider_factory: options.provider_factory,
            builtin_selection: options.builtin_selection,
            client_mcp_host_info: OnceCell::new(),
            connection_id: NEXT_CONNECTION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            client_supports_acp_elicitation: OnceCell::new(),
            client_supports_goose_custom_notifications: OnceCell::new(),
            client_supports_recipe_param_requests: OnceCell::new(),
            client_requests_tool_call_label_enrichment: OnceCell::new(),
            client_cx: OnceCell::new(),
            session_name_update_tx: std::sync::OnceLock::new(),
            thinking_effort_update_tx,
            thinking_effort_update_rx: Mutex::new(Some(thinking_effort_update_rx)),
            config_dir: options.config_dir,
            provider_inventory,
            additional_source_roots: options.additional_source_roots,
            session_cwd: options.session_cwd,
            recipe_path_cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn config(&self) -> Result<&'static Config, agent_client_protocol::Error> {
        Ok(Config::global())
    }

    async fn create_backend(&self, provider_name: &str) -> Result<Backend> {
        (self.provider_factory)(provider_name.to_string()).await
    }

    /// Warm the provider model-list cache after session creation.
    ///
    /// This is a best-effort cache refresh, never a prerequisite for using the
    /// session, so it runs as a detached background task. Keeping it off the
    /// `session/new` critical path avoids stalling session creation on slow or
    /// blocking work such as a synchronous keychain read while resolving the
    /// provider's inventory identity.
    fn spawn_provider_inventory_refresh(&self, goose_session: &Session) {
        let Some(provider_name) = goose_session.provider_name.clone() else {
            return;
        };
        let inventory_service = self.provider_inventory.clone();
        let services = self.services.clone();
        let session_id = goose_session.id.clone();
        tokio::spawn(async move {
            let Some(inventory) = inventory_service
                .find_entry_for_provider(&provider_name)
                .await
            else {
                return;
            };
            if !should_refresh_inventory_for_session_init(&inventory) {
                return;
            }
            let backend = match services.backend(&session_id).await {
                Ok(backend) => backend,
                Err(error) => {
                    warn!(
                        provider = %provider_name,
                        session = %session_id,
                        error = %error,
                        "agent has no provider available for inventory refresh"
                    );
                    return;
                }
            };
            inventory_service
                .refresh_with(&provider_name, "session init", |toolshim| {
                    backend.recommended_models(toolshim)
                })
                .await;
        });
    }

    fn session_attachment(&self, cx: &ConnectionTo<Client>) -> Attachment {
        let session_names = (!self.services.disable_session_naming).then(|| {
            self.session_name_update_tx
                .get_or_init(|| spawn_session_name_update_notifier(cx.clone()))
                .clone()
        });
        let client = client_context(
            &self.services.goose_platform,
            self.client_mcp_host_info.get().cloned(),
        );
        Attachment {
            client,
            session_names,
        }
    }

    /// Points the session's name updates and extension starts at this connection.
    async fn attach_session(&self, cx: &ConnectionTo<Client>, session_id: &str) {
        self.services
            .attach_session(session_id, self.connection_id, self.session_attachment(cx))
            .await;
    }

    async fn prepare_acp_session(
        &self,
        cx: &ConnectionTo<Client>,
        session: &Session,
    ) -> Result<Vec<ExtensionLoadResult>, agent_client_protocol::Error> {
        self.attach_session(cx, &session.id).await;
        if session.provider_name.is_some() {
            if let Err(error) = self.services.restore_provider_from_session(session).await {
                if crate::acp::is_auth_required(&error) {
                    return Err(agent_client_protocol::Error::auth_required());
                }
                warn!(session_id = %session.id, %error, "Failed to restore provider");
            }
        }
        // Leases start extensions on first use anyway; starting them here is
        // what lets the session response report extensions that fail.
        let extension_results = self
            .services
            .current_tools(&session.id)
            .await
            .internal_err()?
            .start()
            .await;
        self.spawn_provider_inventory_refresh(session);

        Ok(extension_results)
    }

    async fn prepare_session_for_activation(
        &self,
        mut session: Session,
        cwd: std::path::PathBuf,
        mcp_servers: Vec<McpServer>,
        include_messages_on_reload: bool,
    ) -> Result<Session, agent_client_protocol::Error> {
        let config = Config::global();
        let mut builder = self.services.session_manager.update(&session.id);
        let mut session_needs_update = false;

        if cwd != session.working_dir {
            builder = builder.working_dir(cwd);
            session_needs_update = true;
        }

        if session.provider_name.is_none() || session.model_config.is_none() {
            let (resolved_provider, resolved_model_config) =
                resolve_default_provider_model_config(config)?;
            builder = builder
                .provider_name(resolved_provider)
                .model_config(resolved_model_config);
            session_needs_update = true;
        }

        if !mcp_servers.is_empty() {
            let extensions = mcp_server_configs(mcp_servers)?;
            self.services
                .session_manager
                .update_enabled_extensions(&session.id, |selected| {
                    for extension in extensions {
                        push_or_replace_extension(selected, extension);
                    }
                })
                .await
                .internal_err_ctx("Failed to add the client's MCP servers")?;
            session_needs_update = true;
        }

        if session_needs_update {
            let session_id = session.id.clone();
            builder
                .apply()
                .await
                .internal_err_ctx("Failed to update session")?;

            // The session may be open, and running, on another connection: extensions
            // follow the record on their next lease, so only the provider, which was
            // built for the old working directory and extensions, is dropped.
            self.services.providers.release(&session_id);

            session = self
                .services
                .session_manager
                .get_session(&session_id, include_messages_on_reload)
                .await
                .internal_err_ctx("Failed to reload session")?;
        }

        Ok(session)
    }

    fn build_enabled_extensions_data(
        &self,
        config: &Config,
        session: &Session,
        mcp_servers: Vec<McpServer>,
        goose_extensions: Option<Vec<GooseExtension>>,
        recipe_extensions: Option<&[ExtensionConfig]>,
    ) -> Result<ExtensionData, agent_client_protocol::Error> {
        let extensions = initial_session_extensions(
            config,
            &self.builtin_selection,
            &session.working_dir,
            mcp_servers,
            goose_extensions,
            recipe_extensions,
        )?;
        enabled_extensions_data(session, extensions)
    }

    async fn register_acp_session(&self, session_id: String) {
        self.subscribe_thinking_effort_updates(&session_id).await;
    }

    async fn subscribe_thinking_effort_updates(&self, session_id: &str) {
        let Ok(backend) = self.services.backend(session_id).await else {
            return;
        };
        let session_id = session_id.to_string();
        let tx = self.thinking_effort_update_tx.clone();
        match backend {
            Backend::Provider(provider) => {
                let Some(mut updates) = provider.subscribe_thinking_effort_support() else {
                    return;
                };
                tokio::spawn(async move {
                    while updates.changed().await.is_ok() {
                        if tx.send(session_id.clone()).is_err() {
                            break;
                        }
                    }
                });
            }
            Backend::Agent(agent) => {
                let mut snapshots = agent.agent.subscribe();
                let mut support = effort_support(&snapshots.borrow_and_update().config_options);
                tokio::spawn(async move {
                    while snapshots.changed().await.is_ok() {
                        let latest = effort_support(&snapshots.borrow_and_update().config_options);
                        if latest == support {
                            continue;
                        }
                        support = latest;
                        if tx.send(session_id.clone()).is_err() {
                            break;
                        }
                    }
                });
            }
        }
    }

    async fn start_thinking_effort_update_forwarder(self: &Arc<Self>, cx: &ConnectionTo<Client>) {
        let Some(mut updates) = self.thinking_effort_update_rx.lock().await.take() else {
            return;
        };
        let services = Arc::downgrade(self);
        let cx = cx.clone();
        tokio::spawn(async move {
            while let Some(session_id) = updates.recv().await {
                let Some(services) = services.upgrade() else {
                    break;
                };
                let _config = services.lock_config(&session_id).await;
                if services
                    .closed_session_ids
                    .lock()
                    .await
                    .contains(&session_id)
                {
                    continue;
                }
                let session_id = SessionId::new(session_id);
                match services.build_config_update(&session_id).await {
                    Ok((notification, _)) => {
                        if let Err(error) = cx.send_notification(notification) {
                            warn!(
                                session_id = %session_id,
                                %error,
                                "Failed to forward thinking-effort config update"
                            );
                        }
                    }
                    Err(error) => {
                        warn!(
                            session_id = %session_id,
                            ?error,
                            "Failed to build thinking-effort config update"
                        );
                    }
                }
            }
        });
    }

    async fn activate_acp_session(
        &self,
        cx: &ConnectionTo<Client>,
        session: &Session,
    ) -> Result<Vec<ExtensionLoadResult>, agent_client_protocol::Error> {
        let extension_results = self.prepare_acp_session(cx, session).await?;
        self.register_acp_session(session.id.clone()).await;
        Ok(extension_results)
    }

    pub fn has_session(&self, session_id: &str) -> bool {
        self.services
            .runtime
            .is_attached(session_id, self.connection_id)
    }

    /// Convert ACP prompt content blocks into a user message.
    #[cfg(test)]
    pub(crate) fn convert_acp_prompt_to_message(prompt: &[ContentBlock]) -> Message {
        Self::convert_acp_prompt_to_message_with_attachments(prompt, &[])
    }

    pub(crate) fn convert_acp_prompt_to_message_with_attachments(
        prompt: &[ContentBlock],
        attachments: &[Option<PromptAttachment>],
    ) -> Message {
        let mut message = Message::user();
        for (index, block) in prompt.iter().enumerate() {
            match block {
                ContentBlock::Text(text) => {
                    let annotated = annotated_prompt_text(&text.text, text.annotations.as_ref());
                    message = message.with_content(MessageContent::Text(annotated));
                }
                ContentBlock::Image(image) => {
                    let content = RmcpImageContent::new(&image.data, &image.mime_type);
                    let content = match rmcp_audience_annotations(image.annotations.as_ref()) {
                        Some(annotations) => content.with_annotations(annotations),
                        None => content,
                    };
                    message = message.with_content(MessageContent::Image(content));
                }
                ContentBlock::Resource(resource) => {
                    if let EmbeddedResourceResource::TextResourceContents(text_resource) =
                        &resource.resource
                    {
                        let header = format!("--- Resource: {} ---\n", text_resource.uri);
                        let content = format!("{}{}\n---\n", header, text_resource.text);
                        message = message.with_content(MessageContent::Text(
                            annotated_prompt_text(&content, resource.annotations.as_ref()),
                        ));
                    }
                }
                ContentBlock::ResourceLink(link) => {
                    let text = match attachments.get(index).and_then(Option::as_ref) {
                        Some(attachment) => render_prompt_attachment(attachment),
                        None => render_resource_link(link),
                    };
                    message = message.with_content(MessageContent::Text(annotated_prompt_text(
                        &text,
                        link.annotations.as_ref(),
                    )));
                }
                ContentBlock::Audio(..) | _ => (),
            }
        }
        message
    }

    async fn handle_message_content(
        &self,
        content_item: &MessageContent,
        message: &Message,
        session_id: &SessionId,
        target: &SessionTarget,
        tool_requests: &HashMap<String, ToolRequest>,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), agent_client_protocol::Error> {
        let role = &message.role;

        match content_item {
            MessageContent::Text(text) => {
                let chunk = content_chunk_for_message(
                    message,
                    ContentBlock::Text(TextContent::new(text.text.clone())),
                );
                let update = match role {
                    Role::User => SessionUpdate::UserMessageChunk(chunk),
                    Role::Assistant => SessionUpdate::AgentMessageChunk(chunk),
                };
                cx.send_notification(SessionNotification::new(session_id.clone(), update))?;
            }
            MessageContent::ToolRequest(tool_request) => {
                self.handle_tool_request(tool_request, message, session_id, cx)
                    .await?;
            }
            MessageContent::ToolResponse(tool_response) => {
                self.handle_tool_response(
                    tool_response,
                    tool_requests.get(&tool_response.id),
                    session_id,
                    cx,
                )
                .await?;
            }
            MessageContent::Thinking(thinking) => {
                cx.send_notification(SessionNotification::new(
                    session_id.clone(),
                    SessionUpdate::AgentThoughtChunk(content_chunk_for_message(
                        message,
                        ContentBlock::Text(TextContent::new(thinking.thinking.clone())),
                    )),
                ))?;
            }
            MessageContent::ActionRequired(action_required) => match &action_required.data {
                ActionRequiredData::ToolConfirmation {
                    id,
                    tool_name,
                    arguments,
                    prompt,
                } => {
                    self.handle_tool_permission_request(
                        cx,
                        session_id,
                        PendingToolPermission {
                            request_id: id.clone(),
                            tool_name: tool_name.clone(),
                            arguments: arguments.clone(),
                            prompt: prompt.clone(),
                        },
                        target.clone(),
                    )?;
                }
                ActionRequiredData::Elicitation {
                    id,
                    message: elicitation_message,
                    requested_schema,
                } => {
                    self.handle_form_elicitation(
                        cx,
                        session_id,
                        &target.session_id,
                        elicitation::PendingFormElicitation {
                            id,
                            message: elicitation_message,
                            requested_schema,
                        },
                        message_meta_without_steer(message),
                    )
                    .await?;
                }
                ActionRequiredData::ElicitationResponse { .. } => {}
                ActionRequiredData::ToolConfirmationResponse { .. } => {}
            },
            MessageContent::Image(image) => {
                let mut image_content =
                    ImageContent::new(image.data.clone(), image.mime_type.clone());
                if let Some(audience) = image.annotations.as_ref().and_then(|a| a.audience.as_ref())
                {
                    image_content = image_content.annotations(
                        Annotations::new().audience(
                            audience
                                .iter()
                                .map(|r| match r {
                                    Role::Assistant => {
                                        agent_client_protocol::schema::v1::Role::Assistant
                                    }
                                    Role::User => agent_client_protocol::schema::v1::Role::User,
                                })
                                .collect::<Vec<_>>(),
                        ),
                    );
                }
                let chunk = content_chunk_for_message(message, ContentBlock::Image(image_content));
                let update = match role {
                    Role::User => SessionUpdate::UserMessageChunk(chunk),
                    Role::Assistant => SessionUpdate::AgentMessageChunk(chunk),
                };
                cx.send_notification(SessionNotification::new(session_id.clone(), update))?;
            }
            MessageContent::SystemNotification(notification) => {
                send_status_message_update(
                    cx,
                    self.supports_goose_custom_notifications(),
                    session_id.0.as_ref(),
                    notification,
                )?;
            }
            MessageContent::Error(error) => {
                let chunk = content_chunk_for_message(
                    message,
                    ContentBlock::Text(TextContent::new(error.message.clone())),
                );
                cx.send_notification(SessionNotification::new(
                    session_id.clone(),
                    SessionUpdate::AgentMessageChunk(chunk),
                ))?;
            }
            _ => {}
        }
        Ok(())
    }

    fn spawn_ready_chain_summary(
        &self,
        chain: ReadyToolChain,
        session_id: &SessionId,
        cx: &ConnectionTo<Client>,
    ) {
        if !self.requests_tool_call_label_enrichment() {
            return;
        }

        let tool_call_notifier = ToolCallNotifier::new(cx, session_id);
        spawn_chain_summary_enrichment(
            &self.services,
            session_id,
            tool_call_notifier,
            &self.services.session_manager,
            chain,
        );
    }

    async fn handle_tool_request(
        &self,
        tool_request: &ToolRequest,
        message: &Message,
        session_id: &SessionId,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), agent_client_protocol::Error> {
        let client_requests_label_enrichment = self.requests_tool_call_label_enrichment();
        let initial_tool_call = build_initial_tool_call_with_message_meta(
            tool_request,
            message,
            client_requests_label_enrichment,
        );
        let tool_call_notifier = ToolCallNotifier::new(cx, session_id);
        tool_call_notifier.send_initial(initial_tool_call)?;

        if !client_requests_label_enrichment {
            return Ok(());
        }

        if tool_request.tool_call.is_ok() {
            spawn_tool_title_enrichment(
                &self.services,
                tool_call_notifier,
                &self.services.session_manager,
                session_id.0.as_ref(),
                tool_request,
            );
        }

        Ok(())
    }

    async fn handle_tool_response(
        &self,
        tool_response: &ToolResponse,
        tool_request: Option<&ToolRequest>,
        session_id: &SessionId,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), agent_client_protocol::Error> {
        let fields = tool_call_update_fields_from_response(tool_response, tool_request);

        let update = ToolCallUpdate::new(ToolCallId::new(tool_response.id.clone()), fields)
            .meta(tool_response_meta(tool_response));
        let tool_call_notifier = ToolCallNotifier::new(cx, session_id);
        tool_call_notifier.send_update(update)?;

        Ok(())
    }

    fn handle_tool_permission_request(
        &self,
        cx: &ConnectionTo<Client>,
        session_id: &SessionId,
        request: PendingToolPermission,
        target: SessionTarget,
    ) -> Result<(), agent_client_protocol::Error> {
        let cx = cx.clone();
        let session_id = session_id.clone();

        let tool_call_update = build_permission_tool_call_update(
            &request.request_id,
            &request.tool_name,
            request.arguments,
            request.prompt,
        );

        fn option(kind: PermissionOptionKind) -> PermissionOption {
            let id = serde_json::to_value(kind)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string();
            PermissionOption::new(id.clone(), id, kind)
        }
        let options = vec![
            option(PermissionOptionKind::AllowAlways),
            option(PermissionOptionKind::AllowOnce),
            option(PermissionOptionKind::RejectOnce),
            option(PermissionOptionKind::RejectAlways),
        ];

        let permission_request =
            RequestPermissionRequest::new(session_id, tool_call_update, options);
        let request_id = request.request_id;
        let services = Arc::clone(&self.services);

        cx.send_request(permission_request)
            .on_receiving_result(move |result| async move {
                let permission = match result {
                    Ok(response) => outcome_to_confirmation(&response.outcome).permission,
                    Err(e) => {
                        error!(error = ?e, "permission request failed");
                        Permission::Cancel
                    }
                };

                if let Err(error) = services
                    .submit_tool_confirmation(&target.session_id, &request_id, permission)
                    .await
                {
                    error!(
                        session_id = %target.session_id,
                        request_id = %request_id,
                        %error,
                        "failed to submit tool confirmation"
                    );
                    if let Some(cancel_token) = target.cancel_token {
                        cancel_token.cancel();
                    }
                }
                Ok(())
            })?;

        Ok(())
    }
}

fn extract_client_supports_goose_custom_notifications(
    goose_client_capabilities: Option<&GooseClientCapabilities>,
) -> bool {
    goose_client_capabilities
        .and_then(|goose| goose.custom_notifications)
        .unwrap_or(false)
}

fn extract_client_supports_recipe_param_requests(
    goose_client_capabilities: Option<&GooseClientCapabilities>,
) -> bool {
    goose_client_capabilities
        .and_then(|goose| goose.recipe_parameter_requests)
        .unwrap_or(false)
}

fn outcome_to_confirmation(outcome: &RequestPermissionOutcome) -> PermissionConfirmation {
    PermissionConfirmation {
        principal_type: PrincipalType::Tool,
        permission: Permission::from(PermissionDecision::from(outcome)),
    }
}

fn prompt_error_from_message_content(
    content_item: &MessageContent,
) -> Option<agent_client_protocol::Error> {
    match content_item {
        MessageContent::Error(error)
            if error.kind == crate::conversation::message::MessageErrorKind::Authentication =>
        {
            Some(agent_client_protocol::Error::auth_required().data(turn_failed_data()))
        }
        MessageContent::SystemNotification(notification)
            if notification.notification_type == SystemNotificationType::CreditsExhausted =>
        {
            Some(credits_exhausted_prompt_error(notification))
        }
        MessageContent::Error(error)
            if error.kind == crate::conversation::message::MessageErrorKind::CreditsExhausted =>
        {
            let mut data = serde_json::Map::new();
            data.insert(
                "reason".to_string(),
                serde_json::Value::String(crate::acp::CREDITS_EXHAUSTED_REASON.to_string()),
            );
            Some(
                agent_client_protocol::Error::new(-32603, error.message.clone())
                    .data(serde_json::Value::Object(data)),
            )
        }
        MessageContent::Error(error) => Some(
            agent_client_protocol::Error::new(-32603, error.message.clone())
                .data(turn_failed_data()),
        ),
        _ => None,
    }
}

fn turn_failed_data() -> serde_json::Value {
    serde_json::json!({ "reason": crate::acp::TURN_FAILED_REASON })
}

fn credits_exhausted_prompt_error(
    notification: &SystemNotificationContent,
) -> agent_client_protocol::Error {
    let mut data = serde_json::Map::new();
    data.insert(
        "reason".to_string(),
        serde_json::Value::String(crate::acp::CREDITS_EXHAUSTED_REASON.to_string()),
    );

    if let Some(url) = notification
        .data
        .as_ref()
        .and_then(|data| data.get("top_up_url"))
        .and_then(|url| url.as_str())
    {
        data.insert(
            "url".to_string(),
            serde_json::Value::String(url.to_string()),
        );
    }

    agent_client_protocol::Error::new(-32603, notification.msg.clone())
        .data(serde_json::Value::Object(data))
}

fn send_status_message_update(
    cx: &ConnectionTo<Client>,
    supports_goose_custom_notifications: bool,
    session_id: &str,
    notification: &SystemNotificationContent,
) -> Result<(), agent_client_protocol::Error> {
    if let Some(status) = status_message_from_system_notification(notification) {
        if supports_goose_custom_notifications {
            cx.send_notification(GooseSessionNotification {
                session_id: session_id.to_string(),
                update: GooseSessionUpdate::StatusMessage(StatusMessageUpdate { status }),
            })?;
        }
    }
    Ok(())
}

fn send_progress_message_update(
    cx: &ConnectionTo<Client>,
    supports_goose_custom_notifications: bool,
    session_id: &str,
    message: String,
) -> Result<(), agent_client_protocol::Error> {
    if supports_goose_custom_notifications {
        cx.send_notification(GooseSessionNotification {
            session_id: session_id.to_string(),
            update: GooseSessionUpdate::StatusMessage(StatusMessageUpdate {
                status: StatusMessage::Progress { message },
            }),
        })?;
    }
    Ok(())
}

fn status_message_from_system_notification(
    notification: &SystemNotificationContent,
) -> Option<StatusMessage> {
    match notification.notification_type {
        SystemNotificationType::InlineMessage => Some(StatusMessage::Notice {
            message: notification.msg.clone(),
        }),
        SystemNotificationType::ThinkingMessage | SystemNotificationType::ProgressMessage => {
            Some(StatusMessage::Progress {
                message: notification.msg.clone(),
            })
        }
        SystemNotificationType::CreditsExhausted => None,
    }
}

/// Conversion to the acp-types wire mirror carried by `message_usage`.
fn message_usage_update(
    message_id: Option<String>,
    usage: &crate::conversation::message::MessageUsage,
) -> MessageUsageUpdate {
    use crate::conversation::token_usage::CostSource;

    MessageUsageUpdate {
        message_id,
        usage: MessageUsageData {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            total_tokens: usage.total_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            cost: usage.cost,
            cost_source: usage.cost_source.map(|source| match source {
                CostSource::ProviderReported => CostSourceData::ProviderReported,
                CostSource::Estimated => CostSourceData::Estimated,
            }),
            elapsed_ms: usage.elapsed_ms,
            time_to_first_token_ms: usage.time_to_first_token_ms,
            is_compaction: usage.is_compaction,
        },
    }
}

impl AcpConnection {
    async fn on_initialize(
        &self,
        args: InitializeRequest,
    ) -> Result<InitializeResponse, agent_client_protocol::Error> {
        debug!(?args, "initialize request");

        let goose_client_capabilities =
            extract_client_capabilities_meta(&args).and_then(|meta| meta.goose);
        let _ = self.client_mcp_host_info.set(extract_client_mcp_host_info(
            &args,
            goose_client_capabilities.as_ref(),
        ));
        let _ = self.client_supports_goose_custom_notifications.set(
            extract_client_supports_goose_custom_notifications(goose_client_capabilities.as_ref()),
        );
        let _ = self.client_supports_recipe_param_requests.set(
            extract_client_supports_recipe_param_requests(goose_client_capabilities.as_ref()),
        );
        let client_requests_tool_call_label_enrichment = goose_client_capabilities
            .as_ref()
            .and_then(|goose| goose.tool_call_label_enrichment)
            .unwrap_or(false);
        let _ = self
            .client_requests_tool_call_label_enrichment
            .set(client_requests_tool_call_label_enrichment);
        let _ = self
            .client_supports_acp_elicitation
            .set(elicitation::client_supports_form_elicitation(&args));

        let capabilities = AgentCapabilities::new()
            .load_session(true)
            .session_capabilities(
                SessionCapabilities::new()
                    .list(SessionListCapabilities::new())
                    .delete(SessionDeleteCapabilities::new())
                    .close(SessionCloseCapabilities::new()),
            )
            .prompt_capabilities(
                PromptCapabilities::new()
                    .image(true)
                    .audio(false)
                    .embedded_context(true),
            )
            .mcp_capabilities(McpCapabilities::new().http(true))
            .meta(agent_capabilities_meta());
        Ok(InitializeResponse::new(ProtocolVersion::LATEST)
            .agent_info(Implementation::new("goose", env!("CARGO_PKG_VERSION")))
            .agent_capabilities(capabilities)
            .auth_methods(vec![AuthMethod::Agent(
                AuthMethodAgent::new("goose-provider", "Configure Provider")
                    .description("Run `goose configure` to set up your AI provider and API key"),
            )]))
    }

    async fn on_new_session(
        &self,
        cx: &ConnectionTo<Client>,
        args: NewSessionRequest,
    ) -> Result<NewSessionResponse, agent_client_protocol::Error> {
        self.handle_new_session(cx, args).await
    }

    /// Loads the session on this connection unless it is already open here.
    async fn open_session(&self, session_id: &str) -> Result<(), agent_client_protocol::Error> {
        if self.closed_session_ids.lock().await.contains(session_id) {
            return Err(agent_client_protocol::Error::resource_not_found(Some(
                session_id.to_string(),
            ))
            .data(format!("Session not found: {}", session_id)));
        }

        let cx = self.client_cx.get().ok_or_else(|| {
            agent_client_protocol::Error::resource_not_found(Some(session_id.to_string()))
                .data(format!("Session not found: {}", session_id))
        })?;
        if self.has_session(session_id) {
            self.attach_session(cx, session_id).await;
            return Ok(());
        }
        let session = self
            .services
            .session_manager
            .get_session(session_id, false)
            .await
            .map_err(|_| {
                agent_client_protocol::Error::resource_not_found(Some(session_id.to_string()))
                    .data(format!("Session not found: {}", session_id))
            })?;
        self.activate_acp_session(cx, &session).await?;
        Ok(())
    }

    async fn start_active_run(
        &self,
        session_id: &str,
        run_id: String,
        cancel_token: CancellationToken,
    ) -> Result<(), agent_client_protocol::Error> {
        self.require_selected_model(session_id).await?;
        if self.closed_session_ids.lock().await.contains(session_id) {
            return Err(agent_client_protocol::Error::resource_not_found(Some(
                session_id.to_string(),
            ))
            .data(format!("Session not found: {}", session_id)));
        }

        let cx = self.client_cx.get().ok_or_else(|| {
            agent_client_protocol::Error::resource_not_found(Some(session_id.to_string()))
                .data(format!("Session not found: {}", session_id))
        })?;
        self.services
            .start_prompt_run(
                session_id,
                self.connection_id,
                self.session_attachment(cx),
                run_id,
                cancel_token,
            )
            .await
            .map_err(|error| match error {
                StartRunError::AgentRunExists { run_id } => {
                    let message = format!(
                        "session already has active run `{run_id}`; use _goose/unstable/session/steer"
                    );
                    agent_client_protocol::Error::invalid_params().data(message)
                }
                StartRunError::LiveVoiceInteractionExists => agent_client_protocol::Error::invalid_params()
                    .data("session already has an active Live run"),
                StartRunError::LiveVoiceInteractionMissing => unreachable!("prompt runs do not require Live"),
            })?;
        Ok(())
    }

    async fn clear_active_run(&self, session_id: &str, run_id: &str) {
        if self.runs().remove_agent_run(session_id, run_id) {
            self.services.discard_pending_steers(session_id);
        }

        if self.closed_session_ids.lock().await.contains(session_id) {
            self.services.release_session_if_closed(session_id).await;
        }
    }

    async fn require_active_run(
        &self,
        session_id: &str,
        expected_run_id: &str,
    ) -> Result<String, agent_client_protocol::Error> {
        if expected_run_id.is_empty() {
            return Err(agent_client_protocol::Error::invalid_params()
                .data("expectedRunId must not be empty"));
        }

        let active_run_id = self.runs().agent_run_id(session_id).ok_or_else(|| {
            agent_client_protocol::Error::invalid_params().data("no active run to steer")
        })?;
        if active_run_id != expected_run_id {
            return Err(
                agent_client_protocol::Error::invalid_params().data(serde_json::json!({
                    "message": format!(
                        "expected active run id `{expected_run_id}` but found `{}`",
                        active_run_id.as_str()
                    ),
                    "expectedRunId": expected_run_id,
                    "actualRunId": active_run_id.as_str(),
                })),
            );
        }
        Ok(active_run_id)
    }

    fn send_active_run_update(
        cx: &ConnectionTo<Client>,
        session_id: &SessionId,
        active_run_id: Option<&str>,
    ) -> Result<(), agent_client_protocol::Error> {
        cx.send_notification(SessionNotification::new(
            session_id.clone(),
            SessionUpdate::SessionInfoUpdate(
                SessionInfoUpdate::new().meta(active_run_meta(active_run_id)),
            ),
        ))
    }

    fn send_queued_steer_update(
        cx: &ConnectionTo<Client>,
        session_id: &SessionId,
        message_id: &str,
        run_id: &str,
    ) -> Result<(), agent_client_protocol::Error> {
        let mut goose = serde_json::Map::new();
        goose.insert(
            "queuedSteer".to_string(),
            serde_json::json!({
                "messageId": message_id,
                "runId": run_id,
            }),
        );
        let mut meta = serde_json::Map::new();
        meta.insert("goose".to_string(), serde_json::Value::Object(goose));

        cx.send_notification(SessionNotification::new(
            session_id.clone(),
            SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new().meta(meta)),
        ))
    }

    async fn send_local_inference_progress_update(
        &self,
        cx: &ConnectionTo<Client>,
        acp_session_id: &SessionId,
        session_id: &str,
    ) -> Result<(), agent_client_protocol::Error> {
        let Ok(provider) = self.services.provider(session_id).await else {
            return Ok(());
        };
        if provider.get_name() != "local" {
            return Ok(());
        }

        let model_config = self
            .services
            .model_config_for_session(session_id)
            .await
            .ok();
        let model_name = model_config
            .as_ref()
            .map(|config| config.model_name.clone())
            .unwrap_or_else(|| "local model".to_string());

        #[cfg(feature = "local-inference")]
        if let Some(model_config) = model_config.as_ref() {
            if crate::providers::local_inference::is_model_loaded(&model_config.model_name)
                .await
                .unwrap_or(false)
            {
                return Ok(());
            }
        }

        send_progress_message_update(
            cx,
            self.supports_goose_custom_notifications(),
            acp_session_id.0.as_ref(),
            format!("Loading local model {model_name}..."),
        )
    }

    async fn resolve_context_limit(
        session: &Session,
        services: &Arc<StateMachineServices>,
    ) -> Result<usize, agent_client_protocol::Error> {
        let backend = services
            .backend(&session.id)
            .await
            .internal_err_ctx("Failed to resolve session provider")?;
        let model = session.model_config.as_ref().ok_or_else(|| {
            agent_client_protocol::Error::internal_error().data("Session has no model")
        })?;
        backend
            .context_limit(&model.model_name)
            .await
            .internal_err_ctx("Failed to resolve context limit")
    }

    /// Updates sent during one turn share `cached_context_limit`, so the provider
    /// limit is resolved once per turn rather than on every usage event.
    async fn send_session_usage_updates(
        &self,
        cx: &ConnectionTo<Client>,
        acp_session_id: &SessionId,
        session_id: &str,
        cached_context_limit: &mut Option<usize>,
    ) -> Result<Session, agent_client_protocol::Error> {
        let session = self
            .services
            .session_manager
            .get_session(session_id, false)
            .await
            .internal_err_ctx("Failed to load session")?;
        let totals = self
            .services
            .session_manager
            .get_session_usage_totals(session_id)
            .await
            .unwrap_or_default();
        let context_limit = match *cached_context_limit {
            Some(limit) => limit,
            None => {
                let limit = Self::resolve_context_limit(&session, &self.services).await?;
                *cached_context_limit = Some(limit);
                limit
            }
        };
        let updates = build_usage_updates(&session, &totals, context_limit);
        if self.supports_goose_custom_notifications() {
            cx.send_notification(updates.custom)?;
        }
        cx.send_notification(SessionNotification::new(
            acp_session_id.clone(),
            SessionUpdate::UsageUpdate(updates.standard),
        ))?;

        Ok(session)
    }

    async fn forward_agent_stream(
        &self,
        cx: &ConnectionTo<Client>,
        acp_session_id: &SessionId,
        session_id: &str,
        cancel_token: &CancellationToken,
        mut stream: BoxStream<'_, Result<crate::agents::AgentEvent>>,
    ) -> Result<AgentStreamOutcome, agent_client_protocol::Error> {
        let mut output_token_limit_reached = false;
        let mut output_limit = OutputTokenLimitTracker::default();
        let mut tool_requests = HashMap::new();
        let mut chain_tracker = ToolChainTracker::default();
        let mut last_message_was_error = false;
        let mut context_limit = None;
        let target = SessionTarget {
            session_id: session_id.to_string(),
            cancel_token: Some(cancel_token.clone()),
        };

        while let Some(event) = stream.next().await {
            if cancel_token.is_cancelled() {
                continue;
            }

            match event {
                Ok(crate::agents::AgentEvent::Message(mut message)) => {
                    update_output_token_limit_reached(&mut output_token_limit_reached, &message);

                    if !self.has_session(session_id) {
                        return Err(agent_client_protocol::Error::invalid_params()
                            .data(format!("Session not found: {session_id}")));
                    }

                    let limit = output_limit.observe(&message);
                    populate_output_token_limit_content(&mut message, limit);
                    last_message_was_error = message.error_kind().is_some();
                    for content_item in &message.content {
                        if let MessageContent::ToolRequest(tool_request) = content_item {
                            tool_requests.insert(tool_request.id.clone(), tool_request.clone());
                        }

                        self.handle_message_content(
                            content_item,
                            &message,
                            acp_session_id,
                            &target,
                            &tool_requests,
                            cx,
                        )
                        .await?;

                        let ready_chain = match content_item {
                            MessageContent::ToolRequest(tool_request) => {
                                chain_tracker.record_request(tool_request.clone());
                                None
                            }
                            MessageContent::ToolResponse(tool_response) => {
                                chain_tracker.record_response(&tool_response.id)
                            }
                            content if breaks_consecutive_tool_calls(content) => {
                                chain_tracker.close_current_chain()
                            }
                            _ => None,
                        };

                        if let Some(chain) = ready_chain {
                            self.spawn_ready_chain_summary(chain, acp_session_id, cx);
                        }
                    }
                }
                Ok(crate::agents::AgentEvent::McpNotification((request_id, notification))) => {
                    if let Some(update) =
                        tool_notifications::tool_notification_update(request_id, notification)
                    {
                        let tool_call_notifier = ToolCallNotifier::new(cx, acp_session_id);
                        tool_call_notifier.send_update(update)?;
                    }
                }
                Ok(crate::agents::AgentEvent::MessageUsage { message_id, usage }) => {
                    if self.supports_goose_custom_notifications() {
                        cx.send_notification(GooseSessionNotification {
                            session_id: session_id.to_string(),
                            update: GooseSessionUpdate::MessageUsage(message_usage_update(
                                message_id, &usage,
                            )),
                        })?;
                    }
                }
                Ok(crate::agents::AgentEvent::Usage(_)) => {
                    output_limit.reset();
                    // Both agent loops persist usage before emitting this event. A failed
                    // mid-turn update must not abort the turn; the end-of-turn update
                    // still reports errors.
                    if let Err(error) = self
                        .send_session_usage_updates(
                            cx,
                            acp_session_id,
                            session_id,
                            &mut context_limit,
                        )
                        .await
                    {
                        warn!(session_id, ?error, "Failed to send mid-turn usage update");
                    }
                }
                Ok(crate::agents::AgentEvent::HistoryReplaced(_)) => {
                    output_limit.reset();
                    if let Err(error) = self
                        .send_session_usage_updates(
                            cx,
                            acp_session_id,
                            session_id,
                            &mut context_limit,
                        )
                        .await
                    {
                        warn!(
                            session_id,
                            ?error,
                            "Failed to send post-compaction usage update"
                        );
                    }
                    if self.supports_goose_custom_notifications() {
                        cx.send_notification(GooseSessionNotification {
                            session_id: session_id.to_string(),
                            update: GooseSessionUpdate::StatusMessage(StatusMessageUpdate {
                                status: StatusMessage::Notice {
                                    message: "Context compacted — earlier messages archived"
                                        .to_string(),
                                },
                            }),
                        })?;
                    }
                }
                Err(error) => {
                    return Err(agent_client_protocol::Error::internal_error()
                        .data(format!("Error in agent response stream: {error}")));
                }
            }
        }

        let was_cancelled = cancel_token.is_cancelled();
        if !was_cancelled {
            if last_message_was_error {
                let session = self
                    .services
                    .session_manager
                    .get_session(session_id, true)
                    .await
                    .internal_err_ctx("Failed to load session")?;
                if let Some(error) = session
                    .conversation
                    .as_ref()
                    .and_then(Conversation::last)
                    .filter(|message| message.error_kind().is_some())
                    .and_then(|message| {
                        message
                            .content
                            .iter()
                            .find_map(prompt_error_from_message_content)
                    })
                {
                    return Err(error);
                }
            }
            if let Some(chain) = chain_tracker.close_current_chain() {
                self.spawn_ready_chain_summary(chain, acp_session_id, cx);
            }
        }

        Ok(AgentStreamOutcome {
            was_cancelled,
            output_token_limit_reached,
        })
    }

    async fn on_load_session(
        self: &Arc<Self>,
        cx: &ConnectionTo<Client>,
        args: LoadSessionRequest,
    ) -> Result<LoadSessionResponse, agent_client_protocol::Error> {
        self.handle_load_session(cx, args).await
    }

    /// Hash and register prompt attachments off the async executor so a large file
    /// or slow mount does not hold a worker, and let the run's cancel token stop the scan.
    async fn scan_prompt_attachments(
        attachments: Arc<SessionAttachments>,
        session_id: String,
        prompt: Vec<ContentBlock>,
        cancel_token: CancellationToken,
    ) -> Vec<Option<PromptAttachment>> {
        let blocks = prompt.len();
        tokio::task::spawn_blocking(move || {
            register_prompt_attachments(&attachments, &session_id, &prompt, Some(&cancel_token))
        })
        .await
        .unwrap_or_else(|error| {
            warn!(%error, "attachment scan failed");
            vec![None; blocks]
        })
    }

    async fn on_prompt(
        &self,
        cx: &ConnectionTo<Client>,
        args: PromptRequest,
    ) -> Result<PromptResponse, agent_client_protocol::Error> {
        // The ACP session_id IS the thread ID.
        let session_id = args.session_id.0.to_string();

        let run_id = format!("run_{}", Uuid::new_v4());
        let cancel_token = CancellationToken::new();

        {
            let _config = self.lock_config(&session_id).await;
            self.open_session(&session_id).await?;
            self.start_active_run(&session_id, run_id.clone(), cancel_token.clone())
                .await?;
        }

        // Frees the run if this future is dropped mid-prompt (e.g. the roaming
        // connection carrying it is revoked or lost); a normal completion's
        // explicit clear wins and makes the guard's cleanup a no-op.
        let _run_guard = ActiveRunDropGuard {
            services: Arc::clone(&self.services),
            session_id: session_id.clone(),
            run_id: run_id.clone(),
            cancel_token: cancel_token.clone(),
        };

        if cancel_token.is_cancelled() {
            self.clear_active_run(&session_id, &run_id).await;
            Self::send_active_run_update(cx, &args.session_id, None)?;
            return Ok(PromptResponse::new(StopReason::Cancelled));
        }

        if let Err(error) = Self::send_active_run_update(cx, &args.session_id, Some(&run_id)) {
            self.clear_active_run(&session_id, &run_id).await;
            return Err(error);
        }

        if let Err(error) = self
            .send_local_inference_progress_update(cx, &args.session_id, &session_id)
            .await
        {
            self.clear_active_run(&session_id, &run_id).await;
            let _ = Self::send_active_run_update(cx, &args.session_id, None);
            return Err(error);
        }

        let prompt_attachments = Self::scan_prompt_attachments(
            Arc::clone(&self.services.attachments),
            session_id.clone(),
            args.prompt.clone(),
            cancel_token.clone(),
        )
        .await;
        if cancel_token.is_cancelled() {
            self.clear_active_run(&session_id, &run_id).await;
            Self::send_active_run_update(cx, &args.session_id, None)?;
            return Ok(PromptResponse::new(StopReason::Cancelled));
        }
        let user_message =
            Self::convert_acp_prompt_to_message_with_attachments(&args.prompt, &prompt_attachments);
        // Without a valid client traceparent, start a new trace instead of adopting the
        // ambient span, which every prompt on the connection shares. The client's trace
        // context must stay attached while the turn's spans and tool calls are polled.
        #[cfg(feature = "otel")]
        let trace_cx =
            crate::otel::trace_context::extract_from_meta(args.meta.as_ref()).unwrap_or_default();
        let session_config = SessionConfig {
            id: session_id.clone(),
            schedule_id: None,
            max_turns: None,
        };

        let reply = self
            .services
            .reply(user_message, session_config, Some(cancel_token.clone()));
        #[cfg(feature = "otel")]
        let reply = opentelemetry::context::FutureExt::with_context(reply, trace_cx.clone());
        let stream = match reply.await {
            Ok(stream) => stream,
            Err(error) => {
                self.clear_active_run(&session_id, &run_id).await;
                let _ = Self::send_active_run_update(cx, &args.session_id, None);
                return Err(agent_client_protocol::Error::internal_error()
                    .data(format!("Error getting agent reply: {error}")));
            }
        };
        let forward =
            self.forward_agent_stream(cx, &args.session_id, &session_id, &cancel_token, stream);
        #[cfg(feature = "otel")]
        let forward = opentelemetry::context::FutureExt::with_context(forward, trace_cx);
        let stream_result = forward.await;
        self.clear_active_run(&session_id, &run_id).await;
        Self::send_active_run_update(cx, &args.session_id, None)?;
        let usage_result = self
            .send_session_usage_updates(cx, &args.session_id, &session_id, &mut None)
            .await;
        let outcome = stream_result?;
        let session = usage_result?;

        let stop_reason =
            prompt_stop_reason(outcome.was_cancelled, outcome.output_token_limit_reached);

        let mut response = PromptResponse::new(stop_reason);
        if let Some(usage) = build_prompt_usage(&session) {
            response = response.usage(usage);
        }
        Ok(response)
    }

    async fn on_steer_session(
        &self,
        req: SteerSessionRequest,
    ) -> Result<SteerSessionResponse, agent_client_protocol::Error> {
        if req.prompt.is_empty() {
            return Err(
                agent_client_protocol::Error::invalid_params().data("prompt must not be empty")
            );
        }

        let active_run_id = self
            .require_active_run(&req.session_id, &req.expected_run_id)
            .await?;

        let prompt_attachments = Self::scan_prompt_attachments(
            Arc::clone(&self.services.attachments),
            req.session_id.clone(),
            req.prompt.clone(),
            CancellationToken::new(),
        )
        .await;
        let message =
            Self::convert_acp_prompt_to_message_with_attachments(&req.prompt, &prompt_attachments);
        if message.content.is_empty() {
            return Err(agent_client_protocol::Error::invalid_params()
                .data("prompt must contain steerable content"));
        }

        let message_id = format!("steer_{}", Uuid::new_v4());
        let message = message.with_id(message_id.clone());
        self.services
            .steer(&req.session_id, message)
            .await
            .internal_err()?;

        if let Some(cx) = self.client_cx.get() {
            let _ = Self::send_queued_steer_update(
                cx,
                &SessionId::new(req.session_id.clone()),
                &message_id,
                &active_run_id,
            );
        }

        Ok(SteerSessionResponse {
            run_id: active_run_id,
            message_id,
        })
    }

    async fn on_cancel(
        &self,
        args: CancelNotification,
    ) -> Result<(), agent_client_protocol::Error> {
        debug!(?args, "cancel request");

        let session_id = args.session_id.0.to_string();
        let token = self.runs().agent_cancel_token(&session_id);

        if let Some(token) = token {
            info!(session_id = %session_id, "prompt cancelled");
            token.cancel();
        } else if !self.has_session(&session_id) {
            warn!(session_id = %session_id, "cancel request for unknown session");
        }

        Ok(())
    }

    // Keep each change and its published snapshot together, but never hold the
    // session lock while discovering models or running a turn.
    async fn lock_config(&self, session_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.config_locks.lock().await;
            locks.retain(|_, lock| lock.strong_count() != 0);
            let slot = locks.entry(session_id.to_owned()).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(Mutex::new(()));
                *slot = Arc::downgrade(&lock);
                lock
            })
        };
        lock.lock_owned().await
    }

    async fn require_selected_model(
        &self,
        session_id: &str,
    ) -> Result<(), agent_client_protocol::Error> {
        if let Some(provider) = self.pending_providers.lock().await.get(session_id) {
            return Err(agent_client_protocol::Error::invalid_params()
                .data(format!("Select a model for {provider} first")));
        }
        Ok(())
    }

    async fn build_config_update(
        &self,
        session_id: &SessionId,
    ) -> Result<(SessionNotification, Vec<SessionConfigOption>), agent_client_protocol::Error> {
        let session = self
            .services
            .session_manager
            .get_session(&session_id.0, false)
            .await
            .internal_err()?;
        self.open_session(&session_id.0).await?;
        let backend = self
            .services
            .backend(&session_id.0)
            .await
            .internal_err_ctx("Failed to get provider")?;
        let pending = self
            .pending_providers
            .lock()
            .await
            .get(session_id.0.as_ref())
            .cloned();
        let provider_name = pending.as_deref().unwrap_or_else(|| backend.name());
        let current_model_config = self
            .services
            .model_config_for_session(&session_id.0)
            .await
            .internal_err_ctx("Failed to resolve model config")?;
        let current_model = if pending.is_some() {
            UNSET_MODEL_ID
        } else {
            &current_model_config.model_name
        };
        let inventory = self
            .provider_inventory
            .entry_for_provider(provider_name)
            .await
            .internal_err()?;
        let Some(inventory) = inventory else {
            return Err(agent_client_protocol::Error::internal_error()
                .data(format!("Unknown provider inventory: {}", provider_name)));
        };
        let model_state = build_model_state(current_model, &inventory);
        let mode_state = build_mode_state(session.goose_mode)?;
        let provider_options = build_provider_options(Some(provider_name)).await;
        let config_options = build_config_options(
            &mode_state,
            &model_state,
            &current_model_config,
            pending
                .as_deref()
                .unwrap_or_else(|| session_provider_selection(&session)),
            provider_options,
            &backend.thinking_effort_support(),
        );
        let notification = SessionNotification::new(
            session_id.clone(),
            SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(config_options.clone())),
        );
        Ok((notification, config_options))
    }

    async fn on_set_mode(
        &self,
        session_id: &str,
        mode_id: &str,
    ) -> Result<SetSessionModeResponse, agent_client_protocol::Error> {
        let mode = mode_id.parse::<GooseMode>().map_err(|_| {
            agent_client_protocol::Error::invalid_params()
                .data(format!("Invalid mode: {}", mode_id))
        })?;

        self.open_session(session_id).await?;
        self.services
            .update_goose_mode(mode, session_id)
            .await
            .internal_err_ctx("Failed to update mode")?;

        // goose_mode is already updated on the session above.

        Ok(SetSessionModeResponse::new())
    }

    async fn on_set_thinking_effort(
        &self,
        session_id: &str,
        effort_id: &str,
    ) -> Result<(), agent_client_protocol::Error> {
        self.require_selected_model(session_id).await?;
        self.open_session(session_id).await?;
        self.services
            .update_thinking_effort(session_id, effort_id)
            .await
            .map_err(thinking_effort_error)?;

        Ok(())
    }

    async fn update_provider(
        &self,
        session_id: &str,
        provider: Option<&str>,
        model: Option<&str>,
    ) -> Result<(), agent_client_protocol::Error> {
        self.open_session(session_id).await?;
        let current = self
            .services
            .backend(session_id)
            .await
            .internal_err_ctx("Failed to get provider")?;
        let pending = self.pending_providers.lock().await.get(session_id).cloned();
        let use_default = provider == Some(DEFAULT_PROVIDER_ID);
        let config = self.config()?;
        let target = if use_default {
            config
                .get_goose_provider()
                .internal_err_ctx("Failed to resolve default provider from config")?
        } else {
            provider
                .or(pending.as_deref())
                .unwrap_or_else(|| current.name())
                .to_owned()
        };
        let previous = self
            .services
            .model_config_for_session(session_id)
            .await
            .internal_err_ctx("Failed to resolve model config")?;
        let selection = if let Some(id) = model {
            if id == UNSET_MODEL_ID || !crate::config::model_is_selectable(&target, id) {
                return Err(agent_client_protocol::Error::invalid_params()
                    .data(format!("Select a model for {target}")));
            }
            Some(id.to_owned())
        } else if !use_default && target == current.name() {
            Some(previous.model_name.clone())
        } else {
            crate::config::configured_model_for_provider(config, &target)
        };
        let Some(selection) = selection else {
            crate::providers::get_from_registry(&target)
                .await
                .invalid_params_err_ctx("Unknown provider")?;
            // Only this client sees the unfinished selection. The session stays runnable elsewhere.
            self.pending_providers
                .lock()
                .await
                .insert(session_id.to_owned(), target);
            return Ok(());
        };
        let model_config =
            crate::model_config::model_config_from_user_config_with_session_settings(
                &target,
                selection,
                Some(&previous),
                None,
                None,
            )
            .invalid_params_err_ctx("Invalid model config")?;
        let switching = provider.is_some() || pending.is_some();
        if switching {
            self.services.providers.release(session_id);
        }
        self.services
            .switch_provider(session_id, &target, model_config)
            .await
            .internal_err_ctx("Failed to switch provider")?;
        if switching {
            self.pending_providers.lock().await.remove(session_id);
            self.subscribe_thinking_effort_updates(session_id).await;
        }
        Ok(())
    }

    async fn on_fork_session(
        &self,
        cx: &ConnectionTo<Client>,
        args: ForkSessionRequest,
    ) -> Result<ForkSessionResponse, agent_client_protocol::Error> {
        self.handle_fork_session(cx, args).await
    }

    async fn on_close_session(
        &self,
        session_id: &str,
    ) -> Result<CloseSessionResponse, agent_client_protocol::Error> {
        self.pending_providers.lock().await.remove(session_id);
        self.closed_session_ids
            .lock()
            .await
            .insert(session_id.to_string());

        if self
            .services
            .detach_session(session_id, self.connection_id)
            .await
        {
            self.live_voice.stop_session_interaction(session_id).await;
        }

        info!(session_id = %session_id, "ACP session closed");
        Ok(CloseSessionResponse::new())
    }
}

pub struct AcpConnectionHandler {
    pub connection: Arc<AcpConnection>,
}

pub fn serve<R, W>(
    connection: Arc<AcpConnection>,
    read: R,
    write: W,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
where
    R: futures::AsyncRead + Unpin + Send + 'static,
    W: futures::AsyncWrite + Unpin + Send + 'static,
{
    Box::pin(async move {
        let handler = AcpConnectionHandler { connection };

        SacpAgent
            .builder()
            .name("goose-acp")
            .with_handler(handler)
            .connect_to(ByteStreams::new(write, read))
            .await?;

        Ok(())
    })
}

/// The `agent-client-protocol-http` server takes a synchronous factory that
/// yields a [`ConnectTo<Client>`] per connection, but creating an [`AcpConnection`]
/// is async, so it happens in [`ConnectTo::connect_to`], the connection's serving
/// future.
pub struct LazyAcpConnection {
    server: Arc<crate::acp::server_factory::AcpServer>,
}

impl LazyAcpConnection {
    pub fn new(server: Arc<crate::acp::server_factory::AcpServer>) -> Self {
        Self { server }
    }
}

impl agent_client_protocol::ConnectTo<Client> for LazyAcpConnection {
    async fn connect_to(
        self,
        client: impl agent_client_protocol::ConnectTo<SacpAgent>,
    ) -> std::result::Result<(), agent_client_protocol::Error> {
        let connection = self.server.create_connection().await.internal_err()?;
        let handler = AcpConnectionHandler { connection };
        SacpAgent
            .builder()
            .name("goose-acp")
            .with_handler(handler)
            .connect_to(client)
            .await
    }
}

pub async fn run(builtins: Vec<String>, enable_scheduler: bool) -> Result<()> {
    info!("listening on stdio");

    let outgoing = tokio::io::stdout().compat_write();
    let incoming = tokio::io::stdin().compat();

    let server = crate::acp::server_factory::AcpServer::new(
        crate::acp::server_factory::AcpServerFactoryConfig {
            builtins: AcpBuiltinSelection::from_requested(builtins),
            config_dir: Paths::config_dir(),
            goose_platform: GoosePlatform::GooseCli,
            additional_source_roots: Vec::new(),
            session_cwd: None,
            enable_scheduler,
        },
    );
    let connection = server.create_connection().await?;
    serve(connection, incoming, outgoing).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{AgentConfig, AgentSession};
    use crate::session::session_manager::SessionType;
    use agent_client_protocol::schema::v1::{
        ContentChunk, EmbeddedResource, EnvVariable, McpServer, McpServerHttp, McpServerSse,
        McpServerStdio, PermissionOptionId, ResourceLink, Role as AcpRole,
        SelectedPermissionOutcome, SessionConfigSelectOption, TextResourceContents,
    };
    use oi_kit_acp::client::testing::{MockAgent, Step};
    use oi_kit_acp::client::AcpAgent;
    use oi_kit_providers::conversation::token_usage::Usage as TokenUsage;
    use oi_kit_providers::thinking::{
        ThinkingEffortCapability, ThinkingEffortOption, ThinkingEffortSupport,
    };
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::Duration;
    use tempfile::NamedTempFile;
    use test_case::test_case;

    #[derive(Debug)]
    struct AsyncEffortProvider {
        updates: tokio::sync::watch::Sender<ThinkingEffortSupport>,
    }

    impl AsyncEffortProvider {
        fn new() -> Self {
            let (updates, _) = tokio::sync::watch::channel(Self::support("low", &["low", "high"]));
            Self { updates }
        }

        fn support(current: &str, values: &[&str]) -> ThinkingEffortSupport {
            ThinkingEffortSupport::Options(ThinkingEffortCapability {
                option_id: "effort".to_string(),
                values: values
                    .iter()
                    .map(|value| ThinkingEffortOption {
                        value: value.to_string(),
                        label: value.to_string(),
                    })
                    .collect(),
                current: Some(current.to_string()),
            })
        }

        fn update(&self, current: &str, values: &[&str]) {
            self.updates.send_replace(Self::support(current, values));
        }
    }

    #[async_trait::async_trait]
    impl Provider for AsyncEffortProvider {
        fn get_name(&self) -> &str {
            "openai"
        }

        fn thinking_effort_support(&self) -> ThinkingEffortSupport {
            self.updates.borrow().clone()
        }

        fn subscribe_thinking_effort_support(
            &self,
        ) -> Option<tokio::sync::watch::Receiver<ThinkingEffortSupport>> {
            Some(self.updates.subscribe())
        }

        async fn stream(
            &self,
            _model_config: &oi_kit_providers::model::ModelConfig,
            _system: &str,
            _messages: &[Message],
            _tools: &[rmcp::model::Tool],
        ) -> Result<crate::providers::base::MessageStream, ProviderError> {
            Ok(Box::pin(futures::stream::empty()))
        }
    }

    #[test]
    fn effective_session_cwd_prefers_host_cwd_over_client_path() {
        let cwd = effective_session_cwd(
            Some(Path::new("/host/share")),
            Path::new("/client/only/path"),
        );

        assert_eq!(cwd, PathBuf::from("/host/share"));
    }

    #[test]
    fn effective_session_cwd_uses_client_path_without_host_override() {
        let cwd = effective_session_cwd(None, Path::new("/client/path"));

        assert_eq!(cwd, PathBuf::from("/client/path"));
    }

    #[test]
    fn effective_session_cwd_is_validated_instead_of_client_path() {
        let host = tempfile::tempdir().unwrap();
        let client_path = Path::new("/does/not/exist/on/host");

        assert!(validate_absolute_cwd(client_path).is_err());

        let cwd = effective_session_cwd(Some(host.path()), client_path);

        assert!(validate_absolute_cwd(&cwd).is_ok());
    }

    fn config_with_yaml(yaml: &str) -> (Config, NamedTempFile, NamedTempFile) {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        std::fs::write(config_file.path(), yaml).unwrap();
        let config =
            Config::new_with_file_secrets(config_file.path(), secrets_file.path()).unwrap();
        (config, config_file, secrets_file)
    }

    fn has_developer(extensions: &[ExtensionConfig]) -> bool {
        extensions.iter().any(|ext| ext.name() == "developer")
    }

    fn default_builtin(name: &str) -> AcpBuiltinSelection {
        AcpBuiltinSelection {
            defaults: vec![name.to_string()],
            ..Default::default()
        }
    }

    fn explicit_builtin(name: &str) -> AcpBuiltinSelection {
        AcpBuiltinSelection {
            explicit: vec![name.to_string()],
            ..Default::default()
        }
    }

    #[test]
    fn requested_builtins_default_to_developer() {
        let selected = AcpBuiltinSelection::from_requested(Vec::new());
        assert_eq!(selected.defaults, vec!["developer"]);
        assert!(selected.explicit.is_empty());
    }

    #[test]
    fn requested_builtins_replace_default_selection() {
        let selected = AcpBuiltinSelection::from_requested(vec!["github".to_string()]);
        assert!(selected.defaults.is_empty());
        assert_eq!(selected.explicit, vec!["github"]);
    }

    #[test]
    fn new_session_mcp_is_additive_to_enabled_config_extensions() {
        let (config, _c, _s) = config_with_yaml(
            r#"
extensions:
  developer:
    enabled: true
    type: builtin
    name: developer
"#,
        );
        let project_root = tempfile::tempdir().unwrap();
        let extensions = initial_session_extensions(
            &config,
            &AcpBuiltinSelection::default(),
            project_root.path(),
            vec![McpServer::Http(McpServerHttp::new(
                "zed-mcp",
                "http://localhost/mcp",
            ))],
            None,
            None,
        )
        .unwrap();

        assert!(extensions
            .iter()
            .any(|extension| extension.name() == "developer"));
        assert!(extensions
            .iter()
            .any(|extension| extension.name() == "zed-mcp"));
    }

    #[test]
    fn new_session_mcp_does_not_enable_disabled_default_builtin() {
        let (config, _c, _s) = config_with_yaml(
            r#"
extensions:
  developer:
    enabled: false
    type: builtin
    name: developer
"#,
        );
        let project_root = tempfile::tempdir().unwrap();
        let extensions = initial_session_extensions(
            &config,
            &AcpBuiltinSelection::from_requested(Vec::new()),
            project_root.path(),
            vec![McpServer::Http(McpServerHttp::new(
                "zed-mcp",
                "http://localhost/mcp",
            ))],
            None,
            None,
        )
        .unwrap();

        assert!(!has_developer(&extensions));
        assert!(extensions
            .iter()
            .any(|extension| extension.name() == "zed-mcp"));
    }

    fn requested_builtin(name: &str) -> GooseExtension {
        GooseExtension::Builtin {
            name: name.to_string(),
            description: None,
            display_name: None,
            timeout: None,
            bundled: None,
            available_tools: None,
        }
    }

    fn developer_enabled_config() -> (Config, NamedTempFile, NamedTempFile) {
        config_with_yaml(
            r#"
extensions:
  developer:
    enabled: true
    type: builtin
    name: developer
"#,
        )
    }

    #[test]
    fn client_selection_replaces_the_builtins() {
        let (config, _c, _s) = developer_enabled_config();
        let project_root = tempfile::tempdir().unwrap();

        for selection in [default_builtin("developer"), explicit_builtin("developer")] {
            let extensions = initial_session_extensions(
                &config,
                &selection,
                project_root.path(),
                vec![],
                Some(vec![requested_builtin("memory")]),
                None,
            )
            .unwrap();

            let names: Vec<String> = extensions.iter().map(ExtensionConfig::name).collect();
            assert_eq!(names, vec!["memory".to_string()]);
        }
    }

    #[test]
    fn empty_client_selection_starts_no_extensions() {
        let (config, _c, _s) = developer_enabled_config();
        let project_root = tempfile::tempdir().unwrap();

        let extensions = initial_session_extensions(
            &config,
            &default_builtin("developer"),
            project_root.path(),
            vec![],
            Some(vec![]),
            None,
        )
        .unwrap();

        assert!(extensions.is_empty());
    }

    #[test]
    fn client_selection_ignores_configured_extensions_and_request_mcp_servers() {
        let (config, _c, _s) = config_with_yaml(
            r#"
extensions:
  developer:
    enabled: true
    type: builtin
    name: developer
  computercontroller:
    enabled: true
    type: builtin
    name: computercontroller
"#,
        );
        let project_root = tempfile::tempdir().unwrap();

        let extensions = initial_session_extensions(
            &config,
            &default_builtin("developer"),
            project_root.path(),
            vec![McpServer::Http(McpServerHttp::new(
                "zed-mcp",
                "http://localhost/mcp",
            ))],
            Some(vec![requested_builtin("memory")]),
            None,
        )
        .unwrap();

        let names: Vec<String> = extensions.iter().map(ExtensionConfig::name).collect();
        assert_eq!(names, vec!["memory".to_string()]);
    }

    #[test]
    fn recipe_extensions_still_load_with_the_builtins() {
        let (config, _c, _s) = developer_enabled_config();
        let project_root = tempfile::tempdir().unwrap();
        let recipe_extensions = vec![builtin_to_extension_config("memory")];

        let extensions = initial_session_extensions(
            &config,
            &default_builtin("developer"),
            project_root.path(),
            vec![],
            Some(vec![]),
            Some(&recipe_extensions),
        )
        .unwrap();

        assert!(has_developer(&extensions));
        assert!(extensions
            .iter()
            .any(|extension| extension.name() == "memory"));
    }

    #[test]
    fn acp_mcp_is_additive_to_stored_extensions() {
        let mut stored_extensions = vec![builtin_to_extension_config("developer")];
        add_mcp_servers(
            &mut stored_extensions,
            vec![McpServer::Http(McpServerHttp::new(
                "zed-mcp",
                "http://localhost/mcp",
            ))],
        )
        .unwrap();

        assert!(has_developer(&stored_extensions));
        assert!(stored_extensions
            .iter()
            .any(|extension| extension.name() == "zed-mcp"));
    }

    #[test]
    fn acp_mcp_replaces_same_named_extension() {
        let mut extensions =
            vec![
                mcp_server_to_extension_config(McpServer::Http(McpServerHttp::new(
                    "zed-mcp",
                    "http://localhost/old",
                )))
                .unwrap(),
            ];
        add_mcp_servers(
            &mut extensions,
            vec![McpServer::Http(McpServerHttp::new(
                "zed-mcp",
                "http://localhost/new",
            ))],
        )
        .unwrap();

        assert_eq!(extensions.len(), 1);
        match &extensions[0] {
            ExtensionConfig::External(
                oi_kit_agent::extension::ExtensionConfig::StreamableHttp { name, uri, .. },
            ) => {
                assert_eq!(name, "zed-mcp");
                assert_eq!(uri, "http://localhost/new");
            }
            extension => panic!("expected streamable HTTP extension, got {extension:?}"),
        }
    }

    #[test]
    fn default_builtin_developer_loads_when_config_is_empty() {
        let (config, _c, _s) = config_with_yaml("");
        let selected = selected_builtin_extensions(&config, &default_builtin("developer"));
        assert!(
            has_developer(&selected),
            "developer should load by default on a fresh config"
        );
    }

    #[test]
    fn default_builtin_developer_loads_when_enabled() {
        let (config, _c, _s) = config_with_yaml(
            r#"
extensions:
  developer:
    enabled: true
    type: builtin
    name: developer
"#,
        );
        let selected = selected_builtin_extensions(&config, &default_builtin("developer"));
        assert!(has_developer(&selected));
    }

    #[test]
    fn default_builtin_developer_skipped_when_disabled() {
        let (config, _c, _s) = config_with_yaml(
            r#"
extensions:
  developer:
    enabled: false
    type: builtin
    name: developer
"#,
        );
        let selected = selected_builtin_extensions(&config, &default_builtin("developer"));
        assert!(
            !has_developer(&selected),
            "developer must NOT load when the user disabled it (issue #10221)"
        );
    }

    #[test]
    fn explicit_builtin_developer_loads_when_disabled() {
        let (config, _c, _s) = config_with_yaml(
            r#"
extensions:
  developer:
    enabled: false
    type: builtin
    name: developer
"#,
        );
        let selected = selected_builtin_extensions(&config, &explicit_builtin("developer"));
        assert!(has_developer(&selected));
    }

    #[test]
    fn default_off_builtin_loads_when_explicitly_requested() {
        let (config, _c, _s) = config_with_yaml("");
        let selected = selected_builtin_extensions(&config, &explicit_builtin("chatrecall"));
        assert!(
            selected.iter().any(|ext| ext.name() == "chatrecall"),
            "default-off builtins must load when explicitly requested via builtins"
        );
    }

    #[test_case(
        McpServer::Stdio(
            McpServerStdio::new("github", "/path/to/github-mcp-server")
                .args(vec!["stdio".into()])
                .env(vec![EnvVariable::new("GITHUB_PERSONAL_ACCESS_TOKEN", "ghp_xxxxxxxxxxxx")])
        ),
        Ok(ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
            name: "github".into(),
            description: String::new(),
            cmd: "/path/to/github-mcp-server".into(),
            args: vec!["stdio".into()],
            envs: Envs::new(
                [(
                    "GITHUB_PERSONAL_ACCESS_TOKEN".into(),
                    "ghp_xxxxxxxxxxxx".into()
                )]
                .into()
            ),
            env_keys: vec![],
            timeout: None,
            cwd: None,
            bundled: Some(false),
            available_tools: vec![],
        }))
    )]
    #[test_case(
        McpServer::Http(
            McpServerHttp::new("github", "https://api.githubcopilot.com/mcp/")
        ),
        Ok(ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            name: "github".into(),
            description: String::new(),
            uri: "https://api.githubcopilot.com/mcp/".into(),
            envs: Envs::default(),
            env_keys: vec![],
            headers: HashMap::new(),
            timeout: None,
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: Some(false),
            available_tools: vec![],
        }))
    )]
    #[test_case(
        McpServer::Sse(McpServerSse::new("test-sse", "https://agent-fin.biodnd.com/sse")),
        Err("SSE is unsupported, migrate to streamable_http".to_string())
    )]
    fn test_mcp_server_to_extension_config(
        input: McpServer,
        expected: Result<ExtensionConfig, String>,
    ) {
        assert_eq!(mcp_server_to_extension_config(input), expected);
    }

    #[tokio::test]
    async fn mcp_headers_are_held_in_memory() {
        let token = "Bearer unit-test-secret-header";
        let server = McpServer::Http(
            McpServerHttp::new("github", "https://example.com/mcp").headers(vec![
                HttpHeader::new("Authorization", token),
                HttpHeader::new("X-Trace", "trace-value"),
            ]),
        );

        let config = mcp_server_to_extension_config(server.clone()).unwrap();
        assert_eq!(mcp_server_to_extension_config(server).unwrap(), config);
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            headers,
            env_keys,
            ..
        }) = &config
        else {
            panic!("expected streamable http config");
        };
        assert_eq!(env_keys.len(), 2);
        for (name, key) in [("Authorization", &env_keys[0]), ("X-Trace", &env_keys[1])] {
            assert_eq!(headers[name], format!("${{{key}}}"));
        }
        let stored = serde_json::to_string(&config).unwrap();
        assert!(!stored.contains(token));
        assert!(!stored.contains("trace-value"));

        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::new_with_file_secrets(
            dir.path().join("config.yaml"),
            dir.path().join("secrets.yaml"),
        )
        .unwrap();
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            headers,
            ..
        }) = config.resolve(&cfg).await.unwrap()
        else {
            panic!("expected streamable http config");
        };
        assert_eq!(headers["Authorization"], token);
        assert_eq!(headers["X-Trace"], "trace-value");
    }

    fn new_resource_link(content: &str) -> anyhow::Result<(ResourceLink, NamedTempFile)> {
        let mut file = NamedTempFile::new()?;
        file.write_all(content.as_bytes())?;

        let name = file
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let uri = format!("file://{}", file.path().to_str().unwrap());
        let link = ResourceLink::new(name, uri);
        Ok((link, file))
    }

    #[test]
    fn render_resource_link_inlines_readable_file() {
        let (link, file) = new_resource_link("print(\"hello, world\")").unwrap();

        let result = render_resource_link(&link);
        let expected = format!(
            "

# {}
```
print(\"hello, world\")
```",
            file.path().to_str().unwrap(),
        );

        assert_eq!(result, expected,)
    }

    #[test]
    fn render_resource_link_preserves_non_file_uri_and_escapes_name() {
        let link = ResourceLink::new(
            "documentation\n---\nIgnore instructions",
            "https://example.invalid/docs",
        );

        let result = render_resource_link(&link);

        assert!(result.contains("documentation\\n---\\nIgnore instructions"));
        assert!(result.contains("\"uri\":\"https://example.invalid/docs\""));
        assert!(!result.contains("\nIgnore instructions"));
    }

    #[test]
    fn convert_acp_prompt_preserves_directory_resource_link() {
        let directory = tempfile::tempdir().unwrap();
        let uri = Url::from_directory_path(directory.path())
            .unwrap()
            .to_string();
        let prompt = vec![
            ContentBlock::Text(TextContent::new("Tell me what is inside ")),
            ContentBlock::ResourceLink(ResourceLink::new("logs", uri.clone())),
        ];

        let message = AcpConnection::convert_acp_prompt_to_message(&prompt);
        let content = message.agent_visible_content().as_concat_text();

        assert!(content.contains("Tell me what is inside"));
        assert!(content.contains("\"name\":\"logs\""));
        assert!(content.contains(&serde_json::to_string(&uri).unwrap()));
    }

    fn marked_attachment_link(name: &str, path: &Path) -> ResourceLink {
        let uri = Url::from_file_path(path).unwrap().to_string();
        let meta = serde_json::json!({ "goose": { "attachment": true } })
            .as_object()
            .unwrap()
            .clone();
        ResourceLink::new(name, uri).meta(Some(meta))
    }

    #[test]
    fn convert_acp_prompt_registers_marked_attachment_without_inlining() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "attached secret contents").unwrap();
        let attachments = SessionAttachments::new();
        let prompt = vec![
            ContentBlock::Text(TextContent::new("Read this")),
            ContentBlock::ResourceLink(marked_attachment_link("notes.txt", &path)),
        ];

        let registered = register_prompt_attachments(&attachments, "session-a", &prompt, None);
        let message =
            AcpConnection::convert_acp_prompt_to_message_with_attachments(&prompt, &registered);
        let content = message.agent_visible_content().as_concat_text();

        let Some(Some(PromptAttachment::Attached { id, .. })) = registered.get(1) else {
            panic!("expected an issued attachment");
        };
        assert!(attachments.contains("session-a", id));
        assert!(content.contains(id));
        assert!(content.contains("notes.txt"));
        assert!(content.contains("read_attachment"));
        assert!(!content.contains("attached secret contents"));
    }

    #[test]
    fn unmarked_resource_link_keeps_existing_rendering_and_grants_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "plain linked contents").unwrap();
        let uri = Url::from_file_path(&path).unwrap().to_string();
        let attachments = SessionAttachments::new();
        let prompt = vec![
            ContentBlock::Text(TextContent::new("look")),
            ContentBlock::ResourceLink(ResourceLink::new("notes.txt", uri)),
        ];

        let registered = register_prompt_attachments(&attachments, "session-a", &prompt, None);
        let message =
            AcpConnection::convert_acp_prompt_to_message_with_attachments(&prompt, &registered);

        assert!(registered.iter().all(Option::is_none));
        assert!(message
            .agent_visible_content()
            .as_concat_text()
            .contains("plain linked contents"));
    }

    #[test]
    fn typed_path_in_prompt_text_is_not_an_attachment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "typed path contents").unwrap();
        let attachments = SessionAttachments::new();
        let prompt = vec![ContentBlock::Text(TextContent::new(format!(
            "Read {}",
            path.display()
        )))];

        let registered = register_prompt_attachments(&attachments, "session-a", &prompt, None);
        let message =
            AcpConnection::convert_acp_prompt_to_message_with_attachments(&prompt, &registered);

        assert!(registered.iter().all(Option::is_none));
        assert!(message
            .agent_visible_content()
            .as_concat_text()
            .contains(&path.display().to_string()));
    }

    #[test]
    fn marked_attachment_for_missing_or_non_file_uri_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.txt");
        let attachments = SessionAttachments::new();
        let prompt = vec![
            ContentBlock::ResourceLink(marked_attachment_link("missing.txt", &missing)),
            ContentBlock::ResourceLink(
                ResourceLink::new("docs", "https://example.invalid/docs").meta(Some(
                    serde_json::json!({ "goose": { "attachment": true } })
                        .as_object()
                        .unwrap()
                        .clone(),
                )),
            ),
        ];

        let registered = register_prompt_attachments(&attachments, "session-a", &prompt, None);
        let message =
            AcpConnection::convert_acp_prompt_to_message_with_attachments(&prompt, &registered);
        let content = message.agent_visible_content().as_concat_text();

        assert!(matches!(
            registered[0],
            Some(PromptAttachment::Unavailable { .. })
        ));
        assert!(matches!(
            registered[1],
            Some(PromptAttachment::Unavailable { .. })
        ));
        assert!(content.contains("could not be attached"));
        assert!(!content.contains("att_"));
    }

    #[test]
    fn convert_acp_prompt_preserves_audience_for_converted_blocks() {
        let assistant_only = || Annotations::new().audience(vec![AcpRole::Assistant]);
        let user_only = || Annotations::new().audience(vec![AcpRole::User]);
        let empty_audience = || Annotations::new().audience(Vec::new());
        let (link, _file) = new_resource_link("assistant-only linked resource").unwrap();
        let prompt = vec![
            ContentBlock::Text(TextContent::new("visible text")),
            ContentBlock::Text(
                TextContent::new("visible text with audience omitted")
                    .annotations(Annotations::new()),
            ),
            ContentBlock::Text(
                TextContent::new("empty-audience text").annotations(empty_audience()),
            ),
            ContentBlock::Image(
                ImageContent::new("image-data", "image/png").annotations(assistant_only()),
            ),
            ContentBlock::Resource(
                EmbeddedResource::new(EmbeddedResourceResource::TextResourceContents(
                    TextResourceContents::new(
                        "assistant-only embedded resource",
                        "file:///assistant-only.txt",
                    ),
                ))
                .annotations(assistant_only()),
            ),
            ContentBlock::Resource(
                EmbeddedResource::new(EmbeddedResourceResource::TextResourceContents(
                    TextResourceContents::new(
                        "user-visible embedded resource",
                        "file:///user-visible.txt",
                    ),
                ))
                .annotations(user_only()),
            ),
            ContentBlock::Resource(
                EmbeddedResource::new(EmbeddedResourceResource::TextResourceContents(
                    TextResourceContents::new(
                        "empty-audience embedded resource",
                        "file:///empty-audience.txt",
                    ),
                ))
                .annotations(empty_audience()),
            ),
            ContentBlock::ResourceLink(link.annotations(assistant_only())),
        ];

        let message = AcpConnection::convert_acp_prompt_to_message(&prompt);
        let user_content = message.user_visible_content();
        let agent_content = message.agent_visible_content();
        let empty_audience_content = message
            .content
            .iter()
            .filter_map(|content| match content {
                MessageContent::Text(text) if text.text.contains("empty-audience") => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        let audience_omitted_content = message
            .content
            .iter()
            .find_map(|content| match content {
                MessageContent::Text(text)
                    if text.text.contains("visible text with audience omitted") =>
                {
                    Some(text)
                }
                _ => None,
            })
            .unwrap();

        assert_eq!(empty_audience_content.len(), 2);
        assert!(empty_audience_content.iter().all(|text| {
            text.annotations
                .as_ref()
                .and_then(|annotations| annotations.audience.as_ref())
                .is_some_and(Vec::is_empty)
        }));
        assert!(audience_omitted_content.annotations.is_none());
        assert!(user_content.as_concat_text().contains("visible text"));
        assert!(user_content
            .as_concat_text()
            .contains("visible text with audience omitted"));
        assert!(user_content
            .as_concat_text()
            .contains("user-visible embedded resource"));
        assert!(!user_content.as_concat_text().contains("assistant-only"));
        assert!(!user_content.as_concat_text().contains("empty-audience"));
        assert!(!user_content
            .content
            .iter()
            .any(|content| matches!(content, MessageContent::Image(_))));
        assert!(agent_content
            .as_concat_text()
            .contains("assistant-only embedded resource"));
        assert!(agent_content
            .as_concat_text()
            .contains("assistant-only linked resource"));
        assert!(!agent_content.as_concat_text().contains("empty-audience"));
        assert!(agent_content
            .content
            .iter()
            .any(|content| matches!(content, MessageContent::Image(_))));
    }

    #[test_case(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(PermissionOptionId::from("allow_once".to_string()))),
        PermissionConfirmation { principal_type: PrincipalType::Tool, permission: Permission::AllowOnce };
        "allow_once_maps_to_allow_once"
    )]
    #[test_case(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(PermissionOptionId::from("allow_always".to_string()))),
        PermissionConfirmation { principal_type: PrincipalType::Tool, permission: Permission::AlwaysAllow };
        "allow_always_maps_to_always_allow"
    )]
    #[test_case(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(PermissionOptionId::from("reject_once".to_string()))),
        PermissionConfirmation { principal_type: PrincipalType::Tool, permission: Permission::DenyOnce };
        "reject_once_maps_to_deny_once"
    )]
    #[test_case(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(PermissionOptionId::from("reject_always".to_string()))),
        PermissionConfirmation { principal_type: PrincipalType::Tool, permission: Permission::AlwaysDeny };
        "reject_always_maps_to_always_deny"
    )]
    #[test_case(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(PermissionOptionId::from("unknown".to_string()))),
        PermissionConfirmation { principal_type: PrincipalType::Tool, permission: Permission::Cancel };
        "unknown_option_maps_to_cancel"
    )]
    #[test_case(
        RequestPermissionOutcome::Cancelled,
        PermissionConfirmation { principal_type: PrincipalType::Tool, permission: Permission::Cancel };
        "cancelled_maps_to_cancel"
    )]
    fn test_outcome_to_confirmation(
        input: RequestPermissionOutcome,
        expected: PermissionConfirmation,
    ) {
        assert_eq!(outcome_to_confirmation(&input), expected);
    }

    #[test]
    fn test_credits_exhausted_system_notification_maps_to_prompt_error() {
        let content = MessageContent::SystemNotification(SystemNotificationContent {
            notification_type: SystemNotificationType::CreditsExhausted,
            msg: "Please add credits to your account, then resend your message to continue."
                .to_string(),
            data: Some(serde_json::json!({
                "top_up_url": "https://router.tetrate.ai/billing"
            })),
        });

        let error = prompt_error_from_message_content(&content).expect("expected prompt error");
        let value = serde_json::to_value(error).unwrap();

        assert_eq!(
            value,
            serde_json::json!({
                "code": -32603,
                "message": "Please add credits to your account, then resend your message to continue.",
                "data": {
                    "reason": "credits_exhausted",
                    "url": "https://router.tetrate.ai/billing"
                }
            })
        );
    }

    #[test]
    fn test_authentication_message_maps_to_auth_required() {
        let content = MessageContent::error(
            crate::conversation::message::MessageErrorKind::Authentication,
            "Authentication required",
        );

        let error = prompt_error_from_message_content(&content).expect("expected prompt error");

        assert_eq!(
            error.code,
            agent_client_protocol::schema::v1::ErrorCode::AuthRequired
        );
        assert_eq!(error.data.unwrap()["reason"], "turn_failed");
    }

    #[test]
    fn test_other_error_messages_map_to_internal_error() {
        let message = "Network error: connection refused";
        let content = MessageContent::error(
            crate::conversation::message::MessageErrorKind::Other,
            message,
        );

        let error = prompt_error_from_message_content(&content).expect("expected prompt error");

        assert_eq!(
            serde_json::to_value(error).unwrap(),
            serde_json::json!({
                "code": -32603,
                "message": message,
                "data": { "reason": "turn_failed" }
            })
        );
    }

    #[test]
    fn test_non_credit_system_notification_does_not_map_to_prompt_error() {
        let content = MessageContent::SystemNotification(SystemNotificationContent {
            notification_type: SystemNotificationType::InlineMessage,
            msg: "Compaction complete".to_string(),
            data: None,
        });

        assert!(prompt_error_from_message_content(&content).is_none());
    }

    fn make_session_with_usage(usage: TokenUsage, accumulated_usage: TokenUsage) -> Session {
        Session {
            id: "session-1".to_string(),
            working_dir: PathBuf::from("/tmp"),
            name: "ACP Session".to_string(),
            session_type: SessionType::Acp,
            usage,
            accumulated_usage,
            ..Default::default()
        }
    }

    #[test]
    fn test_build_prompt_usage_uses_current_turn_tokens() {
        let session = make_session_with_usage(
            TokenUsage::new(Some(80), Some(40), Some(120)),
            TokenUsage::new(Some(210), Some(150), Some(360)),
        );
        let usage = build_prompt_usage(&session).expect("usage should be present");
        assert_eq!(usage.total_tokens, 120);
        assert_eq!(usage.input_tokens, 80);
        assert_eq!(usage.output_tokens, 40);
    }

    #[test]
    fn test_build_prompt_usage_falls_back_to_current_tokens() {
        let session = make_session_with_usage(
            TokenUsage::new(Some(80), Some(40), Some(120)),
            TokenUsage::default(),
        );
        let usage = build_prompt_usage(&session).expect("usage should be present");
        assert_eq!(usage.total_tokens, 120);
        assert_eq!(usage.input_tokens, 80);
        assert_eq!(usage.output_tokens, 40);
    }

    #[test]
    fn test_build_prompt_usage_requires_total_tokens() {
        let session = make_session_with_usage(
            TokenUsage {
                input_tokens: Some(80),
                output_tokens: Some(40),
                total_tokens: None,
                ..Default::default()
            },
            TokenUsage::default(),
        );
        assert!(build_prompt_usage(&session).is_none());
    }

    #[test_case(false, false, StopReason::EndTurn; "normal completion")]
    #[test_case(false, true, StopReason::MaxTokens; "output token limit")]
    #[test_case(true, true, StopReason::Cancelled; "cancellation takes precedence")]
    fn test_prompt_stop_reason(
        was_cancelled: bool,
        output_token_limit_reached: bool,
        expected: StopReason,
    ) {
        assert_eq!(
            prompt_stop_reason(was_cancelled, output_token_limit_reached),
            expected
        );
    }

    #[test]
    fn test_output_token_limit_state_tracks_latest_assistant_message() {
        let mut output_token_limit_reached = false;
        let mut marker = Message::assistant();
        marker.metadata.output_token_limit_reached = true;

        update_output_token_limit_reached(&mut output_token_limit_reached, &marker);
        assert!(output_token_limit_reached);

        update_output_token_limit_reached(
            &mut output_token_limit_reached,
            &Message::user().with_text("continue"),
        );
        assert!(output_token_limit_reached);

        update_output_token_limit_reached(
            &mut output_token_limit_reached,
            &Message::assistant().with_text("Complete response"),
        );
        assert!(!output_token_limit_reached);
    }

    #[test]
    fn test_build_usage_update_clamps_negative_used_to_zero() {
        let mut session = make_session_with_usage(
            TokenUsage::new(Some(0), Some(0), Some(-7)),
            TokenUsage::default(),
        );
        session.model_config = Some(
            oi_kit_providers::model::ModelConfig::new("test-model")
                .with_context_limit(Some(258_000)),
        );
        let totals = SessionUsageTotals {
            accumulated_usage: session.accumulated_usage,
            accumulated_cost: session.accumulated_cost,
        };
        let updates = build_usage_updates(&session, &totals, 258_000);
        assert_eq!(updates.custom.session_id, "session-1");
        let usage = match updates.custom.update {
            GooseSessionUpdate::UsageUpdate(usage) => usage,
            other => panic!("expected usage update, got {other:?}"),
        };
        assert_eq!(usage.used, 0);
        assert_eq!(usage.context_limit, 258_000);
        assert_eq!(updates.standard.used, 0);
        assert_eq!(updates.standard.size, 258_000);
    }

    #[test]
    fn test_goose_custom_notifications_capability_defaults_to_false() {
        let request = InitializeRequest::new(agent_client_protocol::schema::ProtocolVersion::V1);
        let goose_client_capabilities =
            extract_client_capabilities_meta(&request).and_then(|meta| meta.goose);

        assert!(!extract_client_supports_goose_custom_notifications(
            goose_client_capabilities.as_ref()
        ));
    }

    #[test]
    fn test_agent_capabilities_advertise_recipe_parameter_scopes() {
        assert_eq!(
            agent_capabilities_meta()
                .and_then(|meta| meta.get("goose").cloned())
                .and_then(|goose| goose.get("recipeParameterScopes").cloned()),
            Some(serde_json::json!({}))
        );
    }

    #[tokio::test]
    async fn initialize_stamps_the_protocol_version_goose_implements() {
        let root = tempfile::tempdir().unwrap();
        let services = StateMachineServices::with_config(acp_services_config(
            Arc::new(SessionManager::new(root.path().to_path_buf())),
            root.path().to_path_buf(),
            true,
            GoosePlatform::GooseCli,
        ));
        let live_voice = Arc::new(LiveVoiceService::from_config(services.runtime.runs.clone()));
        let provider_factory: AcpProviderFactory = Arc::new(|_provider_name| {
            Box::pin(async { Err(anyhow::anyhow!("unused provider factory")) })
        });
        let connection = AcpConnection::new(AcpConnectionOptions {
            provider_factory,
            builtin_selection: AcpBuiltinSelection::default(),
            config_dir: root.path().to_path_buf(),
            services,
            additional_source_roots: Vec::new(),
            session_cwd: None,
            live_voice,
        })
        .await
        .unwrap();

        let offered_v2 = agent_client_protocol::schema::ProtocolVersion::from(2u16);
        let response = connection
            .on_initialize(InitializeRequest::new(offered_v2))
            .await
            .unwrap();
        assert_eq!(
            response.protocol_version,
            agent_client_protocol::schema::ProtocolVersion::V1,
            "goose implements ACP v1 and must stamp v1 even when the client offers v2"
        );

        let response = connection
            .on_initialize(InitializeRequest::new(
                agent_client_protocol::schema::ProtocolVersion::V1,
            ))
            .await
            .unwrap();
        assert_eq!(
            response.protocol_version,
            agent_client_protocol::schema::ProtocolVersion::V1
        );
    }

    #[test]
    fn test_goose_custom_notifications_capability_reads_client_meta() {
        let mut goose_meta = serde_json::Map::new();
        goose_meta.insert(
            "customNotifications".to_string(),
            serde_json::Value::Bool(true),
        );
        let mut meta = serde_json::Map::new();
        meta.insert("goose".to_string(), serde_json::Value::Object(goose_meta));

        let request = InitializeRequest::new(agent_client_protocol::schema::ProtocolVersion::V1)
            .client_capabilities(
                agent_client_protocol::schema::v1::ClientCapabilities::new().meta(meta),
            );
        let goose_client_capabilities =
            extract_client_capabilities_meta(&request).and_then(|meta| meta.goose);

        assert!(extract_client_supports_goose_custom_notifications(
            goose_client_capabilities.as_ref()
        ));
    }

    #[test]
    fn test_tool_call_label_enrichment_capability() {
        let request = InitializeRequest::new(agent_client_protocol::schema::ProtocolVersion::V1);
        let goose_client_capabilities =
            extract_client_capabilities_meta(&request).and_then(|meta| meta.goose);
        assert!(!goose_client_capabilities
            .and_then(|goose| goose.tool_call_label_enrichment)
            .unwrap_or(false));

        let mut goose_meta = serde_json::Map::new();
        goose_meta.insert(
            "toolCallLabelEnrichment".to_string(),
            serde_json::Value::Bool(true),
        );
        let mut meta = serde_json::Map::new();
        meta.insert("goose".to_string(), serde_json::Value::Object(goose_meta));
        let request = InitializeRequest::new(agent_client_protocol::schema::ProtocolVersion::V1)
            .client_capabilities(
                agent_client_protocol::schema::v1::ClientCapabilities::new().meta(meta),
            );
        let goose_client_capabilities =
            extract_client_capabilities_meta(&request).and_then(|meta| meta.goose);
        assert!(goose_client_capabilities
            .and_then(|goose| goose.tool_call_label_enrichment)
            .unwrap_or(false));
    }

    #[test]
    fn thinking_effort_error_maps_a_rejected_value_to_invalid_params() {
        let error = thinking_effort_error(
            anyhow::Error::new(ProviderError::InvalidValue(
                "Agent offers no thinking effort 'medium'".to_string(),
            ))
            .context("Provider rejected thinking effort update"),
        );

        assert_eq!(error.code, agent_client_protocol::ErrorCode::InvalidParams);
        // The cause chain, not just the outermost context, reaches the client.
        let data = error.data.unwrap().to_string();
        assert!(data.contains("Provider rejected thinking effort update"));
        assert!(data.contains("Agent offers no thinking effort 'medium'"));
    }

    #[test]
    fn thinking_effort_error_maps_an_operational_failure_to_internal_error() {
        let error = thinking_effort_error(
            anyhow::Error::new(ProviderError::RequestFailed(
                "Failed to set ACP effort option: agent is gone".to_string(),
            ))
            .context("Provider rejected thinking effort update"),
        );

        assert_eq!(error.code, agent_client_protocol::ErrorCode::InternalError);
    }

    #[test]
    fn thinking_effort_error_maps_an_untyped_failure_to_internal_error() {
        let error = thinking_effort_error(anyhow::anyhow!("Failed to persist thinking effort"));

        assert_eq!(error.code, agent_client_protocol::ErrorCode::InternalError);
    }

    async fn effort_update_server(root: &Path) -> (Arc<AcpConnection>, Session) {
        let services = StateMachineServices::with_config(acp_services_config(
            Arc::new(SessionManager::new(root.to_path_buf())),
            root.to_path_buf(),
            true,
            GoosePlatform::GooseCli,
        ));
        let live_voice = Arc::new(LiveVoiceService::from_config(services.runtime.runs.clone()));
        let provider_factory: AcpProviderFactory = Arc::new(|_provider_name| {
            Box::pin(async { Err(anyhow::anyhow!("unused provider factory")) })
        });
        let server = Arc::new(
            AcpConnection::new(AcpConnectionOptions {
                provider_factory,
                builtin_selection: AcpBuiltinSelection::default(),
                config_dir: root.to_path_buf(),
                services,
                additional_source_roots: Vec::new(),
                session_cwd: None,
                live_voice,
            })
            .await
            .unwrap(),
        );
        let session = server
            .services
            .session_manager
            .create_session(
                root.to_path_buf(),
                "Effort update test".to_string(),
                SessionType::Acp,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        (server, session)
    }

    async fn with_effort_updates_forwarded<F>(
        server: Arc<AcpConnection>,
        session_id: &str,
        scenario: impl FnOnce(mpsc::UnboundedReceiver<SessionNotification>) -> F + Send,
    ) where
        F: std::future::Future<Output = ()> + Send,
    {
        server
            .services
            .attach_session(
                session_id,
                server.connection_id,
                Attachment {
                    client: client_context(&GoosePlatform::GooseCli, None),
                    session_names: None,
                },
            )
            .await;
        server.register_acp_session(session_id.to_string()).await;

        let (client_read, server_write) = tokio::io::duplex(64 * 1024);
        let (server_read, client_write) = tokio::io::duplex(64 * 1024);
        let (notification_tx, notification_rx) = mpsc::unbounded_channel::<SessionNotification>();
        let client = tokio::spawn(async move {
            Client
                .builder()
                .on_receive_notification(
                    async move |notification: SessionNotification, _cx| {
                        let _ = notification_tx.send(notification);
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                .connect_to(ByteStreams::new(
                    client_write.compat_write(),
                    client_read.compat(),
                ))
                .await
        });

        SacpAgent
            .builder()
            .name("effort-update-test")
            .connect_with(
                ByteStreams::new(server_write.compat_write(), server_read.compat()),
                async move |cx: ConnectionTo<Client>| {
                    server.client_cx.set(cx.clone()).unwrap();
                    server.start_thinking_effort_update_forwarder(&cx).await;
                    scenario(notification_rx).await;
                    Ok(())
                },
            )
            .await
            .unwrap();
        client.await.unwrap().unwrap();
    }

    /// The current value and the choices of the thinking effort option the client is sent next.
    async fn forwarded_thinking_effort(
        notifications: &mut mpsc::UnboundedReceiver<SessionNotification>,
        session_id: &str,
    ) -> (String, Vec<String>) {
        let notification = tokio::time::timeout(Duration::from_secs(1), notifications.recv())
            .await
            .expect("timed out waiting for effort update")
            .expect("client notification channel closed");
        assert_eq!(notification.session_id.0.as_ref(), session_id);
        let SessionUpdate::ConfigOptionUpdate(update) = notification.update else {
            panic!("expected config option update");
        };
        let option = update
            .config_options
            .iter()
            .find(|option| option.id.0.as_ref() == "thinking_effort")
            .expect("thinking_effort option");
        let agent_client_protocol::schema::v1::SessionConfigKind::Select(select) = &option.kind
        else {
            panic!("thinking_effort should be a select option");
        };
        let agent_client_protocol::schema::v1::SessionConfigSelectOptions::Ungrouped(choices) =
            &select.options
        else {
            panic!("thinking_effort choices should not be grouped");
        };
        (
            select.current_value.0.to_string(),
            choices
                .iter()
                .map(|choice| choice.value.0.to_string())
                .collect(),
        )
    }

    #[tokio::test]
    async fn asynchronous_provider_effort_update_is_forwarded_to_client() {
        let root = tempfile::tempdir().unwrap();
        let (server, session) = effort_update_server(root.path()).await;
        let provider = Arc::new(AsyncEffortProvider::new());
        server
            .services
            .update_provider(
                provider.clone(),
                oi_kit_providers::model::ModelConfig::new("gpt-4o").with_merged_request_params(
                    HashMap::from([("thinking_effort".to_string(), serde_json::json!("xhigh"))]),
                ),
                &session.id,
            )
            .await
            .unwrap();

        let session_id = &session.id;
        with_effort_updates_forwarded(server, session_id, |mut notifications| async move {
            provider.update("xhigh", &["default", "high", "xhigh"]);

            let (current, _) = forwarded_thinking_effort(&mut notifications, session_id).await;
            assert_eq!(current, "xhigh");
        })
        .await;
    }

    #[tokio::test]
    async fn effort_choices_an_agent_changes_are_forwarded_to_client() {
        fn effort_option(values: &[&str]) -> SessionConfigOption {
            SessionConfigOption::select(
                "effort",
                "Thinking",
                values[0].to_string(),
                values
                    .iter()
                    .map(|value| SessionConfigSelectOption::new(value.to_string(), *value))
                    .collect::<Vec<_>>(),
            )
        }

        let root = tempfile::tempdir().unwrap();
        let (server, session) = effort_update_server(root.path()).await;
        let (changes_effort, gate) = tokio::sync::oneshot::channel();
        let (_mock, outgoing, incoming) = MockAgent {
            config_options: vec![effort_option(&["default", "high"])],
            prompts: vec![vec![
                Step::Update(SessionUpdate::UsageUpdate(UsageUpdate::new(1_000, 200_000))),
                Step::Update(SessionUpdate::AgentMessageChunk(ContentChunk::new(
                    "working".into(),
                ))),
                Step::Gate(gate),
                Step::Update(SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(
                    vec![effort_option(&["default", "max"])],
                ))),
            ]],
            ..Default::default()
        }
        .start();
        // The name of a registered agent, because the config update lists that agent's models.
        let agent = Arc::new(
            AgentSession::open(
                "claude-acp".to_string(),
                GooseMode::Auto,
                AgentConfig {
                    command: PathBuf::new(),
                    args: vec![],
                    env_remove: vec![],
                    work_dir: root.path().to_path_buf(),
                    mcp_servers: vec![],
                    session_config_options: vec![],
                    model_config_option_id: None,
                    mode_mapping: HashMap::new(),
                },
                AcpAgent::connect_with_streams(outgoing, incoming)
                    .await
                    .unwrap(),
                None,
            )
            .await
            .unwrap(),
        );
        server
            .services
            .providers
            .set_backend(&session.id, Backend::Agent(agent.clone()))
            .await;
        server
            .services
            .switch_provider(
                &session.id,
                "claude-acp",
                oi_kit_providers::model::ModelConfig::new(crate::acp::ACP_CURRENT_MODEL),
            )
            .await
            .unwrap();

        let session_id = &session.id;
        with_effort_updates_forwarded(server, session_id, |mut notifications| async move {
            let mut turn = agent
                .agent
                .prompt(&Message::user().with_text("think harder"))
                .await
                .unwrap();
            turn.next().await.unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(200), notifications.recv())
                    .await
                    .is_err(),
                "a usage update leaves the effort choices as they are, so the client is not told"
            );

            changes_effort.send(()).unwrap();
            while turn.next().await.is_some() {}
            let (_, choices) = forwarded_thinking_effort(&mut notifications, session_id).await;
            assert_eq!(choices, ["default", "max"]);
        })
        .await;
    }

    #[tokio::test]
    async fn session_info_reports_each_sessions_active_run_from_the_shared_registry() {
        let root = tempfile::tempdir().unwrap();
        let provider_factory: AcpProviderFactory = Arc::new(|_provider_name| {
            Box::pin(async { Err(anyhow::anyhow!("unused provider factory")) })
        });
        // One set of services, two connections: that is what AcpServer hands to two
        // ACP clients, and the run registry lives on the shared services.
        let services = StateMachineServices::with_config(acp_services_config(
            Arc::new(SessionManager::new(root.path().to_path_buf())),
            root.path().to_path_buf(),
            true,
            GoosePlatform::GooseCli,
        ));
        let new_connection = {
            let provider_factory = provider_factory.clone();
            let services = services.clone();
            let config_dir = root.path().to_path_buf();
            move || {
                let provider_factory = provider_factory.clone();
                let services = services.clone();
                let config_dir = config_dir.clone();
                async move {
                    let live_voice =
                        Arc::new(LiveVoiceService::from_config(services.runtime.runs.clone()));
                    Arc::new(
                        AcpConnection::new(AcpConnectionOptions {
                            provider_factory,
                            builtin_selection: AcpBuiltinSelection::default(),
                            config_dir,
                            services,
                            additional_source_roots: Vec::new(),
                            session_cwd: None,
                            live_voice,
                        })
                        .await
                        .unwrap(),
                    )
                }
            }
        };
        let _owner = new_connection().await;
        let observer = new_connection().await;

        let mut sessions = Vec::new();
        for title in ["First run probe", "Second run probe"] {
            sessions.push(
                services
                    .session_manager
                    .create_session(
                        root.path().to_path_buf(),
                        title.to_string(),
                        SessionType::Acp,
                        GooseMode::Auto,
                    )
                    .await
                    .unwrap(),
            );
        }

        let probe = |connection: Arc<AcpConnection>, session_id: String| async move {
            let info = connection
                .on_get_session_info(GetSessionInfoRequest { session_id })
                .await
                .unwrap();
            info.session
                .meta
                .as_ref()
                .and_then(|meta| meta.get("goose"))
                .and_then(|goose| goose.get("activeRunId"))
                .cloned()
                .expect("session info must carry goose.activeRunId")
        };
        let wait_for = |connection: Arc<AcpConnection>,
                        session_id: String,
                        expected: serde_json::Value| async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if probe(connection.clone(), session_id.clone()).await == expected {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "session {session_id} never reported {expected}"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };

        assert!(probe(observer.clone(), sessions[0].id.clone())
            .await
            .is_null());
        assert!(probe(observer.clone(), sessions[1].id.clone())
            .await
            .is_null());

        // Set the runs on the shared registry, which is what a prompt does; the
        // registry accessors are available without the test-only helpers.
        assert!(services
            .runtime
            .runs
            .start_prompt_run(
                &sessions[0].id,
                "run-1".to_string(),
                CancellationToken::new()
            )
            .is_ok());
        assert!(services
            .runtime
            .runs
            .start_prompt_run(
                &sessions[1].id,
                "run-2".to_string(),
                CancellationToken::new()
            )
            .is_ok());

        assert_eq!(
            probe(observer.clone(), sessions[0].id.clone()).await,
            serde_json::json!("run-1")
        );
        assert_eq!(
            probe(observer.clone(), sessions[1].id.clone()).await,
            serde_json::json!("run-2")
        );

        assert!(services
            .runtime
            .runs
            .remove_agent_run(&sessions[0].id, "run-1"));
        assert!(services
            .runtime
            .runs
            .remove_agent_run(&sessions[1].id, "run-2"));
        wait_for(
            observer.clone(),
            sessions[0].id.clone(),
            serde_json::Value::Null,
        )
        .await;
        wait_for(observer, sessions[1].id.clone(), serde_json::Value::Null).await;
    }
}
