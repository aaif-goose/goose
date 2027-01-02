use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Result};
use oi_kit_providers::model::ModelConfig;
use oi_kit_providers::thinking::ThinkingEffortSupport;
use tracing::warn;

use crate::acp::{explained, AgentSession};
use crate::agents::latest_provider_session_id;
use crate::config::{Config, ExtensionConfig};
use crate::providers::base::Provider;
use crate::providers::provider_registry::ProviderEntry;
use crate::session::extension_data::EnabledExtensionsState;
use crate::session::{Session, SessionManager};

#[derive(Clone)]
pub enum Backend {
    Provider(Arc<dyn Provider>),
    Agent(Arc<AgentSession>),
}

impl Backend {
    pub fn name(&self) -> &str {
        match self {
            Backend::Provider(provider) => provider.get_name(),
            Backend::Agent(agent) => &agent.name,
        }
    }

    pub fn is_closed(&self) -> bool {
        match self {
            Backend::Provider(_) => false,
            Backend::Agent(agent) => agent.is_closed(),
        }
    }

    pub async fn context_limit(&self, model: &str) -> Result<usize> {
        match self {
            Backend::Provider(provider) => {
                crate::context_limit::get_context_limit(provider.as_ref(), model).await
            }
            Backend::Agent(agent) => agent.context_limit(model).await,
        }
    }

