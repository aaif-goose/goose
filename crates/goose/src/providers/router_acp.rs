use anyhow::Result;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::acp::{
    configured_model_for_provider, extension_configs_to_mcp_servers, AcpProvider,
    AcpProviderConfig, ACP_CURRENT_MODEL,
};
use crate::config::{Config, ConfigError};
use crate::providers::base::{
    current_working_dir, ProviderDef, ProviderDescriptor, ProviderMetadata,
};

pub const KORY_PROVIDER_NAME: &str = "kory";
pub const ROUTER_ACP_PROVIDER_NAME: &str = "router-acp";
const KORY_DOC_URL: &str = "https://github.com/hickoryai/kory-cli";
const KORY_ROUTER_CONFIG_KEY: &str = "KORY_ROUTER_CONFIG";
const LEGACY_ROUTER_CONFIG_KEY: &str = "ROUTER_ACP_CONFIG";

pub fn is_kory_router(provider_name: &str) -> bool {
    matches!(provider_name, KORY_PROVIDER_NAME | ROUTER_ACP_PROVIDER_NAME)
}

pub fn is_router_acp(provider_name: &str) -> bool {
    is_kory_router(provider_name)
}

pub struct KoryProvider;
pub struct RouterAcpProvider;

impl ProviderDescriptor for KoryProvider {
    fn metadata() -> ProviderMetadata {
        ProviderMetadata::new(
            KORY_PROVIDER_NAME,
            "Kory",
            "Built-in multi-account ACP router across agents and models.",
            ACP_CURRENT_MODEL,
            vec![],
            KORY_DOC_URL,
            vec![],
        )
        .with_setup_steps(vec![
            "Run `kory configure` to connect provider accounts and adjust routing settings",
            "Use .kory/router.yaml for project overrides, or set KORY_ROUTER_CONFIG to select a specific file",
        ])
    }
}

impl ProviderDescriptor for RouterAcpProvider {
    fn metadata() -> ProviderMetadata {
        ProviderMetadata::new(
            ROUTER_ACP_PROVIDER_NAME,
            "Kory Router (Legacy Alias)",
            "Legacy alias for Kory's built-in session router.",
            ACP_CURRENT_MODEL,
            vec![],
            KORY_DOC_URL,
            vec![],
        )
    }
}

struct GooseStartupObserver;

impl kory_router::session::StartupObserver for GooseStartupObserver {
    fn on_target_started(&self, target: &str) {
        crate::acp::startup_progress::observe_target_started(target);
    }

    fn on_target_failed(&self, target: &str) {
        crate::acp::startup_progress::observe_target_failed(target);
    }
}

