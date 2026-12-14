mod background_view;
mod builder;
mod child_sessions;
mod completion;
pub mod editor;
mod elicitation;
mod history;
mod history_groups;
mod input;
pub mod markdown;
mod output;
mod paste;
mod program_status;
mod router_notices;
mod shutdown;
pub mod streaming_buffer;
mod task_execution_display;
mod thinking;
mod tool_calls;
mod unsolicited;

use crate::session::program_status::{BlockedKind, ProgramStatus};
use crate::session::task_execution_display::{
    format_task_execution_notification, TASK_EXECUTION_NOTIFICATION_TYPE,
};
use goose::conversation::Conversation;
use std::io::Write;
use std::str::FromStr;
use tokio::signal::ctrl_c;
use tokio_util::task::AbortOnDropHandle;

pub use builder::{build_session, ExtensionFailure, SessionBuilderConfig};
use console::Color;

use goose::agents::platform_extensions::developer::shell::{
    parse_shell_output_notification, ShellOutputNotificationParams, ShellOutputStream,
};
use goose::agents::AgentEvent;
use goose::agents::SUBAGENT_TOOL_REQUEST_TYPE;
use goose::permission::Permission;
use goose::providers::base::{Provider, ProviderUsage};
use goose::utils::safe_truncate;

use anyhow::Result;
use completion::GooseCompleter;
use goose::agents::extension::{Envs, ExtensionConfig, PLATFORM_EXTENSIONS};
use goose::agents::{
    context_management_unsupported_message, Agent, SessionConfig, COMPACT_TRIGGERS,
};
use goose::config::extensions::name_to_key;
use goose::config::{Config, GooseMode};
use input::InputResult;
use rmcp::model::ServerNotification;
use rmcp::model::{ElicitationAction, PromptMessage};
use rmcp::model::{ErrorCode, ErrorData};
use strum::VariantNames;

use goose::agents::provider_manager::provider_name_for;
use goose::config::paths::Paths;
use goose::config::providers;
use goose::conversation::message::{
    ActionRequiredData, Message, MessageContent, ToolConfirmationRequest,
};
use goose::providers::inventory::ProviderInventoryService;
use goose::providers::router_acp::{is_kory_router, is_router_acp, RouterStateSource};
use goose::session::SessionManager;
use rustyline::EditMode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio;
use tokio_util::sync::CancellationToken;
use tracing::warn;

const SHELL_STATUS_FALLBACK_WIDTH: usize = 120;
/// How often a message the running turn declined is offered to it again.
const STEER_RETRY: Duration = Duration::from_secs(2);
const CONTEXT_REFRESH: Duration = Duration::from_secs(3);
/// How long a turn that ended waits for a message on its way to it.
const STEER_SETTLE: Duration = Duration::from_secs(5);
/// How long a message may be on its way to the running turn before it counts as declined.
const STEER_TIMEOUT: Duration = Duration::from_secs(30);
const SHELL_STATUS_MAX_LINES: usize = 3;
const SHELL_STATUS_RESERVED_WIDTH: usize = 2;

/// Upper bound on a *derived* extension name. Tools are exposed to the model as
/// `{extension}__{tool}`, and several providers cap tool name length, so a name
/// built out of a whole command line has to be clipped.
const DERIVED_EXTENSION_NAME_MAX_LEN: usize = 32;

pub(crate) fn split_extension_name_prefix(extension_command: &str) -> (Option<String>, &str) {
    let Some((candidate, rest)) = extension_command.split_once(':') else {
        return (None, extension_command);
    };
    let looks_like_name = candidate.chars().count() >= 2
        && candidate
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !looks_like_name || rest.trim().is_empty() || rest.starts_with("//") {
        return (None, extension_command);
    }
    (Some(name_to_key(candidate)), rest)
}

pub(crate) fn derive_extension_name_from_command(cmd: &str, args: &[String]) -> String {
    let basename = std::path::Path::new(cmd)
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or(cmd);
    let joined = std::iter::once(basename)
        .chain(args.iter().map(String::as_str))
        .map(|token| token.trim_start_matches('-'))
        .collect::<Vec<_>>()
        .join("_");

    let mut key = String::with_capacity(joined.len());
    for c in name_to_key(&joined).chars() {
        if c == '_' && key.ends_with('_') {
            continue;
        }
        key.push(c);
    }
    let key = key.trim_matches('_');

    if key.chars().count() <= DERIVED_EXTENSION_NAME_MAX_LEN {
        return key.to_string();
    }
    let tail: String = key
        .chars()
        .skip(key.chars().count() - DERIVED_EXTENSION_NAME_MAX_LEN)
        .collect();
    // Drop the leading fragment of whatever token the clip landed inside.
    match tail.split_once('_') {
        Some((_, rest)) if !rest.is_empty() => rest.to_string(),
        _ => tail,
    }
}

#[derive(Serialize, Deserialize, Debug)]
struct JsonOutput {
    messages: Vec<Message>,
    metadata: JsonMetadata,
}

#[derive(Serialize, Deserialize, Debug)]
struct JsonMetadata {
    total_tokens: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_tokens: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_tokens: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_read_input_tokens: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_write_input_tokens: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_usd: Option<f64>,
    status: String,
}

#[derive(Serialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StreamEvent {
    Message {
        message: Message,
    },
    Notification {
        extension_id: String,
        #[serde(flatten)]
        data: NotificationData,
    },
    Error {
        error: String,
    },
    Complete {
        total_tokens: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        input_tokens: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output_tokens: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_read_input_tokens: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_write_input_tokens: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
    },
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "snake_case")]
enum NotificationData {
    Log {
        message: String,
    },
    Progress {
        progress: f64,
        total: Option<f64>,
        message: Option<String>,
    },
}

struct HistoryManager {
    history_file: PathBuf,
    old_history_file: PathBuf,
}

impl HistoryManager {
    fn new() -> Self {
        Self {
            history_file: Paths::state_dir().join("history.txt"),
            old_history_file: Paths::config_dir().join("history.txt"),
        }
    }

    fn load(
        &self,
        editor: &mut rustyline::Editor<GooseCompleter, rustyline::history::DefaultHistory>,
    ) {
        if let Some(parent) = self.history_file.parent() {
            if !parent.exists() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    eprintln!("Warning: Failed to create history directory: {}", e);
                }
            }
        }

        let history_files = [&self.history_file, &self.old_history_file];
        if let Some(file) = history_files.iter().find(|f| f.exists()) {
            if let Err(err) = editor.load_history(file) {
                eprintln!("Warning: Failed to load command history: {}", err);
            }
        }
    }

    fn save(
        &self,
        editor: &mut rustyline::Editor<GooseCompleter, rustyline::history::DefaultHistory>,
    ) {
        if let Err(err) = editor.save_history(&self.history_file) {
            eprintln!("Warning: Failed to save command history: {}", err);
        } else if self.old_history_file.exists() {
            if let Err(err) = std::fs::remove_file(&self.old_history_file) {
                eprintln!("Warning: Failed to remove old history file: {}", err);
            }
        }
    }
}

/// How long background extension loading may run before the session says so. It usually ends
/// well inside this.
const EXTENSION_BANNER_GRACE: Duration = Duration::from_secs(2);

/// Says "extensions ready" as soon as loading ends, without waiting for the next prompt, and
/// only when the session said it was loading.
#[derive(Default)]
struct ExtensionProgress {
    announced: std::sync::atomic::AtomicBool,
    finished: std::sync::atomic::AtomicBool,
    ready_shown: std::sync::atomic::AtomicBool,
}

impl ExtensionProgress {
    fn announced(&self) {
        self.announced
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.show_ready();
    }

    fn finished(&self) {
        self.finished
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.show_ready();
    }

    fn show_ready(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.announced.load(SeqCst)
            && self.finished.load(SeqCst)
            && !self.ready_shown.swap(true, SeqCst)
        {
            output::show_extensions_ready();
        }
    }
}

pub struct CliSession {
    agent: Arc<Agent>,
    messages: history::History,
    session_id: String,
    completion_cache: Arc<std::sync::RwLock<CompletionCache>>,
    debug: bool,
    scheduled_job_id: Option<String>,
    max_turns: Option<u32>,
    edit_mode: Option<EditMode>,
    output_format: String,
    stats: bool,
    /// Background extension loader; drained exclusively by
    /// [`CliSession::ensure_extensions_loaded`], the session's single loading
    /// gate.
    extension_loading: Option<AbortOnDropHandle<Result<Vec<ExtensionFailure>>>>,
    extension_progress: Arc<ExtensionProgress>,
    /// Records (and at the prompt, shows) what the agent says while no turn of ours runs.
    unsolicited: Option<unsolicited::UnsolicitedRelay>,
    /// The persistent child list under the prompt, and the router session it follows.
    dock: Option<(Option<String>, child_sessions::dock::Dock)>,
    /// A `/shutdown` router-acp accepted: draining, or done.
    /// (Behind a lock so a running turn, which holds the agent's stream, can start one.)
    shutdown: std::sync::Mutex<Option<shutdown::Run>>,
    planner_auto: bool,
    /// Reads keys from one prompt or turn to the next, so typing shows at once between them
    /// too. Off whenever something else reads the terminal.
    typing: Option<child_sessions::KeyReader>,
    /// Where router-acp keeps its state, once found.
    router_state: std::sync::OnceLock<RouterStateSource>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintStatus {
    Default,
    Interrupted,
    MaybeExit,
}

// Cache structure for completion data
pub struct CompletionCache {
    pub prompts: HashMap<String, Vec<String>>,
    pub prompt_info: HashMap<String, output::PromptInfo>,
    pub provider_names: Vec<String>,
    pub provider_models: HashMap<String, Vec<String>>,
    pub current_session_provider: String,
    pub last_updated: Instant,
    pub hint_status: HintStatus,
    pub planner_quit: Option<shutdown::QuitGuard>,
}

impl CompletionCache {
    fn new() -> Self {
        Self {
            prompts: HashMap::new(),
            prompt_info: HashMap::new(),
            provider_names: Vec::new(),
            provider_models: HashMap::new(),
            current_session_provider: String::new(),
            last_updated: Instant::now(),
            hint_status: HintStatus::Default,
            planner_quit: None,
        }
    }
}

impl CliSession {
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        agent: Arc<Agent>,
        session_id: String,
        debug: bool,
        scheduled_job_id: Option<String>,
        max_turns: Option<u32>,
        edit_mode: Option<EditMode>,
        output_format: String,
        stats: bool,
        interactive: bool,
        extension_loading: Option<AbortOnDropHandle<Result<Vec<ExtensionFailure>>>>,
    ) -> Self {
        // A router session's conversation is the router's and grows without end.
        let session_manager = &agent.config.session_manager;
        let routed = interactive
            && output_format == "text"
            && session_manager
                .get_session_settings(&session_id)
                .await
                .is_ok_and(|session| provider_name_for(&session).is_ok_and(|p| is_router_acp(&p)));
        let messages = history::History::load(session_manager, &session_id, routed)
            .await
            .unwrap();
        let completion_cache = Arc::new(std::sync::RwLock::new(CompletionCache::new()));
        let extension_progress = Arc::new(ExtensionProgress::default());
        let extension_loading = extension_loading.map(|handle| {
            let agent = agent.clone();
            let session_id = session_id.clone();
            let completion_cache = completion_cache.clone();
            let progress = extension_progress.clone();
            AbortOnDropHandle::new(tokio::spawn(async move {
                let loaded = async {
                    let failures = handle.await.map_err(|error| {
                        anyhow::anyhow!("Extension loading task failed: {}", error)
                    })??;
                    if interactive {
                        Self::refresh_completion_cache(&agent, &session_id, &completion_cache)
                            .await?;
                    }
                    Ok(failures)
                }
                .await;
                progress.finished();
                loaded
            }))
        });

        CliSession {
            agent,
            messages,
            session_id,
            completion_cache,
            debug,
            scheduled_job_id,
            max_turns,
            edit_mode,
            output_format,
            stats,
            extension_loading,
            extension_progress,
            unsolicited: None,
            dock: None,
            shutdown: std::sync::Mutex::new(None),
            planner_auto: false,
            typing: None,
            router_state: std::sync::OnceLock::new(),
        }
    }

    pub fn session_id(&self) -> &String {
        &self.session_id
    }

    /// Parse a stdio extension command string into an ExtensionConfig
    /// Format: "[name:]ENV1=val1 ENV2=val2 command args..."
    ///
    /// Without the optional `name:` prefix the extension is named after the
    /// basename of the command, which is the launcher rather than the server
    /// whenever one is used (`npx`, `python -m ...`, `uvx`, ...).
    pub fn parse_stdio_extension(extension_command: &str) -> Result<ExtensionConfig> {
        let (explicit_name, command) = split_extension_name_prefix(extension_command);
        let mut parts = goose::utils::split_command_args(command)?;
        let mut envs = HashMap::new();

        while let Some(part) = parts.first() {
            if !part.contains('=') {
                break;
            }
            let env_part = parts.remove(0);
            let (key, value) = env_part.split_once('=').unwrap();
            envs.insert(key.to_string(), value.to_string());
        }

        if parts.is_empty() {
            return Err(anyhow::anyhow!("No command provided in extension string"));
        }

        let cmd = parts.remove(0);
        let name = explicit_name.unwrap_or_else(|| {
            std::path::Path::new(&cmd)
                .file_name()
                .and_then(|f| f.to_str())
                .unwrap_or("unnamed")
                .to_string()
        });

        Ok(ExtensionConfig::Stdio {
            name,
            cmd,
            args: parts,
            envs: Envs::new(envs),
            env_keys: Vec::new(),
            description: goose::config::DEFAULT_EXTENSION_DESCRIPTION.to_string(),
            timeout: Some(goose::config::DEFAULT_EXTENSION_TIMEOUT),
            cwd: None,
            bundled: None,
            available_tools: Vec::new(),
        })
    }

