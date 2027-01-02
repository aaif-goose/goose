use anyhow::{anyhow, bail, Result};
use oi_kit_acp::client::{AcpAgent, AgentProcess, ConfigOption, McpServer, Modes};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tracing::warn;

use super::explained;
use crate::agents::extension_config::ExtensionConfigResolver;
use crate::config::{Config, ExtensionConfig, GooseMode};
use crate::providers::base::current_working_dir;
use crate::providers::provider_registry::AgentConfigBuilder;
use oi_kit_providers::context_limit::ContextLimitResolver;
use oi_kit_providers::errors::ProviderError;
use oi_kit_providers::model::ModelConfig;
use oi_kit_providers::thinking::{
    ThinkingEffortCapability, ThinkingEffortOption, ThinkingEffortSupport,
};

pub const ACP_CURRENT_MODEL: &str = "current";

const EFFORT_CONFIG_OPTION_ID: &str = "effort";

pub(super) const THINKING_EFFORT_PARAM: &str = "thinking_effort";

pub struct AgentConfig {
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env_remove: Vec<String>,
    pub work_dir: PathBuf,
    pub mcp_servers: Vec<McpServer>,
    pub session_config_options: Vec<(String, String)>,
    pub model_config_option_id: Option<String>,
    pub mode_mapping: HashMap<GooseMode, Vec<String>>,
}

/// An agent that is given up on before its session is open may never answer, so the client
/// is stopped without waiting for it.
struct Opening(Option<AcpAgent>);

impl Drop for Opening {
    fn drop(&mut self) {
        if let Some(agent) = self.0.take() {
            agent.abandon();
        }
    }
}

pub struct AgentSession {
    pub name: String,
    pub agent: Arc<AcpAgent>,
    pub(crate) config: AgentConfig,
    /// The mode goose last asked for. The agent can change its own mode, so readers go
    /// through `goose_mode()`.
    goose_mode: Mutex<GooseMode>,
    applied_model: Mutex<Option<String>>,
}

impl AgentSession {
    pub async fn connect(
        name: String,
        goose_mode: GooseMode,
        config: AgentConfig,
        saved_session_id: Option<&str>,
    ) -> Result<Self> {
        let agent = AcpAgent::connect(AgentProcess {
            command: config.command.clone(),
            args: config.args.clone(),
            env_remove: config.env_remove.clone(),
        })
        .await?;
        Self::open(name, goose_mode, config, agent, saved_session_id).await
    }

    /// A session that belongs to no goose session: in the current directory, on the
    /// agent's own model.
    pub async fn standalone(name: &str, agent_config: AgentConfigBuilder) -> Result<Self> {
        let config = agent_config(&[], current_working_dir(), true)?;
        let goose_mode = Config::global().resolve_goose_mode()?;
        Self::connect(name.to_string(), goose_mode, config, None).await
    }

    pub async fn open(
        name: String,
        goose_mode: GooseMode,
        config: AgentConfig,
        agent: AcpAgent,
        saved_session_id: Option<&str>,
    ) -> Result<Self> {
        let mut opening = Opening(Some(agent));
        let agent = opening.0.as_ref().unwrap();

        let loaded = match saved_session_id {
            Some(id) => agent
                .open_load(id, &config.work_dir, &config.mcp_servers)
                .await
                .inspect_err(|error| {
                    warn!("ACP agent could not load session {id}, opening a new one: {error:#}")
                })
                .is_ok(),
            None => false,
        };
        if !loaded {
            agent
                .open_new(&config.work_dir, &config.mcp_servers)
                .await?;
        }
        configure(agent, &config, goose_mode).await?;

        let applied_model = config.model_config_option_id.as_ref().and_then(|id| {
            if loaded {
                agent
                    .snapshot()
                    .config_options
                    .into_iter()
                    .find(|option| &option.id == id)
                    .map(|option| option.current)
            } else {
                config
                    .session_config_options
                    .iter()
                    .find(|(option_id, _)| option_id == id)
                    .map(|(_, value)| value.clone())
            }
        });
        Ok(Self {
            name,
            agent: Arc::new(opening.0.take().unwrap()),
            config,
            goose_mode: Mutex::new(goose_mode),
            applied_model: Mutex::new(applied_model),
        })
    }

    pub fn goose_mode(&self) -> GooseMode {
        let asked = *self.goose_mode.lock().unwrap();
        let snapshot = self.agent.snapshot();
        option_in_category(&snapshot.config_options, "mode")
            .map(|option| &option.current)
            .or(snapshot.modes.as_ref().map(|modes| &modes.current))
            .and_then(|mode_id| {
                resolve_mode(
                    &reverse_mode_mapping(&self.config.mode_mapping),
                    mode_id,
                    asked,
                )
            })
            .unwrap_or(asked)
    }

    pub async fn update_mode(&self, mode: GooseMode) -> Result<()> {
        if let Some(candidates) = self.config.mode_mapping.get(&mode) {
            let snapshot = self.agent.snapshot();
            let Some(mode_id) = select_mode_id(candidates, snapshot.modes.as_ref()) else {
                bail!(
                    "None of the mode ids [{}] are offered by the agent",
                    candidates.join(", ")
                );
            };
            let result = match option_in_category(&snapshot.config_options, "mode") {
                Some(option) => self.agent.set_config_option(&option.id, &mode_id).await,
                None => self.agent.set_mode(&mode_id).await,
            };
            result.map_err(|error| explained("Failed to set mode", error))?;
        }

        *self.goose_mode.lock().unwrap() = mode;
        Ok(())
    }

    pub async fn apply_model(&self, model_name: &str) -> Result<()> {
        let Some(config_id) = &self.config.model_config_option_id else {
            return Ok(());
        };
        if model_name == ACP_CURRENT_MODEL
            || self.applied_model.lock().unwrap().as_deref() == Some(model_name)
        {
            return Ok(());
        }

        let value = if self.name == crate::providers::cursor_agent::CURSOR_AGENT_PROVIDER_NAME {
            crate::providers::cursor_agent::resolve_model(model_name, &self.models()?)
        } else {
            model_name.to_owned()
        };
        self.agent.set_config_option(config_id, &value).await?;
        *self.applied_model.lock().unwrap() = Some(model_name.to_string());
        Ok(())
    }

    /// The agent's own current value is the redundant-send guard, not a record of what
    /// goose last sent: the agent resets its effort by itself, on a model switch for one.
    async fn set_effort_option(
        &self,
        capability: &ThinkingEffortCapability,
        value: &str,
    ) -> Result<()> {
        if capability.current.as_deref() == Some(value) {
            return Ok(());
        }
        self.agent
            .set_config_option(&capability.option_id, value)
            .await
    }

    pub async fn apply_effort(&self, model_config: &ModelConfig) -> Result<()> {
        let Some(capability) = extract_effort_capability(&self.agent.snapshot().config_options)
        else {
            return Ok(());
        };
        let Some(mapped) = resolve_effort_value(&capability, model_config) else {
            return Ok(());
        };

        self.set_effort_option(&capability, &mapped).await
    }