fn explicit_config_param(config: &Config) -> Result<Option<String>> {
    for key in [KORY_ROUTER_CONFIG_KEY, LEGACY_ROUTER_CONFIG_KEY] {
        match config.get_param::<String>(key) {
            Ok(value) if !value.trim().is_empty() => return Ok(Some(value)),
            Ok(_) | Err(ConfigError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(None)
}

pub fn resolve_router_config(config: &Config, cwd: &Path) -> Result<(PathBuf, bool)> {
    let param = explicit_config_param(config)?;
    let has_env = std::env::var_os(kory_router::project_config::CONFIG_ENV).is_some()
        || std::env::var_os(kory_router::project_config::LEGACY_CONFIG_ENV).is_some();
    let selected = kory_router::project_config::select(param.as_deref().map(Path::new), cwd)
        .map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        selected.is_absolute(),
        "kory returned a non-absolute configuration path"
    );
    Ok((selected, param.is_some() || has_env))
}

pub fn load_router_config(path: &Path, explicit: bool) -> Result<kory_router::config::Config> {
    if explicit {
        kory_router::config::Config::from_file(path).map_err(Into::into)
    } else {
        kory_router::config::Config::load_or_default(path).map_err(Into::into)
    }
}

async fn build_in_process_shared(
    config_path: PathBuf,
    explicit: bool,
    working_dir: PathBuf,
) -> Result<Arc<kory_router::session::Shared>> {
    kory_router::transport::raise_open_file_limit();
    let cfg = tokio::task::spawn_blocking(move || -> Result<kory_router::config::Config> {
        match kory_router::accounts::adopt_seat_directories(&config_path) {
            Ok(report) => report.iter().for_each(|line| tracing::info!("{line}")),
            Err(err) => tracing::warn!("{err}"),
        }
        match kory_router::accounts::merge_same_login_accounts(&config_path) {
            Ok(report) => report.iter().for_each(|line| tracing::info!("{line}")),
            Err(err) => tracing::warn!("{err}"),
        }
        let cfg = load_router_config(&config_path, explicit)?;
        kory_router::local_state::migrate(&cfg);
        Ok(cfg)
    })
    .await??;

    let observer: Arc<dyn kory_router::session::StartupObserver> = Arc::new(GooseStartupObserver);
    kory_router::session::Shared::new_in_process(cfg, working_dir, Some(observer))
        .map_err(|error| anyhow::anyhow!("failed to initialize kory router: {error}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterStateSource {
    pub config: PathBuf,
    explicit: bool,
}

impl RouterStateSource {
    pub fn configured() -> Result<Self> {
        Self::configured_for(&current_working_dir())
    }

    pub fn configured_for(cwd: &Path) -> Result<Self> {
        let (config, explicit) = resolve_router_config(Config::global(), cwd)?;
        Ok(Self { config, explicit })
    }

    pub async fn delegates(
        &self,
        parent_session_ids: &[String],
        logs: &DelegateLogs,
        timeout: Duration,
    ) -> Result<Vec<RouterDelegate>> {
        let config_path = self.config.clone();
        let explicit = self.explicit;
        let parents = parent_session_ids.to_vec();
        let recent = logs.recent;
        let whole = logs.whole.clone();
        let live_only = logs.live_only;

        tokio::time::timeout(
            timeout,
            tokio::task::spawn_blocking(move || -> Result<Vec<RouterDelegate>> {
                let cfg = load_router_config(&config_path, explicit)?;
                if kory_router::state::StateStore::state_absent(&cfg.state_file) {
                    return Ok(Vec::new());
                }
                let store = kory_router::state::StateStore::open_readonly(
                    &cfg.state_file,
                    cfg.retention(),
                )?;
                let children = store.delegate_children(
                    &parents,
                    &kory_router::state::DelegateLogs {
                        recent: Some(recent),
                        whole,
                        live_only,
                    },
                )?;
                let envelope = serde_json::to_vec(&serde_json::json!({
                    "version": kory_router::state::STATE_QUERY_VERSION,
                    "command": "delegates",
                    "data": { "children": children },
                }))?;
                parse_delegates(&envelope)
            }),
        )
        .await
        .map_err(|_| anyhow::anyhow!("kory state-query timed out"))??
    }

    pub async fn accounts(&self, timeout: Duration) -> Result<Vec<RouterAccount>> {
        let config_path = self.config.clone();
        let explicit = self.explicit;
        tokio::time::timeout(
            timeout,
            tokio::task::spawn_blocking(move || -> Result<Vec<RouterAccount>> {
                let cfg = load_router_config(&config_path, explicit)?;
                let status = serde_json::to_vec(&kory_router::account_usage::status(&cfg))?;
                parse_accounts(&status)
            }),
        )
        .await
        .map_err(|_| anyhow::anyhow!("kory account-status timed out"))??
    }

    /// Every MCP server of `project`'s `.mcp.json` with the router's sign-in state for it.
    pub async fn mcp_servers(
        &self,
        project: &Path,
        timeout: Duration,
    ) -> Result<Vec<RouterMcpServer>> {
        let cfg = self.load().await?;
        let status = tokio::time::timeout(
            timeout,
            kory_router::mcp_oauth::project_status_json(
                project,
                &kory_router::mcp_oauth::store_root(),
                cfg.mcp_credential_command.as_ref(),
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("kory mcp-status timed out"))?;
        Ok(parse_mcp_servers(&status))
    }

    async fn load(&self) -> Result<kory_router::config::Config> {
        let config_path = self.config.clone();
        let explicit = self.explicit;
        tokio::task::spawn_blocking(move || load_router_config(&config_path, explicit)).await?
    }

    pub async fn session_status(
        &self,
        session_id: &str,
        timeout: Duration,
    ) -> Result<RouterSessionStatus> {
        let config_path = self.config.clone();
        let explicit = self.explicit;
        let session_id = session_id.to_string();
        tokio::time::timeout(
            timeout,
            tokio::task::spawn_blocking(move || -> Result<RouterSessionStatus> {
                let cfg = load_router_config(&config_path, explicit)?;
                if kory_router::state::StateStore::state_absent(&cfg.state_file) {
                    return Ok(RouterSessionStatus::default());
                }
                let store = kory_router::state::StateStore::open_readonly(
                    &cfg.state_file,
                    cfg.retention(),
                )?;
                let Some(record) = store.session_metadata(&session_id) else {
                    return Ok(RouterSessionStatus::default());
                };
                let scores = match &cfg.score_table {
                    Some(path) => kory_router::candidate::ScoreTable::from_file(path)
                        .map_err(anyhow::Error::msg)?,
                    None => kory_router::candidate::ScoreTable::builtin(),
                }
                .with_pinned_versions(&cfg);
                Ok(RouterSessionStatus::from_session(
                    &record.session,
                    &cfg,
                    &scores,
                ))
            }),
        )
        .await
        .map_err(|_| anyhow::anyhow!("kory state-query timed out"))??
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouterSessionStatus {
    pub agent: Option<String>,
    pub model: String,
    pub context: Option<(usize, usize)>,
    pub compaction_percent: Option<u8>,
}

impl RouterSessionStatus {
    fn from_session(
        session: &kory_router::state::PersistedSession,
        cfg: &kory_router::config::Config,
        scores: &kory_router::candidate::ScoreTable,
    ) -> Self {
        let candidate = kory_router::candidate::CandidateId::new(&session.agent, &session.model);
        let wire = kory_router::candidate::CandidateId::new(
            &session.agent,
            cfg.wire_api_model(&candidate),
        );
        let model = scores
            .row(&wire)
            .and_then(|row| row.family.as_ref().zip(row.version.as_ref()))
            .map(|(family, version)| {
                let version = if version.contains('.') {
                    version.clone()
                } else {
                    format!("{version}.0")
                };
                format!("{family}-{version}")
            })
            .unwrap_or_else(|| session.model.clone());
        Self {
            agent: (!session.agent.is_empty()).then(|| session.agent.clone()),
            model,
            context: scores
                .lookup(&candidate)
                .context_window
                .filter(|limit| *limit > 0)
                .map(|limit| (session.context_used as usize, limit as usize)),
            compaction_percent: cfg
                .agents
                .iter()
                .find(|agent| agent.name == session.agent)
                .and_then(|agent| agent.compaction_percent),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterMcpServer {
    pub name: String,
    pub state: McpServerState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpServerState {
    SignedIn,
    SignedOut,
    Degraded,
}

/// The servers the router brokers a sign-in for. One it only passes through (stdio, SSE or
/// its own credential) has no state and cannot be signed in or out, so it is left out.
pub fn parse_mcp_servers(status: &serde_json::Value) -> Vec<RouterMcpServer> {
    status["servers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(RouterMcpServer {
                name: row["name"].as_str()?.to_string(),
                state: match row["state"].as_str()? {
                    "signed-in" => McpServerState::SignedIn,
                    "signed-out" => McpServerState::SignedOut,
                    _ => McpServerState::Degraded,
                },
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct RouterAccount {
    pub id: String,
    pub provider: String,
    pub label: String,
    pub plan: Option<String>,
    pub state: AccountState,
    pub usage: AccountUsage,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccountUsage {
    pub session: Option<AccountUsageWindow>,
    pub weekly: Option<AccountUsageWindow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccountUsageWindow {
    pub percent: i64,
    pub max_percent: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountState {
    Available,
    Paused,
    SignedOut,
}

pub fn parse_accounts(json: &[u8]) -> Result<Vec<RouterAccount>> {
    #[derive(Deserialize)]
    struct Status {
        accounts: Vec<Account>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Account {
        id: String,
        provider: Option<String>,
        label: Option<String>,
        plan: Option<String>,
        auth_state: Option<String>,
        routing: Option<Routing>,
        usage: Option<Usage>,
        reserve_capacity: Option<ReserveCapacity>,
    }
    #[derive(Deserialize)]
    struct Routing {
        available: Option<bool>,
        reason: Option<String>,
    }
    #[derive(Deserialize)]
    struct Usage {
        #[serde(default)]
        windows: Vec<Window>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Window {
        id: Option<String>,
        percent: Option<i64>,
        scope: Option<String>,
        reserve_kind: Option<String>,
    }
    #[derive(Deserialize)]
    struct ReserveCapacity {
        session: Option<f64>,
        weekly: Option<f64>,
    }
    let status: Status = serde_json::from_slice(json)?;
    Ok(status
        .accounts
        .into_iter()
        .map(|account| {
            let routing = account.routing.as_ref();
            let state = if routing.and_then(|r| r.reason.as_deref()) == Some("authentication") {
                AccountState::SignedOut
            } else if routing.and_then(|r| r.available) == Some(true) {
                AccountState::Available
            } else if account.auth_state.as_deref() != Some("authenticated") {
                AccountState::SignedOut
            } else {
                AccountState::Paused
            };
            let window_usage = |kind: &str, reserve: Option<f64>| {
                let window = account
                    .usage
                    .as_ref()?
                    .windows
                    .iter()
                    .filter(|window| {
                        window.scope.is_none()
                            && window.id.as_deref() != Some("weekly_scoped")
                            && window.percent.is_some_and(|percent| percent >= 0)
                            && window.reserve_kind.as_deref() == Some(kind)
                    })
                    .max_by_key(|window| window.percent)?;
                Some(AccountUsageWindow {
                    percent: window.percent?,
                    max_percent: reserve
                        .filter(|reserve| {
                            reserve.is_finite() && *reserve > 0.0 && *reserve <= 100.0
                        })
                        .map_or(100.0, |reserve| 100.0 - reserve),
                })
            };
            let reserve = account.reserve_capacity.as_ref();
            let usage = AccountUsage {
                session: window_usage("session", reserve.and_then(|r| r.session)),
                weekly: window_usage("weekly", reserve.and_then(|r| r.weekly)),
            };
            let provider = account
                .provider
                .unwrap_or_else(|| account.id.split('@').next().unwrap_or_default().to_string());
            RouterAccount {
                plan: account.plan.filter(|plan| !plan.is_empty()),
                provider: if provider == "antigravity" {
                    "gemini".to_string()
                } else {
                    provider
                },
                label: account
                    .label
                    .filter(|label| !label.is_empty())
                    .unwrap_or_else(|| account.id.clone()),
                state,
                usage,
                id: account.id,
            }
        })
        .collect())
}

pub fn parse_session_agent(json: &[u8]) -> Result<Option<String>> {
    let value: serde_json::Value = serde_json::from_slice(json)?;
    if value.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
        anyhow::bail!("unexpected kory state-query session reply");
    }
    Ok(value
        .pointer("/data/session/agent")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string))
}

#[derive(Debug, Clone, Default)]
pub struct DelegateLogs {
    pub recent: usize,
    pub whole: Vec<String>,
    pub live_only: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouterDelegate {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub turn_started_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub has_response: bool,
    #[serde(default)]
    pub work_id: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    pub routing: Option<serde_json::Value>,
    #[serde(default)]
    pub log: Vec<RouterDelegateLog>,
}

impl RouterDelegate {
    pub fn parent_id(&self) -> Option<&str> {
        self.routing
            .as_ref()
            .and_then(|routing| routing.get("parent"))
            .and_then(serde_json::Value::as_str)
            .or_else(|| self.id.rsplit_once(DELEGATE_ID_SEPARATOR).map(|(p, _)| p))
    }
}

pub const DELEGATE_ID_SEPARATOR: &str = "::delegate-";

#[derive(Debug, Clone, Deserialize)]
pub struct RouterDelegateLog {
    pub ts: Option<DateTime<Utc>>,
    pub kind: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub summary: String,
    pub detail: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct StateQueryEnvelope {
    version: u32,
    command: String,
    data: DelegatesData,
}

#[derive(Deserialize)]
struct DelegatesData {
    children: Vec<RouterDelegate>,
}

pub fn parse_delegates(json: &[u8]) -> Result<Vec<RouterDelegate>> {
    let envelope: StateQueryEnvelope = serde_json::from_slice(json)?;
    if envelope.version != 1 || envelope.command != "delegates" {
        anyhow::bail!(
            "unexpected kory state-query reply: version {} {}",
            envelope.version,
            envelope.command
        );
    }
    Ok(envelope.data.children)
}

fn current_kory_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("kory"))
}

pub async fn connect_completion_session(
    work_dir: PathBuf,
    config: PathBuf,
    candidate: Option<String>,
) -> Result<AcpProvider> {
    let shared = build_in_process_shared(config, true, work_dir.clone()).await?;
    let (server_chan, client_chan) = agent_client_protocol::Channel::duplex();
    tokio::spawn(async move {
        if let Err(err) = kory_router::session::serve_shared(shared, server_chan).await {
            if !kory_router::transport::is_disconnect(&err) {
                tracing::warn!(%err, "in-process kory completion router exited with error");
            }
        }
    });

    let provider_config = AcpProviderConfig {
        command: current_kory_exe(),
        args: vec![],
        env: vec![],
        env_remove: vec![],
        work_dir,
        mcp_servers: vec![],
        session_mode_id: None,
        session_config_options: candidate
            .map(|candidate| vec![("router.candidate".to_string(), candidate)])
            .unwrap_or_default(),
        model_config_option_id: None,
        mode_mapping: HashMap::new(),
        terminal: false,
        notification_callback: None,
    };
    AcpProvider::connect_with_transport(
        KORY_PROVIDER_NAME.to_string(),
        crate::config::GooseMode::Chat,
        provider_config,
        client_chan,
    )
    .await
}

fn create_in_process(
    provider_name: &'static str,
    extensions: Vec<crate::config::ExtensionConfig>,
    working_dir: PathBuf,
    use_default_model: bool,
) -> BoxFuture<'static, Result<AcpProvider>> {
    Box::pin(async move {
        let config = Config::global();
        let RouterStateSource {
            config: router_config,
            explicit,
        } = RouterStateSource::configured_for(&working_dir)?;
        let goose_mode = config.resolve_goose_mode()?;
        let model = if use_default_model {
            ACP_CURRENT_MODEL.to_string()
        } else {
            let configured = configured_model_for_provider(config, provider_name);
            if configured == ACP_CURRENT_MODEL && provider_name == KORY_PROVIDER_NAME {
                configured_model_for_provider(config, ROUTER_ACP_PROVIDER_NAME)
            } else {
                configured
            }
        };

        let session_config_options = if model == ACP_CURRENT_MODEL || model == "default" {
            vec![]
        } else {
            vec![("model".to_string(), model)]
        };

        let shared = build_in_process_shared(router_config, explicit, working_dir.clone()).await?;
        let (server_chan, client_chan) = agent_client_protocol::Channel::duplex();
        tokio::spawn(async move {
            if let Err(err) = kory_router::session::serve_shared(shared, server_chan).await {
                if !kory_router::transport::is_disconnect(&err) {
                    tracing::warn!(%err, "in-process kory router exited with error");
                }
            }
        });

        let provider_config = AcpProviderConfig {
            command: current_kory_exe(),
            args: vec![],
            env: vec![],
            env_remove: vec![],
            work_dir: working_dir,
            mcp_servers: extension_configs_to_mcp_servers(&extensions),
            session_mode_id: None,
            session_config_options,
            model_config_option_id: Some("model".to_string()),
            mode_mapping: HashMap::new(),
            terminal: true,
            notification_callback: None,
        };

        AcpProvider::connect_with_transport(
            provider_name.to_string(),
            goose_mode,
            provider_config,
            client_chan,
        )
        .await
    })
}

impl ProviderDef for KoryProvider {
    type Provider = AcpProvider;
    const SESSION_BOUND: bool = true;
    const RUNS_OWN_TOOL_LOOP: bool = true;

    fn from_env(
        extensions: Vec<crate::config::ExtensionConfig>,
        tls_config: Option<crate::providers::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        Self::from_env_with_working_dir(extensions, current_working_dir(), tls_config)
    }

    fn from_env_with_working_dir(
        extensions: Vec<crate::config::ExtensionConfig>,
        working_dir: PathBuf,
        _tls_config: Option<crate::providers::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        create_in_process(KORY_PROVIDER_NAME, extensions, working_dir, false)
    }

    fn from_env_with_default_model(
        extensions: Vec<crate::config::ExtensionConfig>,
        _tls_config: Option<crate::providers::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        create_in_process(KORY_PROVIDER_NAME, extensions, current_working_dir(), true)
    }
}

impl ProviderDef for RouterAcpProvider {
    type Provider = AcpProvider;
    const SESSION_BOUND: bool = true;
    const RUNS_OWN_TOOL_LOOP: bool = true;

    fn from_env(
        extensions: Vec<crate::config::ExtensionConfig>,
        tls_config: Option<crate::providers::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        Self::from_env_with_working_dir(extensions, current_working_dir(), tls_config)
    }

    fn from_env_with_working_dir(
        extensions: Vec<crate::config::ExtensionConfig>,
        working_dir: PathBuf,
        _tls_config: Option<crate::providers::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        create_in_process(ROUTER_ACP_PROVIDER_NAME, extensions, working_dir, false)
    }

    fn from_env_with_default_model(
        extensions: Vec<crate::config::ExtensionConfig>,
        _tls_config: Option<crate::providers::api_client::TlsConfig>,
    ) -> BoxFuture<'static, Result<AcpProvider>> {
        create_in_process(
            ROUTER_ACP_PROVIDER_NAME,
            extensions,
            current_working_dir(),
            true,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn session_status_follows_the_requested_session_and_its_model_changes() {
        use kory_router::state::{PersistedSession, StateStore};

        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("router.yaml");
        let state = dir.path().join("state.db");
        let scores = dir.path().join("scores.yaml");
        std::fs::write(
            &scores,
            r#"
models:
  - {id: gemini-4-neon, family: neon, version: '4', context_window: 1000000}
  - {id: claude-opus-5-5, family: opus, version: '5.5', context_window: 200000}
"#,
        )
        .unwrap();
        std::fs::write(
            &config,
            format!(
                r#"
state_file: {}
score_table: {}
agents:
  - name: gemini@personal
    command: {{type: stdio, command: unused}}
    model_selection: {{type: config-option}}
    compaction_percent: 50
    models: [{{id: gemini-4-neon, cost_rank: 1}}]
  - name: claude@work
    command: {{type: stdio, command: unused}}
    model_selection: {{type: config-option}}
    compaction_percent: 80
    models: [{{id: opus, api_model: claude-opus-5-5, cost_rank: 1}}]
"#,
                state.display(),
                scores.display()
            ),
        )
        .unwrap();
        let cfg = kory_router::config::Config::load_or_default(&config).unwrap();
        let store = StateStore::load(&state, cfg.retention());
        store.upsert(
            "parent".into(),
            PersistedSession {
                agent: "gemini@personal".into(),
                model: "gemini-4-neon".into(),
                context_used: 165_000,
                ..Default::default()
            },
        );
        let child_id = "parent::delegate-child";
        store.upsert(
            child_id.into(),
            PersistedSession {
                agent: "claude@work".into(),
                model: "opus".into(),
                context_used: 32_000,
                parent_session_id: Some("parent".into()),
                ..Default::default()
            },
        );
        let source = RouterStateSource {
            config,
            explicit: true,
        };
        let timeout = Duration::from_secs(5);
        let parent = source.session_status("parent", timeout).await.unwrap();
        let child = source.session_status(child_id, timeout).await.unwrap();
        assert_eq!(
            parent,
            RouterSessionStatus {
                agent: Some("gemini@personal".into()),
                model: "neon-4.0".into(),
                context: Some((165_000, 1_000_000)),
                compaction_percent: Some(50),
            }
        );
        assert_eq!(
            child,
            RouterSessionStatus {
                agent: Some("claude@work".into()),
                model: "opus-5.5".into(),
                context: Some((32_000, 200_000)),
                compaction_percent: Some(80),
            }
        );
        store.set_context_used(child_id, 48_000);
        assert_eq!(
            source
                .session_status(child_id, timeout)
                .await
                .unwrap()
                .context,
            Some((48_000, 200_000))
        );
        assert_eq!(
            source.session_status("parent", timeout).await.unwrap(),
            parent
        );
        store.upsert(
            child_id.into(),
            PersistedSession {
                agent: "gemini@personal".into(),
                model: "gemini-4-neon".into(),
                ..Default::default()
            },
        );
        let switched = source.session_status(child_id, timeout).await.unwrap();
        assert_eq!(switched.agent, parent.agent);
        assert_eq!(switched.model, parent.model);
        assert_eq!(switched.context.unwrap().1, 1_000_000);
        assert_eq!(switched.compaction_percent, Some(50));
        assert_eq!(
            source.session_status("missing", timeout).await.unwrap(),
            RouterSessionStatus::default()
        );
    }

    #[test]
    fn account_status_preserves_authentication_and_routing_evidence() {
        let reply = br#"{"revision":"r","accounts":[
            {"id":"claude@a","provider":"claude","label":"a@example.com","plan":"Personal Max","authState":"authenticated","credentialPresent":true,"priority":1,"routing":{"available":true,"reason":null,"resetsAt":null}},
            {"id":"claude@w","provider":"claude","label":"w@example.com","authState":"authenticated","routing":{"available":false,"reason":"capacity","resetsAt":"2026-11-25T04:00:00.377938+00:00"}},
            {"id":"claude@b","provider":"claude","label":"b@example.com","authState":"rejected","routing":{"available":false,"reason":"authentication","resetsAt":null}},
            {"id":"grok@c","label":"","routing":null}]}"#;
        let accounts = parse_accounts(reply).unwrap();
        assert_eq!(accounts.len(), 4);
        assert_eq!(accounts[0].state, AccountState::Available);
        assert_eq!(accounts[0].label, "a@example.com");
        assert_eq!(
            accounts[1].state,
            AccountState::Paused,
            "authenticated but at a limit is still signed in"
        );
        assert_eq!(accounts[2].state, AccountState::SignedOut);
        assert_eq!(
            (
                accounts[3].provider.as_str(),
                accounts[3].label.as_str(),
                accounts[3].state
            ),
            ("grok", "grok@c", AccountState::SignedOut),
            "a missing provider, label or sign-in falls back without guessing it signed in"
        );
        let sparse = parse_accounts(br#"{"accounts":[
            {"id":"codex@a","routing":{"available":true}},
            {"id":"codex@b","authState":"refreshing","routing":{"available":true}},
            {"id":"codex@c","authState":"authenticated","routing":{"available":true,"reason":"authentication"}},
            {"id":"grok@d"}]}"#).unwrap();
        assert_eq!(
            sparse.iter().map(|a| a.state).collect::<Vec<_>>(),
            [
                AccountState::Available,
                AccountState::Available,
                AccountState::SignedOut,
                AccountState::SignedOut
            ]
        );
    }

    #[test]
    fn legacy_antigravity_provider_displays_as_gemini_and_keeps_its_id() {
        let legacy = parse_accounts(br#"{"accounts":[
            {"id":"antigravity@a","provider":"antigravity","label":"a@example.com","routing":{"available":true}},
            {"id":"antigravity@b","routing":{"available":true}}]}"#).unwrap();
        let canonical = parse_accounts(
            br#"{"accounts":[{"id":"gemini@a","provider":"gemini","routing":{"available":true}}]}"#,
        )
        .unwrap();
        assert_eq!(
            legacy
                .iter()
                .chain(&canonical)
                .map(|a| (a.provider.as_str(), a.id.as_str()))
                .collect::<Vec<_>>(),
            [
                ("gemini", "antigravity@a"),
                ("gemini", "antigravity@b"),
                ("gemini", "gemini@a")
            ]
        );
    }

    #[test]
    fn session_agent_comes_from_a_v1_session_envelope() {
        let reply = br#"{"version":1,"command":"session","data":{"session":{"router_session_id":"rtr-1","agent":"claude@a","model":"claude-opus-5-5","routing":{"candidate":"claude@a/claude-opus-5-5"}}}}"#;
        assert_eq!(
            parse_session_agent(reply).unwrap().as_deref(),
            Some("claude@a")
        );
        assert!(parse_session_agent(br#"{"version":2}"#).is_err());
    }

    #[test]
    fn delegates_reply_is_read_only_from_a_v1_delegates_envelope() {
        let reply = br#"{"version":1,"command":"delegates","data":{"children":[{
            "id":"rtr-1::delegate-d1","title":"t","agent":null,"model":"opus",
            "createdAt":"2026-10-13T20:32:10Z","updatedAt":"2026-10-13T20:40:19Z",
            "tokensTotal":1,"contextUsed":2,"routing":null,"hasResponse":false,
            "log":[{"ts":"2026-10-13T20:32:10Z","kind":"delegate_task","role":"user",
                    "summary":"task","detail":{"work_id":"w"}}]}]}}"#;
        let delegates = parse_delegates(reply).unwrap();
        assert_eq!(delegates[0].turn_started_at, None);
        assert_eq!(delegates[0].parent_id(), Some("rtr-1"));
        assert_eq!(delegates[0].log[0].kind, "delegate_task");

        let running = br#"{"version":1,"command":"delegates","data":{"children":[{
            "id":"rtr-1::delegate-d1","state":"running","turnStartedAt":"2026-10-13T20:35:10Z"
        }]}}"#;
        let delegates = parse_delegates(running).unwrap();
        assert_eq!(
            delegates[0].turn_started_at,
            Some("2026-10-13T20:35:10Z".parse().unwrap())
        );

        let other = br#"{"version":2,"command":"delegates","data":{"children":[]}}"#;
        assert!(parse_delegates(other).is_err());
    }

    #[test]
    #[serial_test::serial]
    fn router_config_uses_in_process_discovery_and_legacy_fallbacks() {
        let directory = tempfile::tempdir().unwrap();
        let home_str = directory.path().to_string_lossy().to_string();
        let _guard = env_lock::lock_env([
            ("HOME", Some(home_str.as_str())),
            (KORY_ROUTER_CONFIG_KEY, None::<&str>),
            (LEGACY_ROUTER_CONFIG_KEY, None::<&str>),
        ]);
        let config = Config::new(directory.path().join("config.yaml"), "test").unwrap();
        let cwd = directory.path().join("project");
        std::fs::create_dir_all(cwd.join(".git")).unwrap();

        let (default_path, explicit) = resolve_router_config(&config, &cwd).unwrap();
        assert_eq!(
            default_path,
            directory.path().join(".config/kory/router.yaml")
        );
        assert!(!explicit);

        std::fs::create_dir_all(cwd.join(".router-acp")).unwrap();
        std::fs::write(cwd.join(".router-acp/router.yaml"), "{}\n").unwrap();
        assert_eq!(
            resolve_router_config(&config, &cwd).unwrap().0,
            cwd.join(".router-acp/router.yaml")
        );

        std::fs::create_dir_all(cwd.join(".kory")).unwrap();
        std::fs::write(cwd.join(".kory/router.yaml"), "{}\n").unwrap();
        assert_eq!(
            resolve_router_config(&config, &cwd).unwrap().0,
            cwd.join(".kory/router.yaml")
        );

        let override_file = directory.path().join("custom.yaml");
        config
            .set_param(
                LEGACY_ROUTER_CONFIG_KEY,
                override_file.display().to_string(),
            )
            .unwrap();
        let (resolved, explicit) = resolve_router_config(&config, &cwd).unwrap();
        assert_eq!(resolved, override_file);
        assert!(explicit);
    }
}