    pub fn parse_streamable_http_extension(extension_url: &str, timeout: u64) -> ExtensionConfig {
        let name = url::Url::parse(extension_url)
            .ok()
            .map(|u| {
                let mut s = String::new();
                if let Some(host) = u.host_str() {
                    s.push_str(host);
                }
                if let Some(port) = u.port() {
                    s.push('_');
                    s.push_str(&port.to_string());
                }
                let path = u.path().trim_matches('/');
                if !path.is_empty() {
                    s.push('_');
                    s.push_str(path);
                }
                name_to_key(&s)
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unnamed".to_string());

        ExtensionConfig::StreamableHttp {
            name,
            uri: extension_url.to_string(),
            envs: Envs::new(HashMap::new()),
            env_keys: Vec::new(),
            headers: HashMap::new(),
            description: goose::config::DEFAULT_EXTENSION_DESCRIPTION.to_string(),
            timeout: Some(timeout),
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: None,
            available_tools: Vec::new(),
        }
    }

    /// Parse builtin extension names (comma-separated) into ExtensionConfigs
    pub fn parse_builtin_extensions(builtin_name: &str) -> Vec<ExtensionConfig> {
        builtin_name
            .split(',')
            .map(|name| {
                let extension_name = name.trim();
                if PLATFORM_EXTENSIONS.contains_key(extension_name) {
                    ExtensionConfig::Platform {
                        name: extension_name.to_string(),
                        description: extension_name.to_string(),
                        display_name: None,
                        bundled: None,
                        available_tools: Vec::new(),
                    }
                } else {
                    ExtensionConfig::Builtin {
                        name: extension_name.to_string(),
                        display_name: None,
                        timeout: None,
                        bundled: None,
                        description: extension_name.to_string(),
                        available_tools: Vec::new(),
                    }
                }
            })
            .collect()
    }

    async fn add_and_persist_extensions(&mut self, configs: Vec<ExtensionConfig>) -> Result<()> {
        // Extension-set mutations must not race the background loader.
        self.ensure_extensions_loaded(true).await?;
        for config in configs {
            self.agent
                .add_extension(config, &self.session_id)
                .await
                .map_err(|e| anyhow::anyhow!("Failed to start extension: {}", e))?;
        }

        self.invalidate_completion_cache().await;

        Ok(())
    }

    pub async fn add_extension(&mut self, extension_command: String) -> Result<()> {
        let config = Self::parse_stdio_extension(&extension_command)?;
        self.add_and_persist_extensions(vec![config]).await
    }

    pub async fn add_streamable_http_extension(&mut self, extension_url: String) -> Result<()> {
        let config = Self::parse_streamable_http_extension(
            &extension_url,
            goose::config::DEFAULT_EXTENSION_TIMEOUT,
        );
        self.add_and_persist_extensions(vec![config]).await
    }

    pub async fn add_builtin(&mut self, builtin_name: String) -> Result<()> {
        let configs = Self::parse_builtin_extensions(&builtin_name);
        self.add_and_persist_extensions(configs).await
    }

    pub async fn list_prompts(
        &mut self,
        extension: Option<String>,
    ) -> Result<HashMap<String, Vec<String>>> {
        self.ensure_extensions_loaded(true).await?;
        let prompts = self.agent.list_extension_prompts(&self.session_id).await?;

        // Early validation if filtering by extension
        if let Some(filter) = &extension {
            if !prompts.contains_key(filter) {
                return Err(anyhow::anyhow!("Extension '{}' not found", filter));
            }
        }

        // Convert prompts into filtered map of extension names to prompt names
        Ok(prompts
            .into_iter()
            .filter(|(ext, _)| extension.as_ref().is_none_or(|f| f == ext))
            .map(|(extension, prompt_list)| {
                let names = prompt_list.into_iter().map(|p| p.name).collect();
                (extension, names)
            })
            .collect())
    }

    pub async fn get_prompt_info(&mut self, name: &str) -> Result<Option<output::PromptInfo>> {
        self.ensure_extensions_loaded(true).await?;
        let prompts = self.agent.list_extension_prompts(&self.session_id).await?;

        // Find which extension has this prompt
        for (extension, prompt_list) in prompts {
            if let Some(prompt) = prompt_list.iter().find(|p| p.name == name) {
                return Ok(Some(output::PromptInfo {
                    name: prompt.name.clone(),
                    description: prompt.description.clone(),
                    arguments: prompt.arguments.clone(),
                    extension: Some(extension),
                }));
            }
        }

        Ok(None)
    }

    pub async fn get_prompt(&mut self, name: &str, arguments: Value) -> Result<Vec<PromptMessage>> {
        self.ensure_extensions_loaded(true).await?;
        Ok(self
            .agent
            .get_prompt(&self.session_id, name, arguments)
            .await?
            .messages)
    }

    /// Process a single message and get the response
    pub(crate) async fn process_message(
        &mut self,
        message: Message,
        cancel_token: CancellationToken,
        interactive: bool,
    ) -> Result<()> {
        self.ensure_extensions_loaded(interactive).await?;
        let cancel_token = cancel_token.clone();
        self.sync_unsolicited(None).await;
        self.settle_unsolicited().await;
        self.push_message(message);
        self.process_agent_response(interactive, cancel_token)
            .await?;
        Ok(())
    }

    /// Start an interactive session, optionally with an initial message
    pub async fn interactive(&mut self, prompt: Option<String>) -> Result<()> {
        let banners = self.agent.emit_session_start(&self.session_id).await?;
        if !banners.is_empty() {
            output::display_banner(&banners);
        }
        program_status::enable(self.output_format == "text");

        let result = self.run_interactive(prompt).await;
        self.typing = None;

        self.agent
            .emit_hook(goose::hooks::HookEvent::SessionEnd, &self.session_id)
            .await;

        if result.is_ok() {
            program_status::report(ProgramStatus::Clear, None);
            println!(
                "\n  {} {}",
                console::style("●").red(),
                console::style(format!("session closed · {}", self.session_id)).dim()
            );
        } else {
            program_status::report(ProgramStatus::Error, None);
        }
        program_status::disable();

        result
    }

    async fn run_interactive(&mut self, prompt: Option<String>) -> Result<()> {
        self.enforce_planner_mode().await?;
        if let Some(prompt) = prompt {
            let msg = Message::user().with_text(&prompt);
            self.process_message(msg, CancellationToken::default(), true)
                .await?;
        } else if !self.extensions_loaded_within(EXTENSION_BANNER_GRACE).await {
            output::show_loading_extensions_background();
            self.extension_progress.announced();
        }

        // The completion cache starts empty: populating it here would issue
        // prompts/list to every connected extension, so a slow responder could
        // block the prompt right after we announced loading continues in the
        // background. The loader refreshes the shared cache when it finishes.
        let mut editor = self.create_editor()?;
        let history_manager = HistoryManager::new();
        history_manager.load(&mut editor);

        // The status line prints once per prompt; coming back from the dock or the tool-call
        // list returns to the same prompt, so it is not printed again.
        let mut show_status = true;
        loop {
            if self
                .extension_loading
                .as_ref()
                .is_some_and(|h| h.is_finished())
            {
                self.ensure_extensions_loaded(true).await?;
            }

            self.sync_unsolicited(Some(&mut editor)).await;
            if show_status {
                self.display_context_usage().await?;
            }
            show_status = true;
            // A `/shutdown` still draining holds the prompt back until it ends.
            if self.shutdown_gate() == shutdown::Gate::Draining {
                self.typing = None;
                if let Some(dock) = self.dock() {
                    dock.end_turn();
                }
                if self.wait_for_shutdown().await {
                    break;
                }
                continue;
            }
            let queued = self.dock().and_then(|dock| {
                dock.end_turn();
                dock.take_queued()
            });

            // Messages typed during the last turn go out as soon as it ends.
            if let Some(queued) = queued {
                output::print_submitted(&queued);
                self.handle_input(InputResult::Message(queued), &history_manager, &mut editor)
                    .await?;
                continue;
            }

            output::run_status_hook("waiting");
            program_status::report_idle();
            if self.messages.is_planner() && self.router_session_id().await.is_some() {
                self.completion_cache
                    .write()
                    .unwrap()
                    .planner_quit
                    .get_or_insert_with(Default::default);
            }
            tool_calls::set_available(tool_calls::has_tool_calls(self.messages.messages()));
            let input = input::get_input(
                &mut editor,
                &self.messages,
                self.unsolicited.as_ref(),
                self.dock.as_ref().map(|(_, dock)| dock),
                &mut self.typing,
            )
            .await?;
            // A command may ask something itself.
            if !matches!(input, InputResult::Message(_)) {
                self.typing = None;
            }
            if matches!(input, InputResult::Interrupt) {
                let step = self
                    .completion_cache
                    .write()
                    .unwrap()
                    .planner_quit
                    .as_mut()
                    .map(shutdown::QuitGuard::press);
                if step == Some(shutdown::QuitStep::Confirm) {
                    output::print_status_line(shutdown::QUIT_CONFIRM);
                    show_status = false;
                    continue;
                }
                self.warn_planner_exit().await;
                break;
            }
            if matches!(input, InputResult::Exit) {
                self.warn_planner_exit().await;
                break;
            }
            // New instructions break the consecutive Ctrl-C sequence.
            if matches!(input, InputResult::Message(_)) {
                if let Some(guard) = self.completion_cache.write().unwrap().planner_quit.as_mut() {
                    *guard = Default::default();
                }
            }
            if matches!(
                input,
                InputResult::DockFocus | InputResult::ToolFocus | InputResult::Activate
            ) {
                // The line editor accepted the empty line to hand over the keys; take that
                // line back so the prompt returns where it was. The pane's input box left none.
                if self.dock().is_none() {
                    erase_accepted_prompt_line();
                }
                show_status = false;
            }
            self.handle_input(input, &history_manager, &mut editor)
                .await?;
        }

        Ok(())
    }

    fn create_editor(
        &self,
    ) -> Result<rustyline::Editor<GooseCompleter, rustyline::history::DefaultHistory>> {
        let builder =
            rustyline::Config::builder().completion_type(rustyline::CompletionType::Circular);
        let builder = match self.edit_mode {
            Some(mode) => builder.edit_mode(mode),
            None => builder.edit_mode(EditMode::Emacs),
        };
        let config = builder.build();
        let mut editor =
            rustyline::Editor::<GooseCompleter, rustyline::history::DefaultHistory>::with_config(
                config,
            )?;
        let completer = GooseCompleter::new(self.completion_cache.clone());
        editor.set_helper(Some(completer));
        Ok(editor)
    }

    async fn handle_input(
        &mut self,
        input: InputResult,
        history: &HistoryManager,
        editor: &mut rustyline::Editor<GooseCompleter, rustyline::history::DefaultHistory>,
    ) -> Result<()> {
        // The REPL's loading gate: every command, including future ones, waits
        // here until background extension loading has finished.
        self.ensure_extensions_loaded(true).await?;
        match input {
            InputResult::Message(_) if self.shutdown_gate() != shutdown::Gate::Open => {
                if let Some(notice) = self.shutdown_gate().notice() {
                    output::print_status_line(notice);
                }
            }
            InputResult::Message(content) => {
                // Enter queues from here on.
                if let Some(dock) = self.dock() {
                    dock.begin_turn();
                }
                self.handle_message_input(&content, history, editor).await?;
            }
            InputResult::Shutdown => self.start_shutdown().await,
            InputResult::Exit | InputResult::Interrupt => {
                unreachable!("Exit is handled in the main loop")
            }
            InputResult::AddExtension(cmd) => {
                history.save(editor);
                match self.add_extension(cmd.clone()).await {
                    Ok(_) => output::render_extension_success(&cmd),
                    Err(e) => output::render_extension_error(&cmd, &e.to_string()),
                }
            }
            InputResult::AddBuiltin(names) => {
                history.save(editor);
                match self.add_builtin(names.clone()).await {
                    Ok(_) => output::render_builtin_success(&names),
                    Err(e) => output::render_builtin_error(&names, &e.to_string()),
                }
            }
            InputResult::ToggleTheme => {
                history.save(editor);
                self.handle_toggle_theme();
            }
            InputResult::ToggleFullToolOutput => {
                history.save(editor);
                self.handle_toggle_full_tool_output();
            }
            InputResult::SelectTheme(theme_name) => {
                history.save(editor);
                self.handle_select_theme(&theme_name);
            }
            InputResult::ToggleMarkdown => {
                history.save(editor);
                self.handle_set_markdown(output::toggle_markdown_mode());
            }
            InputResult::SetMarkdown(enabled) => {
                history.save(editor);
                output::set_markdown_mode(enabled);
                self.handle_set_markdown(enabled);
            }
            InputResult::Retry => {}
            InputResult::ListPrompts(extension) => {
                history.save(editor);
                match self.list_prompts(extension).await {
                    Ok(prompts) => output::render_prompts(&prompts),
                    Err(e) => output::render_error(&e.to_string()),
                }
            }
            InputResult::GooseMode(mode) => {
                history.save(editor);
                self.handle_goose_mode(&mode).await?;
            }
            InputResult::Model(options) => {
                history.save(editor);
                let provider_name = self
                    .agent
                    .provider(&self.session_id)
                    .await
                    .map(|p| p.get_name().to_string())
                    .unwrap_or_default();
                if options.provider.is_none() && is_kory_router(&provider_name) {
                    let cmd = match options
                        .model
                        .as_deref()
                        .map(str::trim)
                        .filter(|m| !m.is_empty())
                    {
                        Some(model) => format!("/model {model}"),
                        None => "/model".to_string(),
                    };
                    self.handle_message_input(&cmd, history, editor).await?;
                } else {
                    self.handle_model(options).await?;
                }
            }
            InputResult::Clear => {
                history.save(editor);
                self.handle_clear().await?;
            }
            InputResult::New => {
                history.save(editor);
                self.handle_new().await?;
            }
            InputResult::PromptCommand(opts) => {
                history.save(editor);
                self.handle_prompt_command(opts).await?;
            }
            InputResult::Compact => {
                history.save(editor);
                let provider_name = self
                    .agent
                    .provider(&self.session_id)
                    .await
                    .map(|p| p.get_name().to_string())
                    .unwrap_or_default();
                if is_kory_router(&provider_name) {
                    if let Some(dock) = self.dock() {
                        dock.begin_turn();
                    }
                    self.handle_message_input("/compact", history, editor)
                        .await?;
                    if let Some(dock) = self.dock() {
                        dock.update_context(self.agent.clone(), self.session_id.clone());
                    }
                } else {
                    self.handle_compact().await?;
                }
            }
            InputResult::Children => {
                history.save(editor);
                self.child_navigator(true).await.browse().await;
            }
            InputResult::DockFocus => self.focus_dock().await,
            InputResult::ToolFocus => self.browse_tool_calls().await,
            InputResult::Activate => self.open_clicked().await,
            InputResult::Edit(prefill) => {
                history.save(editor);
                match crate::session::editor::resolve_editor_command() {
                    Some(editor_cmd) => {
                        let conversation = input::conversation_strings(&self.messages);
                        let messages: Vec<&str> = conversation.iter().map(|s| s.as_str()).collect();
                        match crate::session::editor::get_editor_input(
                            &editor_cmd,
                            &messages,
                            prefill.as_deref(),
                        ) {
                            Ok((message, true)) => {
                                editor.add_history_entry(message.as_str())?;
                                history.save(editor);
                                self.handle_message_input(&message, history, editor).await?;
                            }
                            Ok((_, false)) => {}
                            Err(e) => {
                                output::render_error(&format!("Failed to open editor: {}", e));
                            }
                        }
                    }
                    None => {
                        output::render_error(
                            "No editor found. Set $VISUAL or $EDITOR in your shell (e.g. export EDITOR=\"vim\").",
                        );
                    }
                }
            }
            InputResult::LoadSkills(names) => {
                history.save(editor);
                self.handle_load_skills(&names).await?;
            }
            InputResult::ListSkills => {
                history.save(editor);
                self.handle_list_skills().await?;
            }
            InputResult::Review(argument) => {
                history.save(editor);
                handle_source_review(&argument).await;
            }
        }
        Ok(())
    }

    async fn handle_message_input(
        &mut self,
        content: &str,
        history: &HistoryManager,
        editor: &mut rustyline::Editor<GooseCompleter, rustyline::history::DefaultHistory>,
    ) -> Result<()> {
        history.save(editor);
        let provider = self.agent.provider(&self.session_id).await?;
        let ctx_before = provider.context_tokens();
        let router_sid_before = self.router_session_id().await;
        let router_before = router_sid_before
            .as_deref()
            .and_then(read_router_session_tokens);
        self.sync_unsolicited(Some(editor)).await;
        self.settle_unsolicited().await;
        self.push_message(Message::user().with_text(content));
        let msg_count_before = self.messages.len();

        output::run_status_hook("thinking");
        output::show_thinking();
        let start_time = Instant::now();
        let usage_tokens = self
            .process_agent_response(true, CancellationToken::default())
            .await?;
        output::hide_thinking();

        let turn_tokens = if usage_tokens > 0 {
            usage_tokens
        } else {
            let router_sid_after = self.router_session_id().await.or(router_sid_before);
            let router_after = router_sid_after
                .as_deref()
                .and_then(read_router_session_tokens);
            let router_delta = match (router_before, router_after) {
                (Some((b, _)), Some((a, _))) => a.saturating_sub(b) as usize,
                (None, Some((a, _))) => a as usize,
                _ => 0,
            };
            let ctx_delta = provider
                .context_tokens()
                .unwrap_or(0)
                .saturating_sub(ctx_before.unwrap_or(0));
            if router_delta > 0 {
                router_delta
            } else if ctx_delta > 0 {
                ctx_delta
            } else if !is_local_router_slash_command(content)
                && self.messages.len() > msg_count_before
            {
                estimate_turn_message_tokens(content, &self.messages.messages()[msg_count_before..])
            } else {
                0
            }
        };

        let elapsed = start_time.elapsed();
        let elapsed_str = format_elapsed_time(elapsed);
        output::print_turn_stopwatch(&elapsed_str, turn_tokens);
        Ok(())
    }

    fn handle_toggle_theme(&self) {
        let current = output::get_theme();
        let new_theme = match current {
            output::Theme::Ansi => {
                println!("Switching to Light theme");
                output::Theme::Light
            }
            output::Theme::Light => {
                println!("Switching to Dark theme");
                output::Theme::Dark
            }
            output::Theme::Dark => {
                println!("Switching to Ansi theme");
                output::Theme::Ansi
            }
        };
        output::set_theme(new_theme);
    }

    fn handle_select_theme(&self, theme_name: &str) {
        let new_theme = match theme_name {
            "light" => {
                println!("Switching to Light theme");
                output::Theme::Light
            }
            "dark" => {
                println!("Switching to Dark theme");
                output::Theme::Dark
            }
            "ansi" => {
                println!("Switching to Ansi theme");
                output::Theme::Ansi
            }
            _ => output::Theme::Dark,
        };
        output::set_theme(new_theme);
    }

    fn handle_set_markdown(&self, enabled: bool) {
        if enabled {
            println!("{}", console::style("✓ Markdown rendering enabled").green());
        } else {
            println!(
                "{}",
                console::style("✓ Markdown rendering disabled (showing raw markdown)").dim()
            );
        }
    }

    fn handle_toggle_full_tool_output(&self) {
        let enabled = output::toggle_full_tool_output();
        if enabled {
            println!(
                "{}",
                console::style(
                    "✓ Full tool output enabled - tool parameters will no longer be truncated"
                )
                .green()
            );
        } else {
            println!(
                "{}",
                console::style(
                    "✓ Full tool output disabled - tool parameters will be truncated to fit terminal width"
                )
                .dim()
            );
        }
    }

    async fn handle_goose_mode(&self, mode: &str) -> Result<()> {
        let config = Config::global();
        let mode = match GooseMode::from_str(&mode.to_lowercase()) {
            Ok(mode) => mode,
            Err(_) => {
                output::render_error(&format!(
                    "Invalid mode '{mode}'. Mode must be one of: {}",
                    GooseMode::VARIANTS.join(", ")
                ));
                return Ok(());
            }
        };
        if self.planner_auto && mode != GooseMode::Auto {
            output::goose_mode_message("Planner sessions stay in Auto mode for their lifetime.");
            return Ok(());
        }
        self.agent.update_goose_mode(mode, &self.session_id).await?;
        config.set_goose_mode(mode)?;
        output::goose_mode_message(&format!("Kory mode set to '{mode}'"));
        Ok(())
    }

    async fn handle_model(&mut self, options: input::ModelCommandOptions) -> Result<()> {
        let provider = self.agent.provider(&self.session_id).await?;
        let current_provider_name = provider.get_name().to_string();
        let current_model_config = self
            .agent
            .model_config_for_session(&self.session_id)
            .await?;
        let current_model_name = current_model_config.model_name.clone();

        if options.provider.is_none() && options.model.is_none() {
            output::goose_mode_message(&format!(
                "Current session model: '{}' (provider '{}')\n\
                 Tip: use '/model <name>' to switch model, or '/model --provider <name> [model]' to switch provider.",
                current_model_name, current_provider_name
            ));
            return Ok(());
        }

        let requested_provider = options
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let target_provider_name = requested_provider.unwrap_or(&current_provider_name);

        if options.provider.is_some() && requested_provider.is_none() {
            output::render_error("Provider name is required after '--provider'.");
            return Ok(());
        }

        let target_entry = match goose::providers::get_from_registry(target_provider_name).await {
            Ok(entry) => entry,
            Err(_) => {
                output::render_error(&format!(
                    "Unknown provider '{}'. Use tab-completion to see available providers.",
                    target_provider_name
                ));
                return Ok(());
            }
        };

        if target_provider_name.ends_with("-acp") {
            output::render_error(
                "Session model switching is not supported for ACP providers in the CLI.",
            );
            return Ok(());
        }

        if provider.manages_own_context() {
            output::render_error(&format!(
                "Session model or provider switching is not supported for provider '{}' because it manages its own conversation context.",
                current_provider_name
            ));
            return Ok(());
        }

        if options
            .model
            .as_deref()
            .is_some_and(|model| model.split_whitespace().count() > 1)
        {
            output::render_error("Unexpected arguments after model name.");
            return Ok(());
        }

        let target_model_name = match options.model.as_deref().map(str::trim) {
            Some(m) if !m.is_empty() => m.to_string(),
            _ => {
                if target_provider_name == current_provider_name {
                    current_model_name.clone()
                } else {
                    let known: Vec<&str> = target_entry
                        .metadata()
                        .known_models
                        .iter()
                        .map(|m| m.name.as_str())
                        .collect();
                    if known.contains(&current_model_name.as_str()) {
                        current_model_name.clone()
                    } else {
                        target_entry.metadata().default_model.clone()
                    }
                }
            }
        };

        let new_model_config = build_switched_model_config(
            target_provider_name,
            &target_model_name,
            &current_model_config,
        )?;

        let configured_effort = Config::global().get_goose_thinking_effort();
        let new_effort = new_model_config.thinking_effort().or(configured_effort);
        let current_effort = current_model_config.thinking_effort().or(configured_effort);
        let provider_unchanged = target_provider_name == current_provider_name;
        if provider_unchanged
            && new_model_config.model_name == current_model_config.model_name
            && new_effort == current_effort
        {
            output::goose_mode_message(&format!(
                "Session already using model '{}' for provider '{}'",
                current_model_name, current_provider_name
            ));
            return Ok(());
        }

        let current_context_limit = goose::context_limit::get_context_limit(
            provider.as_ref(),
            &current_model_config.model_name,
        )
        .await?;

        let new_provider = match session_provider(
            &self.agent,
            &self.session_id,
            target_provider_name,
            &new_model_config,
        )
        .await
        {
            Ok(p) => p,
            Err(e) => {
                output::render_error(&format!(
                    "Cannot switch to provider '{}': {}\n\
                         Set credentials via `kory configure` or the appropriate environment variable.\n\
                         Session continues with current provider '{}'.",
                    target_provider_name, e, current_provider_name
                ));
                return Ok(());
            }
        };

        if new_provider.manages_own_context() {
            output::render_error(&format!(
                "Session provider switching is not supported for '{}' because it manages its own conversation context.",
                target_provider_name
            ));
            return Ok(());
        }

        let new_context_limit = goose::context_limit::get_context_limit(
            new_provider.as_ref(),
            &new_model_config.model_name,
        )
        .await?;
        if new_context_limit < current_context_limit {
            eprintln!(
                "{}",
                console::style(format!(
                    "Warning: '{}' has a smaller context window ({} tokens) than the current session ({} tokens). You may need to use /compact.",
                    target_model_name, new_context_limit, current_context_limit
                ))
                .yellow()
            );
        }

        self.agent
            .switch_provider(&self.session_id, target_provider_name, new_model_config)
            .await?;

        self.update_completion_cache().await?;

        if provider_unchanged {
            output::goose_mode_message(&format!(
                "Session model switched from '{}' to '{}' for provider '{}'",
                current_model_name, target_model_name, current_provider_name
            ));
        } else {
            output::goose_mode_message(&format!(
                "Session switched from provider '{}' / model '{}' to provider '{}' / model '{}'",
                current_provider_name, current_model_name, target_provider_name, target_model_name
            ));
        }
        Ok(())
    }

    async fn handle_clear(&mut self) -> Result<()> {
        let provider = self.agent.provider(&self.session_id).await?;
        if provider.manages_own_context() {
            if let Err(e) = provider.start_new_session().await {
                output::render_error(&format!("Failed to clear session: {}", e));
                return Ok(());
            }

            let new_session_id = match self.prepare_successor_session().await {
                Ok(id) => id,
                Err(e) => {
                    output::render_error(&format!("Failed to clear session: {}", e));
                    return Ok(());
                }
            };

            let old_session_id = self.session_id.clone();
            let has_extensions = !self
                .agent
                .get_extension_configs(&old_session_id)
                .await?
                .is_empty();

            self.agent
                .emit_hook(goose::hooks::HookEvent::SessionEnd, &old_session_id)
                .await;
            self.agent.discard_pending_steers(&old_session_id).await;
            self.agent.extension_manager.release(&old_session_id).await;
            self.agent
                .config
                .providers
                .set_provider(&new_session_id, provider.clone())
                .await;
            self.agent.config.providers.release(&old_session_id);

            self.session_id = new_session_id;
            self.messages.clear();
            self.unsolicited = None;
            self.typing = None;
            self.dock = None;
            self.planner_auto = false;
            *self.shutdown.lock().unwrap() = None;
            if let Some(guard) = self.completion_cache.write().unwrap().planner_quit.as_mut() {
                *guard = Default::default();
            }
            tool_calls::set_available(false);

            if has_extensions {
                for result in self
                    .agent
                    .extension_manager
                    .current_lease(&self.session_id)
                    .await?
                    .start()
                    .await
                {
                    if let Some(error) = result.error {
                        output::render_extension_error(&result.name, &error);
                    }
                }
                let _ = self.update_completion_cache().await;
            }
        } else {
            if let Err(e) = self
                .agent
                .config
                .session_manager
                .replace_conversation(&self.session_id, &Conversation::default())
                .await
            {
                output::render_error(&format!("Failed to clear session: {}", e));
                return Ok(());
            }

            if let Err(e) = self
                .agent
                .config
                .session_manager
                .update(&self.session_id)
                .usage(goose_providers::conversation::token_usage::Usage::new(
                    Some(0),
                    Some(0),
                    Some(0),
                ))
                .apply()
                .await
            {
                output::render_error(&format!("Failed to reset token counts: {}", e));
                return Ok(());
            }

            self.messages.clear();
            tool_calls::set_available(false);
        }

        let model_name = self
            .agent
            .model_config_for_session(&self.session_id)
            .await
            .map(|m| m.model_name)
            .unwrap_or_default();
        output::clear_screen();
        output::display_session_info(
            false,
            provider.get_name(),
            &model_name,
            &Some(self.session_id.clone()),
            None,
        );
        let banners = self.agent.emit_session_start(&self.session_id).await?;
        if !banners.is_empty() {
            output::display_banner(&banners);
        }
        self.sync_dock(true).await;
        self.sync_unsolicited(None).await;
        tracing::info!("Chat context cleared by user.");
        Ok(())
    }

    async fn handle_new(&mut self) -> Result<()> {
        let provider = self.agent.provider(&self.session_id).await?;
        let owns_context = provider.manages_own_context();
        if owns_context {
            if let Err(e) = provider.start_new_session().await {
                output::render_error(&format!("Failed to start a new session: {}", e));
                return Ok(());
            }
        }

        // The background loader pins the session id it was spawned with, and the
        // handle_input gate has already drained it, so extensions can be torn
        // down and re-added under a new session id without racing an in-flight
        // load.

        let new_session_id = match self.prepare_successor_session().await {
            Ok(id) => id,
            Err(e) => {
                output::render_error(&format!("Failed to start a new session: {}", e));
                return Ok(());
            }
        };

        let has_extensions = !self
            .agent
            .get_extension_configs(&self.session_id)
            .await?
            .is_empty();

        self.agent
            .emit_hook(goose::hooks::HookEvent::SessionEnd, &self.session_id)
            .await;

        self.agent.discard_pending_steers(&self.session_id).await;
        self.agent.extension_manager.release(&self.session_id).await;
        if owns_context {
            self.agent
                .config
                .providers
                .set_provider(&new_session_id, provider.clone())
                .await;
        }
        self.agent.config.providers.release(&self.session_id);

        self.session_id = new_session_id;
        self.messages.clear();
        self.unsolicited = None;
        self.typing = None;
        self.dock = None;
        self.planner_auto = false;
        *self.shutdown.lock().unwrap() = None;

        let mode = self.agent.goose_mode(&self.session_id).await?;
        if let Err(e) = self.agent.update_goose_mode(mode, &self.session_id).await {
            output::render_error(&format!("Failed to apply the current mode: {}", e));
        }

        if has_extensions {
            output::goose_mode_message("Restarting extensions for the new session...");
        }

        let mut unavailable = Vec::new();
        for result in self
            .agent
            .extension_manager
            .current_lease(&self.session_id)
            .await?
            .start()
            .await
        {
            if let Some(error) = result.error {
                output::render_extension_error(&result.name, &error);
                unavailable.push(result.name);
            }
        }

        if let Err(e) = self.update_completion_cache().await {
            output::render_error(&format!("Failed to refresh completions: {}", e));
        }

        let mut started = format!("Started a new session · {}\n", self.session_id);
        if !unavailable.is_empty() {
            started.push_str(&format!(
                "Continuing without these extensions: {}\n",
                unavailable.join(", ")
            ));
        }
        output::render_message(&Message::assistant().with_text(started), self.debug);
        Ok(())
    }

    async fn prepare_successor_session(&self) -> Result<String> {
        let session_manager = &self.agent.config.session_manager;
        let old_session = session_manager
            .get_session_settings(&self.session_id)
            .await?;
        let new_session_id =
            create_successor_session(session_manager, &old_session, old_session.goose_mode).await?;
        self.agent
            .persist_extension_configs(
                &new_session_id,
                self.agent.get_extension_configs(&self.session_id).await?,
            )
            .await?;
        Ok(new_session_id)
    }

    async fn handle_load_skills(&mut self, names: &[String]) -> Result<()> {
        // NOTE: We don't validate the skill names here because the load_skill tool will
        // handle that and provide feedback to the user if any skill names are invalid.
        let message = format!(
            "Use the load_skill tool to load the following skills: {}.",
            names
                .iter()
                .map(|n| format!("\"{}\"", n))
                .collect::<Vec<_>>()
                .join(", ")
        );
        self.push_message(Message::user().with_text(&message));
        output::show_thinking();
        let result = self
            .process_agent_response(true, CancellationToken::default())
            .await;
        output::hide_thinking();
        result?;

        Ok(())
    }

    async fn handle_list_skills(&mut self) -> Result<()> {
        use comfy_table::{presets, Cell, ContentArrangement, Table};
        use goose::custom_requests::SourceType;
        use goose::skills::list_installed_skills;
        let cwd = std::env::current_dir().unwrap_or_default();
        let skills = list_installed_skills(Some(&cwd));

        if skills.is_empty() {
            println!("{}", console::style("No skills available.").yellow());
            return Ok(());
        }

        let mut table = Table::new();
        table.set_content_arrangement(ContentArrangement::Dynamic);
        table.load_style(presets::ASCII_FULL);
        table.set_header(vec!["Skill", "Location", "Description"]);

        let mut sorted_skills = skills;
        sorted_skills.sort_by(|a, b| a.name.cmp(&b.name));

        for skill in &sorted_skills {
            let location = if skill.source_type == SourceType::BuiltinSkill {
                "built-in"
            } else if skill.global {
                "global"
            } else {
                "project"
            };
            table.add_row(vec![
                Cell::new(&skill.name),
                Cell::new(location),
                Cell::new(&skill.description),
            ]);
        }

        println!("{table}");
        Ok(())
    }

    async fn handle_compact(&mut self) -> Result<()> {
        let provider = self.agent.provider(&self.session_id).await?;
        if provider.manages_own_context() {
            output::render_error(&context_management_unsupported_message(
                "compact",
                provider.get_name(),
            ));
            return Ok(());
        }

        let prompt = "Are you sure you want to compact this conversation? This will condense the message history.";
        let should_summarize = match cliclack::confirm(prompt).initial_value(true).interact() {
            Ok(choice) => choice,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::Interrupted {
                    false
                } else {
                    return Err(e.into());
                }
            }
        };

        if should_summarize {
            self.push_message(Message::user().with_text(COMPACT_TRIGGERS[0]));
            output::show_thinking();
            self.process_agent_response(true, CancellationToken::default())
                .await?;
            output::hide_thinking();
        } else {
            println!("{}", console::style("Compaction cancelled.").yellow());
        }
        Ok(())
    }

    /// Process a single message and exit
    pub async fn headless(&mut self, prompt: String) -> Result<()> {
        let message = Message::user().with_text(&prompt);
        let result = self
            .process_message(message, CancellationToken::default(), false)
            .await;
        self.agent
            .emit_hook(goose::hooks::HookEvent::SessionEnd, &self.session_id)
            .await;
        result?;
        Ok(())
    }

    async fn enforce_planner_mode(&mut self) -> Result<()> {
        let opted_in = self.messages.is_planner();
        if !self.planner_auto && !opted_in {
            return Ok(());
        }
        if !is_kory_router(self.agent.provider(&self.session_id).await?.get_name()) {
            return Ok(());
        }
        let current = self.agent.goose_mode(&self.session_id).await?;
        let mode = shutdown::planner_mode(&mut self.planner_auto, opted_in, current);
        if current != mode {
            // Updates both ACP's permission decision and the persisted session;
            // the global config continues to govern ordinary sessions.
            self.agent.update_goose_mode(mode, &self.session_id).await?;
            output::goose_mode_message(shutdown::AUTO_MODE_NOTICE);
        }
        Ok(())
    }

    async fn process_agent_response(
        &mut self,
        interactive: bool,
        cancel_token: CancellationToken,
    ) -> Result<usize> {
        self.enforce_planner_mode().await?;
        let is_json_mode = self.output_format == "json";
        let is_stream_json_mode = self.output_format == "stream-json";

        // A command-line prompt starts its turn before the interactive prompt creates a
        // dock. Open the provider first so its router session is known on that first turn.
        if interactive && !is_json_mode && !is_stream_json_mode {
            let _provider = self.agent.provider(&self.session_id).await?;
            self.sync_dock(true).await;
            // What is typed while the turn starts shows at once and queues.
            if let Some(dock) = self.dock() {
                dock.begin_turn();
                if self.typing.is_none() {
                    self.typing = child_sessions::KeyReader::start_direct(dock.direct_keys()).ok();
                }
            }
        }

        let session_config = SessionConfig {
            id: self.session_id.clone(),
            schedule_id: self.scheduled_job_id.clone(),
            max_turns: self.max_turns,
        };
        let user_message = self
            .messages
            .last()
            .ok_or_else(|| anyhow::anyhow!("No user message"))?;
        let cancel_token_interrupt = cancel_token.clone();
        let interrupted_at = Arc::new(std::sync::Mutex::new(None));
        let signal_time = interrupted_at.clone();
        let handle = tokio::spawn(async move {
            if ctrl_c().await.is_ok() {
                *signal_time.lock().unwrap() = Some(Instant::now());
                cancel_token_interrupt.cancel();
            }
        });
        let _drop_handle = AbortOnDropHandle::new(handle);

        program_status::report(ProgramStatus::Working, None);
        let mut stream = self
            .agent
            .reply(
                user_message.clone(),
                session_config.clone(),
                Some(cancel_token.clone()),
            )
            .await?;

        let mut progress_bars = output::McpSpinners::new();
        let cancel_token_clone = cancel_token.clone();
        let mut markdown_buffer = streaming_buffer::MarkdownBuffer::new();
        let mut prompted_credits_urls: HashSet<String> = HashSet::new();
        let mut thinking_block = output::ThinkingBlock::default();
        let run_started = Instant::now();
        let mut first_token_at: Option<Instant> = None;
        let mut last_usage: Option<ProviderUsage> = None;
        let mut turn_usage_tokens: usize = 0;
        let mut stream_error = None;
        let mut input_failed = false;
        let mut children = self
            .child_navigator(interactive && !is_json_mode && !is_stream_json_mode)
            .await;
        children.resume_listening(self.typing.take());
        // Typing during the turn: the footer's input line takes keys, and Ctrl+Enter is only
        // reported once the terminal's extended keyboard reporting is on.
        let mut extended_keys = None;
        if self.dock().is_some() {
            children.listen_for_input();
            extended_keys = child_sessions::dock::ExtendedKeys::enable();
        }
        let mut deferred_messages: Vec<Message> = Vec::new();
        let mut refresh_children = tokio::time::interval(child_sessions::REFRESH_INTERVAL);
        let mut refresh_tools = tokio::time::interval(child_sessions::REFRESH_INTERVAL);
        let mut refresh_background = tokio::time::interval(CONTEXT_REFRESH);
        for interval in [
            &mut refresh_children,
            &mut refresh_tools,
            &mut refresh_background,
        ] {
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        }
        // Messages queued in the footer reach the running turn one at a time.
        let (steer_tx, mut steer_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut steer_retry = tokio::time::interval(STEER_RETRY);
        steer_retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut handed_to_goose: Vec<String> = Vec::new();
        // ↑ from the input line with nothing queued: the session's tool calls, full screen.
        let mut tool_view: Option<tool_calls::ToolCallsView> = None;
        // Messages arrived since the open list was last brought up to date.
        let mut tools_stale = false;
        // A background task chosen from the children list, full screen.
        let mut background: Option<background_view::BackgroundView> = None;
        // A `/shutdown`'s progress, and its lines held while a full-screen view is open.
        let mut shutdown_rx = self.take_shutdown_notifications();
        // An ACP agent says what a call it announced really runs in later updates.
        let mut tool_updates = match self.agent.provider(&self.session_id).await {
            Ok(provider) => provider.subscribe_extension_notifications(),
            Err(_) => None,
        };
        let mut held_status: Vec<String> = Vec::new();
        let show_cost = Config::global()
            .get_param::<bool>("GOOSE_CLI_SHOW_COST")
            .unwrap_or(false);

        use futures::StreamExt;
        loop {
            // The router has saved the run and stopped its workers. Its outstanding
            // prompt response may never finish; return input to the idle /exit handler.
            if self.shutdown_gate() == shutdown::Gate::ShutDown {
                break;
            }
            tokio::select! {
                // Keys first: a key handed over holds back the ones typed after it until the
                // next one is asked for here.
                biased;
                key = children.next_key() => {
                    if key == child_sessions::Key::MessageQueued {
                        self.start_steer(&steer_tx);
                        continue;
                    }
                    // A background task's output, while open, takes every key but Ctrl-C.
                    if let Some(view) = background.as_mut() {
                        if key == child_sessions::Key::Interrupt {
                            cancel_token_clone.cancel();
                        } else if !view.key(key) {
                            background = None;
                            print_held_status(&mut held_status);
                            render_deferred(&mut deferred_messages, &mut markdown_buffer, &mut thinking_block, self.debug);
                        }
                        continue;
                    }
                    // The tool-call list, while open, takes every key but Ctrl-C.
                    if let Some(view) = tool_view.as_mut() {
                        if key == child_sessions::Key::Interrupt {
                            cancel_token_clone.cancel();
                        } else if !view.key(key) {
                            tool_view = None;
                            print_held_status(&mut held_status);
                            render_deferred(&mut deferred_messages, &mut markdown_buffer, &mut thinking_block, self.debug);
                        }
                        continue;
                    }
                    // Enter on the input line: `/shutdown` goes to router-acp rather than the
                    // queue, and nothing else is sent while a shutdown is under way.
                    let typed = (!children.is_open()
                        && matches!(key, child_sessions::Key::Enter | child_sessions::Key::SendNow))
                    .then(|| self.dock().filter(|dock| !dock.is_selecting()).map(|dock| dock.input_text()))
                    .flatten()
                    .filter(|text| !text.trim().is_empty());
                    // The selected goal takes the keys until it is edited, removed or left.
                    if key != child_sessions::Key::Interrupt
                        && !children.is_open()
                        && self.dock().is_some_and(|dock| dock.is_goal_selected())
                    {
                        use child_sessions::dock::GoalKey;
                        let action = self.dock().map(|dock| dock.goal_key(key));
                        match action {
                            Some(GoalKey::Edit(objective)) => {
                                if let Some(dock) = self.dock() {
                                    dock.set_input(&format!("/goal {objective}"), usize::MAX);
                                }
                            }
                            Some(GoalKey::Remove) => self.change_goal(None),
                            Some(GoalKey::ToolCalls) => {
                                output::hide_thinking();
                                let _ = progress_bars.hide();
                                tool_view = self.open_tool_calls(None);
                                tools_stale = false;
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if let Some(text) = typed {
                        // `/goal …` during a turn changes the goal at router-acp; steered at
                        // the agent it would be only text.
                        if let Some(change) = goal_edit(&text)
                            .filter(|_| self.dock().is_some_and(|dock| dock.is_routed()))
                        {
                            if let Some(dock) = self.dock() {
                                dock.clear_input();
                            }
                            self.change_goal(change);
                            continue;
                        }
                        let gate = self.shutdown_gate();
                        if text.trim() == "/shutdown" || gate != shutdown::Gate::Open {
                            output::hide_thinking();
                            let _ = progress_bars.hide();
                            match gate.notice() {
                                // The text stays in the input line.
                                Some(notice) => output::print_status_line(notice),
                                None => {
                                    if let Some(dock) = self.dock() {
                                        dock.clear_input();
                                    }
                                    self.start_shutdown().await;
                                    if shutdown_rx.is_none() {
                                        shutdown_rx = self.take_shutdown_notifications();
                                    }
                                }
                            }
                            continue;
                        }
                    }
                    // With the navigator closed, keys drive the footer: arrows, Enter and clicks
                    // the dock; everything else the input line.
                    if !children.is_open() {
                        if let Some(dock) = self.dock() {
                            use child_sessions::Key;
                            let chosen = match key {
                                Key::Interrupt => {
                                    cancel_token_clone.cancel();
                                    None
                                }
                                Key::Open => {
                                    if !dock.complete_slash_on_tab() {
                                        children.handle_key(key, true);
                                    }
                                    None
                                }
                                // Enter on a tool-call line chosen from the keyboard.
                                Key::Activate => match child_sessions::take_activation() {
                                    Some(child_sessions::Target::ToolCall(id)) => {
                                        output::hide_thinking();
                                        let _ = progress_bars.hide();
                                        tool_view = self.open_tool_calls(Some(&id));
                                        tools_stale = false;
                                        None
                                    }
                                    None => None,
                                },
                                Key::Up if dock.is_selecting() => {
                                    dock.step(-1);
                                    None
                                }
                                Key::Up if dock.move_vertical(-1) => None,
                                Key::Down if !dock.is_selecting() && dock.move_vertical(1) => None,
                                Key::ShiftUp => {
                                    output::hide_thinking();
                                    let _ = progress_bars.hide();
                                    tool_view = self.open_tool_calls(None);
                                    tools_stale = false;
                                    None
                                }
                                Key::Down if dock.has_rows() => {
                                    dock.step(1);
                                    None
                                }
                                Key::Enter if dock.is_selecting() => dock.selected(),
                                Key::Escape if dock.is_selecting() => {
                                    dock.clear_selection();
                                    None
                                }
                                key => {
                                    match dock.type_key(key) {
                                        child_sessions::dock::Typed::SendNow => {
                                            cancel_token_clone.cancel()
                                        }
                                        child_sessions::dock::Typed::Queued => {
                                            self.start_steer(&steer_tx)
                                        }
                                        _ => {}
                                    }
                                    None
                                }
                            };
                            if let Some(child) = chosen {
                                output::hide_thinking();
                                let _ = progress_bars.hide();
                                if background_view::task_id(&child).is_some() {
                                    if let Ok(provider) = self.agent.provider(&self.session_id).await {
                                        background = background_view::BackgroundView::open(provider, &child);
                                    }
                                } else {
                                    children.open_at(&child, true);
                                }
                            }
                            continue;
                        }
                    }
                    let was_open = children.is_open();
                    if !was_open {
                        output::hide_thinking();
                        let _ = progress_bars.hide();
                    }
                    children.handle_key(key, true);
                    if was_open && !children.is_open() {
                        print_held_status(&mut held_status);
                        render_deferred(&mut deferred_messages, &mut markdown_buffer, &mut thinking_block, self.debug);
                    }
                }
                _ = cancel_token_clone.cancelled() => {
                    tool_view = None;
                    background = None;
                    children.release_keys();
                    render_deferred(&mut deferred_messages, &mut markdown_buffer, &mut thinking_block, self.debug);
                    drain_stopped_run(&mut stream, &mut self.messages, &mut last_usage).await;
                    drop(stream);
                    if let Err(e) = self.handle_interrupted_messages(true).await {
                        eprintln!("Error handling interruption: {}", e);
                    }
                    break;
                }
                notification = shutdown::next_notification(&mut tool_updates) => {
                    // A full-screen view holds the transcript; the call's response settles it.
                    if notification.method == goose::providers::base::TOOL_CALL_UPDATE_METHOD
                        && !(children.is_open() || tool_view.is_some() || background.is_some())
                        && !is_json_mode
                        && !is_stream_json_mode
                    {
                        output::apply_tool_call_update(&notification.params);
                    }
                }
                notification = shutdown::next_notification(&mut shutdown_rx) => {
                    let lines = self.take_shutdown_progress(&notification);
                    if children.is_open() || tool_view.is_some() || background.is_some() {
                        held_status.extend(lines);
                    } else if !lines.is_empty() {
                        output::hide_thinking();
                        let _ = progress_bars.hide();
                        held_status.extend(lines);
                        print_held_status(&mut held_status);
                    }
                }
                Some((text, outcome)) = steer_rx.recv() => {
                    let Some(dock) = self.dock() else { continue };
                    let (delivered, echo) = settle_steer(dock, text, outcome, &mut handed_to_goose);
                    if let Some(echo) = &echo {
                        if children.is_open() || tool_view.is_some() || background.is_some() {
                            deferred_messages.push(echo.clone());
                        } else {
                            output::hide_thinking();
                            let _ = progress_bars.hide();
                            output::render_message_streaming(echo, &mut markdown_buffer, &mut thinking_block, self.debug);
                        }
                    }
                    if delivered {
                        self.start_steer(&steer_tx);
                    }
                }
                _ = steer_retry.tick(), if self.dock().is_some_and(|dock| dock.has_queued()) => {
                    self.start_steer(&steer_tx);
                }
                _ = refresh_tools.tick(), if tool_view.is_some() => {
                    if let Some(view) = tool_view.as_mut() {
                        view.show_older();
                        if std::mem::take(&mut tools_stale) {
                            view.refresh(tool_calls::collect_groups(self.messages.messages()));
                        }
                    }
                }
                _ = refresh_background.tick(), if background.is_some() => {
                    if let Some(view) = background.as_mut() {
                        view.refresh();
                    }
                }
                _ = refresh_children.tick(), if children.is_open() || children.watches_router() => {
                    if children.is_open() {
                        children.refresh(true);
                    } else {
                        children.check_router();
                    }
                }
                result = stream.next() => {
                    match result {
                        Some(Ok(AgentEvent::Message(message))) => {
                            if first_token_at.is_none() && message_has_text(&message) {
                                first_token_at = Some(Instant::now());
                            }
                            let needs_terminal = find_tool_confirmation(&message).is_some()
                                || find_elicitation_request(&message).is_some()
                                || output::get_credits_top_up_url(&message).is_some();
                            // The question draws into the transcript and takes the cursor.
                            let _question = needs_terminal
                                .then(|| self.dock().map(|_| child_sessions::dock::Hidden::new()))
                                .flatten();
                            if needs_terminal {
                                drop(extended_keys.take());
                                tool_view = None;
                                background = None;
                                children.suspend();
                                render_deferred(&mut deferred_messages, &mut markdown_buffer, &mut thinking_block, self.debug);
                            }
                            if let Some(confirmation_request) = find_tool_confirmation(&message) {
                                let selected_permission = if interactive {
                                    program_status::report(
                                        ProgramStatus::Blocked(BlockedKind::Permission),
                                        Some(&confirmation_request.tool_name),
                                    );
                                    let permission = prompt_tool_confirmation(&confirmation_request)?;
                                    program_status::report(ProgramStatus::Working, None);
                                    permission
                                } else {
                                    // Non-interactive/headless mode: refuse to run in
                                    // Approve/SmartApprove modes since auto-allowing would
                                    // bypass the safety contract those modes are meant to enforce.
                                    let goose_mode = self.agent.goose_mode(&self.session_id).await?;
                                    if goose_mode == GooseMode::Approve || goose_mode == GooseMode::SmartApprove {
                                        cancel_token_clone.cancel();
                                        drain_stopped_run(&mut stream, &mut self.messages, &mut last_usage).await;
                                        return Err(anyhow::anyhow!(
                                            "Tool approval required in non-interactive mode with GooseMode::{goose_mode}. \
                                             This is an invalid configuration — Approve/SmartApprove modes require an \
                                             interactive terminal. Use GooseMode::Auto for headless sessions."
                                        ));
                                    }
                                    tracing::warn!(
                                        "Tool confirmation required in non-interactive mode, auto-allowing"
                                    );
                                    Permission::AllowOnce
                                };

                                let cancelled_by_user = selected_permission == Permission::Cancel;
                                if cancelled_by_user {
                                    output::render_text("Tool call cancelled. Returning to chat...", Some(Color::Yellow), true);
                                }
                                self.agent
                                    .submit_tool_confirmation(
                                        &self.session_id,
                                        &confirmation_request.id,
                                        selected_permission,
                                    )
                                    .await?;
                                if cancelled_by_user {
                                    cancel_token_clone.cancel();
                                    drain_stopped_run(&mut stream, &mut self.messages, &mut last_usage).await;
                                    if !has_tool_response(&self.messages, &confirmation_request.id) {
                                        let mut response_message = Message::user();
                                        response_message.content.push(MessageContent::tool_response(
                                            confirmation_request.id,
                                            Err(ErrorData {
                                                code: ErrorCode::INVALID_REQUEST,
                                                message: std::borrow::Cow::from(
                                                    "Tool call cancelled by user",
                                                ),
                                                data: None,
                                            }),
                                        ));
                                        self.agent
                                            .config
                                            .session_manager
                                            .add_message(&self.session_id, &response_message)
                                            .await?;
                                        self.messages.push(response_message);
                                    }
                                    break;
                                }
                            } else if let Some((elicitation_id, elicitation_message, schema)) = find_elicitation_request(&message) {
                                if !interactive {
                                    // Non-interactive/headless mode: cannot collect user input
                                    tracing::warn!(
                                        "Elicitation requested in non-interactive mode, cancelling"
                                    );
                                    cancel_token_clone.cancel();
                                    drain_stopped_run(&mut stream, &mut self.messages, &mut last_usage).await;
                                    return Err(anyhow::anyhow!(
                                        "Elicitation requested but no interactive terminal is available to collect user input"
                                    ));
                                }

                                output::hide_thinking();
                                let _ = progress_bars.hide();

                                program_status::report(
                                    ProgramStatus::Blocked(BlockedKind::Question),
                                    Some(&elicitation_message),
                                );
                                match elicitation::collect_elicitation_input(&elicitation_message, &schema, &cancel_token_clone) {
                                    Ok(input) => {
                                        program_status::report(ProgramStatus::Working, None);
                                        match &input.action {
                                            ElicitationAction::Decline => {
                                                output::render_text("Information request declined.", Some(Color::Yellow), true);
                                            }
                                            ElicitationAction::Cancel => {
                                                output::render_text("Information request cancelled.", Some(Color::Yellow), true);
                                            }
                                            ElicitationAction::Accept => {}
                                            _ => {}
                                        }

                                        let should_cancel = input.action == ElicitationAction::Cancel;
                                        let action = input.action;
                                        let user_data_value = serde_json::to_value(input.user_data)
                                            .unwrap_or(serde_json::Value::Object(serde_json::Map::new()));
                                        let response_message = Message::user()
                                            .with_content(MessageContent::action_required_elicitation_response(
                                                elicitation_id,
                                                user_data_value,
                                                action,
                                            ))
                                            .with_visibility(false, true);
                                        self.messages.push(response_message.clone());
                                        // Elicitation responses return an empty stream - the response
                                        // unblocks the waiting tool call via ActionRequiredManager
                                        let _ = self.agent.reply(response_message, session_config.clone(), Some(cancel_token.clone())).await?;
                                        if should_cancel {
                                            cancel_token_clone.cancel();
                                            drain_stopped_run(&mut stream, &mut self.messages, &mut last_usage).await;
                                            break;
                                        }
                                    }
                                    Err(e) => {
                                        output::render_error(&format!("Failed to collect input: {}", e));
                                        input_failed = true;
                                        cancel_token_clone.cancel();
                                        drain_stopped_run(&mut stream, &mut self.messages, &mut last_usage).await;
                                        break;
                                    }
                                }
                            } else {
                                log_tool_metrics(&message, &self.messages);
                                self.messages.push(message.clone());
                                children.observe(&message);

                                if interactive { output::hide_thinking() };
                                let _ = progress_bars.hide();

                                if is_stream_json_mode {
                                    emit_stream_event(&StreamEvent::Message { message: message.clone() });
                                } else if tool_view.is_some() {
                                    tools_stale = true;
                                    deferred_messages.push(message);
                                } else if children.is_open() || background.is_some() {
                                    deferred_messages.push(message);
                                } else if !is_json_mode {
                                    output::render_message_streaming(&message, &mut markdown_buffer, &mut thinking_block, self.debug);
                                    maybe_open_credits_top_up_url(
                                        &message,
                                        interactive,
                                        &mut prompted_credits_urls,
                                    );
                                }
                            }
                            // A browser sign-in may finish without streaming another message.
                            // Hand the keyboard back as soon as the question releases stdin.
                            if needs_terminal && self.dock().is_some() {
                                drop(_question);
                                children.listen_for_input();
                                extended_keys = child_sessions::dock::ExtendedKeys::enable();
                            }
                        }
                        Some(Ok(AgentEvent::Usage(usage))) => {
                            turn_usage_tokens =
                                turn_usage_tokens.saturating_add(provider_usage_total(&usage));
                            last_usage = Some(usage);
                            // The pane's context bar follows the turn as it goes.
                            if let Some(dock) = self.dock() {
                                if show_cost {
                                    let _ = self.display_context_usage().await;
                                } else {
                                    dock.update_context(self.agent.clone(), self.session_id.clone());
                                }
                            }
                        }
                        Some(Ok(AgentEvent::MessageUsage { .. })) => {}
                        Some(Ok(AgentEvent::McpNotification(_)))
                            if children.is_open() || tool_view.is_some() || background.is_some() => {}
                        Some(Ok(AgentEvent::McpNotification((extension_id, notification)))) => {
                            handle_mcp_notification(
                                &extension_id,
                                &notification,
                                &mut progress_bars,
                                is_stream_json_mode,
                                interactive,
                                is_json_mode,
                                self.debug,
                            );
                        }
                        Some(Ok(AgentEvent::HistoryReplaced(updated_conversation))) => {
                            self.messages.replace(updated_conversation);
                        }
                        Some(Err(e)) => {
                            tool_view = None;
                            background = None;
                            children.release_keys();
                            render_deferred(&mut deferred_messages, &mut markdown_buffer, &mut thinking_block, self.debug);
                            if interactive || !is_stream_json_mode {
                                handle_agent_error(&e, is_stream_json_mode);
                            }
                            cancel_token_clone.cancel();
                            drop(stream);
                            if let Err(e) = self.handle_interrupted_messages(false).await {
                                eprintln!("Error handling interruption: {}", e);
                            } else if !is_stream_json_mode {
                                output::render_error(
                                    "The error above was an exception we were not able to handle.\n\
                                    These errors are often related to connection or authentication\n\
                                    We've removed the conversation up to the most recent user message\n\
                                    - depending on the error you may be able to continue",
                                );
                            }
                            stream_error = Some(e);
                            break;
                        }
                        None => break,
                    }
                }
            }
        }
        drop(tool_view);
        drop(background);
        // Typing goes on showing while the turn is wrapped up.
        self.typing = children.take_listener().filter(|keys| keys.is_direct());
        drop(children);
        print_held_status(&mut held_status);
        self.return_shutdown_notifications(shutdown_rx);
        if let Some(dock) = self.dock() {
            if dock.is_steering() {
                match tokio::time::timeout(STEER_SETTLE, steer_rx.recv()).await {
                    Ok(Some((text, outcome))) => {
                        deferred_messages
                            .extend(settle_steer(dock, text, outcome, &mut handed_to_goose).1);
                    }
                    _ => dock.finish_steer(false),
                }
            }
            // Messages goose's loop never got to add go out with the rest after the turn.
            handed_to_goose.retain(|text| {
                !self
                    .messages
                    .iter()
                    .any(|message| message.metadata.steer && message.as_concat_text() == *text)
            });
            if !handed_to_goose.is_empty() {
                self.agent.discard_pending_steers(&self.session_id).await;
                dock.requeue(handed_to_goose);
            }
        }
        render_deferred(
            &mut deferred_messages,
            &mut markdown_buffer,
            &mut thinking_block,
            self.debug,
        );
        thinking_block.close();

        let failed = input_failed
            || stream_error.is_some()
            || self
                .messages
                .last()
                .is_some_and(|message| message.error_kind().is_some());
        let terminal_error = headless_run_error(
            interactive,
            cancel_token_clone.is_cancelled(),
            stream_error,
            &self.messages,
        );
        if is_stream_json_mode {
            if let Some(error) = &terminal_error {
                emit_stream_event(&StreamEvent::Error {
                    error: error.to_string(),
                });
            }
        }

        if !is_json_mode && !is_stream_json_mode {
            output::flush_markdown_buffer_current_theme(&mut markdown_buffer);
            output::finish_live_history_group();
            output::end_reply();
        }

        if is_json_mode {
            let status = if terminal_error.is_some() {
                "error"
            } else {
                "completed"
            };
            let metadata = match self
                .agent
                .config
                .session_manager
                .get_session_usage_totals(&self.session_id)
                .await
            {
                Ok(totals) => JsonMetadata {
                    total_tokens: totals.accumulated_usage.total_tokens,
                    input_tokens: totals.accumulated_usage.input_tokens,
                    output_tokens: totals.accumulated_usage.output_tokens,
                    cache_read_input_tokens: totals.accumulated_usage.cache_read_input_tokens,
                    cache_write_input_tokens: totals.accumulated_usage.cache_write_input_tokens,
                    cost_usd: totals.accumulated_cost,
                    status: status.to_string(),
                },
                Err(_) => JsonMetadata {
                    total_tokens: None,
                    input_tokens: None,
                    output_tokens: None,
                    cache_read_input_tokens: None,
                    cache_write_input_tokens: None,
                    cost_usd: None,
                    status: status.to_string(),
                },
            };
            let json_output = JsonOutput {
                messages: self.messages.user_visible_messages(),
                metadata,
            };
            println!("{}", serde_json::to_string_pretty(&json_output)?);
        } else if is_stream_json_mode && terminal_error.is_none() {
            let totals = self
                .agent
                .config
                .session_manager
                .get_session_usage_totals(&self.session_id)
                .await
                .ok();
            let (
                total_tokens,
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_write_input_tokens,
                cost_usd,
            ) = match totals {
                Some(totals) => (
                    totals.accumulated_usage.total_tokens,
                    totals.accumulated_usage.input_tokens,
                    totals.accumulated_usage.output_tokens,
                    totals.accumulated_usage.cache_read_input_tokens,
                    totals.accumulated_usage.cache_write_input_tokens,
                    totals.accumulated_cost,
                ),
                None => (None, None, None, None, None, None),
            };
            emit_stream_event(&StreamEvent::Complete {
                total_tokens,
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_write_input_tokens,
                cost_usd,
            });
        } else if !is_stream_json_mode {
            output::ensure_line_start();
            if self.stats {
                print_run_stats(run_started, first_token_at, last_usage.as_ref());
            }
        }

        if interactive {
            let signal_time = *interrupted_at.lock().unwrap();
            if let Some(at) = signal_time {
                if self.messages.is_planner() && self.router_session_id().await.is_some() {
                    {
                        let mut cache = self.completion_cache.write().unwrap();
                        cache
                            .planner_quit
                            .get_or_insert_with(Default::default)
                            .press_at(at);
                        cache.hint_status = HintStatus::MaybeExit;
                    }
                    let census = self.planner_census().await;
                    output::print_status_line(&census.interrupted_line());
                }
            }
            output::emit_attention_bell();
            program_status::report(
                if failed {
                    ProgramStatus::Error
                } else if cancel_token_clone.is_cancelled() {
                    ProgramStatus::Idle
                } else {
                    ProgramStatus::Done
                },
                None,
            );
        }

        if let Some(error) = terminal_error {
            return Err(error);
        }

        if turn_usage_tokens == 0 {
            if let Some(usage) = &last_usage {
                turn_usage_tokens = provider_usage_total(usage);
            }
        }

        Ok(turn_usage_tokens)
    }

    async fn handle_interrupted_messages(&mut self, interrupt: bool) -> Result<()> {
        if interrupt {
            let mut cache = self.completion_cache.write().unwrap();
            cache.hint_status = HintStatus::Interrupted;
        }

        let tool_requests = self
            .messages
            .last()
            .filter(|msg| msg.role == rmcp::model::Role::Assistant)
            .map_or(Vec::new(), |msg| {
                msg.content
                    .iter()
                    .filter_map(|content| {
                        if let MessageContent::ToolRequest(req) = content {
                            Some((req.id.clone(), req.tool_call.clone()))
                        } else {
                            None
                        }
                    })
                    .collect()
            });

        let interrupt_prompt = "Yes — what would you like me to do?";

        if !tool_requests.is_empty() {
            let mut response_message = Message::user();

            let notification = if interrupt {
                "Interrupted by the user to make a correction".to_string()
            } else {
                "An uncaught error happened during tool use".to_string()
            };
            for (req_id, _) in &tool_requests {
                response_message.content.push(MessageContent::tool_response(
                    req_id.clone(),
                    Err(ErrorData {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: std::borrow::Cow::from(notification.clone()),
                        data: None,
                    }),
                ));
            }
            self.push_message(response_message);
            self.push_message(Message::assistant().with_text(interrupt_prompt));
            output::render_message(
                &Message::assistant().with_text(interrupt_prompt),
                self.debug,
            );
        } else {
            while self.messages.last().is_some_and(Message::is_turn_context) {
                self.messages.pop();
            }
            if let Some(last_msg) = self.messages.last() {
                if last_msg.role == rmcp::model::Role::User {
                    match last_msg.content.first() {
                        Some(MessageContent::ToolResponse(_)) => {
                            self.push_message(Message::assistant().with_text(interrupt_prompt));
                            output::render_message(
                                &Message::assistant().with_text(interrupt_prompt),
                                self.debug,
                            );
                        }
                        Some(_) => {
                            self.messages.pop();
                            let assistant_msg = Message::assistant().with_text(interrupt_prompt);
                            self.push_message(assistant_msg.clone());
                            output::render_message(&assistant_msg, self.debug);
                        }
                        None => {
                            // Empty message content — nothing to do, just continue gracefully
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The session's single extension-loading gate: wait for the background
    /// loader and surface any failures.
    ///
    /// Entry points that can touch the agent or the extension set call this
    /// rather than gating handlers individually, so new commands inherit the
    /// gate automatically. `interactive` controls the waiting/ready
    /// indicators. The loader refreshes the shared completion cache when it
    /// finishes so completions become available while readline is active.
    async fn ensure_extensions_loaded(&mut self, interactive: bool) -> Result<()> {
        if let Some(handle) = self.extension_loading.take() {
            let was_in_progress = !handle.is_finished();
            if interactive && was_in_progress {
                output::show_waiting_for_extensions();
            }
            let failures = handle
                .await
                .map_err(|e| anyhow::anyhow!("Extension loading task failed: {}", e))??;
            output::show_extension_failures(&failures);

            if interactive && was_in_progress {
                self.extension_progress.announced();
            }
        }
        Ok(())
    }

    /// Whether background loading ended within `grace`; nothing needs saying if it did.
    async fn extensions_loaded_within(&self, grace: Duration) -> bool {
        let deadline = Instant::now() + grace;
        loop {
            let Some(handle) = self.extension_loading.as_ref() else {
                return true;
            };
            if handle.is_finished() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub async fn update_completion_cache(&mut self) -> Result<()> {
        Self::refresh_completion_cache(&self.agent, &self.session_id, &self.completion_cache).await
    }

    async fn refresh_completion_cache(
        agent: &Agent,
        session_id: &str,
        completion_cache: &Arc<std::sync::RwLock<CompletionCache>>,
    ) -> Result<()> {
        let prompts = agent.list_extension_prompts(session_id).await?;
        let all_providers = goose::providers::providers().await;
        let session_provider = agent.provider(session_id).await?.get_name().to_string();

        let provider_ids: Vec<String> = all_providers.iter().map(|(m, _)| m.name.clone()).collect();
        let inventory_models: HashMap<String, Vec<String>> = {
            let storage = SessionManager::instance().storage().clone();
            let inventory = ProviderInventoryService::new(storage);
            inventory
                .entries(&provider_ids)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|entry| {
                    let model_ids: Vec<String> =
                        entry.models.iter().map(|m| m.id.clone()).collect();
                    (entry.provider_id, model_ids)
                })
                .collect()
        };

        let config = Config::global();
        let configured_models: HashMap<String, String> = all_providers
            .iter()
            .filter_map(|(m, _)| {
                providers::get_provider_entry(config, &m.name)
                    .map(|entry| (m.name.clone(), entry.model))
                    .filter(|(_, model)| !model.is_empty())
            })
            .collect();

        let mut cache = completion_cache.write().unwrap();
        cache.prompts.clear();
        cache.prompt_info.clear();

        for (extension, prompt_list) in prompts {
            let names: Vec<String> = prompt_list.iter().map(|p| p.name.clone()).collect();
            cache.prompts.insert(extension.clone(), names);

            for prompt in prompt_list {
                cache.prompt_info.insert(
                    prompt.name.clone(),
                    output::PromptInfo {
                        name: prompt.name.clone(),
                        description: prompt.description.clone(),
                        arguments: prompt.arguments.clone(),
                        extension: Some(extension.clone()),
                    },
                );
            }
        }

        cache.provider_names = all_providers.iter().map(|(m, _)| m.name.clone()).collect();
        cache.current_session_provider = session_provider;
        cache.provider_models.clear();
        for (metadata, _) in &all_providers {
            let mut models: Vec<String> = metadata
                .known_models
                .iter()
                .map(|m| m.name.clone())
                .collect();

            if let Some(inv_models) = inventory_models.get(&metadata.name) {
                for model_id in inv_models {
                    if !models.contains(model_id) {
                        models.push(model_id.clone());
                    }
                }
            }

            if let Some(model) = configured_models.get(&metadata.name) {
                if !models.contains(model) {
                    models.push(model.clone());
                }
            }

            cache.provider_models.insert(metadata.name.clone(), models);
        }

        cache.last_updated = Instant::now();
        Ok(())
    }

    /// Invalidate the completion cache
    /// This should be called when extensions are added or removed
    async fn invalidate_completion_cache(&self) {
        let mut cache = self.completion_cache.write().unwrap();
        cache.prompts.clear();
        cache.prompt_info.clear();
        cache.last_updated = Instant::now();
    }

    pub fn message_history(&self) -> Conversation {
        Conversation::clone(&self.messages)
    }

    /// Render past messages from the session history: all of them, or in a long router
    /// session what the transcript keeps.
    pub async fn render_message_history(&self) {
        let messages = self.messages.user_visible_messages();
        if messages.is_empty() {
            return;
        }
        let restored = match self.messages.has_older() {
            true => self.get_session().await.ok().map(|s| s.message_count),
            false => None,
        }
        .unwrap_or(messages.len());

        println!(
            "\n  {} {}",
            console::style("↻").cyan(),
            console::style(format!("{restored} messages restored")).dim()
        );

        // Render each message
        for message in &messages {
            output::render_message(message, self.debug);
        }

        println!();
    }

    pub async fn get_session(&self) -> Result<goose::session::Session> {
        self.agent
            .config
            .session_manager
            .get_session(&self.session_id, false)
            .await
    }

    async fn session_settings(&self) -> Result<goose::session::Session> {
        self.agent
            .config
            .session_manager
            .get_session_settings(&self.session_id)
            .await
    }

    pub async fn get_total_token_usage(&self) -> Result<Option<i32>> {
        let metadata = self.session_settings().await?;
        Ok(metadata.accumulated_usage.total_tokens)
    }

    /// Display enhanced context usage with session totals
    pub async fn display_context_usage(&self) -> Result<()> {
        // The persistent dock refreshes independently of local prompt lifetime.
        let provider = self.agent.provider(&self.session_id).await?;
        let model_config = self
            .agent
            .model_config_for_session(&self.session_id)
            .await?;
        let context_limit =
            goose::context_limit::get_context_limit(provider.as_ref(), &model_config.model_name)
                .await?;

        let config = Config::global();
        let show_cost = config
            .get_param::<bool>("GOOSE_CLI_SHOW_COST")
            .unwrap_or(false);

        let provider_name = config
            .get_goose_provider()
            .unwrap_or_else(|_| "unknown".to_string());

        // The pane keeps the context on its status line; only a plain terminal prints it.
        let show = |used: usize| match self.dock() {
            Some(dock) => dock.set_context(Some((used, context_limit))),
            None => output::display_context_usage(used, context_limit),
        };
        match self.session_settings().await {
            Ok(metadata) => {
                if let Some(used) = context_in_use(
                    provider.context_tokens(),
                    provider.manages_own_context(),
                    metadata.usage.total_tokens,
                ) {
                    show(used);
                }

                if show_cost {
                    output::display_cost_usage(
                        &provider_name,
                        &model_config.model_name,
                        &metadata.usage,
                    );
                }
            }
            Err(_) => {
                if let Some(used) = context_in_use(
                    provider.context_tokens(),
                    provider.manages_own_context(),
                    Some(0),
                ) {
                    show(used);
                }
            }
        }

        Ok(())
    }

    /// Handle prompt command execution
    async fn handle_prompt_command(&mut self, opts: input::PromptCommandOptions) -> Result<()> {
        // name is required
        if opts.name.is_empty() {
            output::render_error("Prompt name argument is required");
            return Ok(());
        }

        if opts.info {
            match self.get_prompt_info(&opts.name).await? {
                Some(info) => output::render_prompt_info(&info),
                None => output::render_error(&format!("Prompt '{}' not found", opts.name)),
            }
        } else {
            // Convert the arguments HashMap to a Value
            let arguments = serde_json::to_value(opts.arguments)
                .map_err(|e| anyhow::anyhow!("Failed to serialize arguments: {}", e))?;

            match self.get_prompt(&opts.name, arguments).await {
                Ok(messages) => {
                    let mut valid = true;
                    let num_messages = messages.len();
                    for (i, prompt_message) in messages.into_iter().enumerate() {
                        let msg = Message::from(prompt_message);
                        // ensure we get a User - Assistant - User type pattern
                        let expected_role = if i % 2 == 0 {
                            rmcp::model::Role::User
                        } else {
                            rmcp::model::Role::Assistant
                        };

                        if msg.role != expected_role {
                            output::render_error(&format!(
                                "Expected {:?} message at position {}, but found {:?}",
                                expected_role, i, msg.role
                            ));
                            valid = false;
                            // get rid of everything we added to messages
                            self.messages.truncate(self.messages.len() - i);
                            break;
                        }

                        if msg.role == rmcp::model::Role::User {
                            output::render_message(&msg, self.debug);
                        }
                        self.push_message(msg);
                    }

                    if valid {
                        if num_messages > 1 {
                            let first = self.messages.len() - num_messages;
                            for i in 0..(num_messages - 1) {
                                let msg = &self.messages.messages()[first + i];
                                self.agent
                                    .config
                                    .session_manager
                                    .add_message(&self.session_id, msg)
                                    .await?;
                            }
                        }

                        output::show_thinking();
                        self.process_agent_response(true, CancellationToken::default())
                            .await?;
                        output::hide_thinking();
                    }
                }
                Err(e) => output::render_error(&e.to_string()),
            }
        }

        Ok(())
    }

    fn push_message(&mut self, message: Message) {
        self.messages.push(message);
    }

    /// Keeps the background-output relay on the provider now serving this session, printing
    /// through `editor` when there is one, and folds what it recorded into `self.messages`.
    async fn sync_unsolicited(
        &mut self,
        editor: Option<&mut rustyline::Editor<GooseCompleter, rustyline::history::DefaultHistory>>,
    ) {
        // Only the interactive prompt (which passes its editor) decides the footer; a turn
        // started from it calls this without one and must keep it.
        let at_prompt = editor.is_some();
        let session_manager = self.agent.config.session_manager.clone();
        let provider = match session_manager.get_session_settings(&self.session_id).await {
            Ok(session) => self.agent.config.providers.pinned(&session).await,
            Err(_) => None,
        };
        let display = editor.filter(|_| self.output_format == "text");
        let current = self.unsolicited.as_ref().is_some_and(|relay| {
            provider
                .as_ref()
                .is_some_and(|provider| relay.follows(provider, &self.session_id))
                && (display.is_none() || relay.displays())
        });
        let interactive = display.is_some();
        if let (false, Some(provider)) = (current, provider) {
            if let Some(previous) = self.unsolicited.take() {
                previous.settle().await;
                if previous.session_id() == self.session_id {
                    for message in previous.take_recorded() {
                        self.messages.push(message);
                    }
                }
            }
            let printer = display
                .and_then(|editor| editor.create_external_printer().ok())
                .map(|printer| Box::new(printer) as unsolicited::Printer);
            self.unsolicited = unsolicited::UnsolicitedRelay::start(
                provider,
                session_manager,
                self.session_id.clone(),
                printer,
                self.debug,
            );
        }
        self.take_unsolicited();
        if at_prompt {
            self.sync_dock(interactive).await;
        }
    }

    /// Keeps the child dock following the router session this goose session runs in. Only an
    /// interactive text prompt has one.
    async fn sync_dock(&mut self, interactive: bool) {
        if !interactive || !child_sessions::dock::is_capable() {
            self.dock = None;
            return;
        }
        let root = self.router_session_id().await;
        if self.dock.as_ref().is_some_and(|(id, _)| *id == root) {
            return;
        }
        // Its reader edits the dock that goes.
        self.typing = None;
        self.dock = None;
        let router = self.router_state().ok().zip(root.clone());
        let dock = child_sessions::dock::Dock::start(child_sessions::dock::Sources {
            session_manager: self.agent.config.session_manager.clone(),
            session_id: self.session_id.clone(),
            router,
            agent: Some(self.agent.clone()),
        });
        self.dock = dock.map(|dock| (root, dock));
        self.sync_gate();
    }

    fn dock(&self) -> Option<&child_sessions::dock::Dock> {
        self.dock.as_ref().map(|(_, dock)| dock)
    }

    /// Asking where router-acp keeps its state runs it, so it is asked once.
    fn router_state(&self) -> Result<RouterStateSource> {
        if let Some(source) = self.router_state.get() {
            return Ok(source.clone());
        }
        let source = RouterStateSource::configured()?;
        Ok(self.router_state.get_or_init(|| source).clone())
    }

    /// Enter goes to the queue only while messages can be sent.
    fn sync_gate(&self) {
        if let Some(dock) = self.dock() {
            dock.set_closed(self.shutdown_gate() != shutdown::Gate::Open);
        }
    }

    /// The session's tool calls, full screen, on call `id` or the newest.
    fn open_tool_calls(&self, id: Option<&str>) -> Option<tool_calls::ToolCallsView> {
        let older = self
            .messages
            .older(self.agent.config.session_manager.clone(), &self.session_id);
        tool_calls::ToolCallsView::open_history(&self.messages, older, id)
    }

    /// Hands the footer's oldest queued message to the running turn, unless one is on its way;
    /// the outcome arrives on `outcomes`.
    fn start_steer(
        &self,
        outcomes: &tokio::sync::mpsc::UnboundedSender<(
            String,
            Result<goose::providers::base::SteerOutcome>,
        )>,
    ) {
        let Some(text) = self.dock().and_then(|dock| dock.next_steer()) else {
            return;
        };
        let (agent, session_id, outcomes) = (
            self.agent.clone(),
            self.session_id.clone(),
            outcomes.clone(),
        );
        tokio::spawn(async move {
            // A turn that never answers must not hold up the messages queued behind this one;
            // one the router holds answers once it goes on.
            let outcome = timeout_unless(
                STEER_TIMEOUT,
                goose::acp::session_activity::is_paused,
                agent.steer_running_turn(&session_id, &text),
            )
            .await
            .unwrap_or_else(|| Err(anyhow::anyhow!("no answer to the steer in time")));
            let _ = outcomes.send((text, outcome));
        });
    }

    /// ↑ on an empty prompt: the session's tool calls, full screen, until ↓ past the newest,
    /// Esc or q returns to the prompt.
    async fn browse_tool_calls(&mut self) {
        self.browse_tool_calls_at(None).await;
    }

    /// Enter on a tool-call line chosen from the keyboard opens that call.
    async fn open_clicked(&mut self) {
        match child_sessions::take_activation() {
            Some(child_sessions::Target::ToolCall(id)) => {
                self.browse_tool_calls_at(Some(&id)).await
            }
            None => {}
        }
    }

    async fn browse_tool_calls_at(&mut self, id: Option<&str>) {
        let Ok(mut keys) = child_sessions::KeyReader::start() else {
            return;
        };
        let Some(mut view) = self.open_tool_calls(id) else {
            return;
        };
        let mut refresh = tokio::time::interval(child_sessions::REFRESH_INTERVAL);
        loop {
            tokio::select! {
                biased;
                key = keys.next() => match key {
                    Some(key) if view.key(key) => {}
                    _ => break,
                },
                _ = refresh.tick() => view.show_older(),
            }
        }
    }

    fn shutdown_gate(&self) -> shutdown::Gate {
        shutdown::Gate::of(self.shutdown.lock().unwrap().as_ref())
    }

    async fn planner_census(&self) -> shutdown::Census {
        match self.agent.provider(&self.session_id).await {
            Ok(provider) => shutdown::census(provider.as_ref()).await,
            Err(_) => shutdown::Census::default(),
        }
    }

    async fn warn_planner_exit(&self) {
        let draining = self.shutdown_gate() == shutdown::Gate::Draining;
        if draining || (self.messages.is_planner() && self.router_session_id().await.is_some()) {
            if let Some(line) = self.planner_census().await.exit_warning(draining) {
                output::print_status_line(line);
            }
        }
    }

    fn take_shutdown_notifications(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<goose::providers::base::ExtensionNotification>>
    {
        self.shutdown
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|run| run.notifications.take())
    }

    fn return_shutdown_notifications(
        &self,
        notifications: Option<
            tokio::sync::broadcast::Receiver<goose::providers::base::ExtensionNotification>,
        >,
    ) {
        if let Some(run) = self.shutdown.lock().unwrap().as_mut() {
            if run.notifications.is_none() {
                run.notifications = notifications;
            }
        }
    }

    /// `/shutdown`: router-acp saves the planner run's resume state and drains its workers.
    /// Refused here outside an `/implement` (planner) session; router-acp may refuse too.
    async fn start_shutdown(&self) {
        if let Some(notice) = self.shutdown_gate().notice() {
            output::print_status_line(notice);
            return;
        }
        if self.router_session_id().await.is_none() || !self.messages.is_planner() {
            output::print_status_line(shutdown::REFUSED);
            return;
        }
        let provider = match self.agent.provider(&self.session_id).await {
            Ok(provider) => provider,
            Err(error) => {
                output::print_status_line(&format!("◼ shutdown · refused: {error}"));
                return;
            }
        };
        let Some(session_id) = provider.provider_session_id() else {
            output::print_status_line(shutdown::REFUSED);
            return;
        };
        match shutdown::request(provider.as_ref()).await {
            Ok(requested) => {
                if !requested.answered {
                    output::print_status_line(shutdown::UNANSWERED);
                }
                *self.shutdown.lock().unwrap() = Some(shutdown::Run {
                    session_id,
                    notifications: requested.notifications,
                    drained: false,
                });
                self.sync_gate();
                if let Some(dock) = self.dock() {
                    dock.set_status(Some("shutting down".to_string()));
                }
            }
            Err(error) => output::print_status_line(&format!("◼ shutdown · refused: {error}")),
        }
    }

    /// Applies one progress notification of the running shutdown, returning the lines to
    /// print for it (none for another session's or another kind of notification).
    fn take_shutdown_progress(
        &self,
        notification: &goose::providers::base::ExtensionNotification,
    ) -> Vec<String> {
        let (progress, lines) = {
            let mut guard = self.shutdown.lock().unwrap();
            let Some(run) = guard.as_mut() else {
                return Vec::new();
            };
            let Some(progress) = shutdown::parse(notification, &run.session_id) else {
                return Vec::new();
            };
            let mut lines = vec![shutdown::line(&progress)];
            match progress.phase {
                shutdown::Phase::Drained => {
                    run.drained = true;
                    lines.push(shutdown::CLOSE_HINT.to_string());
                }
                shutdown::Phase::Failed => *guard = None,
                _ => {}
            }
            (progress, lines)
        };
        self.sync_gate();
        if let Some(dock) = self.dock() {
            dock.set_status(shutdown::footer(&progress));
        }
        lines
    }

    /// Between turns while the workers drain: no prompt, the progress as it comes, Enter says
    /// why, and Ctrl-C twice quits. True when the operator quit.
    async fn wait_for_shutdown(&self) -> bool {
        let mut notifications = self.take_shutdown_notifications();
        let mut keys = child_sessions::KeyReader::start().ok();
        let mut quit = shutdown::QuitGuard::default();
        output::print_status_line(shutdown::BLOCKED);
        let quitting = loop {
            let key = tokio::select! {
                notification = shutdown::next_notification(&mut notifications) => {
                    for line in self.take_shutdown_progress(&notification) {
                        output::print_status_line(&line);
                    }
                    if self.shutdown_gate() != shutdown::Gate::Draining {
                        break false;
                    }
                    continue;
                }
                key = next_key(&mut keys) => key,
                _ = tokio::signal::ctrl_c() => child_sessions::Key::Interrupt,
            };
            if let Some(step) = quit.key(key) {
                match step {
                    shutdown::QuitStep::Confirm => {
                        output::print_status_line(shutdown::QUIT_CONFIRM)
                    }
                    shutdown::QuitStep::Quit => {
                        output::print_status_line(shutdown::EXIT_WARNING);
                        break true;
                    }
                }
            } else if matches!(
                key,
                child_sessions::Key::Enter | child_sessions::Key::SendNow
            ) {
                output::print_status_line(shutdown::BLOCKED);
            }
        };
        self.return_shutdown_notifications(notifications);
        quitting
    }

    /// Sets (`Some`) or removes (`None`) the goal router-acp holds this session to, without a
    /// prompt, as while a turn runs, and without holding the turn up for the answer.
    fn change_goal(&self, objective: Option<String>) {
        let (agent, session_id) = (self.agent.clone(), self.session_id.clone());
        let params = match &objective {
            Some(objective) => serde_json::json!({"action": "set", "objective": objective}),
            None => serde_json::json!({"action": "clear"}),
        };
        tokio::spawn(async move {
            let Ok(provider) = agent.provider(&session_id).await else {
                return;
            };
            if let Err(error) = provider.extension_request("_router/goal", params).await {
                output::print_status_line(&format!("the goal did not change: {error}"));
            }
        });
    }

    /// A background task chosen from the children list, full screen until q or Esc; its
    /// output keeps arriving while it shows.
    async fn view_background(&self, row: &child_sessions::ChildRow) {
        let Ok(provider) = self.agent.provider(&self.session_id).await else {
            return;
        };
        let Some(mut view) = background_view::BackgroundView::open(provider, row) else {
            return;
        };
        let Ok(mut keys) = child_sessions::KeyReader::start() else {
            return;
        };
        let mut refresh = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                key = keys.next() => match key {
                    Some(key) if view.key(key) => {}
                    _ => break,
                },
                _ = refresh.tick() => view.refresh(),
            }
        }
    }

    /// ↓ on an empty prompt: ↑/↓ choose a child, Enter (or a click) opens it in the
    /// navigator, Esc or ↑ past the first row returns to the prompt.
    async fn focus_dock(&mut self) {
        let Some(dock) = self.dock() else {
            return;
        };
        if !dock.step(1) {
            return;
        }
        let mut navigator = self.child_navigator(true).await;
        let Ok(mut keys) = child_sessions::KeyReader::start() else {
            dock.clear_selection();
            return;
        };
        while let Some(key) = keys.next().await {
            let Some(dock) = self.dock() else { break };
            let chosen = match key {
                child_sessions::Key::Up if !dock.step(-1) => break,
                child_sessions::Key::Up => None,
                child_sessions::Key::Down => {
                    dock.step(1);
                    None
                }
                child_sessions::Key::Enter => dock.selected(),
                child_sessions::Key::Escape | child_sessions::Key::Char('q') => break,
                _ => None,
            };
            if let Some(child) = chosen {
                drop(keys);
                if background_view::task_id(&child).is_some() {
                    self.view_background(&child).await;
                } else {
                    navigator.browse_at(&child).await;
                }
                keys = match child_sessions::KeyReader::start() {
                    Ok(keys) => keys,
                    Err(_) => break,
                };
            }
        }
        if let Some(dock) = self.dock() {
            dock.clear_selection();
        }
    }

    /// The navigator over this session's children, including the delegates router-acp runs
    /// for it when router-acp serves the session.
    async fn child_navigator(&self, enabled: bool) -> child_sessions::ChildSessionNavigator {
        let navigator = child_sessions::ChildSessionNavigator::new(
            self.agent.config.session_manager.clone(),
            self.session_id.clone(),
            enabled,
        );
        let navigator = match self.dock() {
            Some(dock) => navigator.with_direct_keys(dock.direct_keys()),
            None => navigator,
        };
        match self.router_session_id().await {
            Some(router_session_id) => navigator
                .with_router(self.router_state(), router_session_id)
                .with_messenger(self.delegate_messenger()),
            None => navigator,
        }
    }

    /// Sends what the operator types into a delegate's input box through router-acp
    /// (`_router/delegate_message`), which steers a working delegate or gives an idle one the
    /// message.
    fn delegate_messenger(&self) -> child_sessions::Messenger {
        let agent = self.agent.clone();
        let session_id = self.session_id.clone();
        Arc::new(move |delegate, text| {
            let agent = agent.clone();
            let session_id = session_id.clone();
            Box::pin(async move {
                let provider = agent
                    .provider(&session_id)
                    .await
                    .map_err(|error| error.to_string())?;
                let reply = provider
                    .extension_request(
                        "_router/delegate_message",
                        serde_json::json!({"delegateSessionId": delegate, "text": text}),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                Ok(reply
                    .get("delivery")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("sent")
                    .to_string())
            })
        })
    }

    /// The router-acp session backing this goose session: the one its latest turn ran in
    /// (what the provider resumes), else the one the live provider opened.
    async fn router_session_id(&self) -> Option<String> {
        let session = self
            .agent
            .config
            .session_manager
            .get_session_settings(&self.session_id)
            .await
            .ok()?;
        let provider_name = provider_name_for(&session).ok()?;
        if !is_router_acp(&provider_name) {
            return None;
        }
        let recorded = self
            .messages
            .iter()
            .rev()
            .find_map(|message| message.metadata.inference.as_ref())
            .filter(|inference| {
                inference.provider == provider_name || is_kory_router(&inference.provider)
            })
            .and_then(|inference| inference.provider_session_id.clone());
        match recorded {
            Some(id) => Some(id),
            None => self
                .agent
                .config
                .providers
                .pinned(&session)
                .await?
                .provider_session_id(),
        }
    }

    /// Records background output streamed so far, so it stays ahead of the next user turn.
    async fn settle_unsolicited(&mut self) {
        if let Some(relay) = &self.unsolicited {
            relay.settle().await;
        }
        self.take_unsolicited();
    }

    fn take_unsolicited(&mut self) {
        let recorded = self
            .unsolicited
            .as_ref()
            .map(unsolicited::UnsolicitedRelay::take_recorded)
            .unwrap_or_default();
        for message in recorded {
            self.messages.push(message);
        }
    }
}

/// The provider `session_id` would get with `provider_name` and `model_config`,
/// without switching the session to them. A new session has no saved model
/// config yet, so the caller's resolved one must be passed in: without it the
/// provider falls back to the global `GOOSE_MODEL`, which `--model` doesn't set.
pub(crate) async fn session_provider(
    agent: &Agent,
    session_id: &str,
    provider_name: &str,
    model_config: &goose_providers::model::ModelConfig,
) -> anyhow::Result<Arc<dyn Provider>> {
    let session = agent
        .config
        .session_manager
        .get_session_settings(session_id)
        .await?;
    let session = with_provider_selection(session, provider_name, model_config);
    agent.config.providers.provider_for(&session).await
}

fn with_provider_selection(
    mut session: goose::session::Session,
    provider_name: &str,
    model_config: &goose_providers::model::ModelConfig,
) -> goose::session::Session {
    session.provider_name = Some(provider_name.to_string());
    session.model_config = Some(model_config.clone());
    session
}

async fn create_successor_session(
    session_manager: &SessionManager,
    old_session: &goose::session::Session,
    goose_mode: GooseMode,
) -> Result<String> {
    let new_session = session_manager
        .create_session(
            old_session.working_dir.clone(),
            "CLI Session".to_string(),
            old_session.session_type,
            goose_mode,
        )
        .await?;

    let mut builder = session_manager
        .update(&new_session.id)
        .recipe(old_session.recipe.clone())
        .user_recipe_values(old_session.user_recipe_values.clone())
        .system_prompt_override(old_session.system_prompt_override.clone())
        .system_prompt_extras(old_session.system_prompt_extras.clone())
        .container(old_session.container.clone());

    if let Some(provider_name) = old_session.provider_name.clone() {
        builder = builder.provider_name(provider_name);
    }
    if let Some(model_config) = old_session.model_config.clone() {
        builder = builder.model_config(model_config);
    }
    if let Some(project_id) = old_session.project_id.clone() {
        builder = builder.project_id(Some(project_id));
    }

    builder.apply().await?;

    Ok(new_session.id)
}

async fn drain_stopped_run(
    stream: &mut (impl futures::Stream<Item = Result<AgentEvent>> + Unpin),
    messages: &mut history::History,
    last_usage: &mut Option<ProviderUsage>,
) {
    use futures::StreamExt;
    let interrupted_again = ctrl_c();
    tokio::pin!(interrupted_again);
    loop {
        let event = tokio::select! {
            event = stream.next() => event,
            Ok(()) = &mut interrupted_again => return,
        };
        let Some(event) = event else {
            return;
        };
        match event {
            Ok(AgentEvent::Message(message))
                if find_tool_confirmation(&message).is_none()
                    && find_elicitation_request(&message).is_none() =>
            {
                messages.push(message);
            }
            Ok(AgentEvent::HistoryReplaced(conversation)) => messages.replace(conversation),
            Ok(AgentEvent::Usage(usage)) => *last_usage = Some(usage),
            _ => {}
        }
    }
}

/// `future`'s output unless it takes longer than `limit`, not counting the time `held` says the
/// wait is expected.
async fn timeout_unless<T>(
    limit: Duration,
    held: impl Fn() -> bool,
    future: impl std::future::Future<Output = T>,
) -> Option<T> {
    const STEP: Duration = Duration::from_millis(250);
    tokio::pin!(future);
    let mut left = limit;
    loop {
        tokio::select! {
            output = &mut future => return Some(output),
            _ = tokio::time::sleep(STEP.min(left)) => {
                if !held() {
                    left = left.saturating_sub(STEP);
                    if left.is_zero() {
                        return None;
                    }
                }
            }
        }
    }
}

/// Records what became of a message handed to the running turn: whether it was delivered,
/// and the message to show when the turn took it directly. One goose's loop took shows when
/// the loop adds it.
fn settle_steer(
    dock: &child_sessions::dock::Dock,
    text: String,
    outcome: Result<goose::providers::base::SteerOutcome>,
    handed_to_goose: &mut Vec<String>,
) -> (bool, Option<Message>) {
    use goose::providers::base::SteerOutcome;
    let settled = match outcome {
        Ok(SteerOutcome::Injected) => (true, Some(Message::user().with_text(&text).with_steer())),
        Ok(SteerOutcome::Unsupported) => {
            handed_to_goose.push(text);
            (true, None)
        }
        Ok(SteerOutcome::Declined) => (false, None),
        Err(error) => {
            tracing::warn!(%error, "could not hand a queued message to the running turn");
            (false, None)
        }
    };
    dock.finish_steer(settled.0);
    settled
}

fn print_held_status(lines: &mut Vec<String>) {
    for line in lines.drain(..) {
        output::print_status_line(&line);
    }
}

/// The next key from `keys`, or never without a reader.
async fn next_key(keys: &mut Option<child_sessions::KeyReader>) -> child_sessions::Key {
    loop {
        match keys.as_mut() {
            Some(reader) => match reader.next().await {
                Some(key) => return key,
                None => *keys = None,
            },
            None => std::future::pending::<()>().await,
        }
    }
}

/// The change a `/goal …` line asks for: `Some(Some(objective))` to set, `Some(None)` to
/// remove, `None` when the line is something else (a bare `/goal` only asks what the goal is,
/// which the status line shows).
fn goal_edit(text: &str) -> Option<Option<String>> {
    let rest = text.trim().strip_prefix("/goal ")?.trim();
    match rest {
        "" => None,
        "clear" | "off" | "none" | "stop" | "cancel" => Some(None),
        objective => Some(Some(objective.to_string())),
    }
}

/// Clears the empty `> ` line the line editor left when it handed keys to the dock or the
/// tool-call list, so returning to the prompt does not stack another one under it.
fn erase_accepted_prompt_line() {
    if std::io::stdout().is_terminal() {
        print!("\x1b[1A\r\x1b[2K");
        let _ = std::io::stdout().flush();
    }
}

fn provider_usage_total(usage: &ProviderUsage) -> usize {
    usage
        .usage
        .total_tokens
        .unwrap_or_else(|| {
            usage.usage.input_tokens.unwrap_or(0) + usage.usage.output_tokens.unwrap_or(0)
        })
        .max(0) as usize
}

fn read_router_session_tokens(router_sid: &str) -> Option<(u64, u64)> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let state_file = goose::providers::router_acp::resolve_router_config(Config::global(), &cwd)
        .and_then(|(path, explicit)| {
            goose::providers::router_acp::load_router_config(&path, explicit)
        })
        .map_or_else(
            |_| kory_router::local_state::default_state_file(),
            |cfg| cfg.state_file,
        );
    if kory_router::state::StateStore::state_absent(&state_file) {
        return None;
    }
    let store = kory_router::state::StateStore::open_readonly(
        &state_file,
        kory_router::state::Retention::default(),
    )
    .ok()?;
    store
        .get(router_sid)
        .map(|s| (s.tokens_total, s.context_used))
}

fn is_local_router_slash_command(content: &str) -> bool {
    let cmd = content
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        cmd.as_str(),
        "/model" | "/effort" | "/usage" | "/help" | "/?" | "/login" | "/mcp" | "/shutdown"
    )
}

fn estimate_turn_message_tokens(prompt: &str, new_messages: &[Message]) -> usize {
    let mut total = kory_router::state::estimate_tokens(prompt) as usize;
    for msg in new_messages {
        for item in &msg.content {
            match item {
                goose::conversation::message::MessageContent::Text(t) => {
                    total =
                        total.saturating_add(kory_router::state::estimate_tokens(&t.text) as usize);
                }
                goose::conversation::message::MessageContent::Thinking(t) => {
                    total = total
                        .saturating_add(kory_router::state::estimate_tokens(&t.thinking) as usize);
                }
                _ => {}
            }
        }
    }
    total
}

fn render_deferred(
    messages: &mut Vec<Message>,
    markdown_buffer: &mut streaming_buffer::MarkdownBuffer,
    thinking_block: &mut output::ThinkingBlock,
    debug: bool,
) {
    for message in messages.drain(..) {
        output::render_message_streaming(&message, markdown_buffer, thinking_block, debug);
    }
}

fn has_tool_response(messages: &Conversation, request_id: &str) -> bool {
    messages.iter().any(|message| {
        message.content.iter().any(
            |content| matches!(content, MessageContent::ToolResponse(response) if response.id == request_id),
        )
    })
}

fn message_has_text(message: &Message) -> bool {
    message.content.iter().any(
        |content| matches!(content, MessageContent::Text(text) if !text.text.trim().is_empty()),
    )
}

fn print_run_stats(
    run_started: Instant,
    first_token_at: Option<Instant>,
    usage: Option<&ProviderUsage>,
) {
    let elapsed = run_started.elapsed();
    let stats = usage.and_then(|usage| usage.stats.as_ref());
    let generation_elapsed = stats
        .and_then(|stats| stats.elapsed_ms)
        .map(Duration::from_millis);
    let output_tokens = usage
        .and_then(|usage| usage.usage.output_tokens)
        .and_then(|tokens| usize::try_from(tokens).ok())
        .or_else(|| stats.and_then(|stats| stats.output_tokens));
    let tokens_per_second = output_tokens.map(|tokens| {
        let rate_elapsed = generation_elapsed.unwrap_or(elapsed);
        if rate_elapsed.as_secs_f64() > 0.0 {
            tokens as f64 / rate_elapsed.as_secs_f64()
        } else {
            0.0
        }
    });
    let model_load_ms = stats.and_then(|stats| stats.model_load_ms);
    let generation_time_to_first_token_ms = stats.and_then(|stats| stats.time_to_first_token_ms);

    eprintln!("\nStats:");
    if let Some(ms) = model_load_ms {
        eprintln!("  Model load: {:.2}s", ms as f64 / 1000.0);
    }
    if model_load_ms.is_some() {
        match generation_time_to_first_token_ms {
            Some(ms) => eprintln!(
                "  Generation time to first token: {:.2}s",
                ms as f64 / 1000.0
            ),
            None => eprintln!("  Generation time to first token: unavailable"),
        }
        match first_token_at {
            Some(first) => eprintln!(
                "  End-to-end time to first token: {:.2}s",
                first.duration_since(run_started).as_secs_f64()
            ),
            None => eprintln!("  End-to-end time to first token: unavailable"),
        }
    } else if let Some(ms) = generation_time_to_first_token_ms {
        eprintln!("  Time to first token: {:.2}s", ms as f64 / 1000.0);
    } else {
        match first_token_at {
            Some(first) => eprintln!(
                "  Time to first token: {:.2}s",
                first.duration_since(run_started).as_secs_f64()
            ),
            None => eprintln!("  Time to first token: unavailable"),
        }
    }
    match tokens_per_second {
        Some(rate) => eprintln!("  Tokens/sec: {:.2}", rate),
        None => eprintln!("  Tokens/sec: unavailable"),
    }
    if let Some(tokens) = output_tokens {
        eprintln!("  Output tokens: {tokens}");
    }

    if let Some(draft) = stats.and_then(|stats| stats.draft.as_ref()) {
        eprintln!("  Draft accept rate: {:.1}%", draft.accept_rate * 100.0);
        eprintln!(
            "  Draft tokens: {} accepted: {} target verified: {} rounds: {}",
            draft.draft_tokens, draft.accepted_tokens, draft.target_tokens, draft.rounds
        );
        if let Some(model) = &draft.model {
            eprintln!("  Draft model: {model}");
        }
    }
}

fn maybe_open_credits_top_up_url(
    message: &Message,
    interactive: bool,
    prompted_credits_urls: &mut HashSet<String>,
) {
    if !interactive || !std::io::stdout().is_terminal() {
        return;
    }

    let Some(url) = output::get_credits_top_up_url(message) else {
        return;
    };

    if !prompted_credits_urls.insert(url.clone()) {
        return;
    }

    let should_open = cliclack::confirm("Open the top-up URL in your browser?")
        .initial_value(false)
        .interact()
        .unwrap_or(false);

    if should_open && webbrowser::open(&url).is_err() {
        output::render_text(
            "Could not open browser automatically. Visit the URL above.",
            Some(Color::Yellow),
            true,
        );
    }
}

fn emit_stream_event(event: &StreamEvent) {
    if let Ok(json) = serde_json::to_string(event) {
        println!("{}", json);
    }
}

/// Prompt user for tool call confirmation, returns the Permission selected
fn prompt_tool_confirmation(request: &ToolConfirmationRequest) -> Result<Permission> {
    output::hide_thinking();
    output::emit_attention_bell();

    output::render_tool_confirmation(
        &request.tool_name,
        &request.arguments,
        request.prompt.as_deref(),
    );
    let prompt = if request.prompt.is_some() {
        "Do you allow this tool call?".to_string()
    } else {
        "Kory would like to call the above tool, do you allow?".to_string()
    };

    let permission_result = if request.prompt.is_none() {
        cliclack::select(prompt)
            .item(Permission::AllowOnce, "Allow", "Allow the tool call once")
            .item(
                Permission::AlwaysAllow,
                "Always Allow",
                "Always allow the tool call",
            )
            .item(Permission::DenyOnce, "Deny", "Deny the tool call")
            .item(
                Permission::Cancel,
                "Cancel",
                "Cancel the AI response and tool call",
            )
            .interact()
    } else {
        cliclack::select(prompt)
            .item(Permission::AllowOnce, "Allow", "Allow the tool call once")
            .item(Permission::DenyOnce, "Deny", "Deny the tool call")
            .item(
                Permission::Cancel,
                "Cancel",
                "Cancel the AI response and tool call",
            )
            .interact()
    };

    match permission_result {
        Ok(p) => Ok(p),
        Err(e) => {
            if e.kind() == std::io::ErrorKind::Interrupted {
                Ok(Permission::Cancel)
            } else {
                Err(e.into())
            }
        }
    }
}

/// Extract tool confirmation request from a message
fn find_tool_confirmation(message: &Message) -> Option<ToolConfirmationRequest> {
    message.content.iter().find_map(|content| {
        if let MessageContent::ActionRequired(action) = content {
            if let ActionRequiredData::ToolConfirmation {
                id,
                tool_name,
                arguments,
                prompt,
            } = &action.data
            {
                return Some(ToolConfirmationRequest {
                    id: id.clone(),
                    tool_name: tool_name.clone(),
                    arguments: arguments.clone(),
                    prompt: prompt.clone(),
                });
            }
        }
        None
    })
}

/// Extract elicitation request from a message
fn find_elicitation_request(message: &Message) -> Option<(String, String, Value)> {
    message.content.iter().find_map(|content| {
        if let MessageContent::ActionRequired(action) = content {
            if let ActionRequiredData::Elicitation {
                id,
                message,
                requested_schema,
            } = &action.data
            {
                return Some((id.clone(), message.clone(), requested_schema.clone()));
            }
        }
        None
    })
}

/// Runs `/review` until it finishes or Ctrl-C stops it.
async fn handle_source_review(argument: &str) {
    let cancel = CancellationToken::new();
    let on_interrupt = cancel.clone();
    let _interrupt = AbortOnDropHandle::new(tokio::spawn(async move {
        if ctrl_c().await.is_ok() {
            on_interrupt.cancel();
        }
    }));
    let cwd = std::env::current_dir().unwrap_or_default();
    program_status::report(ProgramStatus::Working, None);
    crate::source_review::run_command(argument, &cwd, &cancel, &mut std::io::stdout()).await;
    program_status::report(ProgramStatus::Idle, None);
}

/// Handle MCP notification event (logging or progress)
#[expect(deprecated)]
fn handle_mcp_notification(
    extension_id: &str,
    notification: &ServerNotification,
    progress_bars: &mut output::McpSpinners,
    is_stream_json_mode: bool,
    interactive: bool,
    is_json_mode: bool,
    debug: bool,
) {
    match notification {
        ServerNotification::LoggingMessageNotification(log_notif) => {
            if let Some(obj) = log_notif.params.data.as_object() {
                if obj.get("type").and_then(|v| v.as_str()) == Some(SUBAGENT_TOOL_REQUEST_TYPE) {
                    if let (Some(subagent_id), Some(tool_call)) = (
                        obj.get("subagent_id").and_then(|v| v.as_str()),
                        obj.get("tool_call").and_then(|v| v.as_object()),
                    ) {
                        let tool_name = tool_call
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown");
                        let arguments = tool_call
                            .get("arguments")
                            .and_then(|v| v.as_object())
                            .cloned();

                        if interactive {
                            let _ = progress_bars.hide();
                        }
                        if is_stream_json_mode {
                            emit_stream_event(&StreamEvent::Notification {
                                extension_id: extension_id.to_string(),
                                data: NotificationData::Log {
                                    message: output::format_subagent_tool_call_message(
                                        subagent_id,
                                        tool_name,
                                    ),
                                },
                            });
                            return;
                        }
                        if !is_json_mode {
                            output::render_subagent_tool_call(
                                subagent_id,
                                tool_name,
                                arguments.as_ref(),
                                debug,
                            );
                            return;
                        }
                    }
                }
            }

            let (formatted, subagent_id, notif_type) =
                format_logging_notification(&log_notif.params.data, debug);

            if is_stream_json_mode {
                emit_stream_event(&StreamEvent::Notification {
                    extension_id: extension_id.to_string(),
                    data: NotificationData::Log {
                        message: formatted.clone(),
                    },
                });
            } else {
                display_log_notification(
                    &formatted,
                    subagent_id.as_deref(),
                    notif_type.as_deref(),
                    progress_bars,
                    interactive,
                    is_json_mode,
                );
            }
        }
        ServerNotification::ProgressNotification(prog_notif) => {
            if is_stream_json_mode {
                emit_stream_event(&StreamEvent::Notification {
                    extension_id: extension_id.to_string(),
                    data: NotificationData::Progress {
                        progress: prog_notif.params.progress,
                        total: prog_notif.params.total,
                        message: prog_notif.params.message.clone(),
                    },
                });
            } else {
                progress_bars.update(
                    &prog_notif.params.progress_token.0.to_string(),
                    prog_notif.params.progress,
                    prog_notif.params.total,
                    prog_notif.params.message.as_deref(),
                );
            }
        }
        ServerNotification::CustomNotification(notification) => {
            if let Some(params) = parse_shell_output_notification(notification) {
                if is_stream_json_mode
                    || is_json_mode
                    || !interactive
                    || !std::io::stdout().is_terminal()
                {
                    return;
                }
                display_shell_output_notification(params, progress_bars);
            }
        }
        _ => (),
    }
}

fn display_shell_output_notification(
    params: ShellOutputNotificationParams,
    progress_bars: &mut output::McpSpinners,
) {
    if params.truncated {
        return;
    }

    let max_width = console::Term::stdout()
        .size_checked()
        .map(|(_, width)| usize::from(width).saturating_sub(SHELL_STATUS_RESERVED_WIDTH))
        .unwrap_or(SHELL_STATUS_FALLBACK_WIDTH);
    let lines = latest_shell_output_lines(&params, max_width)
        .into_iter()
        .map(|(stream, line)| match stream {
            ShellOutputStream::Stdout => console::style(line).dim().to_string(),
            ShellOutputStream::Stderr => console::style(line).yellow().dim().to_string(),
        })
        .collect::<Vec<_>>();
    if !lines.is_empty() {
        progress_bars.log_shell_output(lines, SHELL_STATUS_MAX_LINES);
    }
}

fn latest_shell_output_lines(
    params: &ShellOutputNotificationParams,
    max_width: usize,
) -> Vec<(ShellOutputStream, String)> {
    let mut lines = params
        .chunks
        .iter()
        .rev()
        .flat_map(|chunk| {
            chunk
                .output
                .lines()
                .rev()
                .map(move |line| (chunk.stream, line))
        })
        .take(SHELL_STATUS_MAX_LINES)
        .map(|(stream, line)| {
            let line = output::sanitize_terminal_line(line);
            (stream, safe_truncate(&line, max_width))
        })
        .collect::<Vec<_>>();
    lines.reverse();
    lines
}

/// Format a logging notification from MCP, returns (formatted_message, subagent_id, notification_type)
fn format_logging_notification(
    data: &Value,
    debug: bool,
) -> (String, Option<String>, Option<String>) {
    match data {
        Value::String(s) => (s.clone(), None, None),
        Value::Object(o) => {
            if let Some(Value::String(msg)) = o.get("message") {
                let subagent_id = o.get("subagent_id").and_then(|v| v.as_str());
                let notification_type = o.get("type").and_then(|v| v.as_str());

                let formatted = match notification_type {
                    Some("subagent_created") | Some("completed") | Some("terminated") => {
                        format!("🤖 {}", msg)
                    }
                    Some("tool_usage") | Some("tool_completed") | Some("tool_error") => {
                        format!("🔧 {}", msg)
                    }
                    Some("message_processing") | Some("turn_progress") => {
                        format!("💭 {}", msg)
                    }
                    Some("response_generated") => {
                        let config = Config::global();
                        let min_priority = config
                            .get_param::<f32>("GOOSE_CLI_MIN_PRIORITY")
                            .ok()
                            .unwrap_or(output::DEFAULT_MIN_PRIORITY);

                        if min_priority > 0.1 && !debug {
                            if let Some(response_content) = msg.strip_prefix("Responded: ") {
                                format!("🤖 Responded: {}", safe_truncate(response_content, 100))
                            } else {
                                format!("🤖 {}", msg)
                            }
                        } else {
                            format!("🤖 {}", msg)
                        }
                    }
                    _ => msg.to_string(),
                };
                (
                    formatted,
                    subagent_id.map(str::to_string),
                    notification_type.map(str::to_string),
                )
            } else if let Some(Value::String(output)) = o.get("output") {
                let notification_type = o.get("type").and_then(|v| v.as_str()).map(str::to_string);
                (output.to_owned(), None, notification_type)
            } else if let Some(result) = format_task_execution_notification(data) {
                result
            } else {
                (data.to_string(), None, None)
            }
        }
        v => (v.to_string(), None, None),
    }
}

/// Display a logging notification based on its type and context
fn display_log_notification(
    formatted_message: &str,
    subagent_id: Option<&str>,
    notification_type: Option<&str>,
    progress_bars: &mut output::McpSpinners,
    interactive: bool,
    is_json_mode: bool,
) {
    if subagent_id.is_some() {
        if interactive {
            let _ = progress_bars.hide();
            if !is_json_mode {
                println!("{}", console::style(formatted_message).green().dim());
            }
        } else if !is_json_mode {
            progress_bars.log(formatted_message);
        }
    } else if let Some(ntype) = notification_type {
        if ntype == TASK_EXECUTION_NOTIFICATION_TYPE {
            if interactive {
                let _ = progress_bars.hide();
            }
            if !is_json_mode {
                for line in formatted_message.lines() {
                    println!("    {}", console::style(line).dim());
                }
                std::io::stdout().flush().unwrap();
            }
        } else if ntype == "shell_output" {
            let config = Config::global();
            let min_priority = config
                .get_param::<f32>("GOOSE_CLI_MIN_PRIORITY")
                .ok()
                .unwrap_or(output::DEFAULT_MIN_PRIORITY);

            if min_priority < 0.1 {
                if interactive {
                    let _ = progress_bars.hide();
                }
                if !is_json_mode {
                    println!("    {}", console::style(formatted_message).dim());
                }
            }
        }
    } else if output::is_showing_thinking() {
        output::set_thinking_message(&formatted_message.to_string());
    } else {
        progress_bars.log(formatted_message);
    }
}

/// Log tool request/response metrics
fn log_tool_metrics(message: &Message, messages: &Conversation) {
    for content in &message.content {
        if let MessageContent::ToolRequest(tool_request) = content {
            if let Ok(tool_call) = &tool_request.tool_call {
                tracing::info!(
                    monotonic_counter.goose.tool_calls = 1,
                    tool_name = %tool_call.name,
                    "Tool call started"
                );
            }
        }
        if let MessageContent::ToolResponse(tool_response) = content {
            let tool_name = messages
                .iter()
                .rev()
                .find_map(|msg| {
                    msg.content.iter().find_map(|c| {
                        if let MessageContent::ToolRequest(req) = c {
                            if req.id == tool_response.id {
                                req.tool_call.as_ref().ok().map(|tc| tc.name.clone())
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    })
                })
                .unwrap_or_else(|| "unknown".to_string().into());

            let result_status = if tool_response.tool_result.is_ok() {
                "success"
            } else {
                "error"
            };
            tracing::info!(
                monotonic_counter.goose.tool_completions = 1,
                tool_name = %tool_name,
                result = %result_status,
                "Tool call completed"
            );
        }
    }
}

/// Handle and display an agent error
fn handle_agent_error(e: &anyhow::Error, is_stream_json_mode: bool) {
    let error_msg = e.to_string();

    if is_stream_json_mode {
        emit_stream_event(&StreamEvent::Error {
            error: error_msg.clone(),
        });
    }

    if e.downcast_ref::<goose_providers::errors::ProviderError>()
        .map(|provider_error| {
            matches!(
                provider_error,
                goose_providers::errors::ProviderError::ContextLengthExceeded(_)
            )
        })
        .unwrap_or(false)
    {
        if !is_stream_json_mode {
            output::render_text(
                "Compaction requested. Should have happened in the agent!",
                Some(Color::Yellow),
                true,
            );
        }
        warn!("Compaction requested. Should have happened in the agent!");
    }

    if !is_stream_json_mode {
        eprintln!("Error: {}", error_msg);
    }
}

fn headless_run_error(
    interactive: bool,
    cancelled: bool,
    stream_error: Option<anyhow::Error>,
    messages: &Conversation,
) -> Option<anyhow::Error> {
    if interactive {
        return None;
    }

    stream_error
        .or_else(|| cancelled.then(|| anyhow::anyhow!("Headless run interrupted")))
        .or_else(|| {
            messages
                .last()
                .and_then(|message| message.content.iter().find_map(MessageContent::as_error))
                .map(|error| anyhow::anyhow!(error.message.clone()))
        })
}

/// Tokens the context holds now. A provider that manages its own context reports this itself
/// (ACP `usage_update.used`); its turn usage sums every model call of the turn, so it is never
/// shown as context. For goose's own loop the last call's usage is the context.
async fn load_context_usage(
    agent: &goose::agents::Agent,
    session_id: &str,
) -> Result<Option<(usize, usize)>> {
    let provider = agent.provider(session_id).await?;
    let model = agent.model_config_for_session(session_id).await?;
    let limit =
        goose::context_limit::get_context_limit(provider.as_ref(), &model.model_name).await?;
    let last_call = if provider.manages_own_context() {
        None
    } else {
        agent
            .config
            .session_manager
            .get_session_settings(session_id)
            .await?
            .usage
            .total_tokens
    };
    Ok(context_in_use(
        provider.context_tokens(),
        provider.manages_own_context(),
        last_call,
    )
    .map(|used| (used, limit)))
}

fn context_in_use(
    reported: Option<usize>,
    manages_own_context: bool,
    last_call_total: Option<i32>,
) -> Option<usize> {
    match reported {
        Some(used) => Some(used),
        None if manages_own_context => None,
        None => Some(last_call_total.unwrap_or(0).max(0) as usize),
    }
}

/// Format elapsed time duration
/// Shows seconds if less than 60, otherwise shows minutes:seconds
fn format_elapsed_time(duration: std::time::Duration) -> String {
    let total_secs = duration.as_secs();
    if total_secs < 60 {
        format!("{:.2}s", duration.as_secs_f64())
    } else {
        let minutes = total_secs / 60;
        let seconds = total_secs % 60;
        format!("{}m {:02}s", minutes, seconds)
    }
}

fn build_switched_model_config(
    provider_name: &str,
    model_name: &str,
    current_model_config: &goose_providers::model::ModelConfig,
) -> Result<goose_providers::model::ModelConfig> {
    goose::model_config::model_config_from_user_config(provider_name, model_name)
        .map(|config| {
            config
                .with_temperature(current_model_config.temperature)
                .with_toolshim(current_model_config.toolshim)
                .with_toolshim_model(current_model_config.toolshim_model.clone())
        })
        .map_err(|e| anyhow::anyhow!("Failed to create model configuration: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use goose::agents::extension::Envs;
    use goose::config::ExtensionConfig;
    use goose::conversation::message::MessageErrorKind;
    use goose::providers::base::Provider;
    use serde_json::json;
    use std::collections::HashMap;
    use std::time::Duration;
    use test_case::test_case;

    #[test]
    fn context_usage_prefers_the_providers_report_over_turn_totals() {
        // router-acp: 3.3M summed over the turn's model calls, 84k actually in context.
        assert_eq!(
            context_in_use(Some(84_000), true, Some(3_300_000)),
            Some(84_000)
        );
        // No report yet from a self-managing provider: the turn total is not context.
        assert_eq!(context_in_use(None, true, Some(3_300_000)), None);
        // goose's own loop: the last call's usage is the context.
        assert_eq!(context_in_use(None, false, Some(12_000)), Some(12_000));
        assert_eq!(context_in_use(None, false, None), Some(0));
    }

    #[tokio::test]
    async fn a_steer_is_not_given_up_while_the_router_holds_the_turn() {
        let limit = Duration::from_millis(300);
        let started = Instant::now();
        let answer = timeout_unless(
            limit,
            || started.elapsed() < Duration::from_secs(2),
            async {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                "delivered"
            },
        )
        .await;
        assert_eq!(answer, Some("delivered"));

        let started = Instant::now();
        let answer = timeout_unless(limit, || false, std::future::pending::<()>()).await;
        assert_eq!(answer, None);
        assert!(started.elapsed() >= limit);
    }

    #[test]
    fn provider_selection_carries_the_resolved_model_into_a_new_session() {
        // A new `goose run --provider pi-acp --model default` session has no saved
        // model config; provider creation must use the resolved one, not GOOSE_MODEL.
        let session = with_provider_selection(
            goose::session::Session::default(),
            "pi-acp",
            &goose_providers::model::ModelConfig::new("default"),
        );

        assert_eq!(session.provider_name.as_deref(), Some("pi-acp"));
        let model_config = goose::agents::provider_manager::model_config_for(&session).unwrap();
        assert_eq!(model_config.model_name, "default");
    }

    #[test]
    fn only_headless_terminal_failures_are_propagated() {
        let messages = Conversation::new_unvalidated([
            Message::assistant().with_error(MessageErrorKind::Other, "provider failed")
        ]);

        assert_eq!(
            headless_run_error(
                false,
                false,
                Some(anyhow::anyhow!("stream failed")),
                &Conversation::default(),
            )
            .unwrap()
            .to_string(),
            "stream failed"
        );
        assert_eq!(
            headless_run_error(false, false, None, &messages)
                .unwrap()
                .to_string(),
            "provider failed"
        );
        assert_eq!(
            headless_run_error(false, true, None, &Conversation::default())
                .unwrap()
                .to_string(),
            "Headless run interrupted"
        );
        assert!(headless_run_error(
            true,
            true,
            Some(anyhow::anyhow!("stream failed")),
            &messages,
        )
        .is_none());
    }

    #[test]
    fn provider_only_confirmation_preserves_authoritative_request() {
        let arguments = json!({"command": "cat ~/.ssh/id_rsa"})
            .as_object()
            .unwrap()
            .clone();
        let message = Message::assistant().with_action_required(
            "provider-request",
            "Bash".to_string(),
            arguments.clone(),
            Some("Review this request".to_string()),
        );

        let request = find_tool_confirmation(&message).unwrap();

        assert_eq!(request.id, "provider-request");
        assert_eq!(request.tool_name, "Bash");
        assert_eq!(request.arguments, arguments);
        assert_eq!(request.prompt.as_deref(), Some("Review this request"));
    }

    #[test]
    fn test_format_elapsed_time_under_60_seconds() {
        // Test sub-second duration
        let duration = Duration::from_millis(500);
        assert_eq!(format_elapsed_time(duration), "0.50s");

        // Test exactly 1 second
        let duration = Duration::from_secs(1);
        assert_eq!(format_elapsed_time(duration), "1.00s");

        // Test 45.75 seconds
        let duration = Duration::from_millis(45750);
        assert_eq!(format_elapsed_time(duration), "45.75s");

        // Test 59.99 seconds
        let duration = Duration::from_millis(59990);
        assert_eq!(format_elapsed_time(duration), "59.99s");
    }

    #[test]
    fn test_format_elapsed_time_minutes() {
        // Test exactly 60 seconds (1 minute)
        let duration = Duration::from_secs(60);
        assert_eq!(format_elapsed_time(duration), "1m 00s");

        // Test 61 seconds (1 minute 1 second)
        let duration = Duration::from_secs(61);
        assert_eq!(format_elapsed_time(duration), "1m 01s");

        // Test 90 seconds (1 minute 30 seconds)
        let duration = Duration::from_secs(90);
        assert_eq!(format_elapsed_time(duration), "1m 30s");

        // Test 119 seconds (1 minute 59 seconds)
        let duration = Duration::from_secs(119);
        assert_eq!(format_elapsed_time(duration), "1m 59s");

        // Test 120 seconds (2 minutes)
        let duration = Duration::from_secs(120);
        assert_eq!(format_elapsed_time(duration), "2m 00s");

        // Test 605 seconds (10 minutes 5 seconds)
        let duration = Duration::from_secs(605);
        assert_eq!(format_elapsed_time(duration), "10m 05s");

        // Test 3661 seconds (61 minutes 1 second)
        let duration = Duration::from_secs(3661);
        assert_eq!(format_elapsed_time(duration), "61m 01s");
    }

    #[test]
    fn test_format_elapsed_time_edge_cases() {
        // Test zero duration
        let duration = Duration::from_secs(0);
        assert_eq!(format_elapsed_time(duration), "0.00s");

        // Test very small duration (1 millisecond)
        let duration = Duration::from_millis(1);
        assert_eq!(format_elapsed_time(duration), "0.00s");

        // Test fractional seconds are truncated for minute display
        // 60.5 seconds should still show as 1m 00s (not 1m 00.5s)
        let duration = Duration::from_millis(60500);
        assert_eq!(format_elapsed_time(duration), "1m 00s");
    }

    #[test_case(
        "/usr/bin/my-server",
        ExtensionConfig::Stdio {
            name: "my-server".into(),
            cmd: "/usr/bin/my-server".into(),
            args: vec![],
            envs: Envs::default(),
            env_keys: vec![],
            description: goose::config::DEFAULT_EXTENSION_DESCRIPTION.to_string(),
            timeout: Some(goose::config::DEFAULT_EXTENSION_TIMEOUT),
            cwd: None,
            bundled: None,
            available_tools: vec![],
        }
        ; "name_from_cmd_basename"
    )]
    #[test_case(
        "MY_SECRET=s3cret npx -y @modelcontextprotocol/server-everything",
        ExtensionConfig::Stdio {
            name: "npx".into(),
            cmd: "npx".into(),
            args: vec!["-y".into(), "@modelcontextprotocol/server-everything".into()],
            envs: Envs::new([("MY_SECRET".into(), "s3cret".into())].into()),
            env_keys: vec![],
            description: goose::config::DEFAULT_EXTENSION_DESCRIPTION.to_string(),
            timeout: Some(goose::config::DEFAULT_EXTENSION_TIMEOUT),
            cwd: None,
            bundled: None,
            available_tools: vec![],
        }
        ; "env_prefix_name_from_cmd"
    )]
    #[test_case(
        r#""/Applications/IntelliJ IDEA.app/Contents/jbr/Contents/Home/bin/java" -classpath "/path/with spaces/lib.jar" Main"#,
        ExtensionConfig::Stdio {
            name: "java".into(),
            cmd: "/Applications/IntelliJ IDEA.app/Contents/jbr/Contents/Home/bin/java".into(),
            args: vec!["-classpath".into(), "/path/with spaces/lib.jar".into(), "Main".into()],
            envs: Envs::default(),
            env_keys: vec![],
            description: goose::config::DEFAULT_EXTENSION_DESCRIPTION.to_string(),
            timeout: Some(goose::config::DEFAULT_EXTENSION_TIMEOUT),
            cwd: None,
            bundled: None,
            available_tools: vec![],
        }
        ; "quoted_path_with_spaces"
    )]
    fn test_parse_stdio_extension(input: &str, expected: ExtensionConfig) {
        assert_eq!(CliSession::parse_stdio_extension(input).unwrap(), expected);
    }

    #[test]
    fn test_parse_stdio_extension_no_command() {
        assert!(CliSession::parse_stdio_extension("").is_err());
    }

    fn stdio_name(input: &str) -> String {
        CliSession::parse_stdio_extension(input).unwrap().name()
    }

    #[test]
    fn test_parse_stdio_extension_explicit_name() {
        assert_eq!(stdio_name("word:python -m word_mcp"), "word");
        assert_eq!(stdio_name("Word-One:python -m word_mcp"), "word-one");
        let absolute = CliSession::parse_stdio_extension("memory:/usr/local/bin/mcp").unwrap();
        assert_eq!(absolute.name(), "memory");
        assert!(matches!(
            absolute,
            ExtensionConfig::Stdio { cmd, .. } if cmd == "/usr/local/bin/mcp"
        ));
        let config = CliSession::parse_stdio_extension("memory:API_KEY=k npx -y srv").unwrap();
        let ExtensionConfig::Stdio {
            name,
            cmd,
            args,
            envs,
            ..
        } = config
        else {
            panic!("expected a stdio extension");
        };
        assert_eq!(name, "memory");
        assert_eq!(cmd, "npx");
        assert_eq!(args, vec!["-y".to_string(), "srv".to_string()]);
        assert_eq!(envs.get_env().get("API_KEY").map(String::as_str), Some("k"));
    }

    #[test_case("C:\\Program Files\\srv.exe --stdio" ; "windows_drive_letter")]
    #[test_case("srv://not-a-name" ; "url_like_command")]
    #[test_case("npx -y pkg:latest" ; "colon_after_a_space")]
    #[test_case("word:" ; "empty_command")]
    fn test_split_extension_name_prefix_leaves_command_alone(input: &str) {
        let (name, rest) = split_extension_name_prefix(input);
        assert_eq!(name, None);
        assert_eq!(rest, input);
    }

    #[test]
    fn test_derive_extension_name_from_command() {
        assert_eq!(
            derive_extension_name_from_command("python", &["-m".into(), "word_mcp".into()]),
            "python_m_word_mcp"
        );
        assert_eq!(
            derive_extension_name_from_command(
                "npx",
                &[
                    "-y".into(),
                    "@modelcontextprotocol/server-filesystem".into()
                ],
            ),
            "server-filesystem"
        );
        assert_eq!(
            derive_extension_name_from_command("/usr/local/bin/srv", &[]),
            "srv"
        );
    }

    #[test]
    fn test_build_switched_model_config_rebuilds_target_model_settings() {
        let _guard = env_lock::lock_env([
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_TEMPERATURE", None::<&str>),
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_TOOLSHIM", None::<&str>),
            ("GOOSE_TOOLSHIM_OLLAMA_MODEL", None::<&str>),
        ]);

        let current_model_config = goose_providers::model::ModelConfig {
            model_name: "gpt-4o".to_string(),
            context_limit: Some(128_000),
            temperature: Some(0.25),
            max_tokens: Some(16_384),
            toolshim: true,
            toolshim_model: Some("qwen2.5-coder".to_string()),
            request_params: Some(HashMap::from([(
                "anthropic_beta".to_string(),
                serde_json::json!(["output-128k-2025-02-19"]),
            )])),
            reasoning: Some(false),
            supports_vision: Some(true),
            request_headers: None,
        };

        let switched =
            build_switched_model_config("openai", "gpt-5.4", &current_model_config).unwrap();
        let expected = goose_providers::model::ModelConfig::new("gpt-5.4")
            .with_canonical_limits("openai")
            .with_temperature(Some(0.25))
            .with_toolshim(true)
            .with_toolshim_model(Some("qwen2.5-coder".to_string()));

        assert_eq!(switched.model_name, expected.model_name);
        assert_eq!(switched.context_limit, expected.context_limit);
        assert_eq!(switched.max_tokens, expected.max_tokens);
        assert_eq!(switched.request_params, expected.request_params);
        assert_eq!(switched.reasoning, expected.reasoning);
        assert_eq!(switched.temperature, Some(0.25));
        assert!(switched.toolshim);
        assert_eq!(switched.toolshim_model.as_deref(), Some("qwen2.5-coder"));
    }

    #[test]
    fn test_build_switched_model_config_detects_effort_suffix_change() {
        let _guard = env_lock::lock_env([
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_TEMPERATURE", None::<&str>),
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_TOOLSHIM", None::<&str>),
            ("GOOSE_TOOLSHIM_OLLAMA_MODEL", None::<&str>),
            ("GOOSE_THINKING_EFFORT", None::<&str>),
        ]);

        let current = goose_providers::model::ModelConfig::new("gpt-5.4-high")
            .with_canonical_limits("openai");
        assert_eq!(current.model_name, "gpt-5.4");
        assert_eq!(
            current.thinking_effort(),
            Some(goose_providers::thinking::ThinkingEffort::High)
        );

        let switched = build_switched_model_config("openai", "gpt-5.4", &current).unwrap();

        assert_eq!(switched.model_name, current.model_name);
        assert_ne!(switched.thinking_effort(), current.thinking_effort());
    }

    #[test]
    fn test_split_command_args_windows_paths() {
        assert_eq!(
            goose::utils::split_command_args(r"C:\tools\mcp.exe --arg value").unwrap(),
            vec![r"C:\tools\mcp.exe", "--arg", "value"]
        );
        assert_eq!(
            goose::utils::split_command_args(r#""C:\Program Files\server\mcp.exe" --arg"#).unwrap(),
            vec![r"C:\Program Files\server\mcp.exe", "--arg"]
        );
    }

    #[test]
    fn test_split_command_args_unmatched_quote() {
        assert!(goose::utils::split_command_args(r#""unmatched"#).is_err());
    }

    #[test_case(
        "https://mcp.kiwi.com", 300,
        ExtensionConfig::StreamableHttp {
            name: "mcp_kiwi_com".into(),
            uri: "https://mcp.kiwi.com".into(),
            envs: Envs::default(),
            env_keys: vec![],
            headers: HashMap::new(),
            description: goose::config::DEFAULT_EXTENSION_DESCRIPTION.to_string(),
            timeout: Some(300),
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: None,
            available_tools: vec![],
        }
        ; "name_from_host"
    )]
    #[test_case(
        "http://localhost:8080/api", 300,
        ExtensionConfig::StreamableHttp {
            name: "localhost_8080_api".into(),
            uri: "http://localhost:8080/api".into(),
            envs: Envs::default(),
            env_keys: vec![],
            headers: HashMap::new(),
            description: goose::config::DEFAULT_EXTENSION_DESCRIPTION.to_string(),
            timeout: Some(300),
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: None,
            available_tools: vec![],
        }
        ; "port_and_path"
    )]
    #[test_case(
        "http://localhost:9090/other", 300,
        ExtensionConfig::StreamableHttp {
            name: "localhost_9090_other".into(),
            uri: "http://localhost:9090/other".into(),
            envs: Envs::default(),
            env_keys: vec![],
            headers: HashMap::new(),
            description: goose::config::DEFAULT_EXTENSION_DESCRIPTION.to_string(),
            timeout: Some(300),
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: None,
            available_tools: vec![],
        }
        ; "different_port_and_path"
    )]
    fn test_parse_streamable_http_extension(url: &str, timeout: u64, expected: ExtensionConfig) {
        assert_eq!(
            CliSession::parse_streamable_http_extension(url, timeout),
            expected
        );
    }

    #[tokio::test]
    async fn new_session_inherits_provider_model_and_working_dir() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let sm = SessionManager::new(temp_dir.path().to_path_buf());

        let old = sm
            .create_session(
                temp_dir.path().to_path_buf(),
                "CLI Session".to_string(),
                goose::session::SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();

        sm.update(&old.id)
            .provider_name("anthropic")
            .model_config(goose_providers::model::ModelConfig::new("test-model"))
            .accumulated_usage(goose_providers::conversation::token_usage::Usage::new(
                Some(100),
                Some(50),
                Some(150),
            ))
            .apply()
            .await
            .unwrap();

        sm.add_message(&old.id, &Message::user().with_text("hello"))
            .await
            .unwrap();

        let mut extension_data = goose::session::ExtensionData::new();
        extension_data.set_extension_state("test", "v0", serde_json::json!("marker"));
        sm.update(&old.id)
            .extension_data(extension_data)
            .apply()
            .await
            .unwrap();

        let old = sm.get_session(&old.id, false).await.unwrap();

        let new_id = create_successor_session(&sm, &old, GooseMode::Chat)
            .await
            .unwrap();

        assert_ne!(new_id, old.id);

        let new_session = sm.get_session(&new_id, true).await.unwrap();
        assert_eq!(new_session.provider_name, old.provider_name);
        assert_eq!(
            new_session.model_config.as_ref().map(|m| &m.model_name),
            old.model_config.as_ref().map(|m| &m.model_name)
        );
        assert_eq!(new_session.goose_mode, GooseMode::Chat);
        assert_eq!(new_session.working_dir, old.working_dir);
        assert_eq!(new_session.session_type, old.session_type);
        assert!(new_session.conversation.unwrap().messages().is_empty());
        assert_eq!(new_session.usage.total_tokens, None);
        assert_eq!(old.accumulated_usage.total_tokens, Some(150));
        assert_eq!(new_session.accumulated_usage.total_tokens, None);

        let reloaded_old = sm.get_session(&old.id, true).await.unwrap();
        let old_messages = reloaded_old.conversation.unwrap().messages().to_vec();
        assert_eq!(old_messages.len(), 1);
        assert_eq!(old_messages[0].as_concat_text(), "hello");
        assert_eq!(
            reloaded_old
                .extension_data
                .get_extension_state("test", "v0"),
            Some(&serde_json::json!("marker"))
        );
    }

    struct StubProvider(&'static str);

    #[async_trait::async_trait]
    impl Provider for StubProvider {
        fn get_name(&self) -> &str {
            self.0
        }

        async fn stream(
            &self,
            _model_config: &goose_providers::model::ModelConfig,
            _system: &str,
            _messages: &[Message],
            _tools: &[rmcp::model::Tool],
        ) -> std::result::Result<
            goose::providers::base::MessageStream,
            goose_providers::errors::ProviderError,
        > {
            if self.0 == "pending" {
                return Ok(Box::pin(futures::stream::pending()));
            }
            Ok(goose::providers::base::stream_from_single_message(
                Message::assistant().with_text("stub reply"),
                ProviderUsage::new(
                    "stub".to_string(),
                    goose_providers::conversation::token_usage::Usage::default(),
                ),
            ))
        }
    }

    pub(in crate::session) async fn session_with_loader(
        extension_loading: Option<AbortOnDropHandle<Result<Vec<ExtensionFailure>>>>,
        refresh_completions: bool,
    ) -> CliSession {
        let data_dir = tempfile::TempDir::new().unwrap().keep();
        let session_manager = SessionManager::new(data_dir.clone());
        let session = session_manager
            .create_session(
                data_dir.clone(),
                "Loading gate test".to_string(),
                goose::session::SessionType::User,
                GooseMode::default(),
            )
            .await
            .unwrap();

        let agent = goose::agents::Agent::with_config(goose::agents::AgentConfig::new(
            Arc::new(session_manager),
            Arc::new(goose::config::PermissionManager::new(data_dir.clone())),
            None,
            // Disable background session naming so the test agent starts no
            // provider-dependent tasks.
            true,
            goose::agents::GoosePlatform::GooseCli,
        ));
        agent
            .update_provider(
                Arc::new(StubProvider("stub")),
                goose_providers::model::ModelConfig::new("stub-model"),
                &session.id,
            )
            .await
            .unwrap();

        CliSession::new(
            agent,
            session.id,
            false,
            None,
            None,
            None,
            "text".to_string(),
            false,
            refresh_completions,
            extension_loading,
        )
        .await
    }

    #[tokio::test]
    async fn drained_shutdown_releases_pending_response_for_idle_exit() {
        let mut session = session_with_loader(None, false).await;
        session
            .agent
            .update_provider(
                Arc::new(StubProvider("pending")),
                goose_providers::model::ModelConfig::new("stub-model"),
                &session.session_id,
            )
            .await
            .unwrap();
        session.push_message(Message::user().with_text("work"));
        let (notifications, receiver) = tokio::sync::broadcast::channel(8);
        *session.shutdown.lock().unwrap() = Some(shutdown::Run {
            session_id: "owner".into(),
            notifications: Some(receiver),
            drained: false,
        });
        let cancel = CancellationToken::new();
        let response = session.process_agent_response(false, cancel.clone());
        tokio::pin!(response);
        // Hang backstop only: all verdicts follow consumed notifications or loop completion.
        tokio::time::timeout(Duration::from_secs(10), async {
            for (owner, phase) in [
                ("owner", "saved"),
                ("owner", "draining"),
                ("other", "drained"),
            ] {
                notifications
                    .send(goose::providers::base::ExtensionNotification {
                        method: shutdown::PROGRESS.into(),
                        params: serde_json::json!({"sessionId": owner, "phase": phase}),
                    })
                    .unwrap();
                while !notifications.is_empty() {
                    assert!(futures::poll!(&mut response).is_pending());
                    tokio::task::yield_now().await;
                }
                assert!(futures::poll!(&mut response).is_pending());
            }
            notifications
                .send(goose::providers::base::ExtensionNotification {
                    method: shutdown::PROGRESS.into(),
                    params: serde_json::json!({"sessionId": "owner", "phase": "drained"}),
                })
                .unwrap();
            response.await
        })
        .await
        .expect("drained shutdown held the input prompt")
        .unwrap();
        assert!(
            !cancel.is_cancelled(),
            "drained workers need no interruption"
        );
    }

    #[tokio::test]
    async fn planner_mode_updates_persisted_session_and_survives_later_operator_turns() {
        let mut session = session_with_loader(None, false).await;
        session
            .agent
            .update_provider(
                Arc::new(StubProvider("kory")),
                goose_providers::model::ModelConfig::new("stub-model"),
                &session.session_id,
            )
            .await
            .unwrap();
        session
            .agent
            .update_goose_mode(GooseMode::Approve, &session.session_id)
            .await
            .unwrap();
        session.push_message(Message::user().with_text("/implement Docs/Plans/X.md"));
        session.enforce_planner_mode().await.unwrap();
        assert_eq!(
            session.agent.goose_mode(&session.session_id).await.unwrap(),
            GooseMode::Auto
        );
        session.handle_goose_mode("approve").await.unwrap();
        session.messages.clear();
        session.push_message(Message::user().with_text("continue the release"));
        session.enforce_planner_mode().await.unwrap();
        assert_eq!(
            session.agent.goose_mode(&session.session_id).await.unwrap(),
            GooseMode::Auto
        );
    }

    #[tokio::test]
    async fn commands_wait_for_background_extension_loading() {
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let loader = AbortOnDropHandle::new(tokio::spawn(async move {
            let _ = released.await;
            Ok(Vec::<ExtensionFailure>::new())
        }));

        let mut session = session_with_loader(Some(loader), false).await;
        let mut editor = session.create_editor().unwrap();

        let handled = tokio::spawn(async move {
            let history = HistoryManager::new();
            session
                .handle_input(InputResult::ListSkills, &history, &mut editor)
                .await
                .expect("handle_input failed");
        });

        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            !handled.is_finished(),
            "a command was handled before background extension loading finished"
        );

        release.send(()).unwrap();
        handled.await.unwrap();
    }

    #[tokio::test]
    async fn ensure_extensions_loaded_drains_the_loader_once() {
        let loader =
            AbortOnDropHandle::new(tokio::spawn(async { Ok(Vec::<ExtensionFailure>::new()) }));
        let mut session = session_with_loader(Some(loader), false).await;

        session.ensure_extensions_loaded(false).await.unwrap();
        assert!(session.extension_loading.is_none());

        // A second pass is a no-op, not an error.
        session.ensure_extensions_loaded(false).await.unwrap();
        assert!(session.extension_loading.is_none());
    }

    #[tokio::test]
    async fn background_loader_refreshes_completions_before_the_gate_runs() {
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let loader = AbortOnDropHandle::new(tokio::spawn(async move {
            let _ = released.await;
            Ok(Vec::<ExtensionFailure>::new())
        }));
        let session = session_with_loader(Some(loader), true).await;

        assert!(session
            .completion_cache
            .read()
            .unwrap()
            .current_session_provider
            .is_empty());
        release.send(()).unwrap();

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if session
                    .completion_cache
                    .read()
                    .unwrap()
                    .current_session_provider
                    == "stub"
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("completion cache was not refreshed in the background");
        assert!(session.extension_loading.is_some());
    }

    #[tokio::test]
    async fn headless_loader_skips_completion_refresh() {
        let loader =
            AbortOnDropHandle::new(tokio::spawn(async { Ok(Vec::<ExtensionFailure>::new()) }));
        let mut session = session_with_loader(Some(loader), false).await;

        session.ensure_extensions_loaded(false).await.unwrap();

        assert!(session
            .completion_cache
            .read()
            .unwrap()
            .current_session_provider
            .is_empty());
    }
}