    pub fn effort_support(&self) -> ThinkingEffortSupport {
        effort_support(&self.agent.snapshot().config_options)
    }

    /// Fails with a `ProviderError`, which tells a value the agent does not offer from a
    /// request that failed.
    pub async fn set_effort(&self, value: &str) -> Result<()> {
        let not_offered =
            || ProviderError::InvalidValue(format!("Agent offers no thinking effort '{value}'"));
        let Some(capability) = extract_effort_capability(&self.agent.snapshot().config_options)
        else {
            // Without an effort option the one choice clients are offered is "off".
            if value.eq_ignore_ascii_case("off") {
                return Ok(());
            }
            return Err(not_offered().into());
        };
        let mapped = map_effort_value(&capability, value).ok_or_else(not_offered)?;

        self.set_effort_option(&capability, &mapped)
            .await
            .map_err(|error| effort_option_error(value, error))?;
        Ok(())
    }

    pub fn models(&self) -> Result<Vec<String>> {
        option_in_category(&self.agent.snapshot().config_options, "model")
            .map(|option| {
                option
                    .values
                    .iter()
                    .map(|(value, _)| value.clone())
                    .collect()
            })
            .ok_or_else(|| anyhow!("{}: agent returned no model config_options", self.name))
    }

    pub async fn context_limit(&self, model: &str) -> Result<usize> {
        let override_limit = Config::global().get_goose_context_limit()?;
        Ok(
            ContextLimitResolver::new(crate::providers::catalog_provider_id(&self.name))
                .resolve(model, override_limit, || async {
                    let size = self.agent.snapshot().context_size;
                    Ok((size > 0).then_some(size as usize))
                })
                .await,
        )
    }
}

async fn configure(agent: &AcpAgent, config: &AgentConfig, goose_mode: GooseMode) -> Result<()> {
    for (id, value) in &config.session_config_options {
        agent.set_config_option(id, value).await.map_err(|error| {
            explained(
                format!("ACP agent rejected session/set_config_option for '{id}'"),
                error,
            )
        })?;
    }

    let Some(modes) = agent.snapshot().modes else {
        return Ok(());
    };
    let Some(candidates) = config.mode_mapping.get(&goose_mode) else {
        return Ok(());
    };
    let Some(mode_id) = select_mode_id(candidates, Some(&modes)) else {
        let available: Vec<&str> = modes.available.iter().map(|(id, _)| id.as_str()).collect();
        bail!(
            "Requested mode(s) [{}] not offered by agent. Available modes: {}",
            candidates.join(", "),
            available.join(", ")
        );
    };
    if modes.current != mode_id {
        agent
            .set_mode(&mode_id)
            .await
            .map_err(|error| explained("ACP agent rejected session/set_mode", error))?;
    }
    Ok(())
}

fn option_in_category<'a>(options: &'a [ConfigOption], category: &str) -> Option<&'a ConfigOption> {
    options
        .iter()
        .find(|option| option.category.as_deref() == Some(category))
}

fn select_mode_id(candidates: &[String], modes: Option<&Modes>) -> Option<String> {
    match modes {
        Some(modes) => candidates
            .iter()
            .find(|candidate| modes.available.iter().any(|(id, _)| id == *candidate))
            .cloned(),
        None => candidates.first().cloned(),
    }
}

pub(crate) async fn resolve_extensions_for_mcp(
    configs: Vec<ExtensionConfig>,
    resolver: &impl ExtensionConfigResolver,
) -> Result<Vec<ExtensionConfig>> {
    let mut resolved = Vec::with_capacity(configs.len());
    for config in configs {
        if matches!(
            config,
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                socket: Some(_),
                ..
            })
        ) {
            resolved.push(config);
            continue;
        }
        resolved.push(config.resolve(resolver).await?);
    }
    Ok(resolved)
}

pub fn extension_configs_to_mcp_servers(configs: &[ExtensionConfig]) -> Vec<McpServer> {
    let mut servers = Vec::new();

    for config in configs {
        match config {
            ExtensionConfig::External(
                oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                    name,
                    socket: Some(_),
                    ..
                },
            ) => {
                tracing::debug!(
                    name,
                    "skipping socket-backed HTTP extension, unsupported by ACP"
                );
            }
            ExtensionConfig::External(
                oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                    name,
                    uri,
                    headers,
                    socket: None,
                    ..
                },
            ) => servers.push(McpServer::Http {
                name: name.clone(),
                url: uri.clone(),
                headers: headers
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            }),
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
                name,
                cmd,
                args,
                envs,
                ..
            }) => servers.push(McpServer::Stdio {
                name: name.clone(),
                command: cmd.clone(),
                args: args.clone(),
                env: envs.get_env().into_iter().collect(),
            }),
            _ => {}
        }
    }

    servers
}

fn extract_effort_capability(config_options: &[ConfigOption]) -> Option<ThinkingEffortCapability> {
    let option = option_in_category(config_options, "thought_level").or_else(|| {
        config_options
            .iter()
            .find(|option| option.id == EFFORT_CONFIG_OPTION_ID)
    })?;
    if option.values.is_empty() {
        return None;
    }
    Some(ThinkingEffortCapability {
        option_id: option.id.clone(),
        values: option
            .values
            .iter()
            .map(|(value, label)| ThinkingEffortOption {
                value: value.clone(),
                label: label.clone(),
            })
            .collect(),
        current: Some(option.current.clone()),
    })
}

pub(crate) fn effort_support(config_options: &[ConfigOption]) -> ThinkingEffortSupport {
    extract_effort_capability(config_options).map_or(
        ThinkingEffortSupport::Unsupported,
        ThinkingEffortSupport::Options,
    )
}

fn map_effort_value(capability: &ThinkingEffortCapability, value: &str) -> Option<String> {
    let offered = |candidate: &str| {
        capability
            .values
            .iter()
            .find(|option| option.value.eq_ignore_ascii_case(candidate))
            .map(|option| option.value.clone())
    };

    offered(value).or_else(|| {
        let synonyms: &[&str] = match value.to_lowercase().as_str() {
            // Harnesses that always reason have no "off"; their default is the
            // closest thing to not forcing an effort level.
            "off" => &["default"],
            "max" => &["xhigh"],
            "xhigh" => &["max"],
            _ => &[],
        };
        synonyms.iter().find_map(|candidate| offered(candidate))
    })
}

// Shared with the config menu, so that what is advertised is what is applied. A saved
// pick the agent no longer offers, because a model switch rebuilt its selector, is not
// cleared: it applies again when the user switches back.
pub(super) fn resolve_effort_value(
    capability: &ThinkingEffortCapability,
    model_config: &ModelConfig,
) -> Option<String> {
    model_config
        .request_param::<String>(THINKING_EFFORT_PARAM)
        .and_then(|value| map_effort_value(capability, &value))
        .or_else(|| {
            Config::global()
                .get_goose_thinking_effort()
                .and_then(|effort| map_effort_value(capability, &effort.to_string()))
        })
}

