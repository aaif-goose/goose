use anyhow::{anyhow, bail, Result};
use async_stream::try_stream;
use futures::StreamExt;
use oi_kit_acp::client::{AcpAgent, AgentProcess, ConfigOption, McpServer, Modes, TurnEvent};
use oi_kit_providers::conversation::token_usage::ProviderUsage;
use rmcp::model::{Role, Tool};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use tokio::sync::{oneshot, watch, Mutex as TokioMutex};

use crate::acp::handoff::{build_handoff_context_memo, memo_token_budget, prompt_token_cost};
use crate::config::{Config, ExtensionConfig, GooseMode};
use crate::conversation::message::{Message, MessageContent};
use crate::permission::permission_confirmation::PrincipalType;
use crate::permission::{Permission, PermissionConfirmation};
use crate::providers::base::{MessageStream, PermissionRouting, Provider};
use crate::token_counter::create_token_counter;
use oi_kit_providers::errors::ProviderError;
use oi_kit_providers::model::ModelConfig;
use oi_kit_providers::thinking::{
    ThinkingEffortCapability, ThinkingEffortOption, ThinkingEffortSupport,
};

/// Sentinel: resolved to the actual model name during connect().
pub const ACP_CURRENT_MODEL: &str = "current";

/// Config option id used by agents that advertise a thinking-effort selector
/// without categorizing it as `thought_level`.
const EFFORT_CONFIG_OPTION_ID: &str = "effort";

/// Session request param holding the selected thinking effort.
pub(super) const THINKING_EFFORT_PARAM: &str = "thinking_effort";

pub struct AcpProviderConfig {
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env_remove: Vec<String>,
    pub work_dir: PathBuf,
    pub mcp_servers: Vec<McpServer>,
    pub session_mode_id: Option<String>,
    pub session_config_options: Vec<(String, String)>,
    /// Config option id used to select the model (e.g. `"model"`). When set, the
    /// provider re-applies this option from the per-completion `ModelConfig`
    /// whenever the active session model changes.
    pub model_config_option_id: Option<String>,
    pub mode_mapping: HashMap<GooseMode, Vec<String>>,
}

/// Whether dropping the handoff memo could plausibly change the outcome. An agent that
/// rejected the very first update has told us nothing except that it disliked the prompt,
/// and the memo is the only part we added — but a spent account or a missing credential
/// says nothing about the prompt at all, so retrying would burn the single fallback the
/// session gets and consume a memo the agent never actually refused.
fn retry_without_memo_could_help(error: &oi_kit_acp::client::Error) -> bool {
    if error.is_auth_required() {
        return false;
    }
    error
        .data
        .as_ref()
        .and_then(|data| data.get("reason"))
        .and_then(serde_json::Value::as_str)
        != Some(crate::acp::CREDITS_EXHAUSTED_REASON)
}

fn provider_error_from_acp(error: oi_kit_acp::client::Error) -> ProviderError {
    if error.is_auth_required() {
        ProviderError::Authentication(error.to_string())
    } else {
        ProviderError::RequestFailed(error.to_string())
    }
}

struct HandoffContextClaim {
    first_prompt: bool,
    include_context: bool,
}

struct HandoffContextClaimGuard {
    handoff_context_sent: Arc<AtomicBool>,
    pending: bool,
}

impl HandoffContextClaimGuard {
    fn new(handoff_context_sent: Arc<AtomicBool>, first_prompt: bool) -> Self {
        Self {
            handoff_context_sent,
            pending: first_prompt,
        }
    }

    fn commit(&mut self) {
        self.pending = false;
    }

    fn rollback(&mut self) {
        if self.pending {
            self.handoff_context_sent.store(false, Ordering::Release);
            self.pending = false;
        }
    }
}

impl Drop for HandoffContextClaimGuard {
    fn drop(&mut self) {
        if self.pending {
            self.handoff_context_sent.store(false, Ordering::Release);
        }
    }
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

pub struct AcpProvider {
    name: String,
    agent: Arc<AcpAgent>,
    config: AcpProviderConfig,
    /// The mode goose last asked for. The agent can change its own mode, so readers go
    /// through `goose_mode()`.
    goose_mode: Mutex<GooseMode>,
    applied_model: Mutex<Option<String>>,
    /// True after the first ACP prompt completes with the handoff context committed.
    /// Failed or abandoned first prompts reset this so the next prompt can retry it.
    handoff_context_sent: Arc<AtomicBool>,
    /// PatBeam patent doctrine + firm style + matter context injected on the first
    /// ACP turn so external CLI agents follow PatBeam's patent rules.
    patent_preamble: Option<String>,
    patent_preamble_sent: Arc<AtomicBool>,
    pending_confirmations:
        Arc<TokioMutex<HashMap<String, oneshot::Sender<PermissionConfirmation>>>>,
    effort_updates: watch::Sender<ThinkingEffortSupport>,
}

impl std::fmt::Debug for AcpProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpProvider")
            .field("name", &self.name)
            .finish()
    }
}

impl AcpProvider {
    pub async fn connect(
        name: String,
        goose_mode: GooseMode,
        config: AcpProviderConfig,
    ) -> Result<Self> {
        let agent = AcpAgent::connect(AgentProcess {
            command: config.command.clone(),
            args: config.args.clone(),
            env_remove: config.env_remove.clone(),
        })
        .await?;
        let preamble = crate::agents::state_machine::format_acp_patent_preamble(&config.work_dir);
        let mut provider = Self::from_agent(name, goose_mode, config, agent).await?;
        provider.patent_preamble = preamble;
        Ok(provider)
    }

    #[doc(hidden)]
    pub fn with_patent_preamble(mut self, preamble: Option<String>) -> Self {
        self.patent_preamble = preamble;
        self
    }

    #[doc(hidden)]
    pub async fn from_agent(
        name: String,
        goose_mode: GooseMode,
        config: AcpProviderConfig,
        agent: AcpAgent,
    ) -> Result<Self> {
        let mut opening = Opening(Some(agent));
        Self::open(opening.0.as_ref().unwrap(), &config, goose_mode, None).await?;
        let agent = opening.0.take().unwrap();

        let applied_model = config.model_config_option_id.as_ref().and_then(|id| {
            config
                .session_config_options
                .iter()
                .find(|(opt_id, _)| opt_id == id)
                .map(|(_, value)| value.clone())
        });
        let provider = Self {
            name,
            agent: Arc::new(agent),
            config,
            goose_mode: Mutex::new(goose_mode),
            applied_model: Mutex::new(applied_model),
            handoff_context_sent: Arc::new(AtomicBool::new(false)),
            patent_preamble: None,
            patent_preamble_sent: Arc::new(AtomicBool::new(false)),
            pending_confirmations: Arc::default(),
            effort_updates: watch::Sender::new(ThinkingEffortSupport::Unsupported),
        };

        // Set here and not by the task, so a subscriber starts from the session's options.
        let mut snapshots = provider.agent.subscribe();
        provider
            .effort_updates
            .send_replace(provider.thinking_effort_support());
        let effort_updates = provider.effort_updates.clone();
        tokio::spawn(async move {
            while snapshots.changed().await.is_ok() {
                let support = effort_support(&snapshots.borrow_and_update().config_options);
                effort_updates.send_if_modified(|current| {
                    let changed = *current != support;
                    *current = support;
                    changed
                });
            }
        });

        Ok(provider)
    }

    async fn open(
        agent: &AcpAgent,
        config: &AcpProviderConfig,
        goose_mode: GooseMode,
        saved_session_id: Option<&str>,
    ) -> Result<()> {
        match saved_session_id {
            Some(id) => {
                agent
                    .open_load(id, &config.work_dir, &config.mcp_servers)
                    .await?
            }
            None => {
                agent
                    .open_new(&config.work_dir, &config.mcp_servers)
                    .await?
            }
        }

        for (id, value) in &config.session_config_options {
            agent.set_config_option(id, value).await.map_err(|err| {
                anyhow!("ACP agent rejected session/set_config_option for '{id}': {err}")
            })?;
        }

        let candidates = initial_mode_candidates(config, goose_mode);
        if candidates.is_empty() {
            return Ok(());
        }
        let snapshot = agent.snapshot();
        // An agent can report its mode as a config option only. Its opening value decides
        // how permission requests are answered, so it has to be the one goose asked for.
        let mode_option = match snapshot.modes {
            Some(_) => None,
            None => option_in_category(&snapshot.config_options, "mode"),
        };
        let Some(modes) = snapshot.modes.clone().or_else(|| {
            mode_option.map(|option| Modes {
                current: option.current.clone(),
                available: option.values.clone(),
            })
        }) else {
            return Ok(());
        };
        let Some(mode_id) = select_mode_id(&candidates, Some(&modes)) else {
            let available: Vec<&str> = modes.available.iter().map(|(id, _)| id.as_str()).collect();
            bail!(
                "Requested mode(s) [{}] not offered by agent. Available modes: {}",
                candidates.join(", "),
                available.join(", ")
            );
        };
        if modes.current == mode_id {
            return Ok(());
        }
        match mode_option {
            Some(option) => agent
                .set_config_option(&option.id, &mode_id)
                .await
                .map_err(|err| {
                    anyhow!(
                        "ACP agent rejected session/set_config_option for '{}': {err}",
                        option.id
                    )
                }),
            None => agent
                .set_mode(&mode_id)
                .await
                .map_err(|err| anyhow!("ACP agent rejected session/set_mode: {err}")),
        }
    }

