#![recursion_limit = "256"]
#![allow(unused_attributes)]

use agent_client_protocol::schema::v1::{
    ListSessionsResponse, McpServer, PermissionOption, PermissionOptionKind,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionModeState, SessionUpdate, ToolCallContent, ToolCallStatus,
    ToolKind,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use fs_err as fs;
use goose::acp::server::{serve, AcpConnection, AcpConnectionOptions, AcpProviderFactory};
pub use goose::acp::PermissionDecision;
use goose::agents::GoosePlatform;
use goose::builtin_extension::register_builtin_extensions;
use goose::config::paths::Paths;
use goose::config::{GooseMode, PermissionManager};
use goose::providers::api_client::{ApiClient, AuthMethod as ApiAuthMethod};
use goose::providers::base::Provider;
use goose::providers::openai::OpenAiProvider;
use goose::scheduler::{ScheduledJob, SchedulerError, ValidatedScheduleRecipe};
use goose::scheduler_trait::SchedulerTrait;
use goose::session::Session as GooseSession;
use goose::session_context::SESSION_ID_HEADER;
use goose_test_support::{ExpectedSessionId, TEST_MODEL};
use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

static ACP_TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static ACP_CONFIG_ROOT: LazyLock<tempfile::TempDir> =
    LazyLock::new(|| tempfile::tempdir().unwrap());

struct FixtureScheduler {
    jobs: tokio::sync::Mutex<Vec<ScheduledJob>>,
}

impl FixtureScheduler {
    fn new() -> Self {
        Self {
            jobs: tokio::sync::Mutex::new(Vec::new()),
        }
    }

    async fn job_mut<F>(&self, id: &str, update: F) -> Result<(), SchedulerError>
    where
        F: FnOnce(&mut ScheduledJob),
    {
        let mut jobs = self.jobs.lock().await;
        let job = jobs
            .iter_mut()
            .find(|job| job.id == id)
            .ok_or_else(|| SchedulerError::JobNotFound(id.to_string()))?;
        update(job);
        Ok(())
    }
}

#[async_trait]
impl SchedulerTrait for FixtureScheduler {
    async fn add_scheduled_job(
        &self,
        job: ScheduledJob,
        _copy_recipe: bool,
    ) -> Result<(), SchedulerError> {
        let mut jobs = self.jobs.lock().await;
        if jobs.iter().any(|existing| existing.id == job.id) {
            return Err(SchedulerError::JobIdExists(job.id));
        }
        jobs.push(job);
        Ok(())
    }

    async fn add_scheduled_job_with_recipe(
        &self,
        job: ScheduledJob,
        _validated_recipe: ValidatedScheduleRecipe,
    ) -> Result<(), SchedulerError> {
        self.add_scheduled_job(job, false).await
    }

    async fn schedule_recipe(
        &self,
        recipe_path: PathBuf,
        cron_schedule: Option<String>,
    ) -> anyhow::Result<(), SchedulerError> {
        let id = recipe_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("test_recipe")
            .to_string();
        self.add_scheduled_job(
            ScheduledJob {
                id,
                source: recipe_path.to_string_lossy().to_string(),
                cron: cron_schedule.unwrap_or_else(|| "0 0 * * * *".to_string()),
                last_run: None,
                currently_running: false,
                paused: false,
                current_session_id: None,
                process_start_time: None,
                parameters: Vec::new(),
                recipe_base_dir: recipe_path
                    .parent()
                    .map(|parent| parent.to_string_lossy().to_string()),
            },
            false,
        )
        .await
    }

    async fn list_scheduled_jobs(&self) -> Vec<ScheduledJob> {
        self.jobs.lock().await.clone()
    }

    async fn remove_scheduled_job(
        &self,
        id: &str,
        _remove_recipe: bool,
    ) -> Result<(), SchedulerError> {
        let mut jobs = self.jobs.lock().await;
        if let Some(index) = jobs.iter().position(|job| job.id == id) {
            jobs.remove(index);
            Ok(())
        } else {
            Err(SchedulerError::JobNotFound(id.to_string()))
        }
    }

    async fn pause_schedule(&self, id: &str) -> Result<(), SchedulerError> {
        self.job_mut(id, |job| job.paused = true).await
    }

    async fn unpause_schedule(&self, id: &str) -> Result<(), SchedulerError> {
        self.job_mut(id, |job| job.paused = false).await
    }

    async fn run_now(&self, id: &str) -> Result<String, SchedulerError> {
        self.job_mut(id, |job| {
            job.last_run = Some(Utc::now());
            job.current_session_id = Some("test_session_123".to_string());
        })
        .await?;
        Ok("test_session_123".to_string())
    }

    async fn sessions(
        &self,
        sched_id: &str,
        _limit: usize,
    ) -> Result<Vec<(String, GooseSession)>, SchedulerError> {
        let jobs = self.jobs.lock().await;
        if jobs.iter().any(|job| job.id == sched_id) {
            Ok(Vec::new())
        } else {
            Err(SchedulerError::JobNotFound(sched_id.to_string()))
        }
    }

    async fn update_schedule(
        &self,
        sched_id: &str,
        new_cron: String,
    ) -> Result<(), SchedulerError> {
        self.job_mut(sched_id, |job| job.cron = new_cron).await
    }

    async fn kill_running_job(&self, sched_id: &str) -> Result<(), SchedulerError> {
        self.job_mut(sched_id, |job| {
            job.currently_running = false;
            job.current_session_id = None;
            job.process_start_time = None;
        })
        .await
    }

    async fn get_running_job_info(
        &self,
        sched_id: &str,
    ) -> Result<Option<(String, DateTime<Utc>)>, SchedulerError> {
        let jobs = self.jobs.lock().await;
        let job = jobs
            .iter()
            .find(|job| job.id == sched_id)
            .ok_or_else(|| SchedulerError::JobNotFound(sched_id.to_string()))?;
        Ok(job.current_session_id.clone().zip(job.process_start_time))
    }
}

fn http_error_response(response: &str) -> Option<(u16, &str)> {
    let (status, body) = response.strip_prefix("status:")?.split_once(' ')?;
    Some((status.parse().ok()?, body))
}

fn write_global_test_config(config_path: &Path, openai_base_url: &str) {
    let contents = fs::read_to_string(config_path).unwrap();
    let mut config: serde_yaml::Mapping = serde_yaml::from_str(&contents).unwrap();
    config.insert(
        serde_yaml::Value::String("OPENAI_HOST".to_string()),
        serde_yaml::Value::String(openai_base_url.to_string()),
    );

    let global_config_dir = Paths::config_dir();
    fs::create_dir_all(&global_config_dir).unwrap();
    let global_config_path = global_config_dir.join(goose::config::base::CONFIG_YAML_NAME);
    fs::write(&global_config_path, serde_yaml::to_string(&config).unwrap()).unwrap();
}

type ExchangeQueue = Arc<Mutex<VecDeque<(String, &'static str)>>>;
type RequestBodies = Arc<Mutex<Vec<serde_json::Value>>>;

pub struct RequestObserver {
    bodies: RequestBodies,
    queue: ExchangeQueue,
}

impl RequestObserver {
    pub fn take_requests(&self) -> Vec<serde_json::Value> {
        std::mem::take(&mut *self.bodies.lock().unwrap())
    }

    pub fn remaining(&self) -> usize {
        self.queue.lock().unwrap().len()
    }
}

pub struct OpenAiFixture {
    _server: MockServer,
    base_url: String,
    exchanges: Vec<(String, &'static str)>,
    queue: ExchangeQueue,
}

impl OpenAiFixture {
    /// Mock OpenAI streaming endpoint. Exchanges are (pattern, response) pairs.
    /// On mismatch, returns 417 of the diff in OpenAI error format.
    pub async fn new(
        exchanges: Vec<(String, &'static str)>,
        expected_session_id: Arc<dyn ExpectedSessionId>,
    ) -> Self {
        Self::with_response_delay(exchanges, expected_session_id, Duration::ZERO).await
    }

    pub async fn with_response_delay(
        exchanges: Vec<(String, &'static str)>,
        expected_session_id: Arc<dyn ExpectedSessionId>,
        delay: Duration,
    ) -> Self {
        Self::start(exchanges, expected_session_id, delay, None).await
    }

    pub async fn observed(
        exchanges: Vec<(String, &'static str)>,
        expected_session_id: Arc<dyn ExpectedSessionId>,
    ) -> (Self, RequestObserver) {
        let bodies = RequestBodies::default();
        let fixture = Self::start(
            exchanges,
            expected_session_id,
            Duration::ZERO,
            Some(bodies.clone()),
        )
        .await;
        let observer = RequestObserver {
            bodies,
            queue: fixture.queue.clone(),
        };
        (fixture, observer)
    }

    async fn start(
        exchanges: Vec<(String, &'static str)>,
        expected_session_id: Arc<dyn ExpectedSessionId>,
        delay: Duration,
        bodies: Option<RequestBodies>,
    ) -> Self {
        let mock_server = MockServer::start().await;
        let queue = Arc::new(Mutex::new(VecDeque::from(exchanges.clone())));

        // Always return the models when asked, as there is no POST data to validate
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_string(include_str!("../acp_test_data/openai_models.json")),
            )
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with({
                let queue = queue.clone();
                let expected_session_id = expected_session_id.clone();
                move |req: &wiremock::Request| {
                    if let Some(bodies) = &bodies {
                        let Ok(json) = req.body_json() else {
                            return ResponseTemplate::new(417).set_body_json(
                                serde_json::json!({"error": {"message": "Invalid JSON request"}}),
                            );
                        };
                        bodies.lock().unwrap().push(json);
                    }
                    let body = std::str::from_utf8(&req.body).unwrap_or("");

                    // Validate session ID header
                    let actual = req
                        .headers
                        .get(SESSION_ID_HEADER)
                        .and_then(|v| v.to_str().ok());
                    if let Err(e) = expected_session_id.validate(actual) {
                        return ResponseTemplate::new(417)
                            .insert_header("content-type", "application/json")
                            .set_body_json(serde_json::json!({"error": {"message": e}}));
                    }

                    // See if the actual request matches the expected pattern
                    let mut q = queue.lock().unwrap();
                    let (expected_body, response) = q.front().cloned().unwrap_or_default();
                    if !expected_body.is_empty() && body.contains(&expected_body) {
                        q.pop_front();
                        if let Some((status, error)) = http_error_response(response) {
                            return ResponseTemplate::new(status)
                                .insert_header("content-type", "application/json")
                                .set_body_string(error);
                        }
                        return ResponseTemplate::new(200)
                            .insert_header("content-type", "text/event-stream")
                            .set_body_string(response)
                            .set_delay(delay);
                    }
                    drop(q);

                    // If there was no body, the request was unexpected. Otherwise, it is a mismatch.
                    let message = if expected_body.is_empty() {
                        format!("Unexpected request:\n  {}", body)
                    } else {
                        format!(
                            "Expected body to contain:\n  {}\n\nActual body:\n  {}",
                            expected_body, body
                        )
                    };
                    // Use OpenAI's error response schema so the provider will pass the error through.
                    ResponseTemplate::new(417)
                        .insert_header("content-type", "application/json")
                        .set_body_json(serde_json::json!({"error": {"message": message}}))
                }
            })
            .mount(&mock_server)
            .await;

        let base_url = mock_server.uri();
        Self {
            _server: mock_server,
            base_url,
            exchanges,
            queue,
        }
    }

    pub fn uri(&self) -> &str {
        &self.base_url
    }

    pub fn reset(&self) {
        let mut queue = self.queue.lock().unwrap();
        *queue = VecDeque::from(self.exchanges.clone());
    }
}

type CompatDuplexStream = tokio_util::compat::Compat<tokio::io::DuplexStream>;

pub struct DuplexTransport {
    outgoing: CompatDuplexStream,
    incoming: CompatDuplexStream,
}

impl DuplexTransport {
    fn new(outgoing: CompatDuplexStream, incoming: CompatDuplexStream) -> Self {
        Self { outgoing, incoming }
    }

    fn into_byte_streams(
        self,
    ) -> agent_client_protocol::ByteStreams<CompatDuplexStream, CompatDuplexStream> {
        agent_client_protocol::ByteStreams::new(self.outgoing, self.incoming)
    }

    pub(crate) fn into_parts(self) -> (CompatDuplexStream, CompatDuplexStream) {
        (self.outgoing, self.incoming)
    }
}

// A fallback never grants more than was asked for, so AllowOnce has none.
#[allow(dead_code)]
pub fn map_permission_response(
    request: &RequestPermissionRequest,
    decision: PermissionDecision,
) -> RequestPermissionResponse {
    let selected_id = match decision {
        PermissionDecision::AllowAlways => {
            find_option(&request.options, PermissionOptionKind::AllowAlways)
                .or_else(|| find_option(&request.options, PermissionOptionKind::AllowOnce))
        }
        PermissionDecision::AllowOnce => {
            find_option(&request.options, PermissionOptionKind::AllowOnce)
        }
        PermissionDecision::RejectAlways => {
            find_option(&request.options, PermissionOptionKind::RejectAlways)
                .or_else(|| find_option(&request.options, PermissionOptionKind::RejectOnce))
        }
        PermissionDecision::RejectOnce => {
            find_option(&request.options, PermissionOptionKind::RejectOnce)
                .or_else(|| find_option(&request.options, PermissionOptionKind::RejectAlways))
        }
        PermissionDecision::Cancel => None,
    };

    if let Some(option_id) = selected_id {
        RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
            SelectedPermissionOutcome::new(option_id),
        ))
    } else {
        RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
    }
}

fn find_option(options: &[PermissionOption], kind: PermissionOptionKind) -> Option<String> {
    options
        .iter()
        .find(|opt| opt.kind == kind)
        .map(|opt| opt.option_id.0.to_string())
}

/// Wires up duplex streams, spawns `serve` for the given agent, and returns
/// the client transport plus the server handle.
#[allow(dead_code)]
pub async fn serve_agent_in_process(
    connection: Arc<AcpConnection>,
) -> (DuplexTransport, JoinHandle<()>) {
    let (client_read, server_write) = tokio::io::duplex(64 * 1024);
    let (server_read, client_write) = tokio::io::duplex(64 * 1024);

    let handle = tokio::spawn(async move {
        if let Err(e) = serve(
            connection,
            server_read.compat(),
            server_write.compat_write(),
        )
        .await
        {
            tracing::error!("ACP server error: {e}");
        }
    });

    let transport = DuplexTransport::new(client_write.compat_write(), client_read.compat());
    (transport, handle)
}

/// One ACP server's shared state: a single `StateMachineServices`, and with it
/// a single session store and active-run registry. A test that needs two
/// clients to see the same server starts one of these instead of one server per
/// client.
pub struct TestAcpServer {
    services: Arc<goose::agents::StateMachineServices>,
    provider_factory: AcpProviderFactory,
    builtins: Vec<String>,
    config_dir: PathBuf,
}

impl TestAcpServer {
    /// The permission manager every connection to this server shares.
    #[allow(dead_code)]
    pub fn permission_manager(&self) -> Arc<PermissionManager> {
        Arc::clone(&self.services.permission_manager)
    }

    /// Serves one more client, the way the HTTP transport serves another
    /// connection: a fresh `AcpConnection` over the same shared services.
    #[allow(dead_code)]
    pub async fn serve_client(&self) -> (DuplexTransport, JoinHandle<()>) {
        let live_voice = Arc::new(goose::acp::server::LiveVoiceService::from_config(
            self.services.runtime.runs.clone(),
        ));
        let connection = AcpConnection::new(AcpConnectionOptions {
            provider_factory: self.provider_factory.clone(),
            builtin_selection: goose::acp::server::AcpBuiltinSelection {
                explicit: self.builtins.clone(),
                ..Default::default()
            },
            config_dir: self.config_dir.clone(),
            services: Arc::clone(&self.services),
            additional_source_roots: Vec::new(),
            session_cwd: None,
            live_voice,
        })
        .await
        .unwrap();
        serve_agent_in_process(Arc::new(connection)).await
    }
}

/// Builds a test ACP server without serving anyone yet, so a test can connect
/// more than one client to it.
#[allow(dead_code)]
pub async fn start_test_acp_server(
    openai_base_url: &str,
    builtins: &[String],
    data_root: &std::path::Path,
    goose_mode: GooseMode,
    provider_factory: Option<AcpProviderFactory>,
    current_model: &str,
    disable_session_naming: bool,
) -> TestAcpServer {
    fs::create_dir_all(data_root).unwrap();
    // TODO: Paths::in_state_dir is global, ignoring per-test data_root
    fs::create_dir_all(Paths::in_state_dir("logs")).unwrap();
    let config_path = data_root.join(goose::config::base::CONFIG_YAML_NAME);
    if !config_path.exists() {
        fs::write(
            &config_path,
            format!(
                "GOOSE_MODEL: {current_model}\nGOOSE_PROVIDER: openai\nGOOSE_MODE: {}\nGOOSE_TOOL_PAIR_SUMMARIZATION: false\n",
                goose_mode
            ),
        )
        .unwrap();
    }
    write_global_test_config(&config_path, openai_base_url);
    let provider_factory = provider_factory.unwrap_or_else(|| {
        let base_url = openai_base_url.to_string();
        Arc::new(move |_provider_name| {
            let base_url = base_url.clone();
            Box::pin(async move {
                let api_client = ApiClient::new_with_tls(
                    base_url,
                    ApiAuthMethod::BearerToken("test-key".to_string()),
                    None,
                )
                .unwrap();
                let provider: Arc<dyn Provider> = Arc::new(OpenAiProvider::new(api_client));
                Ok(provider)
            })
        })
    });

    let mut services_config = goose::acp::server::acp_services_config(
        Arc::new(goose::session::SessionManager::new(data_root.to_path_buf())),
        data_root.to_path_buf(),
        disable_session_naming,
        GoosePlatform::GooseCli,
    );
    services_config.scheduler_service = Some(Arc::new(FixtureScheduler::new()));
    let services = goose::agents::StateMachineServices::with_config(services_config);

    TestAcpServer {
        services,
        provider_factory,
        builtins: builtins.to_vec(),
        config_dir: data_root.to_path_buf(),
    }
}

#[allow(dead_code)]
pub async fn spawn_acp_server_in_process(
    openai_base_url: &str,
    builtins: &[String],
    data_root: &std::path::Path,
    goose_mode: GooseMode,
    provider_factory: Option<AcpProviderFactory>,
    current_model: &str,
    disable_session_naming: bool,
) -> (DuplexTransport, JoinHandle<()>, Arc<PermissionManager>) {
    let server = start_test_acp_server(
        openai_base_url,
        builtins,
        data_root,
        goose_mode,
        provider_factory,
        current_model,
        disable_session_naming,
    )
    .await;
    let permission_manager = server.permission_manager();
    let (transport, handle) = server.serve_client().await;

    (transport, handle, permission_manager)
}

#[derive(Debug)]
pub struct TestOutput {
    pub text: String,
    pub tool_status: Option<ToolCallStatus>,
}

#[derive(Debug, PartialEq)]
pub enum Notification {
    UserMessage,
    AgentMessage,
    AgentThought,
    ToolCall,
    ToolCallKind(ToolKind),
    ToolCallContent(String),
    ToolCallStatus(ToolCallStatus),
    Plan,
    AvailableCommands,
    CurrentMode,
    ConfigOption,
    SessionInfoUpdate {
        title: Option<String>,
        updated_at: Option<String>,
        message_count: Option<u64>,
        user_set_name: Option<bool>,
    },
}

pub fn to_notifications(updates: &[SessionUpdate]) -> Vec<Notification> {
    let mut out = Vec::new();
    for u in updates {
        match u {
            SessionUpdate::UserMessageChunk(_) => {
                if out.last() != Some(&Notification::UserMessage) {
                    out.push(Notification::UserMessage);
                }
            }
            SessionUpdate::AgentMessageChunk(_) => {
                if out.last() != Some(&Notification::AgentMessage) {
                    out.push(Notification::AgentMessage);
                }
            }
            SessionUpdate::AgentThoughtChunk(_) => {
                if out.last() != Some(&Notification::AgentThought) {
                    out.push(Notification::AgentThought);
                }
            }
            SessionUpdate::ToolCall(_) => out.push(Notification::ToolCall),
            SessionUpdate::ToolCallUpdate(upd) => {
                if let Some(kind) = upd.fields.kind {
                    out.push(Notification::ToolCallKind(kind));
                }
                if let Some(ref content) = upd.fields.content {
                    for c in content {
                        let tag = match c {
                            ToolCallContent::Content(_) => "content",
                            ToolCallContent::Diff(_) => "diff",
                            ToolCallContent::Terminal(_) => "terminal",
                            _ => "unknown",
                        };
                        out.push(Notification::ToolCallContent(tag.into()));
                    }
                }
                if let Some(status) = upd.fields.status {
                    out.push(Notification::ToolCallStatus(status));
                }
            }
            SessionUpdate::Plan(_) => out.push(Notification::Plan),
            SessionUpdate::CurrentModeUpdate(_) => out.push(Notification::CurrentMode),
            SessionUpdate::ConfigOptionUpdate(_) => out.push(Notification::ConfigOption),
            SessionUpdate::SessionInfoUpdate(update) => {
                let meta = update.meta.as_ref();
                let is_active_run_update = meta
                    .and_then(|m| m.get("goose"))
                    .and_then(|g| g.get("activeRunId"))
                    .is_some();
                if is_active_run_update {
                    continue;
                }
                out.push(Notification::SessionInfoUpdate {
                    title: update.title.value().cloned(),
                    updated_at: update.updated_at.value().cloned(),
                    message_count: meta
                        .and_then(|m| m.get("messageCount"))
                        .and_then(|v| v.as_u64()),
                    user_set_name: meta
                        .and_then(|m| m.get("userSetName"))
                        .and_then(|v| v.as_bool()),
                });
            }
            _ => {}
        }
    }
    out
}

pub fn assert_notifications(actual: &[Notification], expected: &[Notification]) {
    assert_eq!(actual, expected);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelStateFixture {
    pub current_model_id: String,
    pub available_models: Vec<String>,
}

#[derive(Debug)]
pub struct SessionData<S> {
    pub session: S,
    pub models: Option<ModelStateFixture>,
    pub modes: Option<SessionModeState>,
}

pub struct TestConnectionConfig {
    pub mcp_servers: Vec<McpServer>,
    pub builtins: Vec<String>,
    pub goose_mode: GooseMode,
    pub cwd: Option<tempfile::TempDir>,
    pub data_root: PathBuf,
    pub provider_factory: Option<AcpProviderFactory>,
    // The model the server-side provider starts with. Defaults to TEST_MODEL.
    pub current_model: String,
    pub disable_session_naming: bool,
}

impl Default for TestConnectionConfig {
    fn default() -> Self {
        Self {
            mcp_servers: Vec::new(),
            builtins: Vec::new(),
            goose_mode: GooseMode::default(),
            cwd: None,
            data_root: PathBuf::new(),
            provider_factory: None,
            current_model: TEST_MODEL.to_string(),
            disable_session_naming: true,
        }
    }
}

#[async_trait]
pub trait Connection: Sized {
    type Session: Session;

    fn expected_session_id() -> Arc<dyn ExpectedSessionId>;
    async fn new(config: TestConnectionConfig, openai: OpenAiFixture) -> Self;
    async fn new_session(&mut self) -> anyhow::Result<SessionData<Self::Session>>;
    async fn load_session(
        &mut self,
        session_id: &str,
        mcp_servers: Vec<McpServer>,
    ) -> anyhow::Result<SessionData<Self::Session>>;
    async fn list_sessions(&self) -> anyhow::Result<ListSessionsResponse>;
    async fn close_session(&self, session_id: &str) -> anyhow::Result<()>;
    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()>;
    async fn set_mode(&self, session_id: &str, mode_id: &str) -> anyhow::Result<()>;
    async fn set_model(&self, session_id: &str, model_id: &str) -> anyhow::Result<()>;
    async fn set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> anyhow::Result<()>;
    fn data_root(&self) -> std::path::PathBuf;
    fn reset_openai(&self);
    fn reset_permissions(&self);
}

#[async_trait]
pub trait Session: std::fmt::Debug {
    fn session_id(&self) -> &agent_client_protocol::schema::v1::SessionId;
    fn work_dir(&self) -> std::path::PathBuf;
    /// Drains and returns raw session updates collected by the fixture.
    fn session_updates(&self) -> Vec<SessionUpdate>;
    /// Drains and returns simplified notifications collected by the fixture.
    fn notifications(&self) -> Vec<Notification>;
    async fn prompt(
        &mut self,
        text: &str,
        decision: PermissionDecision,
    ) -> anyhow::Result<TestOutput>;
    async fn prompt_with_image(
        &mut self,
        text: &str,
        image_b64: &str,
        mime_type: &str,
        decision: PermissionDecision,
    ) -> anyhow::Result<TestOutput>;
}

#[allow(dead_code)]
pub fn run_test<F>(fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let _guard = ACP_TEST_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    if std::env::var_os("GOOSE_PATH_ROOT").is_none() {
        std::env::set_var("GOOSE_PATH_ROOT", ACP_CONFIG_ROOT.path());
    }
    register_builtin_extensions(goose_mcp::BUILTIN_EXTENSIONS.clone());

    let handle = std::thread::Builder::new()
        .name("acp-test".to_string())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_stack_size(8 * 1024 * 1024)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(fut);
        })
        .unwrap();
    if let Err(err) = handle.join() {
        // Re-raise the original panic so the test shows the real failure message.
        std::panic::resume_unwind(err);
    }
}

pub async fn send_custom(
    cx: &agent_client_protocol::ConnectionTo<agent_client_protocol::Agent>,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, agent_client_protocol::Error> {
    let msg = agent_client_protocol::UntypedMessage::new(method, params).unwrap();
    cx.send_request(msg).block_task().await
}

pub mod provider;
pub mod server;