/// Separate a value the agent evaluated and refused from an operational failure.
/// Only an agent that actually processed the request answers with the JSON-RPC
/// `invalid_params` code; the client library synthesizes `internal_error` for a
/// dead subprocess or dropped connection, and goose's own send failures carry no
/// ACP error at all.
fn effort_option_error(value: &str, error: anyhow::Error) -> ProviderError {
    match error.downcast_ref::<oi_kit_acp::client::Error>() {
        Some(acp_error) if acp_error.is_invalid_params() => ProviderError::InvalidValue(format!(
            "Agent rejected thinking effort '{value}': {acp_error}"
        )),
        _ => ProviderError::RequestFailed(format!("Failed to set ACP effort option: {error}")),
    }
}

fn reverse_mode_mapping(
    mode_mapping: &HashMap<GooseMode, Vec<String>>,
) -> HashMap<String, Vec<GooseMode>> {
    let mut reverse: HashMap<String, Vec<GooseMode>> = HashMap::new();
    for (mode, ids) in mode_mapping {
        for id in ids {
            reverse.entry(id.clone()).or_default().push(*mode);
        }
    }
    reverse
}

fn resolve_mode(
    reverse_modes: &HashMap<String, Vec<GooseMode>>,
    mode_id: &str,
    current: GooseMode,
) -> Option<GooseMode> {
    let candidates = reverse_modes.get(mode_id)?;
    if candidates.contains(&current) {
        Some(current)
    } else {
        Some(candidates[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::extension::Envs;
    use crate::conversation::message::Message;
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, ConfigOptionUpdate, CurrentModeUpdate, SessionConfigOption,
        SessionConfigOptionCategory, SessionConfigSelectOption, SessionMode, SessionModeId,
        SessionModeState, SessionUpdate, UsageUpdate,
    };
    use futures::StreamExt;
    use oi_kit_acp::client::testing::{MockAgent, MockHandle, Step, SESSION_ID};
    use std::time::Duration;
    use test_case::test_case;

    async fn open(
        mock: MockAgent,
        goose_mode: GooseMode,
        config: AgentConfig,
        saved_session_id: Option<&str>,
    ) -> (Result<AgentSession>, MockHandle) {
        let (mock, outgoing, incoming) = mock.start();
        let agent = AcpAgent::connect_with_streams(outgoing, incoming)
            .await
            .unwrap();
        let session = AgentSession::open(
            "acp-test".to_string(),
            goose_mode,
            config,
            agent,
            saved_session_id,
        )
        .await;
        (session, mock)
    }

    async fn connect(
        mock: MockAgent,
        goose_mode: GooseMode,
        config: AgentConfig,
    ) -> (AgentSession, MockHandle) {
        let (session, mock) = open(mock, goose_mode, config, None).await;
        (session.unwrap(), mock)
    }

    async fn test_session(mock: MockAgent) -> (AgentSession, MockHandle) {
        connect(mock, GooseMode::Auto, test_config(HashMap::new())).await
    }

    fn test_config(mode_mapping: HashMap<GooseMode, Vec<String>>) -> AgentConfig {
        AgentConfig {
            command: PathBuf::new(),
            args: vec![],
            env_remove: vec![],
            work_dir: PathBuf::new(),
            mcp_servers: vec![],
            session_config_options: vec![],
            model_config_option_id: None,
            mode_mapping,
        }
    }

    fn with_model_option(session_config_options: Vec<(String, String)>) -> AgentConfig {
        AgentConfig {
            session_config_options,
            model_config_option_id: Some("model".to_string()),
            ..test_config(HashMap::new())
        }
    }

    async fn run_prompt(session: &AgentSession, text: &str) {
        session
            .agent
            .prompt(&Message::user().with_text(text))
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
    }

    fn config_options_set(mock: &MockHandle) -> Vec<String> {
        mock.received("session/set_config_option")
            .iter()
            .map(|params| {
                format!(
                    "{}={}",
                    params["configId"].as_str().unwrap(),
                    params["value"].as_str().unwrap()
                )
            })
            .collect()
    }

    async fn disconnected_session(mock: MockAgent) -> AgentSession {
        let (session, _mock) = test_session(MockAgent {
            crashes_on: Some("session/set_mode"),
            ..mock
        })
        .await;
        let _ = session.agent.set_mode("crash").await;
        let probe = Message::user().with_text("probe");
        tokio::time::timeout(Duration::from_secs(10), async {
            while session.agent.prompt(&probe).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the client should stop when its connection breaks");
        session
    }

    fn select_options(values: &[&str]) -> Vec<SessionConfigSelectOption> {
        values
            .iter()
            .map(|value| SessionConfigSelectOption::new(value.to_string(), *value))
            .collect()
    }

    fn model_option(current: &str, values: &[&str]) -> SessionConfigOption {
        SessionConfigOption::select(
            "model",
            "Model",
            current.to_string(),
            select_options(values),
        )
        .category(SessionConfigOptionCategory::Model)
    }

    #[test]
    fn giving_up_on_an_agent_that_goes_silent_while_it_opens_does_not_wait_for_it() {
        let (gave_up_tx, gave_up_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let (mock, outgoing, incoming) = MockAgent {
                        ignores: Some("session/set_config_option"),
                        ..Default::default()
                    }
                    .start();
                    let agent = AcpAgent::connect_with_streams(outgoing, incoming)
                        .await
                        .unwrap();
                    let opening = AgentSession::open(
                        "acp-test".to_string(),
                        GooseMode::Auto,
                        with_model_option(vec![("model".to_string(), "sonnet".to_string())]),
                        agent,
                        None,
                    );
                    tokio::select! {
                        _ = opening => unreachable!("the agent never answers"),
                        _ = mock.wait_for("session/set_config_option", 1) => {}
                    }
                });
            gave_up_tx.send(()).unwrap();
        });

        gave_up_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("dropping a session that is still opening should not block");
    }

    #[tokio::test]
    async fn a_saved_session_is_loaded_with_the_model_it_was_left_on() {
        let (session, mock) = open(
            MockAgent {
                capabilities: AgentCapabilities::new().load_session(true),
                config_options: vec![model_option(
                    "session-model",
                    &["session-model", "configured-model"],
                )],
                ..Default::default()
            },
            GooseMode::Auto,
            with_model_option(vec![]),
            Some("saved-session"),
        )
        .await;
        let session = session.unwrap();

        assert_eq!(
            mock.received("session/load")[0]["sessionId"],
            "saved-session"
        );
        assert!(mock.received("session/new").is_empty());
        assert_eq!(
            session.agent.snapshot().session_id.as_deref(),
            Some("saved-session")
        );

        session.apply_model("session-model").await.unwrap();
        assert!(config_options_set(&mock).is_empty());
        session.apply_model("configured-model").await.unwrap();
        assert_eq!(
            mock.received("session/set_config_option"),
            [serde_json::json!({
                "sessionId": "saved-session",
                "configId": "model",
                "value": "configured-model",
            })]
        );
    }

    #[test_case(AgentCapabilities::new().load_session(true), 1 ; "the agent fails to load it")]
    #[test_case(AgentCapabilities::new(), 0 ; "the agent cannot load sessions")]
    #[tokio::test]
    async fn a_saved_session_that_does_not_load_is_replaced_by_a_new_one(
        capabilities: AgentCapabilities,
        loads_tried: usize,
    ) {
        let (session, mock) = open(
            MockAgent {
                capabilities,
                load_session_error: Some(agent_client_protocol::Error::internal_error()),
                ..Default::default()
            },
            GooseMode::Auto,
            test_config(HashMap::new()),
            Some("saved-session"),
        )
        .await;

        assert_eq!(
            session.unwrap().agent.snapshot().session_id.as_deref(),
            Some(SESSION_ID)
        );
        assert_eq!(mock.received("session/load").len(), loads_tried);
        assert_eq!(mock.received("session/new").len(), 1);
    }

    #[tokio::test]
    async fn a_loaded_session_that_rejects_its_options_fails_the_open_with_the_agents_error() {
        let (session, mock) = open(
            MockAgent {
                capabilities: AgentCapabilities::new().load_session(true),
                set_config_option_error: Some(agent_client_protocol::Error::auth_required()),
                ..Default::default()
            },
            GooseMode::Auto,
            with_model_option(vec![("model".to_string(), "sonnet".to_string())]),
            Some("saved-session"),
        )
        .await;
        let error = session.err().unwrap();

        assert!(error
            .to_string()
            .starts_with("ACP agent rejected session/set_config_option for 'model': "));
        assert!(crate::acp::is_auth_required(&error));
        assert!(mock.received("session/new").is_empty());
    }

    #[tokio::test]
    async fn context_limit_is_the_size_the_agent_reports_unless_goose_overrides_it() {
        let (session, _mock) = test_session(MockAgent {
            prompts: vec![vec![Step::Update(SessionUpdate::UsageUpdate(
                UsageUpdate::new(1_000, 200_000),
            ))]],
            ..Default::default()
        })
        .await;
        {
            let _unset = env_lock::lock_env([("GOOSE_CONTEXT_LIMIT", None::<&str>)]);
            assert_eq!(
                session.context_limit("test-model").await.unwrap(),
                oi_kit_providers::model::DEFAULT_CONTEXT_LIMIT
            );
            run_prompt(&session, "current request").await;
            assert_eq!(session.context_limit("test-model").await.unwrap(), 200_000);
        }

        let _override = env_lock::lock_env([("GOOSE_CONTEXT_LIMIT", Some("64"))]);
        assert_eq!(session.context_limit("test-model").await.unwrap(), 64);
    }

    #[tokio::test]
    async fn apply_model_sets_the_option_only_when_the_model_changes() {
        let (session, mock) = connect(
            MockAgent::default(),
            GooseMode::Auto,
            with_model_option(vec![]),
        )
        .await;

        session.apply_model(ACP_CURRENT_MODEL).await.unwrap();
        assert!(config_options_set(&mock).is_empty());

        session.apply_model("old-model").await.unwrap();
        session.apply_model("old-model").await.unwrap();
        session.apply_model("new-model").await.unwrap();
        assert_eq!(
            config_options_set(&mock),
            ["model=old-model", "model=new-model"]
        );
    }

    #[tokio::test]
    async fn apply_model_skips_the_model_the_session_was_opened_with() {
        let (session, mock) = connect(
            MockAgent::default(),
            GooseMode::Auto,
            with_model_option(vec![("model".to_string(), "sonnet".to_string())]),
        )
        .await;

        session.apply_model("sonnet").await.unwrap();

        assert_eq!(config_options_set(&mock), ["model=sonnet"]);
    }

    #[tokio::test]
    async fn apply_model_does_nothing_without_a_model_option() {
        let (session, mock) = test_session(MockAgent::default()).await;

        session.apply_model("any-model").await.unwrap();

        assert!(config_options_set(&mock).is_empty());
    }

    fn effort_capability(values: &[&str], current: &str) -> ThinkingEffortCapability {
        ThinkingEffortCapability {
            option_id: EFFORT_CONFIG_OPTION_ID.to_string(),
            values: values
                .iter()
                .map(|value| ThinkingEffortOption {
                    value: value.to_string(),
                    label: value.to_string(),
                })
                .collect(),
            current: Some(current.to_string()),
        }
    }

    fn effort_option(values: &[&str], current: &str) -> SessionConfigOption {
        SessionConfigOption::select(
            EFFORT_CONFIG_OPTION_ID,
            "Thinking",
            current.to_string(),
            select_options(values),
        )
    }

    async fn test_session_with_effort(
        values: &[&str],
        current: &str,
    ) -> (AgentSession, MockHandle) {
        test_session(MockAgent {
            config_options: vec![effort_option(values, current)],
            ..Default::default()
        })
        .await
    }

    fn model_with_effort(value: &str) -> ModelConfig {
        ModelConfig::new(ACP_CURRENT_MODEL).with_merged_request_params(HashMap::from([(
            THINKING_EFFORT_PARAM.to_string(),
            serde_json::json!(value),
        )]))
    }

    fn config_option(id: &str, category: Option<&str>, current: &str) -> ConfigOption {
        ConfigOption {
            id: id.to_string(),
            name: id.to_string(),
            category: category.map(str::to_string),
            current: current.to_string(),
            values: vec![
                ("default".to_string(), "Default".to_string()),
                (current.to_string(), "Current".to_string()),
            ],
        }
    }

    #[test]
    fn extract_effort_capability_prefers_the_thought_level_category() {
        let options = [
            config_option("model", Some("model"), "sonnet"),
            config_option("effort", None, "low"),
            config_option("reasoning", Some("thought_level"), "xhigh"),
        ];

        assert_eq!(
            extract_effort_capability(&options),
            Some(ThinkingEffortCapability {
                option_id: "reasoning".to_string(),
                values: vec![
                    ThinkingEffortOption {
                        value: "default".to_string(),
                        label: "Default".to_string(),
                    },
                    ThinkingEffortOption {
                        value: "xhigh".to_string(),
                        label: "Current".to_string(),
                    },
                ],
                current: Some("xhigh".to_string()),
            })
        );
    }

    #[test]
    fn extract_effort_capability_falls_back_to_effort_option_id() {
        let options = [
            config_option("model", Some("model"), "sonnet"),
            config_option("effort", None, "low"),
        ];

        let capability =
            extract_effort_capability(&options).expect("effort option should be found");

        assert_eq!(capability.option_id, "effort");
        assert_eq!(capability.current.as_deref(), Some("low"));
    }

    #[test]
    fn extract_effort_capability_returns_none_without_effort_option() {
        let options = [config_option("model", Some("model"), "sonnet")];

        assert!(extract_effort_capability(&options).is_none());
    }

    #[test_case("high" => Some("high".to_string()) ; "exact match passes through")]
    #[test_case("HIGH" => Some("high".to_string()) ; "match ignores case")]
    #[test_case("off" => Some("default".to_string()) ; "off maps to the agent default")]
    #[test_case("max" => Some("xhigh".to_string()) ; "max maps to xhigh")]
    #[test_case("medium" => None ; "value the agent does not offer is not forwarded")]
    fn map_effort_value_maps_goose_values_onto_agent_values(value: &str) -> Option<String> {
        map_effort_value(
            &effort_capability(&["default", "low", "high", "xhigh"], "default"),
            value,
        )
    }

    #[test]
    fn map_effort_value_prefers_max_when_agent_offers_it() {
        let capability = effort_capability(&["default", "max", "xhigh"], "default");

        assert_eq!(
            map_effort_value(&capability, "max"),
            Some("max".to_string())
        );
        assert_eq!(
            map_effort_value(&capability, "xhigh"),
            Some("xhigh".to_string())
        );
    }

    #[tokio::test]
    async fn effort_support_reports_agent_options() {
        let (session, _agent) = test_session_with_effort(&["default", "high"], "default").await;

        assert_eq!(
            session.effort_support(),
            ThinkingEffortSupport::Options(effort_capability(&["default", "high"], "default"))
        );
    }

    #[tokio::test]
    async fn effort_support_is_unsupported_without_an_effort_option() {
        let (session, _agent) = test_session(MockAgent::default()).await;

        assert_eq!(session.effort_support(), ThinkingEffortSupport::Unsupported);
    }

    fn effort_error(result: Result<()>) -> ProviderError {
        result.unwrap_err().downcast().unwrap()
    }

    #[tokio::test]
    async fn set_effort_forwards_the_pick_to_the_agent() {
        let (session, agent) = test_session_with_effort(&["default", "high"], "default").await;

        session.set_effort("high").await.unwrap();

        assert_eq!(config_options_set(&agent), ["effort=high"]);
    }

    #[tokio::test]
    async fn set_effort_is_applied_as_a_no_op_without_an_effort_option() {
        let (session, agent) = test_session(MockAgent::default()).await;

        session.set_effort("off").await.unwrap();
        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn set_effort_rejects_non_off_value_without_an_effort_option() {
        let (session, agent) = test_session(MockAgent::default()).await;

        let result = session.set_effort("high").await;

        assert!(matches!(
            effort_error(result),
            ProviderError::InvalidValue(_)
        ));
        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn set_effort_rejects_values_the_agent_does_not_offer() {
        let (session, agent) = test_session_with_effort(&["default", "high"], "default").await;

        let result = session.set_effort("medium").await;

        assert!(matches!(
            effort_error(result),
            ProviderError::InvalidValue(_)
        ));
        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn set_effort_reports_an_agent_value_rejection_as_invalid() {
        let (session, _agent) = test_session(MockAgent {
            config_options: vec![effort_option(&["default", "high"], "default")],
            set_config_option_error: Some(agent_client_protocol::Error::invalid_params()),
            ..Default::default()
        })
        .await;

        assert!(matches!(
            effort_error(session.set_effort("high").await),
            ProviderError::InvalidValue(_)
        ));
    }

    /// A dead subprocess or dropped connection surfaces as `internal_error` from
    /// the client library, which says nothing about the value the client picked.
    #[tokio::test]
    async fn set_effort_reports_a_transport_failure_as_a_request_failure() {
        let (session, _agent) = test_session(MockAgent {
            config_options: vec![effort_option(&["default", "high"], "default")],
            set_config_option_error: Some(agent_client_protocol::Error::internal_error()),
            ..Default::default()
        })
        .await;

        assert!(matches!(
            effort_error(session.set_effort("high").await),
            ProviderError::RequestFailed(_)
        ));
    }

    #[tokio::test]
    async fn set_effort_reports_a_request_that_was_never_sent_as_a_request_failure() {
        let session = disconnected_session(MockAgent {
            config_options: vec![effort_option(&["default", "high"], "default")],
            ..Default::default()
        })
        .await;

        assert!(matches!(
            effort_error(session.set_effort("high").await),
            ProviderError::RequestFailed(_)
        ));
    }

    #[tokio::test]
    async fn apply_effort_forwards_the_persisted_value() {
        let (session, agent) =
            test_session_with_effort(&["default", "low", "xhigh"], "default").await;

        session
            .apply_effort(&model_with_effort("max"))
            .await
            .unwrap();

        assert_eq!(config_options_set(&agent), ["effort=xhigh"]);
    }

    #[tokio::test]
    async fn apply_effort_skips_when_agent_already_has_the_value() {
        let (session, agent) = test_session_with_effort(&["default", "high"], "high").await;

        session
            .apply_effort(&model_with_effort("high"))
            .await
            .unwrap();

        assert!(config_options_set(&agent).is_empty());
    }

    /// A refresh that reverts the agent's own effort (e.g. a model switch
    /// rebuilding per-model levels) must not be masked by a stale record of
    /// what goose last sent: the persisted value gets re-applied.
    #[tokio::test]
    async fn apply_effort_resends_after_the_agent_resets_its_effort() {
        let (session, agent) = test_session(MockAgent {
            config_options: vec![effort_option(&["default", "high"], "high")],
            prompts: vec![vec![Step::Update(SessionUpdate::ConfigOptionUpdate(
                ConfigOptionUpdate::new(vec![effort_option(&["default", "high"], "default")]),
            ))]],
            ..Default::default()
        })
        .await;
        let model = model_with_effort("high");
        run_prompt(&session, "switch model").await;

        session.apply_effort(&model).await.unwrap();

        assert_eq!(config_options_set(&agent), ["effort=high"]);
    }

    /// The menu advertises the global default once the persisted pick stops
    /// being offered (a model switch rebuilt the agent's selector), so the send
    /// path has to apply it too — otherwise the agent silently runs at its own
    /// current while the client shows the global.
    #[tokio::test]
    async fn apply_effort_falls_back_to_the_global_default() {
        let _guard = env_lock::lock_env([("GOOSE_THINKING_EFFORT", Some("high"))]);
        let (session, agent) = test_session_with_effort(&["default", "high"], "default").await;

        session
            .apply_effort(&model_with_effort("medium"))
            .await
            .unwrap();

        assert_eq!(config_options_set(&agent), ["effort=high"]);
    }

    #[tokio::test]
    async fn apply_effort_skips_unmapped_value() {
        // Unoffered by the capability below, so the global default never wins
        // and the test doesn't depend on the machine's configured value.
        let _guard = env_lock::lock_env([("GOOSE_THINKING_EFFORT", Some("medium"))]);
        let (session, agent) = test_session_with_effort(&["default", "high"], "default").await;

        session
            .apply_effort(&model_with_effort("medium"))
            .await
            .unwrap();

        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn apply_effort_skips_without_an_effort_option() {
        let (session, agent) = test_session(MockAgent::default()).await;

        session
            .apply_effort(&model_with_effort("high"))
            .await
            .unwrap();

        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn apply_effort_skips_session_without_a_persisted_value() {
        let _guard = env_lock::lock_env([("GOOSE_THINKING_EFFORT", Some("medium"))]);
        let (session, agent) = test_session_with_effort(&["default", "high"], "default").await;

        session
            .apply_effort(&ModelConfig::new(ACP_CURRENT_MODEL))
            .await
            .unwrap();

        assert!(config_options_set(&agent).is_empty());
    }

    fn mode_state(current: &str, available: &[&str]) -> SessionModeState {
        SessionModeState::new(
            SessionModeId::new(current),
            available
                .iter()
                .map(|id| SessionMode::new(SessionModeId::new(*id), *id))
                .collect(),
        )
    }

    #[test_case(
        &["full-access", "agent-full-access"],
        &["read-only", "auto", "full-access"],
        Some("full-access")
        ; "zed era ids"
    )]
    #[test_case(
        &["full-access", "agent-full-access"],
        &["read-only", "agent", "agent-full-access"],
        Some("agent-full-access")
        ; "agentclientprotocol era ids"
    )]
    #[test_case(
        &["full-access", "agent-full-access"],
        &["something-else"],
        None
        ; "no candidate offered"
    )]
    fn select_mode_id_picks_first_offered_candidate(
        candidates: &[&str],
        available: &[&str],
        expected: Option<&str>,
    ) {
        let candidates: Vec<String> = candidates.iter().map(|s| s.to_string()).collect();
        let modes = Modes {
            current: available[0].to_string(),
            available: available
                .iter()
                .map(|id| (id.to_string(), id.to_string()))
                .collect(),
        };
        assert_eq!(
            select_mode_id(&candidates, Some(&modes)),
            expected.map(|s| s.to_string())
        );
    }

    #[test]
    fn select_mode_id_first_candidate_when_agent_has_no_modes() {
        let candidates = vec!["full-access".to_string(), "agent-full-access".to_string()];
        assert_eq!(
            select_mode_id(&candidates, None),
            Some("full-access".to_string())
        );
    }

    #[tokio::test]
    async fn update_mode_without_mapping_skips_acp_request_but_tracks_mode() {
        let (session, agent) = test_session(MockAgent::default()).await;

        session.update_mode(GooseMode::Approve).await.unwrap();

        assert!(agent.received("session/set_mode").is_empty());
        assert!(config_options_set(&agent).is_empty());
        assert_eq!(session.goose_mode(), GooseMode::Approve);
    }

    #[tokio::test]
    async fn update_mode_with_mapping_sends_set_mode() {
        let (session, agent) = connect(
            MockAgent::default(),
            GooseMode::Auto,
            test_config(HashMap::from([(
                GooseMode::Approve,
                vec!["plan".to_string()],
            )])),
        )
        .await;

        session.update_mode(GooseMode::Approve).await.unwrap();

        assert_eq!(
            agent.received("session/set_mode"),
            [serde_json::json!({ "sessionId": SESSION_ID, "modeId": "plan" })]
        );
        assert_eq!(session.goose_mode(), GooseMode::Approve);
    }

    #[tokio::test]
    async fn update_mode_sends_candidate_offered_by_agent() {
        let (session, agent) = connect(
            MockAgent {
                modes: Some(mode_state(
                    "read-only",
                    &["read-only", "agent", "agent-full-access"],
                )),
                ..Default::default()
            },
            GooseMode::Approve,
            test_config(HashMap::from([(
                GooseMode::Auto,
                vec!["full-access".to_string(), "agent-full-access".to_string()],
            )])),
        )
        .await;

        session.update_mode(GooseMode::Auto).await.unwrap();

        assert_eq!(
            agent.received("session/set_mode"),
            [serde_json::json!({ "sessionId": SESSION_ID, "modeId": "agent-full-access" })]
        );
        assert_eq!(session.goose_mode(), GooseMode::Auto);
    }

    #[tokio::test]
    async fn update_mode_errors_when_no_candidate_offered() {
        let (session, agent) = connect(
            MockAgent {
                modes: Some(mode_state("agent", &["agent", "agent-full-access"])),
                ..Default::default()
            },
            GooseMode::Auto,
            test_config(HashMap::from([(
                GooseMode::Approve,
                vec!["read-only".to_string()],
            )])),
        )
        .await;

        let result = session.update_mode(GooseMode::Approve).await;

        assert!(result.is_err());
        assert!(agent.received("session/set_mode").is_empty());
        assert_eq!(session.goose_mode(), GooseMode::Auto);
    }

    fn mode_option(current: &str, available: &[&str]) -> SessionConfigOption {
        SessionConfigOption::select(
            "mode",
            "Mode",
            current.to_string(),
            select_options(available),
        )
        .category(SessionConfigOptionCategory::Mode)
    }

    fn yolo_mode_mapping() -> HashMap<GooseMode, Vec<String>> {
        HashMap::from([
            (GooseMode::Auto, vec!["yolo".to_string()]),
            (GooseMode::Approve, vec!["default".to_string()]),
        ])
    }

    #[tokio::test]
    async fn update_mode_sets_the_option_of_an_agent_that_reports_its_mode_as_one() {
        let (session, agent) = connect(
            MockAgent {
                config_options: vec![SessionConfigOption::select(
                    "approval",
                    "Approval",
                    "yolo",
                    select_options(&["default", "yolo"]),
                )
                .category(SessionConfigOptionCategory::Mode)],
                ..Default::default()
            },
            GooseMode::Auto,
            test_config(yolo_mode_mapping()),
        )
        .await;

        session.update_mode(GooseMode::Approve).await.unwrap();

        assert_eq!(config_options_set(&agent), ["approval=default"]);
        assert_eq!(session.goose_mode(), GooseMode::Approve);
    }

    /// The agent reports its mode twice and confirms `session/set_mode` with nothing but
    /// the response, so one of the two would go stale.
    #[tokio::test]
    async fn opening_moves_the_agent_to_the_mode_goose_asked_for() {
        let (session, mock) = connect(
            MockAgent {
                modes: Some(mode_state("yolo", &["default", "yolo"])),
                config_options: vec![mode_option("yolo", &["default", "yolo"])],
                ..Default::default()
            },
            GooseMode::Approve,
            test_config(yolo_mode_mapping()),
        )
        .await;

        assert_eq!(
            mock.received("session/set_mode"),
            [serde_json::json!({ "sessionId": SESSION_ID, "modeId": "default" })]
        );
        assert_eq!(session.goose_mode(), GooseMode::Approve);
    }

    #[tokio::test]
    async fn goose_mode_follows_a_mode_the_agent_switches_to() {
        let (session, _mock) = connect(
            MockAgent {
                modes: Some(mode_state("default", &["default", "yolo"])),
                config_options: vec![mode_option("default", &["default", "yolo"])],
                prompts: vec![vec![Step::Update(SessionUpdate::CurrentModeUpdate(
                    CurrentModeUpdate::new("yolo"),
                ))]],
                ..Default::default()
            },
            GooseMode::Approve,
            test_config(yolo_mode_mapping()),
        )
        .await;
        assert_eq!(session.goose_mode(), GooseMode::Approve);

        run_prompt(&session, "stop asking").await;

        assert_eq!(session.goose_mode(), GooseMode::Auto);
    }

    #[test_case(
        ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
            name: "github".into(),
            description: String::new(),
            cmd: "/path/to/github-mcp-server".into(),
            args: vec!["stdio".into()],
            envs: Envs::new([("GITHUB_PERSONAL_ACCESS_TOKEN".into(), "ghp_xxxxxxxxxxxx".into())].into()),
            env_keys: vec![],
            timeout: None,
            cwd: None,
            bundled: Some(false),
            available_tools: vec![],
        }),
        McpServer::Stdio {
            name: "github".into(),
            command: "/path/to/github-mcp-server".into(),
            args: vec!["stdio".into()],
            env: vec![("GITHUB_PERSONAL_ACCESS_TOKEN".into(), "ghp_xxxxxxxxxxxx".into())],
        }
        ; "stdio_converts_to_mcpserver_stdio"
    )]
    #[test_case(
        ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            name: "github".into(),
            description: String::new(),
            uri: "https://api.githubcopilot.com/mcp/".into(),
            envs: Envs::default(),
            env_keys: vec![],
            headers: HashMap::from([("Authorization".into(), "Bearer ghp_xxxxxxxxxxxx".into())]),
            timeout: None,
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: Some(false),
            available_tools: vec![],
        }),
        McpServer::Http {
            name: "github".into(),
            url: "https://api.githubcopilot.com/mcp/".into(),
            headers: vec![("Authorization".into(), "Bearer ghp_xxxxxxxxxxxx".into())],
        }
        ; "streamable_http_converts_to_mcpserver_http"
    )]
    fn test_extension_configs_to_mcp_servers(config: ExtensionConfig, expected: McpServer) {
        assert_eq!(extension_configs_to_mcp_servers(&[config]), [expected]);
    }

    #[test]
    fn socket_backed_http_is_omitted_without_dropping_ordinary_http() {
        let socket_backed =
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                name: "socket-backed".into(),
                description: String::new(),
                uri: "http://127.0.0.1:4711/mcp".into(),
                envs: Envs::default(),
                env_keys: vec![],
                headers: HashMap::from([("Authorization".into(), "Bearer socket-secret".into())]),
                timeout: None,
                socket: Some("/run/private-mcp.sock".into()),
                client_id: None,
                client_secret_key: None,
                scopes: vec![],
                bundled: Some(false),
                available_tools: vec![],
            });
        let ordinary_http =
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                name: "ordinary-http".into(),
                description: String::new(),
                uri: "https://mcp.example.com/".into(),
                envs: Envs::default(),
                env_keys: vec![],
                headers: HashMap::from([("Authorization".into(), "Bearer network-secret".into())]),
                timeout: None,
                socket: None,
                client_id: None,
                client_secret_key: None,
                scopes: vec![],
                bundled: Some(false),
                available_tools: vec![],
            });

        let result = extension_configs_to_mcp_servers(&[socket_backed, ordinary_http]);

        assert_eq!(
            result,
            [McpServer::Http {
                name: "ordinary-http".to_string(),
                url: "https://mcp.example.com/".to_string(),
                headers: vec![(
                    "Authorization".to_string(),
                    "Bearer network-secret".to_string()
                )],
            }]
        );
    }

    struct TestSecretResolver(HashMap<String, String>);

    impl ExtensionConfigResolver for TestSecretResolver {
        fn get_secret(&self, key: &str) -> Result<String> {
            self.0
                .get(key)
                .cloned()
                .ok_or_else(|| anyhow!("missing secret {key}"))
        }
    }

    #[tokio::test]
    async fn resolve_extensions_for_mcp_resolves_stdio_env_keys_and_http_placeholders() {
        let resolver = TestSecretResolver(HashMap::from([
            (
                "GOOSE_TEST_ACP_STDIO_SECRET".to_string(),
                "stdio-secret-val".to_string(),
            ),
            (
                "GOOSE_TEST_ACP_HTTP_HOST".to_string(),
                "mcp.example.com".to_string(),
            ),
            (
                "GOOSE_TEST_ACP_HTTP_TOKEN".to_string(),
                "http-secret-val".to_string(),
            ),
        ]));
        let configs = vec![
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
                name: "stdio-ext".into(),
                description: String::new(),
                cmd: "/bin/stdio-mcp".into(),
                args: vec!["--flag".into()],
                envs: Envs::new([("STATIC".into(), "1".into())].into()),
                env_keys: vec!["GOOSE_TEST_ACP_STDIO_SECRET".into()],
                timeout: None,
                cwd: None,
                bundled: Some(false),
                available_tools: vec![],
            }),
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                name: "http-ext".into(),
                description: String::new(),
                uri: "https://${GOOSE_TEST_ACP_HTTP_HOST}/mcp".into(),
                envs: Envs::default(),
                env_keys: vec![
                    "GOOSE_TEST_ACP_HTTP_HOST".into(),
                    "GOOSE_TEST_ACP_HTTP_TOKEN".into(),
                ],
                headers: HashMap::from([(
                    "Authorization".into(),
                    "Bearer ${GOOSE_TEST_ACP_HTTP_TOKEN}".into(),
                )]),
                timeout: None,
                socket: None,
                client_id: None,
                client_secret_key: None,
                scopes: vec![],
                bundled: Some(false),
                available_tools: vec![],
            }),
        ];

        let resolved = resolve_extensions_for_mcp(configs, &resolver)
            .await
            .unwrap();
        let servers = extension_configs_to_mcp_servers(&resolved);
        assert_eq!(servers.len(), 2);

        match &servers[0] {
            McpServer::Stdio {
                name,
                command,
                args,
                env,
            } => {
                assert_eq!(name, "stdio-ext");
                assert_eq!(command, "/bin/stdio-mcp");
                assert_eq!(*args, ["--flag"]);
                let env_map: HashMap<_, _> = env.iter().cloned().collect();
                assert_eq!(
                    env_map,
                    HashMap::from([
                        ("STATIC".to_string(), "1".to_string()),
                        (
                            "GOOSE_TEST_ACP_STDIO_SECRET".to_string(),
                            "stdio-secret-val".to_string(),
                        ),
                    ])
                );
            }
            other => panic!("expected stdio server, got {other:?}"),
        }

        assert_eq!(
            servers[1],
            McpServer::Http {
                name: "http-ext".to_string(),
                url: "https://mcp.example.com/mcp".to_string(),
                headers: vec![(
                    "Authorization".to_string(),
                    "Bearer http-secret-val".to_string()
                )],
            }
        );
    }

    #[tokio::test]
    async fn resolve_extensions_for_mcp_resolves_held_client_http_secret_via_config() {
        let key = crate::agents::extension_config::hold_client_secret("acp-client-token".into());
        let configs = vec![ExtensionConfig::External(
            oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                name: "client-http".into(),
                description: String::new(),
                uri: "https://mcp.example.com/".into(),
                envs: Envs::default(),
                headers: HashMap::from([("Authorization".into(), format!("Bearer ${{{key}}}"))]),
                env_keys: vec![key],
                timeout: None,
                socket: None,
                client_id: None,
                client_secret_key: None,
                scopes: vec![],
                bundled: Some(false),
                available_tools: vec![],
            },
        )];

        let resolved = resolve_extensions_for_mcp(configs, Config::global())
            .await
            .unwrap();
        let servers = extension_configs_to_mcp_servers(&resolved);
        assert_eq!(
            servers,
            [McpServer::Http {
                name: "client-http".to_string(),
                url: "https://mcp.example.com/".to_string(),
                headers: vec![(
                    "Authorization".to_string(),
                    "Bearer acp-client-token".to_string()
                )],
            }]
        );
    }

    #[tokio::test]
    async fn resolve_extensions_for_mcp_skips_resolving_socket_backed_http_extensions() {
        let resolver = TestSecretResolver(HashMap::from([(
            "GOOSE_TEST_ORDINARY_HTTP_SECRET".to_string(),
            "resolved-secret".to_string(),
        )]));
        let configs = vec![
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                name: "socket-backed".into(),
                description: String::new(),
                uri: "http://127.0.0.1:4711/mcp".into(),
                envs: Envs::default(),
                env_keys: vec!["GOOSE_TEST_UNRESOLVABLE_SOCKET_SECRET".into()],
                headers: HashMap::from([(
                    "Authorization".into(),
                    "Bearer ${GOOSE_TEST_UNRESOLVABLE_SOCKET_SECRET}".into(),
                )]),
                timeout: None,
                socket: Some("/run/private-mcp.sock".into()),
                client_id: None,
                client_secret_key: None,
                scopes: vec![],
                bundled: Some(false),
                available_tools: vec![],
            }),
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                name: "ordinary-http".into(),
                description: String::new(),
                uri: "https://mcp.example.com/".into(),
                envs: Envs::default(),
                env_keys: vec!["GOOSE_TEST_ORDINARY_HTTP_SECRET".into()],
                headers: HashMap::from([(
                    "Authorization".into(),
                    "Bearer ${GOOSE_TEST_ORDINARY_HTTP_SECRET}".into(),
                )]),
                timeout: None,
                socket: None,
                client_id: None,
                client_secret_key: None,
                scopes: vec![],
                bundled: Some(false),
                available_tools: vec![],
            }),
        ];

        let resolved = resolve_extensions_for_mcp(configs, &resolver)
            .await
            .unwrap();
        let servers = extension_configs_to_mcp_servers(&resolved);
        assert_eq!(
            servers,
            [McpServer::Http {
                name: "ordinary-http".to_string(),
                url: "https://mcp.example.com/".to_string(),
                headers: vec![(
                    "Authorization".to_string(),
                    "Bearer resolved-secret".to_string()
                )],
            }]
        );
    }

    #[test_case(
        HashMap::from([
            (GooseMode::Auto, vec!["yolo".to_string()]),
            (GooseMode::Approve, vec!["default".to_string()]),
            (GooseMode::SmartApprove, vec!["auto_edit".to_string()]),
        ]),
        HashMap::from([
            ("yolo".to_string(), vec![GooseMode::Auto]),
            ("default".to_string(), vec![GooseMode::Approve]),
            ("auto_edit".to_string(), vec![GooseMode::SmartApprove]),
        ])
        ; "gemini provider mapping"
    )]
    #[test_case(
        HashMap::from([
            (GooseMode::Auto, vec!["bypassPermissions".to_string()]),
            (GooseMode::Approve, vec!["default".to_string()]),
            (GooseMode::SmartApprove, vec!["acceptEdits".to_string()]),
        ]),
        HashMap::from([
            ("bypassPermissions".to_string(), vec![GooseMode::Auto]),
            ("default".to_string(), vec![GooseMode::Approve]),
            ("acceptEdits".to_string(), vec![GooseMode::SmartApprove]),
        ])
        ; "claude provider mapping"
    )]
    #[test_case(
        HashMap::from([
            (GooseMode::Auto, vec!["full-access".to_string(), "agent-full-access".to_string()]),
            (GooseMode::Approve, vec!["read-only".to_string()]),
            (GooseMode::SmartApprove, vec!["auto".to_string(), "agent".to_string()]),
        ]),
        HashMap::from([
            ("full-access".to_string(), vec![GooseMode::Auto]),
            ("agent-full-access".to_string(), vec![GooseMode::Auto]),
            ("read-only".to_string(), vec![GooseMode::Approve]),
            ("auto".to_string(), vec![GooseMode::SmartApprove]),
            ("agent".to_string(), vec![GooseMode::SmartApprove]),
        ])
        ; "codex candidates for both bridge generations"
    )]
    fn test_reverse_mode_mapping(
        forward: HashMap<GooseMode, Vec<String>>,
        expected: HashMap<String, Vec<GooseMode>>,
    ) {
        let result = reverse_mode_mapping(&forward);
        assert_eq!(result.len(), expected.len());
        for (key, expected_modes) in &expected {
            let actual = result.get(key).expect("missing key");
            assert_eq!(
                actual.len(),
                expected_modes.len(),
                "length mismatch for key {key}"
            );
            for mode in expected_modes {
                assert!(actual.contains(mode), "missing {mode:?} for key {key}");
            }
        }
    }

    #[tokio::test]
    async fn supported_models_are_the_values_of_the_model_option() {
        let (session, _agent) = test_session(MockAgent {
            config_options: vec![
                effort_option(&["default", "high"], "default"),
                model_option("default", &["default", "sonnet", "haiku"]),
            ],
            ..Default::default()
        })
        .await;

        assert_eq!(session.models().unwrap(), ["default", "sonnet", "haiku"]);
    }

    #[tokio::test]
    async fn supported_models_need_a_model_option() {
        let (session, _agent) = test_session_with_effort(&["default", "high"], "default").await;

        assert_eq!(
            session.models().unwrap_err().to_string(),
            "acp-test: agent returned no model config_options"
        );
    }

    fn duplicate_read_only_reverse_modes() -> HashMap<String, Vec<GooseMode>> {
        HashMap::from([
            ("full-access".to_string(), vec![GooseMode::Auto]),
            (
                "read-only".to_string(),
                vec![GooseMode::Approve, GooseMode::SmartApprove],
            ),
            ("auto".to_string(), vec![GooseMode::SmartApprove]),
        ])
    }

    #[test_case(
        "full-access", GooseMode::Auto, Some(GooseMode::Auto)
        ; "unique mapping returns the only candidate"
    )]
    #[test_case(
        "read-only", GooseMode::Approve, Some(GooseMode::Approve)
        ; "duplicate prefers current when current is Approve"
    )]
    #[test_case(
        "read-only", GooseMode::SmartApprove, Some(GooseMode::SmartApprove)
        ; "duplicate prefers current when current is SmartApprove"
    )]
    #[test_case(
        "read-only", GooseMode::Auto, Some(GooseMode::Approve)
        ; "duplicate falls back to first when current not in candidates"
    )]
    #[test_case(
        "unknown-id", GooseMode::Auto, None
        ; "unknown mode id returns None"
    )]
    fn test_resolve_mode(mode_id: &str, current: GooseMode, expected: Option<GooseMode>) {
        let reverse_modes = duplicate_read_only_reverse_modes();
        let result = resolve_mode(&reverse_modes, mode_id, current);
        if mode_id == "read-only" && expected == Some(GooseMode::Approve) {
            assert!(result == Some(GooseMode::Approve) || result == Some(GooseMode::SmartApprove));
        } else {
            assert_eq!(result, expected);
        }
    }
}