    fn goose_mode(&self) -> GooseMode {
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

    /// Re-apply the model selection config option when the active session model
    /// differs from what was last applied. ACP agents that select their model
    /// via a config option (e.g. Copilot) need this so resumed or switched
    /// sessions actually use the requested model instead of the agent default.
    async fn apply_model_if_changed(&self, model_name: &str) -> Result<()> {
        let Some(config_id) = &self.config.model_config_option_id else {
            return Ok(());
        };
        if model_name == ACP_CURRENT_MODEL
            || self.applied_model.lock().unwrap().as_deref() == Some(model_name)
        {
            return Ok(());
        }

        let value = if self.name == crate::providers::cursor_agent::CURSOR_AGENT_PROVIDER_NAME {
            let models = self.fetch_supported_models().await?;
            crate::providers::cursor_agent::resolve_model(model_name, &models)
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

    /// Forward the session's thinking effort to the agent. A recreated provider (model
    /// switch, provider switch, session reload) starts from the agent's own default, so
    /// the value has to be re-applied rather than assumed. It comes from
    /// `resolve_effort_value`, the same resolver the config menu advertises from, so the
    /// selection ACP clients see is the one that gets sent.
    async fn apply_effort_if_changed(&self, model_config: &ModelConfig) -> Result<()> {
        let Some(capability) = extract_effort_capability(&self.agent.snapshot().config_options)
        else {
            return Ok(());
        };
        let Some(mapped) = resolve_effort_value(&capability, model_config) else {
            return Ok(());
        };

        self.set_effort_option(&capability, &mapped).await
    }

    fn claim_handoff_context(&self, messages: &[Message]) -> HandoffContextClaim {
        let first_prompt = !self.handoff_context_sent.swap(true, Ordering::AcqRel);
        HandoffContextClaim {
            first_prompt,
            include_context: first_prompt && has_handoff_context(messages),
        }
    }

    /// Prior conversation, bounded against the agent's context window. The agent's own
    /// system prompt and tool schemas are invisible to us, hence the conservative share.
    async fn bounded_handoff_memo(
        &self,
        model_config: &ModelConfig,
        messages: &[Message],
        current_prompt: &Message,
    ) -> Option<String> {
        let last_user_index = last_user_message_index(messages)?;
        let counter = match create_token_counter().await {
            Ok(counter) => counter,
            Err(error) => {
                tracing::error!(%error, "no token counter, dropping ACP handoff context");
                return None;
            }
        };

        let context_limit = crate::context_limit::get_context_limit(self, &model_config.model_name)
            .await
            .ok()?;
        let budget = memo_token_budget(context_limit, prompt_token_cost(current_prompt, &counter));

        build_handoff_context_memo(&messages[..last_user_index], budget, &counter)
    }
}

#[async_trait::async_trait]
impl Provider for AcpProvider {
    fn get_name(&self) -> &str {
        &self.name
    }

    fn provider_session_id(&self) -> Option<String> {
        self.agent.snapshot().session_id
    }

    fn skip_canonical_filtering(&self) -> bool {
        // ACP agents advertise their own model ids, which are CLI/account-specific
        // and often absent from the canonical registry, and the agent's order is
        // its priority order. Keep the live list intact for inventory/config.
        true
    }

    async fn resume(&self, session_id: &str) -> Result<(), ProviderError> {
        let previous_session_id = self.agent.snapshot().session_id;
        if previous_session_id.as_deref() == Some(session_id) {
            return Ok(());
        }

        let opened = Self::open(
            &self.agent,
            &self.config,
            self.goose_mode(),
            Some(session_id),
        )
        .await
        .map_err(|error| ProviderError::RequestFailed(error.to_string()));
        // An agent that loaded the session stays on it when it then rejects an option
        // or the mode, so only a failed load leaves the session that was open.
        let snapshot = self.agent.snapshot();
        if snapshot.session_id.as_deref() != Some(session_id) {
            return opened;
        }
        let config_options = snapshot.config_options;
        *self.applied_model.lock().unwrap() =
            self.config
                .model_config_option_id
                .as_ref()
                .and_then(|config_id| {
                    config_options
                        .iter()
                        .find(|option| &option.id == config_id)
                        .map(|option| option.current.clone())
                });
        self.handoff_context_sent.store(true, Ordering::Release);
        if let Some(previous_session_id) = previous_session_id {
            self.agent.close_session(&previous_session_id).await;
        }
        opened
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        oi_kit_providers::context_limit::ContextLimitResolver::new(self.catalog_provider_id())
            .resolve(model, override_limit, || async {
                let size = self.agent.snapshot().context_size;
                Ok((size > 0).then_some(size as usize))
            })
            .await
    }

    async fn update_mode(&self, _session_id: &str, mode: GooseMode) -> Result<(), ProviderError> {
        if let Some(candidates) = self.config.mode_mapping.get(&mode) {
            let snapshot = self.agent.snapshot();
            let mode_id = select_mode_id(candidates, snapshot.modes.as_ref()).ok_or_else(|| {
                ProviderError::RequestFailed(format!(
                    "None of the mode ids [{}] are offered by the agent",
                    candidates.join(", ")
                ))
            })?;
            let result = match option_in_category(&snapshot.config_options, "mode") {
                Some(option) => self.agent.set_config_option(&option.id, &mode_id).await,
                None => self.agent.set_mode(&mode_id).await,
            };
            result.map_err(|e| ProviderError::RequestFailed(format!("Failed to set mode: {e}")))?;
        }

        *self.goose_mode.lock().unwrap() = mode;
        Ok(())
    }

    fn thinking_effort_support(&self) -> ThinkingEffortSupport {
        effort_support(&self.agent.snapshot().config_options)
    }

    fn subscribe_thinking_effort_support(&self) -> Option<watch::Receiver<ThinkingEffortSupport>> {
        Some(self.effort_updates.subscribe())
    }

    async fn set_thinking_effort(
        &self,
        _session_id: &str,
        value: &str,
    ) -> Result<bool, ProviderError> {
        // No effort selector: the only advertised choice is `off`, which is a
        // no-op. Falling back to the caller's legacy path would respawn the
        // agent, while accepting any other value would persist a setting that
        // was never applied.
        let Some(capability) = extract_effort_capability(&self.agent.snapshot().config_options)
        else {
            return if value.eq_ignore_ascii_case("off") {
                Ok(true)
            } else {
                Err(ProviderError::InvalidValue(format!(
                    "Agent offers no thinking effort '{value}'"
                )))
            };
        };
        let mapped = map_effort_value(&capability, value).ok_or_else(|| {
            ProviderError::InvalidValue(format!("Agent offers no thinking effort '{value}'"))
        })?;

        self.set_effort_option(&capability, &mapped)
            .await
            .map_err(|e| effort_option_error(value, e))?;
        Ok(true)
    }

    async fn apply_model_selection(&self, model_config: &ModelConfig) -> Result<(), ProviderError> {
        self.apply_model_if_changed(&model_config.model_name)
            .await
            .map_err(|e| {
                ProviderError::RequestFailed(format!("Failed to set ACP model option: {e}"))
            })
    }

    fn permission_routing(&self) -> PermissionRouting {
        PermissionRouting::ActionRequired
    }

    fn manages_own_context(&self) -> bool {
        true
    }

    async fn handle_permission_confirmation(
        &self,
        request_id: &str,
        confirmation: &PermissionConfirmation,
    ) -> bool {
        let mut pending = self.pending_confirmations.lock().await;
        if let Some(tx) = pending.remove(request_id) {
            let _ = tx.send(confirmation.clone());
            return true;
        }
        false
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        _system: &str,
        messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        self.apply_model_if_changed(&model_config.model_name)
            .await
            .map_err(|e| {
                ProviderError::RequestFailed(format!("Failed to set ACP model option: {e}"))
            })?;

        self.apply_effort_if_changed(model_config)
            .await
            .map_err(|e| {
                ProviderError::RequestFailed(format!("Failed to set ACP effort option: {e}"))
            })?;

        let current_prompt = messages_to_prompt(messages, None);
        if current_prompt.content.is_empty() {
            return Ok(Box::pin(futures::stream::empty()));
        }

        let claim = self.claim_handoff_context(messages);
        let mut handoff_claim_guard =
            HandoffContextClaimGuard::new(self.handoff_context_sent.clone(), claim.first_prompt);
        let include_preamble = self.patent_preamble.is_some()
            && self
                .patent_preamble_sent
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok();
        let mut preamble_claim_guard =
            HandoffContextClaimGuard::new(self.patent_preamble_sent.clone(), include_preamble);
        let memo = if claim.include_context {
            self.bounded_handoff_memo(model_config, messages, &current_prompt)
                .await
        } else {
            None
        };
        if claim.include_context && memo.is_none() {
            // Nothing fit beside this turn's prompt, so the context never left goose. Give
            // it back rather than marking a handoff that never happened as done — a single
            // oversized turn would otherwise cost the session its whole history.
            handoff_claim_guard.rollback();
        }
        let prefix = match (
            include_preamble
                .then(|| self.patent_preamble.clone())
                .flatten(),
            memo,
        ) {
            (Some(preamble), Some(memo)) => Some(format!("{preamble}\n\n{memo}")),
            (Some(preamble), None) => Some(preamble),
            (None, Some(memo)) => Some(memo),
            (None, None) => None,
        };
        // A memo or preamble is only ever an estimate of what the agent will accept, so keep the
        // bare prompt to retry with. Without it a bad estimate leaves the session unresumable.
        let (prompt, mut bare_retry) = match prefix {
            Some(prefix) => (
                messages_to_prompt(messages, Some(prefix)),
                Some(current_prompt),
            ),
            None => (current_prompt, None),
        };
        let mut events = match self.agent.prompt(&prompt).await {
            Ok(events) => events,
            Err(e) => match bare_retry.take() {
                Some(bare_prompt) => {
                    // Consume the handoff before retrying. The memo is the only thing this
                    // attempt added, so rebuilding it next time would reproduce the same
                    // rejection and leave the session permanently unresumable.
                    handoff_claim_guard.commit();
                    preamble_claim_guard.commit();
                    self.agent
                        .prompt(&bare_prompt)
                        .await
                        .map_err(|retry_error| {
                            ProviderError::RequestFailed(format!(
                                "Failed to send ACP prompt: {retry_error}"
                            ))
                        })?
                }
                // Nothing was added to this prompt, so the guard rolls the claim back as
                // it drops and the next attempt can still carry the context.
                None => {
                    return Err(ProviderError::RequestFailed(format!(
                        "Failed to send ACP prompt: {e}"
                    )));
                }
            },
        };

        let agent = self.agent.clone();
        let pending_confirmations = self.pending_confirmations.clone();
        let mode_permission = permission_from_mode(self.goose_mode());
        let model_name = model_config.model_name.clone();

        Ok(Box::pin(try_stream! {
            let mut events_seen = 0usize;

            while let Some(event) = events.next().await {
                events_seen += 1;
                match event {
                    TurnEvent::Message(message) => {
                        yield (Some(message), None);
                    }
                    TurnEvent::Permission { id, card } => {
                        let permission = match mode_permission.clone() {
                            Some(permission) => permission,
                            None => {
                                let (tx, rx) = oneshot::channel();
                                pending_confirmations.lock().await.insert(id.clone(), tx);

                                yield (Some(card), None);

                                let confirmation = rx.await.unwrap_or(PermissionConfirmation {
                                    principal_type: PrincipalType::Tool,
                                    permission: Permission::Cancel,
                                });
                                pending_confirmations.lock().await.remove(&id);
                                confirmation.permission
                            }
                        };
                        agent.answer_permission(&id, permission).await;
                    }
                    TurnEvent::End { stop_reason, usage } => {
                        // Prefer retrying context over silently losing it. A harness may have
                        // ingested the memo before cancelling or refusing, so a retry can duplicate
                        // it, but treating an unprocessed handoff as delivered is unrecoverable.
                        if matches!(stop_reason.as_str(), "cancelled" | "refusal") {
                            handoff_claim_guard.rollback();
                            preamble_claim_guard.rollback();
                        } else {
                            handoff_claim_guard.commit();
                            preamble_claim_guard.commit();
                        }
                        if let Some(usage) = usage {
                            yield (None, Some(ProviderUsage::new(model_name.clone(), usage)));
                        }
                    }
                    TurnEvent::Failed(error) => {
                        if events_seen == 1 && retry_without_memo_could_help(&error) {
                            if let Some(bare_prompt) = bare_retry.take() {
                                // Consume the handoff before retrying. The agent has already
                                // seen and rejected this memo, so rebuilding it on a later
                                // turn would reproduce the rejection forever.
                                handoff_claim_guard.commit();
                                preamble_claim_guard.commit();
                                if let Ok(retry) = agent.prompt(&bare_prompt).await {
                                    tracing::error!(
                                        %error,
                                        "ACP prompt with handoff context rejected, retrying without it"
                                    );
                                    events = retry;
                                    events_seen = 0;
                                    continue;
                                }
                            }
                        }
                        // Reset before yielding so an immediate retry can include the handoff even
                        // while the failed stream value is still alive.
                        handoff_claim_guard.rollback();
                        preamble_claim_guard.rollback();
                        Err(provider_error_from_acp(error))?;
                    }
                }
            }
        }))
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        option_in_category(&self.agent.snapshot().config_options, "model")
            .map(|option| {
                option
                    .values
                    .iter()
                    .map(|(value, _)| value.clone())
                    .collect()
            })
            .ok_or_else(|| {
                ProviderError::RequestFailed(format!(
                    "{}: agent returned no model config_options",
                    self.name
                ))
            })
    }
}

fn option_in_category<'a>(options: &'a [ConfigOption], category: &str) -> Option<&'a ConfigOption> {
    options
        .iter()
        .find(|option| option.category.as_deref() == Some(category))
}

fn initial_mode_candidates(config: &AcpProviderConfig, goose_mode: GooseMode) -> Vec<String> {
    config
        .mode_mapping
        .get(&goose_mode)
        .cloned()
        .or_else(|| config.session_mode_id.clone().map(|id| vec![id]))
        .unwrap_or_default()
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

fn messages_to_prompt(messages: &[Message], handoff_memo: Option<String>) -> Message {
    let mut prompt = Message::user();
    let Some(last_user_index) = last_user_message_index(messages) else {
        return prompt;
    };
    let current: Vec<MessageContent> = messages[last_user_index]
        .agent_visible_content()
        .content
        .into_iter()
        .filter(|content| matches!(content, MessageContent::Text(_) | MessageContent::Image(_)))
        .collect();
    if current.is_empty() {
        return prompt;
    }

    // Not `with_text`, which would normalise what the earlier messages said.
    prompt
        .content
        .extend(handoff_memo.map(MessageContent::text));
    prompt.content.extend(current);
    prompt
}

fn last_user_message_index(messages: &[Message]) -> Option<usize> {
    messages
        .iter()
        .rposition(|m| m.role == Role::User && m.is_agent_visible() && !m.is_turn_context())
}

fn has_handoff_context(messages: &[Message]) -> bool {
    last_user_message_index(messages).is_some_and(|last_user_index| {
        messages[..last_user_index]
            .iter()
            .any(|m| m.is_agent_visible() && !m.is_turn_context())
    })
}

/// Find the agent's thinking-effort selector. Detection is by category so any
/// ACP agent advertising `thought_level` is supported without per-provider
/// config, with the well-known option id as a fallback.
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

fn effort_support(config_options: &[ConfigOption]) -> ThinkingEffortSupport {
    extract_effort_capability(config_options).map_or(
        ThinkingEffortSupport::Unsupported,
        ThinkingEffortSupport::Options,
    )
}

/// Map a goose effort value onto the agent's advertised vocabulary. Values goose
/// and the agent share pass through; goose's own enum values map onto their
/// closest agent equivalent. Anything else yields `None` so we never send a
/// value the agent would reject.
pub(crate) fn map_effort_value(
    capability: &ThinkingEffortCapability,
    value: &str,
) -> Option<String> {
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

/// Resolve the goose-side thinking effort to send to the agent: the session's
/// persisted pick wins, then the global default, each mapped into the agent's
/// vocabulary. `None` leaves the agent on its own current value. Shared with the
/// config menu so the advertised selection is the applied one — a persisted pick
/// the agent no longer offers (its selector was rebuilt by a model switch) falls
/// back to the global on both sides. The unmappable pick is deliberately left
/// persisted: it becomes honorable again if the user switches back.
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

fn permission_from_mode(goose_mode: GooseMode) -> Option<Permission> {
    match goose_mode {
        GooseMode::Auto => Some(Permission::AllowOnce),
        GooseMode::Approve | GooseMode::SmartApprove => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::extension::Envs;
    use crate::conversation::message::TOOL_META_EXTERNAL_DISPATCH_KEY;
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, ConfigOptionUpdate, CurrentModeUpdate, PermissionOption,
        PermissionOptionKind, RequestPermissionRequest, SessionCapabilities,
        SessionCloseCapabilities, SessionConfigOption, SessionConfigOptionCategory,
        SessionConfigSelectOption, SessionMode, SessionModeId, SessionModeState, SessionUpdate,
        StopReason, ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, UsageUpdate,
    };
    use oi_kit_acp::client::testing::{MockAgent, MockHandle, Step, SESSION_ID};
    use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock as RmcpContent};
    use std::time::Duration;
    use test_case::test_case;

    /// The prompt as `stream` builds it on a first prompt, with a budget generous
    /// enough that nothing is dropped. Memo bounding is covered in `acp::handoff`.
    async fn prompt_with_handoff(messages: &[Message]) -> Vec<MessageContent> {
        let counter = crate::token_counter::create_token_counter().await.unwrap();
        let memo = last_user_message_index(messages)
            .and_then(|index| build_handoff_context_memo(&messages[..index], 50_000, &counter));
        messages_to_prompt(messages, memo).content
    }

    fn prompt_text(content: &MessageContent) -> &str {
        match content {
            MessageContent::Text(text) => &text.text,
            _ => panic!("expected text content"),
        }
    }

    #[tokio::test]
    async fn provider_drop_closes_requests_without_forcing_cancellation() {
        let (provider, agent) = test_provider(MockAgent {
            capabilities: AgentCapabilities::new().session_capabilities(
                SessionCapabilities::new().close(SessionCloseCapabilities::new()),
            ),
            ..Default::default()
        })
        .await;

        drop(provider);

        // Only a loop that saw its requests close, and was not cancelled first, gets to
        // close its sessions.
        assert_eq!(
            agent.received("session/close"),
            [serde_json::json!({ "sessionId": SESSION_ID })]
        );
    }

    #[test]
    fn prompt_auth_error_maps_to_provider_authentication() {
        let error = provider_error_from_acp(oi_kit_acp::client::Error {
            code: -32000,
            message: "Authentication required".to_string(),
            data: None,
        });

        assert!(matches!(error, ProviderError::Authentication(_)));
    }

    #[test]
    fn prompt_internal_error_remains_request_failed() {
        let error = provider_error_from_acp(oi_kit_acp::client::Error {
            code: -32603,
            message: "Internal error".to_string(),
            data: None,
        });

        assert!(matches!(error, ProviderError::RequestFailed(_)));
    }

    async fn connect(
        agent: MockAgent,
        goose_mode: GooseMode,
        config: AcpProviderConfig,
    ) -> (AcpProvider, MockHandle) {
        let (agent, outgoing, incoming) = agent.start();
        let provider = AcpProvider::from_agent(
            "acp-test".to_string(),
            goose_mode,
            config,
            AcpAgent::connect_with_streams(outgoing, incoming)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        (provider, agent)
    }

    async fn test_provider(agent: MockAgent) -> (AcpProvider, MockHandle) {
        connect(
            agent,
            GooseMode::Auto,
            test_acp_config(HashMap::new(), None),
        )
        .await
    }

    async fn run_prompt(
        provider: &AcpProvider,
        model: &ModelConfig,
        messages: &[Message],
    ) -> Vec<Result<(Option<Message>, Option<ProviderUsage>), ProviderError>> {
        provider
            .stream(model, "", messages, &[])
            .await
            .unwrap()
            .collect()
            .await
    }

    fn prompts_received(agent: &MockHandle) -> Vec<Vec<String>> {
        agent
            .received("session/prompt")
            .iter()
            .map(|params| {
                params["prompt"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|block| block["text"].as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    }

    fn config_options_set(agent: &MockHandle) -> Vec<String> {
        agent
            .received("session/set_config_option")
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

    /// The client sends its requests one after the other, so when this one is answered
    /// the agent has logged everything that was sent before it.
    async fn settle(provider: &AcpProvider) {
        provider.agent.set_mode("settle").await.unwrap();
    }

    async fn disconnected_provider(agent: MockAgent) -> AcpProvider {
        let (provider, _agent) = test_provider(MockAgent {
            crashes_on: Some("session/set_mode"),
            ..agent
        })
        .await;
        let _ = provider.agent.set_mode("crash").await;
        let probe = Message::user().with_text("probe");
        tokio::time::timeout(Duration::from_secs(10), async {
            while provider.agent.prompt(&probe).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the client should stop when its connection breaks");
        provider
    }

    fn asks_permission(call: &'static str) -> Step {
        Step::Permission(RequestPermissionRequest::new(
            SESSION_ID,
            ToolCallUpdate::new(call, ToolCallUpdateFields::new().title(call.to_string())),
            vec![
                PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
                PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
            ],
        ))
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
                    let config = AcpProviderConfig {
                        session_config_options: vec![("model".to_string(), "sonnet".to_string())],
                        ..test_acp_config(HashMap::new(), None)
                    };
                    let opening = AcpProvider::from_agent(
                        "acp-test".to_string(),
                        GooseMode::Auto,
                        config,
                        agent,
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
            .expect("dropping a provider that is still opening should not block");
    }

    #[test]
    fn messages_to_prompt_sends_the_handoff_memo_as_built() {
        let memo = "cafe\u{301} \u{e0041}".to_string();

        let prompt = messages_to_prompt(
            &[Message::user().with_text("current request")],
            Some(memo.clone()),
        );

        assert_eq!(prompt_text(&prompt.content[0]), memo);
    }

    #[tokio::test]
    async fn messages_to_prompt_without_prior_history_preserves_current_prompt() {
        let messages = vec![Message::user().with_text("current request")];

        let blocks = prompt_with_handoff(&messages).await;

        assert_eq!(blocks.len(), 1);
        assert_eq!(prompt_text(&blocks[0]), "current request");
    }

    #[tokio::test]
    async fn messages_to_prompt_prepends_handoff_context_before_latest_user() {
        let messages = vec![
            Message::user().with_text("inspect src/lib.rs"),
            Message::assistant()
                .with_text("I found the file")
                .with_tool_request("call-1", Ok(CallToolRequestParams::new("read_file"))),
            Message::user().with_tool_response(
                "call-1",
                Ok(CallToolResult::success(vec![RmcpContent::text(
                    "file contents",
                )])),
            ),
            Message::user().with_text("continue from there"),
        ];

        let blocks = prompt_with_handoff(&messages).await;

        assert_eq!(blocks.len(), 2);
        let memo = prompt_text(&blocks[0]);
        assert!(memo.starts_with(
            "Conversation context from goose before this ACP provider session was created:"
        ));
        assert!(memo.contains("[user]: inspect src/lib.rs"));
        assert!(memo.contains("[assistant]: I found the file"));
        assert!(memo.contains("tool_request(read_file):"));
        assert!(memo.contains("tool_response: file contents"));
        assert!(memo.contains("Current user request follows."));
        assert_eq!(prompt_text(&blocks[1]), "continue from there");
    }

    #[tokio::test]
    async fn messages_to_prompt_skips_turn_context_events() {
        use crate::conversation::message::MessageMetadata;

        let turn_context = |text: &str| {
            Message::user()
                .with_text(text)
                .with_metadata(MessageMetadata::agent_only().with_turn_context())
        };
        let messages = vec![
            Message::user().with_text("inspect src/lib.rs"),
            turn_context("<turn-context>old cwd /repo</turn-context>"),
            Message::assistant().with_text("I found the file"),
            Message::user().with_text("continue from there"),
            turn_context("<turn-context>new cwd /repo</turn-context>"),
        ];

        let blocks = prompt_with_handoff(&messages).await;

        assert_eq!(blocks.len(), 2);
        assert!(
            !prompt_text(&blocks[0]).contains("turn-context"),
            "handoff memo must not include turn-context events"
        );
        assert_eq!(
            prompt_text(&blocks[1]),
            "continue from there",
            "the current prompt must be the user's request, not a trailing turn-context event"
        );
    }

    #[tokio::test]
    async fn messages_to_prompt_drops_user_only_acp_rows_from_handoff() {
        use rmcp::model::{Annotations, TextContent};

        let user_only = MessageContent::Text(
            TextContent::new("SECRET_USER_ONLY").with_annotations(
                Annotations::default()
                    .with_priority(0.0)
                    .with_audience(vec![Role::User]),
            ),
        );
        let messages = vec![
            Message::user().with_text("visible prior"),
            Message::assistant().with_content(user_only),
            Message::user().with_text("current request"),
        ];

        let blocks = prompt_with_handoff(&messages).await;

        assert_eq!(blocks.len(), 2);
        let memo = prompt_text(&blocks[0]);
        assert!(memo.contains("visible prior"));
        assert!(!memo.contains("SECRET_USER_ONLY"));
        assert!(!memo.contains("<empty message>"));
        assert_eq!(prompt_text(&blocks[1]), "current request");
    }

    #[tokio::test]
    async fn messages_to_prompt_keeps_latest_user_images_after_handoff_memo() {
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user()
                .with_image("base64-image", "image/png")
                .with_text("describe this"),
        ];

        let blocks = prompt_with_handoff(&messages).await;

        assert_eq!(blocks.len(), 3);
        assert!(prompt_text(&blocks[0]).contains("[assistant]: prior answer"));
        match &blocks[1] {
            MessageContent::Image(image) => {
                assert_eq!(image.data, "base64-image");
                assert_eq!(image.mime_type, "image/png");
            }
            _ => panic!("expected image content"),
        }
        assert_eq!(prompt_text(&blocks[2]), "describe this");
    }

    #[tokio::test]
    async fn messages_to_prompt_excludes_user_only_current_and_handoff_content() {
        use rmcp::model::{Annotations, TextContent};

        fn user_only_text(text: &str) -> MessageContent {
            MessageContent::Text(
                TextContent::new(text)
                    .with_annotations(Annotations::default().with_audience(vec![Role::User])),
            )
        }

        let messages = vec![
            Message::user()
                .with_text("visible prior")
                .with_content(user_only_text("SECRET_PRIOR")),
            Message::user()
                .with_text("visible current")
                .with_content(user_only_text("SECRET_CURRENT")),
        ];

        let rendered = prompt_with_handoff(&messages)
            .await
            .iter()
            .filter_map(|content| match content {
                MessageContent::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(rendered.contains("visible prior"));
        assert!(rendered.contains("visible current"));
        assert!(!rendered.contains("SECRET_PRIOR"));
        assert!(!rendered.contains("SECRET_CURRENT"));
    }

    #[tokio::test]
    async fn messages_to_prompt_drops_handoff_when_current_content_is_user_only() {
        use rmcp::model::{Annotations, TextContent};

        let current = MessageContent::Text(
            TextContent::new("user-only")
                .with_annotations(Annotations::default().with_audience(vec![Role::User])),
        );
        let messages = vec![
            Message::assistant().with_text("prior context"),
            Message::user().with_content(current),
        ];

        assert!(prompt_with_handoff(&messages).await.is_empty());
    }

    #[tokio::test]
    async fn stream_skips_user_only_prompt_without_claiming_handoff_context() {
        use rmcp::model::{Annotations, TextContent};

        let (provider, agent) = test_provider(MockAgent::default()).await;
        let current = MessageContent::Text(
            TextContent::new("user-only")
                .with_annotations(Annotations::default().with_audience(vec![Role::User])),
        );
        let messages = vec![
            Message::assistant().with_text("prior context"),
            Message::user().with_content(current),
        ];

        let mut stream = provider
            .stream(&ModelConfig::new("test-model"), "", &messages, &[])
            .await
            .unwrap();

        assert!(stream.next().await.is_none());
        settle(&provider).await;
        assert!(agent.received("session/prompt").is_empty());
        assert!(!provider.handoff_context_sent.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn handoff_context_is_sent_only_on_first_provider_prompt() {
        let (provider, _agent) = test_provider(MockAgent::default()).await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        let first_claim = provider.claim_handoff_context(&messages);
        assert!(first_claim.first_prompt);
        assert!(first_claim.include_context);

        let second_claim = provider.claim_handoff_context(&messages);
        assert!(!second_claim.first_prompt);
        assert!(!second_claim.include_context);
    }

    #[tokio::test]
    async fn first_prompt_without_history_still_marks_handoff_context_sent() {
        let (provider, _agent) = test_provider(MockAgent::default()).await;
        let first_prompt = vec![Message::user().with_text("new conversation")];
        let later_prompt_with_history = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        let first_claim = provider.claim_handoff_context(&first_prompt);
        assert!(first_claim.first_prompt);
        assert!(!first_claim.include_context);

        let later_claim = provider.claim_handoff_context(&later_prompt_with_history);
        assert!(!later_claim.first_prompt);
        assert!(!later_claim.include_context);
    }

    #[tokio::test]
    async fn resume_replaces_session_and_skips_handoff() {
        let (provider, agent) = test_provider_with_model_option(
            MockAgent {
                capabilities: AgentCapabilities::new()
                    .load_session(true)
                    .session_capabilities(
                        SessionCapabilities::new().close(SessionCloseCapabilities::new()),
                    ),
                config_options: vec![SessionConfigOption::select(
                    "model",
                    "Model",
                    "session-model",
                    effort_select_options(&["session-model", "configured-model"]),
                )
                .category(SessionConfigOptionCategory::Model)],
                ..Default::default()
            },
            Some("configured-model"),
        )
        .await;

        provider.resume("saved-session").await.unwrap();

        assert_eq!(
            agent.received("session/load")[0]["sessionId"],
            "saved-session"
        );
        agent.wait_for("session/close", 1).await;
        assert_eq!(agent.received("session/close")[0]["sessionId"], SESSION_ID);
        assert_eq!(
            provider.provider_session_id().as_deref(),
            Some("saved-session")
        );

        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];
        let claim = provider.claim_handoff_context(&messages);
        assert!(!claim.first_prompt);
        assert!(!claim.include_context);

        provider
            .apply_model_if_changed("configured-model")
            .await
            .unwrap();
        assert_eq!(
            agent.received("session/set_config_option")[1],
            serde_json::json!({
                "sessionId": "saved-session",
                "configId": "model",
                "value": "configured-model",
            })
        );
    }

    #[tokio::test]
    async fn get_context_limit_surfaces_captured_context_size() {
        let (provider, _agent) = test_provider(MockAgent {
            prompts: vec![vec![Step::Update(SessionUpdate::UsageUpdate(
                UsageUpdate::new(1_000, 200_000),
            ))]],
            ..Default::default()
        })
        .await;
        let model = ModelConfig::new("test-model");
        assert_eq!(
            provider.get_context_limit(&model.model_name, None).await,
            oi_kit_providers::model::DEFAULT_CONTEXT_LIMIT
        );

        run_prompt(
            &provider,
            &model,
            &[Message::user().with_text("current request")],
        )
        .await;
        assert_eq!(
            provider.get_context_limit(&model.model_name, None).await,
            200_000
        );
    }

    #[tokio::test]
    async fn handoff_budget_honors_global_context_limit_override() {
        let (provider, _agent) = test_provider(MockAgent {
            opening_updates: vec![SessionUpdate::UsageUpdate(UsageUpdate::new(0, 200_000))],
            ..Default::default()
        })
        .await;
        let model = ModelConfig::new("test-model");
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];
        let current_prompt = Message::user().with_text("current request");
        assert_eq!(
            provider.get_context_limit(&model.model_name, None).await,
            200_000
        );

        let _guard = env_lock::lock_env([("GOOSE_CONTEXT_LIMIT", Some("64"))]);
        assert!(
            provider
                .bounded_handoff_memo(&model, &messages, &current_prompt)
                .await
                .is_none(),
            "the global limit should leave too little room for a handoff memo"
        );
    }

    #[tokio::test]
    async fn streamed_error_after_bare_retry_consumes_handoff_context() {
        let failure = agent_client_protocol::Error::internal_error().data("prompt too large");
        let (provider, agent) = test_provider(MockAgent {
            prompts: vec![
                vec![Step::Fail(failure.clone())],
                vec![Step::Fail(failure)],
                vec![],
            ],
            ..Default::default()
        })
        .await;
        let model = ModelConfig::new("test-model");
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        let first = run_prompt(&provider, &model, &messages).await;
        assert!(
            matches!(first.as_slice(), [Err(ProviderError::RequestFailed(_))]),
            "expected streamed error, got {first:?}"
        );

        assert!(run_prompt(&provider, &model, &messages).await.is_empty());
        assert_eq!(
            prompts_received(&agent)[2],
            ["current request"],
            "a rejected memo must not be rebuilt on the next turn"
        );
    }

    #[tokio::test]
    async fn cancelled_first_prompt_rolls_back_handoff_context_claim() {
        let (provider, _agent) = test_provider(MockAgent {
            prompts: vec![vec![Step::End(StopReason::Cancelled, None)]],
            ..Default::default()
        })
        .await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        assert!(
            run_prompt(&provider, &ModelConfig::new("test-model"), &messages)
                .await
                .is_empty()
        );

        let next_claim = provider.claim_handoff_context(&messages);
        assert!(next_claim.include_context);
    }

    #[tokio::test]
    async fn refused_first_prompt_rolls_back_handoff_context_claim() {
        let (provider, _agent) = test_provider(MockAgent {
            prompts: vec![vec![Step::End(StopReason::Refusal, None)]],
            ..Default::default()
        })
        .await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        assert!(
            run_prompt(&provider, &ModelConfig::new("test-model"), &messages)
                .await
                .is_empty()
        );

        let next_claim = provider.claim_handoff_context(&messages);
        assert!(next_claim.include_context);
    }

    #[tokio::test]
    async fn completed_first_prompt_commits_handoff_context_claim() {
        let (provider, _agent) = test_provider(MockAgent {
            prompts: vec![vec![Step::End(StopReason::EndTurn, None)]],
            ..Default::default()
        })
        .await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        assert!(
            run_prompt(&provider, &ModelConfig::new("test-model"), &messages)
                .await
                .is_empty()
        );

        let next_claim = provider.claim_handoff_context(&messages);
        assert!(!next_claim.include_context);
    }

    #[tokio::test]
    async fn dropped_first_prompt_stream_rolls_back_handoff_context_claim() {
        let (finish_prompt, prompt_finished) = oneshot::channel();
        let (provider, agent) = test_provider(MockAgent {
            prompts: vec![vec![Step::Gate(prompt_finished)]],
            ..Default::default()
        })
        .await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        let stream = provider
            .stream(&ModelConfig::new("test-model"), "", &messages, &[])
            .await
            .unwrap();
        agent.wait_for("session/prompt", 1).await;
        drop(stream);

        let next_claim = provider.claim_handoff_context(&messages);
        // Dropping the provider waits for the prompt in flight, so a failed assertion
        // would hang the test while the gate is closed.
        drop(finish_prompt);
        assert!(next_claim.include_context);
    }

    #[tokio::test]
    async fn failed_first_prompt_send_without_handoff_rolls_back_claim() {
        let provider = disconnected_provider(MockAgent::default()).await;
        let messages = vec![Message::user().with_text("current request")];

        let result = provider
            .stream(&ModelConfig::new("test-model"), "", &messages, &[])
            .await;

        assert!(matches!(result, Err(ProviderError::RequestFailed(_))));
        let next_claim = provider.claim_handoff_context(&messages);
        assert!(next_claim.first_prompt);
    }

    #[tokio::test]
    async fn patent_preamble_sent_once_on_first_turn_only() {
        let (provider, agent) = test_provider(MockAgent {
            prompts: vec![
                vec![Step::End(StopReason::EndTurn, None)],
                vec![Step::End(StopReason::EndTurn, None)],
            ],
            ..Default::default()
        })
        .await;
        let provider = provider.with_patent_preamble(Some(
            "<patbeam-instructions>\nZero fabrication\n</patbeam-instructions>".to_string(),
        ));

        let turn1 = vec![Message::user().with_text("check claim 1")];
        run_prompt(&provider, &ModelConfig::new("test-model"), &turn1).await;

        let turn2 = vec![
            Message::user().with_text("check claim 1"),
            Message::assistant().with_text("done"),
            Message::user().with_text("now check claim 2"),
        ];
        run_prompt(&provider, &ModelConfig::new("test-model"), &turn2).await;

        let prompts = prompts_received(&agent);
        assert_eq!(prompts.len(), 2);
        assert_eq!(
            prompts[0],
            vec![
                "<patbeam-instructions>\nZero fabrication\n</patbeam-instructions>",
                "check claim 1",
            ]
        );
        assert_eq!(prompts[1], vec!["now check claim 2"]);
    }

    #[tokio::test]
    async fn failed_handoff_send_consumes_the_claim() {
        let _guard = env_lock::lock_env([("GOOSE_CONTEXT_LIMIT", None::<&str>)]);
        let provider = disconnected_provider(MockAgent::default()).await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        let result = provider
            .stream(&ModelConfig::new("test-model"), "", &messages, &[])
            .await;

        assert!(matches!(result, Err(ProviderError::RequestFailed(_))));
        let next_claim = provider.claim_handoff_context(&messages);
        assert!(
            !next_claim.include_context,
            "a memo that already failed to send must not be rebuilt"
        );
    }

    #[tokio::test]
    async fn rejected_handoff_prompt_retries_once_without_the_memo() {
        let (provider, agent) = test_provider(MockAgent {
            prompts: vec![
                vec![Step::Fail(
                    agent_client_protocol::Error::invalid_request().data("Prompt is too long"),
                )],
                vec![],
            ],
            ..Default::default()
        })
        .await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        let results = run_prompt(&provider, &ModelConfig::new("test-model"), &messages).await;

        assert!(results.iter().all(|item| item.is_ok()));
        let prompts = prompts_received(&agent);
        assert_eq!(prompts[0].len(), 2, "memo precedes the current prompt");
        assert_eq!(
            prompts[1],
            ["current request"],
            "retry carries the current prompt only"
        );
    }

    #[tokio::test]
    async fn rejected_retry_surfaces_the_error() {
        let rejection = agent_client_protocol::Error::invalid_request().data("Prompt is too long");
        let (provider, agent) = test_provider(MockAgent {
            prompts: vec![
                vec![Step::Fail(rejection.clone())],
                vec![Step::Fail(rejection)],
            ],
            ..Default::default()
        })
        .await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        let results = run_prompt(&provider, &ModelConfig::new("test-model"), &messages).await;

        assert!(matches!(
            results.as_slice(),
            [Err(ProviderError::RequestFailed(_))]
        ));
        settle(&provider).await;
        assert_eq!(
            agent.received("session/prompt").len(),
            2,
            "exactly one retry"
        );
    }

    #[tokio::test]
    async fn auth_failure_surfaces_instead_of_retrying_without_the_memo() {
        let (provider, agent) = test_provider(MockAgent {
            prompts: vec![vec![Step::Fail(
                agent_client_protocol::Error::auth_required(),
            )]],
            ..Default::default()
        })
        .await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        let results = run_prompt(&provider, &ModelConfig::new("test-model"), &messages).await;

        assert!(matches!(
            results.as_slice(),
            [Err(ProviderError::Authentication(_))]
        ));
        settle(&provider).await;
        assert_eq!(
            agent.received("session/prompt").len(),
            1,
            "no retry on an auth failure"
        );
    }

    #[tokio::test]
    async fn a_budget_too_small_for_a_memo_keeps_the_claim() {
        // A window this small leaves no room for a memo beside the current prompt.
        let (provider, agent) = test_provider(MockAgent {
            opening_updates: vec![SessionUpdate::UsageUpdate(UsageUpdate::new(0, 64))],
            prompts: vec![vec![]],
            ..Default::default()
        })
        .await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        assert!(
            run_prompt(&provider, &ModelConfig::new("test-model"), &messages)
                .await
                .is_empty()
        );
        assert_eq!(
            prompts_received(&agent)[0].len(),
            1,
            "no memo fit beside the prompt"
        );

        assert!(
            provider.claim_handoff_context(&messages).include_context,
            "context that never left goose must still be handed off later"
        );
    }

    #[tokio::test]
    async fn exhausted_credits_surface_without_spending_the_handoff() {
        let (provider, agent) = test_provider(MockAgent {
            prompts: vec![vec![Step::Fail(
                agent_client_protocol::Error::internal_error()
                    .data(serde_json::json!({ "reason": crate::acp::CREDITS_EXHAUSTED_REASON })),
            )]],
            ..Default::default()
        })
        .await;
        let messages = vec![
            Message::assistant().with_text("prior answer"),
            Message::user().with_text("current request"),
        ];

        let results = run_prompt(&provider, &ModelConfig::new("test-model"), &messages).await;

        assert!(matches!(
            results.as_slice(),
            [Err(ProviderError::RequestFailed(_))]
        ));
        settle(&provider).await;
        assert_eq!(
            agent.received("session/prompt").len(),
            1,
            "a spent account is not a prompt the agent refused"
        );
        assert!(
            provider.claim_handoff_context(&messages).include_context,
            "the memo survives so a topped-up account still resumes the conversation"
        );
    }

    #[tokio::test]
    async fn a_denied_permission_reaches_the_agent_and_fails_the_tool_call() {
        let (provider, agent) = connect(
            MockAgent {
                prompts: vec![vec![
                    Step::Update(SessionUpdate::ToolCall(ToolCall::new(
                        "call-1",
                        "Delete files",
                    ))),
                    asks_permission("call-1"),
                    Step::Update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                        "call-1",
                        ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
                    ))),
                ]],
                ..Default::default()
            },
            GooseMode::Approve,
            test_acp_config(HashMap::new(), None),
        )
        .await;
        let messages = [Message::user().with_text("clean up")];
        let mut contents = provider
            .stream(&ModelConfig::new("test-model"), "", &messages, &[])
            .await
            .unwrap()
            .map(|item| item.unwrap().0.unwrap().content.remove(0));

        let Some(MessageContent::ToolRequest(request)) = contents.next().await else {
            panic!("expected the tool request");
        };
        assert_eq!(
            request.tool_meta,
            Some(serde_json::json!({
                TOOL_META_EXTERNAL_DISPATCH_KEY: true,
                "goose.acp.kind": "other",
            })),
            "the agent ran this call, so goose must not dispatch it"
        );
        assert!(matches!(
            contents.next().await,
            Some(MessageContent::ActionRequired(_))
        ));
        assert!(
            provider
                .handle_permission_confirmation(
                    "call-1",
                    &PermissionConfirmation {
                        principal_type: PrincipalType::Tool,
                        permission: Permission::DenyOnce,
                    },
                )
                .await
        );

        let Some(MessageContent::ToolResponse(response)) = contents.next().await else {
            panic!("expected the tool response");
        };
        assert_eq!(
            response.tool_result.unwrap().content,
            [RmcpContent::text("Tool call was denied.")]
        );
        assert_eq!(
            agent.received("session/request_permission"),
            [serde_json::json!({ "outcome": { "outcome": "selected", "optionId": "reject" } })]
        );
    }

    async fn test_provider_with_model_option(
        agent: MockAgent,
        applied_model: Option<&str>,
    ) -> (AcpProvider, MockHandle) {
        let (provider, agent) = connect(
            agent,
            GooseMode::Auto,
            AcpProviderConfig {
                model_config_option_id: Some("model".to_string()),
                ..test_acp_config(HashMap::new(), None)
            },
        )
        .await;
        if let Some(model) = applied_model {
            provider.apply_model_if_changed(model).await.unwrap();
        }
        (provider, agent)
    }

    #[tokio::test]
    async fn apply_model_if_changed_sends_set_config_option_on_change() {
        let (provider, agent) =
            test_provider_with_model_option(MockAgent::default(), Some("old-model")).await;

        provider.apply_model_if_changed("new-model").await.unwrap();

        assert_eq!(
            config_options_set(&agent),
            ["model=old-model", "model=new-model"]
        );
    }

    #[tokio::test]
    async fn apply_model_if_changed_skips_when_model_unchanged() {
        let (provider, agent) =
            test_provider_with_model_option(MockAgent::default(), Some("same-model")).await;

        provider.apply_model_if_changed("same-model").await.unwrap();

        assert_eq!(config_options_set(&agent), ["model=same-model"]);
    }

    #[tokio::test]
    async fn apply_model_if_changed_noop_without_option_id() {
        let (provider, agent) = test_provider(MockAgent::default()).await;

        provider.apply_model_if_changed("any-model").await.unwrap();

        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn apply_model_if_changed_skips_sentinel_model() {
        let (provider, agent) = test_provider_with_model_option(MockAgent::default(), None).await;

        provider
            .apply_model_if_changed(ACP_CURRENT_MODEL)
            .await
            .unwrap();

        assert!(config_options_set(&agent).is_empty());
    }

    fn effort_select_options(values: &[&str]) -> Vec<SessionConfigSelectOption> {
        values
            .iter()
            .map(|value| SessionConfigSelectOption::new(value.to_string(), *value))
            .collect()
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
            effort_select_options(values),
        )
    }

    async fn test_provider_with_effort(
        values: &[&str],
        current: &str,
    ) -> (AcpProvider, MockHandle) {
        test_provider(MockAgent {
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

    #[tokio::test]
    async fn effort_subscribers_hear_about_options_the_agent_changes() {
        let (provider, _agent) = test_provider(MockAgent {
            config_options: vec![effort_option(&["default", "high"], "high")],
            prompts: vec![vec![Step::Update(SessionUpdate::ConfigOptionUpdate(
                ConfigOptionUpdate::new(vec![effort_option(&["default", "max"], "default")]),
            ))]],
            ..Default::default()
        })
        .await;
        let mut subscriber = provider.subscribe_thinking_effort_support().unwrap();
        assert_eq!(
            *subscriber.borrow_and_update(),
            ThinkingEffortSupport::Options(effort_capability(&["default", "high"], "high"))
        );

        run_prompt(
            &provider,
            &ModelConfig::new(ACP_CURRENT_MODEL),
            &[Message::user().with_text("switch model")],
        )
        .await;

        tokio::time::timeout(Duration::from_secs(10), subscriber.changed())
            .await
            .expect("the subscriber should be told about the new options")
            .unwrap();
        assert_eq!(
            *subscriber.borrow_and_update(),
            ThinkingEffortSupport::Options(effort_capability(&["default", "max"], "default"))
        );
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
    async fn thinking_effort_support_reports_agent_options() {
        let (provider, _agent) = test_provider_with_effort(&["default", "high"], "default").await;

        assert_eq!(
            provider.thinking_effort_support(),
            ThinkingEffortSupport::Options(effort_capability(&["default", "high"], "default"))
        );
    }

    #[tokio::test]
    async fn thinking_effort_support_is_unsupported_without_an_effort_option() {
        let (provider, _agent) = test_provider(MockAgent::default()).await;

        assert_eq!(
            provider.thinking_effort_support(),
            ThinkingEffortSupport::Unsupported
        );
    }

    #[tokio::test]
    async fn set_thinking_effort_forwards_the_pick_to_the_agent() {
        let (provider, agent) = test_provider_with_effort(&["default", "high"], "default").await;

        assert!(provider
            .set_thinking_effort("session", "high")
            .await
            .unwrap());

        assert_eq!(config_options_set(&agent), ["effort=high"]);
    }

    #[tokio::test]
    async fn set_thinking_effort_is_applied_as_a_no_op_without_an_effort_option() {
        let (provider, agent) = test_provider(MockAgent::default()).await;

        assert!(provider
            .set_thinking_effort("session", "off")
            .await
            .unwrap());
        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn set_thinking_effort_rejects_non_off_value_without_an_effort_option() {
        let (provider, agent) = test_provider(MockAgent::default()).await;

        let result = provider.set_thinking_effort("session", "high").await;

        assert!(matches!(result, Err(ProviderError::InvalidValue(_))));
        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn set_thinking_effort_rejects_values_the_agent_does_not_offer() {
        let (provider, agent) = test_provider_with_effort(&["default", "high"], "default").await;

        let result = provider.set_thinking_effort("session", "medium").await;

        assert!(matches!(result, Err(ProviderError::InvalidValue(_))));
        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn set_thinking_effort_reports_an_agent_value_rejection_as_invalid() {
        let (provider, _agent) = test_provider(MockAgent {
            config_options: vec![effort_option(&["default", "high"], "default")],
            set_config_option_error: Some(agent_client_protocol::Error::invalid_params()),
            ..Default::default()
        })
        .await;

        assert!(matches!(
            provider.set_thinking_effort("session", "high").await,
            Err(ProviderError::InvalidValue(_))
        ));
    }

    /// A dead subprocess or dropped connection surfaces as `internal_error` from
    /// the client library, which says nothing about the value the client picked.
    #[tokio::test]
    async fn set_thinking_effort_reports_a_transport_failure_as_a_request_failure() {
        let (provider, _agent) = test_provider(MockAgent {
            config_options: vec![effort_option(&["default", "high"], "default")],
            set_config_option_error: Some(agent_client_protocol::Error::internal_error()),
            ..Default::default()
        })
        .await;

        assert!(matches!(
            provider.set_thinking_effort("session", "high").await,
            Err(ProviderError::RequestFailed(_))
        ));
    }

    #[tokio::test]
    async fn set_thinking_effort_reports_a_request_that_was_never_sent_as_a_request_failure() {
        let provider = disconnected_provider(MockAgent {
            config_options: vec![effort_option(&["default", "high"], "default")],
            ..Default::default()
        })
        .await;

        assert!(matches!(
            provider.set_thinking_effort("session", "high").await,
            Err(ProviderError::RequestFailed(_))
        ));
    }

    #[tokio::test]
    async fn apply_effort_if_changed_forwards_the_persisted_value() {
        let (provider, agent) =
            test_provider_with_effort(&["default", "low", "xhigh"], "default").await;

        provider
            .apply_effort_if_changed(&model_with_effort("max"))
            .await
            .unwrap();

        assert_eq!(config_options_set(&agent), ["effort=xhigh"]);
    }

    #[tokio::test]
    async fn apply_effort_if_changed_skips_when_agent_already_has_the_value() {
        let (provider, agent) = test_provider_with_effort(&["default", "high"], "high").await;

        provider
            .apply_effort_if_changed(&model_with_effort("high"))
            .await
            .unwrap();

        assert!(config_options_set(&agent).is_empty());
    }

    /// A refresh that reverts the agent's own effort (e.g. a model switch
    /// rebuilding per-model levels) must not be masked by a stale record of
    /// what goose last sent: the persisted value gets re-applied.
    #[tokio::test]
    async fn apply_effort_if_changed_resends_after_the_agent_resets_its_effort() {
        let (provider, agent) = test_provider(MockAgent {
            config_options: vec![effort_option(&["default", "high"], "high")],
            prompts: vec![vec![Step::Update(SessionUpdate::ConfigOptionUpdate(
                ConfigOptionUpdate::new(vec![effort_option(&["default", "high"], "default")]),
            ))]],
            ..Default::default()
        })
        .await;
        let model = model_with_effort("high");
        run_prompt(
            &provider,
            &model,
            &[Message::user().with_text("switch model")],
        )
        .await;

        provider.apply_effort_if_changed(&model).await.unwrap();

        assert_eq!(config_options_set(&agent), ["effort=high"]);
    }

    /// The menu advertises the global default once the persisted pick stops
    /// being offered (a model switch rebuilt the agent's selector), so the send
    /// path has to apply it too — otherwise the agent silently runs at its own
    /// current while the client shows the global.
    #[tokio::test]
    async fn apply_effort_if_changed_falls_back_to_the_global_default() {
        let _guard = env_lock::lock_env([("GOOSE_THINKING_EFFORT", Some("high"))]);
        let (provider, agent) = test_provider_with_effort(&["default", "high"], "default").await;

        provider
            .apply_effort_if_changed(&model_with_effort("medium"))
            .await
            .unwrap();

        assert_eq!(config_options_set(&agent), ["effort=high"]);
    }

    #[tokio::test]
    async fn apply_effort_if_changed_skips_unmapped_value() {
        // Unoffered by the capability below, so the global default never wins
        // and the test doesn't depend on the machine's configured value.
        let _guard = env_lock::lock_env([("GOOSE_THINKING_EFFORT", Some("medium"))]);
        let (provider, agent) = test_provider_with_effort(&["default", "high"], "default").await;

        provider
            .apply_effort_if_changed(&model_with_effort("medium"))
            .await
            .unwrap();

        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn apply_effort_if_changed_skips_without_an_effort_option() {
        let (provider, agent) = test_provider(MockAgent::default()).await;

        provider
            .apply_effort_if_changed(&model_with_effort("high"))
            .await
            .unwrap();

        assert!(config_options_set(&agent).is_empty());
    }

    #[tokio::test]
    async fn apply_effort_if_changed_skips_session_without_a_persisted_value() {
        let _guard = env_lock::lock_env([("GOOSE_THINKING_EFFORT", Some("medium"))]);
        let (provider, agent) = test_provider_with_effort(&["default", "high"], "default").await;

        provider
            .apply_effort_if_changed(&ModelConfig::new(ACP_CURRENT_MODEL))
            .await
            .unwrap();

        assert!(config_options_set(&agent).is_empty());
    }

    fn test_acp_config(
        mode_mapping: HashMap<GooseMode, Vec<String>>,
        session_mode_id: Option<String>,
    ) -> AcpProviderConfig {
        AcpProviderConfig {
            command: PathBuf::new(),
            args: vec![],
            env_remove: vec![],
            work_dir: PathBuf::new(),
            mcp_servers: vec![],
            session_mode_id,
            session_config_options: vec![],
            model_config_option_id: None,
            mode_mapping,
        }
    }

    #[test_case(GooseMode::Auto)]
    #[test_case(GooseMode::Approve)]
    #[test_case(GooseMode::SmartApprove)]
    fn initial_mode_candidates_empty_when_mode_negotiation_disabled(mode: GooseMode) {
        let config = test_acp_config(HashMap::new(), None);
        assert!(initial_mode_candidates(&config, mode).is_empty());
    }

    #[test]
    fn initial_mode_candidates_prefer_mapping_then_fallback() {
        let mapping = HashMap::from([(GooseMode::Auto, vec!["bypassPermissions".to_string()])]);
        let config = test_acp_config(mapping, Some("default".to_string()));

        assert_eq!(
            initial_mode_candidates(&config, GooseMode::Auto),
            vec!["bypassPermissions".to_string()]
        );
        assert_eq!(
            initial_mode_candidates(&config, GooseMode::Approve),
            vec!["default".to_string()]
        );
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
        let (provider, agent) = test_provider(MockAgent::default()).await;

        provider
            .update_mode("session", GooseMode::Approve)
            .await
            .unwrap();

        assert!(agent.received("session/set_mode").is_empty());
        assert!(config_options_set(&agent).is_empty());
        assert_eq!(provider.goose_mode(), GooseMode::Approve);
    }

    #[tokio::test]
    async fn update_mode_with_mapping_sends_set_mode() {
        let (provider, agent) = connect(
            MockAgent::default(),
            GooseMode::Auto,
            test_acp_config(
                HashMap::from([(GooseMode::Approve, vec!["plan".to_string()])]),
                None,
            ),
        )
        .await;

        provider
            .update_mode("session", GooseMode::Approve)
            .await
            .unwrap();

        assert_eq!(
            agent.received("session/set_mode"),
            [serde_json::json!({ "sessionId": SESSION_ID, "modeId": "plan" })]
        );
        assert_eq!(provider.goose_mode(), GooseMode::Approve);
    }

    #[tokio::test]
    async fn update_mode_sends_candidate_offered_by_agent() {
        let (provider, agent) = connect(
            MockAgent {
                modes: Some(mode_state(
                    "read-only",
                    &["read-only", "agent", "agent-full-access"],
                )),
                ..Default::default()
            },
            GooseMode::Approve,
            test_acp_config(
                HashMap::from([(
                    GooseMode::Auto,
                    vec!["full-access".to_string(), "agent-full-access".to_string()],
                )]),
                None,
            ),
        )
        .await;

        provider
            .update_mode("session", GooseMode::Auto)
            .await
            .unwrap();

        assert_eq!(
            agent.received("session/set_mode"),
            [serde_json::json!({ "sessionId": SESSION_ID, "modeId": "agent-full-access" })]
        );
        assert_eq!(provider.goose_mode(), GooseMode::Auto);
    }

    #[tokio::test]
    async fn update_mode_errors_when_no_candidate_offered() {
        let (provider, agent) = connect(
            MockAgent {
                modes: Some(mode_state("agent", &["agent", "agent-full-access"])),
                ..Default::default()
            },
            GooseMode::Auto,
            test_acp_config(
                HashMap::from([(GooseMode::Approve, vec!["read-only".to_string()])]),
                None,
            ),
        )
        .await;

        let result = provider.update_mode("session", GooseMode::Approve).await;

        assert!(result.is_err());
        assert!(agent.received("session/set_mode").is_empty());
        assert_eq!(provider.goose_mode(), GooseMode::Auto);
    }

    fn mode_option(current: &str, available: &[&str]) -> SessionConfigOption {
        SessionConfigOption::select(
            "mode",
            "Mode",
            current.to_string(),
            effort_select_options(available),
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
    async fn a_mode_the_agent_switches_to_decides_how_permissions_are_answered() {
        let (provider, agent) = connect(
            MockAgent {
                modes: Some(mode_state("default", &["default", "yolo"])),
                config_options: vec![mode_option("default", &["default", "yolo"])],
                prompts: vec![
                    vec![Step::Update(SessionUpdate::CurrentModeUpdate(
                        CurrentModeUpdate::new("yolo"),
                    ))],
                    vec![asks_permission("call-1")],
                ],
                ..Default::default()
            },
            GooseMode::Approve,
            test_acp_config(yolo_mode_mapping(), None),
        )
        .await;
        let model = ModelConfig::new("test-model");
        assert_eq!(provider.goose_mode(), GooseMode::Approve);

        run_prompt(
            &provider,
            &model,
            &[Message::user().with_text("stop asking")],
        )
        .await;
        assert_eq!(provider.goose_mode(), GooseMode::Auto);

        let mut asked = provider
            .stream(&model, "", &[Message::user().with_text("clean up")], &[])
            .await
            .unwrap();
        assert!(
            asked.next().await.is_none(),
            "a mode that allows everything shows no card"
        );
        assert_eq!(
            agent.received("session/request_permission"),
            [serde_json::json!({ "outcome": { "outcome": "selected", "optionId": "allow" } })]
        );
    }

    /// The agent reports its mode twice and confirms `session/set_mode` with nothing but
    /// the response, so one of the two would go stale.
    #[tokio::test]
    async fn the_mode_goose_sets_at_open_decides_how_permissions_are_answered() {
        let (provider, agent) = connect(
            MockAgent {
                modes: Some(mode_state("yolo", &["default", "yolo"])),
                config_options: vec![mode_option("yolo", &["default", "yolo"])],
                prompts: vec![vec![asks_permission("call-1")]],
                ..Default::default()
            },
            GooseMode::Approve,
            test_acp_config(yolo_mode_mapping(), None),
        )
        .await;
        assert_eq!(
            agent.received("session/set_mode"),
            [serde_json::json!({ "sessionId": SESSION_ID, "modeId": "default" })]
        );

        let mut asked = provider
            .stream(
                &ModelConfig::new("test-model"),
                "",
                &[Message::user().with_text("clean up")],
                &[],
            )
            .await
            .unwrap();

        let (card, _) = asked.next().await.unwrap().unwrap();
        assert!(matches!(
            card.unwrap().content[..],
            [MessageContent::ActionRequired(_)]
        ));
    }

    #[tokio::test]
    async fn a_mode_reported_only_as_a_config_option_is_set_to_goose_mode_at_open() {
        let (provider, agent) = connect(
            MockAgent {
                config_options: vec![mode_option("yolo", &["default", "yolo"])],
                prompts: vec![vec![asks_permission("call-1")]],
                ..Default::default()
            },
            GooseMode::Approve,
            test_acp_config(yolo_mode_mapping(), None),
        )
        .await;
        assert_eq!(config_options_set(&agent), ["mode=default"]);

        let mut asked = provider
            .stream(
                &ModelConfig::new("test-model"),
                "",
                &[Message::user().with_text("clean up")],
                &[],
            )
            .await
            .unwrap();

        let (card, _) = asked.next().await.unwrap().unwrap();
        assert!(matches!(
            card.unwrap().content[..],
            [MessageContent::ActionRequired(_)]
        ));
    }

    #[tokio::test]
    async fn messages_to_prompt_includes_all_prior_handoff_context() {
        let messages = vec![
            Message::user().with_text("older context that should be retained"),
            Message::assistant().with_text("middle context"),
            Message::assistant().with_text("recent context"),
            Message::user().with_text("current request"),
        ];

        let blocks = prompt_with_handoff(&messages).await;

        assert_eq!(blocks.len(), 2);
        let memo = prompt_text(&blocks[0]);
        assert!(memo.contains("[user]: older context that should be retained"));
        assert!(memo.contains("[assistant]: middle context"));
        assert!(memo.contains("[assistant]: recent context"));
        assert_eq!(prompt_text(&blocks[1]), "current request");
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

    #[test_case(GooseMode::Auto => Some(Permission::AllowOnce) ; "auto allows")]
    #[test_case(GooseMode::Approve => None ; "approve defers")]
    #[test_case(GooseMode::SmartApprove => None ; "smart_approve defers")]
    fn test_permission_from_mode(mode: GooseMode) -> Option<Permission> {
        permission_from_mode(mode)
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
        let (provider, _agent) = test_provider(MockAgent {
            config_options: vec![
                effort_option(&["default", "high"], "default"),
                SessionConfigOption::select(
                    "model",
                    "Model",
                    "default",
                    vec![
                        SessionConfigSelectOption::new("default", "Default (recommended)"),
                        SessionConfigSelectOption::new("sonnet", "Sonnet"),
                        SessionConfigSelectOption::new("haiku", "Haiku"),
                    ],
                )
                .category(SessionConfigOptionCategory::Model),
            ],
            ..Default::default()
        })
        .await;

        assert_eq!(
            provider.fetch_supported_models().await.unwrap(),
            ["default", "sonnet", "haiku"]
        );
    }

    #[tokio::test]
    async fn supported_models_need_a_model_option() {
        let (provider, _agent) = test_provider_with_effort(&["default", "high"], "default").await;

        assert_eq!(
            provider.fetch_supported_models().await,
            Err(ProviderError::RequestFailed(
                "acp-test: agent returned no model config_options".to_string()
            ))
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