    pub fn ptr_eq(&self, other: &Backend) -> bool {
        match (self, other) {
            (Backend::Provider(a), Backend::Provider(b)) => Arc::ptr_eq(a, b),
            (Backend::Agent(a), Backend::Agent(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub fn thinking_effort_support(&self) -> ThinkingEffortSupport {
        match self {
            Backend::Provider(provider) => provider.thinking_effort_support(),
            Backend::Agent(agent) => agent.effort_support(),
        }
    }

    pub async fn recommended_models(&self, toolshim: bool) -> Result<Vec<String>> {
        match self {
            Backend::Provider(provider) => Ok(provider.fetch_recommended_models(toolshim).await?),
            Backend::Agent(agent) => agent.models(),
        }
    }

    pub fn manages_own_context(&self) -> bool {
        match self {
            Backend::Provider(provider) => provider.manages_own_context(),
            Backend::Agent(_) => true,
        }
    }
}

type SessionSlot = Arc<tokio::sync::Mutex<Option<Backend>>>;
type SharedProviders = HashMap<String, (u64, Arc<dyn Provider>)>;

#[derive(Default)]
pub struct ProviderManager {
    shared: tokio::sync::Mutex<SharedProviders>,
    sessions: Mutex<HashMap<String, SessionSlot>>,
    disabled_extension_keys: Arc<HashSet<String>>,
}

impl ProviderManager {
    pub(super) fn with_disabled_extensions(disabled_extension_keys: Arc<HashSet<String>>) -> Self {
        Self {
            disabled_extension_keys,
            ..Self::default()
        }
    }

    pub async fn backend_for(
        &self,
        session: &Session,
        sessions: &SessionManager,
    ) -> Result<Backend> {
        let name = provider_name_for(session)?;
        let slot = self.slot(&session.id);
        let mut slot = slot.lock().await;
        if let Some(backend) = slot
            .as_ref()
            .filter(|backend| backend.name() == name && !backend.is_closed())
        {
            return Ok(backend.clone());
        }
        if slot.as_ref().is_some_and(Backend::is_closed) {
            *slot = None;
        }
        let entry = crate::providers::get_from_registry(&name).await?;
        let Some(agent_config) = entry.agent() else {
            let provider = self
                .create_provider(&name, &entry, session, &mut slot)
                .await?;
            return Ok(Backend::Provider(provider));
        };

        let config = agent_config(
            &self.extensions(session),
            session.working_dir.clone(),
            false,
        )?;
        let saved = sessions.get_session(&session.id, true).await?;
        let saved_session_id = saved
            .conversation
            .as_ref()
            .and_then(|conversation| latest_provider_session_id(conversation.messages(), &name));
        let agent =
            AgentSession::connect(name, session.goose_mode, config, saved_session_id).await?;
        let model_config = entry.normalize_model_config(model_config_for(session)?)?;
        if let Err(e) = agent.apply_model(&model_config.model_name).await {
            warn!("Failed to apply model selection to agent: {e}");
        }
        // Opening sets the mode only on an agent that reports modes; this also covers one
        // that takes its mode as a config option.
        agent
            .update_mode(session.goose_mode)
            .await
            .map_err(|error| explained("Failed to propagate mode to agent", error))?;
        let backend = Backend::Agent(Arc::new(agent));
        *slot = Some(backend.clone());
        Ok(backend)
    }

    pub async fn provider_for(&self, session: &Session) -> Result<Arc<dyn Provider>> {
        let name = provider_name_for(session)?;
        let slot = self.slot(&session.id);
        let mut slot = slot.lock().await;
        let entry = match slot.as_ref().filter(|backend| backend.name() == name) {
            Some(Backend::Provider(provider)) => return Ok(provider.clone()),
            Some(Backend::Agent(_)) => None,
            None => Some(crate::providers::get_from_registry(&name).await?)
                .filter(|entry| entry.agent().is_none()),
        };
        let Some(entry) = entry else {
            bail!(
                "session {} runs on the agent '{name}', which has no model provider",
                session.id
            );
        };
        self.create_provider(&name, &entry, session, &mut slot)
            .await
    }

    fn extensions(&self, session: &Session) -> Vec<ExtensionConfig> {
        let mut extensions = EnabledExtensionsState::extensions_or_default(
            Some(&session.extension_data),
            Config::global(),
        );
        extensions.retain(|config| !self.disabled_extension_keys.contains(&config.key()));
        extensions
    }

    async fn create_provider(
        &self,
        name: &str,
        entry: &ProviderEntry,
        session: &Session,
        slot: &mut Option<Backend>,
    ) -> Result<Arc<dyn Provider>> {
        if !entry.session_bound() {
            let provider = self.shared(name, entry).await?;
            *slot = None;
            return Ok(provider);
        }

        let provider = entry
            .create_with_working_dir(self.extensions(session), session.working_dir.clone())
            .await?;
        let model_config = entry.normalize_model_config(model_config_for(session)?)?;
        if let Err(e) = provider.apply_model_selection(&model_config).await {
            warn!("Failed to apply model selection to provider: {e}");
        }
        provider
            .update_mode(&session.id, session.goose_mode)
            .await
            .map_err(|e| anyhow!("Failed to propagate mode to provider: {e}"))?;
        *slot = Some(Backend::Provider(provider.clone()));
        Ok(provider)
    }

    /// The backend already serving the session, if any; never builds one.
    pub async fn pinned(&self, session: &Session) -> Option<Backend> {
        let name = provider_name_for(session).ok()?;
        self.slot(&session.id)
            .lock()
            .await
            .clone()
            .filter(|backend| backend.name() == name && !backend.is_closed())
    }

    pub async fn set_backend(&self, session_id: &str, backend: Backend) {
        *self.slot(session_id).lock().await = Some(backend);
    }

    pub fn release(&self, session_id: &str) {
        // Dropping an agent waits for its process; the binding makes that happen after
        // the map is unlocked.
        let _slot = self.sessions.lock().unwrap().remove(session_id);
    }

    fn slot(&self, session_id: &str) -> SessionSlot {
        self.sessions
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_default()
            .clone()
    }

    async fn shared(&self, name: &str, entry: &ProviderEntry) -> Result<Arc<dyn Provider>> {
        let generation = Config::global().generation();
        let mut shared = self.shared.lock().await;
        if let Some((cached_generation, provider)) = shared.get(name) {
            if *cached_generation == generation {
                return Ok(provider.clone());
            }
        }
        let provider = entry.create(Vec::new()).await?;
        shared.insert(name.to_string(), (generation, provider.clone()));
        Ok(provider)
    }
}

pub fn provider_name_for(session: &Session) -> Result<String> {
    match &session.provider_name {
        Some(name) => Ok(name.clone()),
        None => Config::global()
            .get_goose_provider()
            .map_err(|_| anyhow!("Could not configure agent: missing provider")),
    }
}

pub fn model_config_for(session: &Session) -> Result<ModelConfig> {
    if let Some(model_config) = &session.model_config {
        return Ok(model_config.clone());
    }
    let config = Config::global();
    let provider_name = provider_name_for(session)?;
    let model_name = config
        .get_goose_model()
        .map_err(|_| anyhow!("Could not resolve model config: missing model"))?;
    crate::model_config::model_config_from_user_config(&provider_name, &model_name)
        .map_err(|e| anyhow!("Could not resolve model config: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::AgentConfig;
    use crate::config::GooseMode;
    use crate::session::SessionType;
    use oi_kit_acp::client::testing::MockAgent;
    use oi_kit_acp::client::AcpAgent;
    use std::path::PathBuf;
    use std::time::Duration;

    async fn open_mock_agent(name: &str, mock: MockAgent) -> AgentSession {
        let (_mock, outgoing, incoming) = mock.start();
        let agent = AcpAgent::connect_with_streams(outgoing, incoming)
            .await
            .unwrap();
        let config = AgentConfig {
            command: PathBuf::new(),
            args: vec![],
            env_remove: vec![],
            work_dir: PathBuf::new(),
            mcp_servers: vec![],
            session_config_options: vec![],
            model_config_option_id: None,
            mode_mapping: HashMap::new(),
        };
        AgentSession::open(name.to_string(), GooseMode::Auto, config, agent, None)
            .await
            .unwrap()
    }

    async fn test_session(provider_name: &str) -> (tempfile::TempDir, SessionManager, Session) {
        let dir = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(dir.path().to_path_buf());
        let mut session = sessions
            .create_session(
                dir.path().to_path_buf(),
                "test".to_string(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        session.provider_name = Some(provider_name.to_string());
        (dir, sessions, session)
    }

    #[tokio::test]
    async fn pinned_and_backend_for_reuse_live_agent_and_evict_closed_agent() {
        let (_dir, sessions, session) = test_session("test-closed-acp-agent").await;
        let manager = ProviderManager::default();
        let agent = Arc::new(
            open_mock_agent(
                "test-closed-acp-agent",
                MockAgent {
                    crashes_on: Some("session/set_mode"),
                    ..Default::default()
                },
            )
            .await,
        );
        let live_backend = Backend::Agent(agent.clone());
        manager.set_backend(&session.id, live_backend.clone()).await;

        assert!(manager.pinned(&session).await.is_some());
        let reused = manager.backend_for(&session, &sessions).await.unwrap();
        assert!(reused.ptr_eq(&live_backend));

        let _ = agent.agent.set_mode("crash").await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !agent.is_closed() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("agent should report closed after connection breaks");

        assert!(manager.pinned(&session).await.is_none());
        assert!(manager.backend_for(&session, &sessions).await.is_err());
        assert!(manager.pinned(&session).await.is_none());
    }
}
