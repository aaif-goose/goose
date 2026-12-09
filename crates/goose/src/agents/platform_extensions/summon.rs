use crate::agents::extension::PlatformExtensionContext;
use crate::agents::platform_extensions::PlatformExtension;
use crate::agents::state_machine::DELEGATED_META_KEY;
use crate::agents::tool_execution::ToolCallContext;
use crate::config::paths::Paths;
use crate::config::{resolve_extensions_for_new_session, Config, GooseMode};
use crate::conversation::message::Message;
use crate::providers;
use crate::recipe::build_recipe::build_recipe_from_template;
use crate::recipe::local_recipes::load_local_recipe_file;
use crate::recipe::{Recipe, RecipeParameter, Response, Settings, RECIPE_FILE_EXTENSIONS};
use crate::session::extension_data::{EnabledExtensionsState, ExtensionData, ExtensionState};
use crate::session::{Session, SessionType};
use crate::sources::parse_frontmatter;
use crate::utils::safe_truncate;
use anyhow::Result;
use async_trait::async_trait;
use goose_acp_types::custom_requests::{SourceEntry, SourceType};
use oi_kit_agent::final_output::FinalOutputTool;
use oi_kit_agent::mcp::client::Error;
use rmcp::model::{
    CallToolResult, ContentBlock, Implementation, InitializeResult, JsonObject, MetaObject,
    ServerCapabilities, Tool,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::warn;

pub static EXTENSION_NAME: &str = "summon";

const SUBAGENT_DESCRIPTION_BUDGET: usize = 160;

fn kind_plural(kind: SourceType) -> &'static str {
    match kind {
        SourceType::Subrecipe => "Subrecipes",
        SourceType::Recipe => "Recipes",
        SourceType::Agent => "Agents",
        _ => "Other",
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct DelegateParams {
    pub instructions: Option<String>,
    pub source: Option<String>,
    pub parameters: Option<HashMap<String, serde_json::Value>>,
    pub extensions: Option<Vec<String>>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub max_turns: Option<usize>,
    pub context: Option<String>,
    pub working_dir: Option<String>,
    pub resume: Option<String>,
}

const DEFAULT_RESUME_INSTRUCTIONS: &str = "Continue the task from where you left off.";

struct SubagentConfig {
    provider_name: String,
    model_config: oi_kit_providers::model::ModelConfig,
    extensions: Vec<crate::config::ExtensionConfig>,
    working_dir: PathBuf,
    max_turns: usize,
}

fn merge_subrecipe_parameters(
    fixed_values: Option<&HashMap<String, String>>,
    provided_parameters: Option<&HashMap<String, serde_json::Value>>,
) -> HashMap<String, String> {
    let mut merged = fixed_values.cloned().unwrap_or_default();
    if let Some(provided_parameters) = provided_parameters {
        for (key, value) in provided_parameters {
            let value = match value {
                serde_json::Value::String(value) => value.clone(),
                other => other.to_string(),
            };
            merged.entry(key.clone()).or_insert(value);
        }
    }
    merged
}

#[derive(Debug, Deserialize)]
struct AgentMetadata {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

fn parse_agent_content(content: &str, path: &Path) -> Option<SourceEntry> {
    let (metadata, body): (AgentMetadata, String) = match parse_frontmatter(content) {
        Ok(Some(parsed)) => parsed,
        Ok(None) => return None,
        Err(e) => {
            // Missing fields means this file has valid YAML but isn't an agent — skip silently.
            // Only warn on actual YAML syntax errors.
            if e.to_string().contains("missing field") {
                return None;
            }
            warn!("Failed to parse agent file {}: {}", path.display(), e);
            return None;
        }
    };

    let description = metadata.description.unwrap_or_else(|| {
        let model_info = metadata
            .model
            .as_ref()
            .map(|m| format!(" ({})", m))
            .unwrap_or_default();
        format!("Agent{}", model_info)
    });

    let mut properties = std::collections::HashMap::new();
    if let Some(model) = metadata.model {
        properties.insert("model".to_string(), serde_json::Value::String(model));
    }

    Some(SourceEntry {
        source_type: SourceType::Agent,
        name: metadata.name,
        description,
        content: body,
        path: path.to_string_lossy().into_owned(),
        global: false,
        writable: true,
        supporting_files: Vec::new(),
        properties,
    })
}

fn scan_recipes_from_dir(
    dir: &Path,
    kind: SourceType,
    suppress_config_warnings: bool,
    sources: &mut Vec<SourceEntry>,
    seen: &mut std::collections::HashSet<String>,
) {
    let Ok(source_dir) = dir.canonicalize() else {
        return;
    };
    let entries = match std::fs::read_dir(&source_dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let path = source_dir.join(&file_name);

        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !RECIPE_FILE_EXTENSIONS.contains(&ext) {
            continue;
        }

        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();

        if name.is_empty() || seen.contains(&name) {
            continue;
        }

        let content = match crate::skills::read_source_file(&source_dir, Path::new(&file_name)) {
            Ok(content) => content,
            Err(error) => {
                warn!("Failed to read recipe {}: {}", path.display(), error);
                continue;
            }
        };

        match Recipe::from_content(&content) {
            Ok(recipe) => {
                seen.insert(name.clone());
                sources.push(SourceEntry {
                    source_type: kind,
                    name,
                    description: recipe.description.clone(),
                    content: recipe.instructions.clone().unwrap_or_default(),
                    path: path.to_string_lossy().into_owned(),
                    global: false,
                    writable: true,
                    supporting_files: Vec::new(),
                    properties: std::collections::HashMap::new(),
                });
            }
            Err(e) => {
                // The working directory commonly contains project config like package.json
                // and tsconfig.json, which parse as valid JSON but lack Recipe fields. In that
                // case treat them as "not a recipe" rather than warning. Dedicated recipe
                // directories still warn so a real recipe with a typo is not silently dropped.
                if suppress_config_warnings && e.to_string().contains("missing field") {
                    continue;
                }
                warn!("Failed to parse recipe {}: {}", path.display(), e);
            }
        }
    }
}

fn scan_agents_from_dir(
    dir: &Path,
    sources: &mut Vec<SourceEntry>,
    seen: &mut std::collections::HashSet<String>,
) {
    let Ok(source_dir) = dir.canonicalize() else {
        return;
    };
    let entries = match std::fs::read_dir(&source_dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let path = source_dir.join(&file_name);

        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext != "md" {
            continue;
        }

        let content = match crate::skills::read_source_file(&source_dir, Path::new(&file_name)) {
            Ok(c) => c,
            Err(e) => {
                warn!("Failed to read agent file {}: {}", path.display(), e);
                continue;
            }
        };

        if let Some(source) = parse_agent_content(&content, &path) {
            if !seen.contains(&source.name) {
                seen.insert(source.name.clone());
                sources.push(source);
            }
        }
    }
}

pub fn discover_filesystem_sources(working_dir: &Path) -> Vec<SourceEntry> {
    let mut sources: Vec<SourceEntry> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    let home = dirs::home_dir();
    let config = Paths::config_dir();

    let local_recipe_dirs: Vec<PathBuf> = vec![
        working_dir.join(".goose/recipes"),
        working_dir.join(".agents/recipes"),
    ];

    let global_recipe_dirs: Vec<PathBuf> = std::env::var("GOOSE_RECIPE_PATH")
        .ok()
        .into_iter()
        .flat_map(|p| {
            let sep = if cfg!(windows) { ';' } else { ':' };
            p.split(sep).map(PathBuf::from).collect::<Vec<_>>()
        })
        .chain(
            [
                home.as_ref().map(|h| h.join(".goose/recipes")),
                Some(config.join("recipes")),
                home.as_ref().map(|h| h.join(".agents/recipes")),
            ]
            .into_iter()
            .flatten(),
        )
        .collect();

    let local_agent_dirs: Vec<PathBuf> = vec![
        working_dir.join(".goose/agents"),
        working_dir.join(".claude/agents"),
        working_dir.join(".agents/agents"),
    ];

    let global_agent_dirs: Vec<PathBuf> = [
        home.as_ref().map(|h| h.join(".goose/agents")),
        home.as_ref().map(|h| h.join(".agents/agents")),
        Some(config.join("agents")),
        home.as_ref().map(|h| h.join(".claude/agents")),
    ]
    .into_iter()
    .flatten()
    .collect();

    scan_recipes_from_dir(
        working_dir,
        SourceType::Recipe,
        true,
        &mut sources,
        &mut seen,
    );

    for dir in local_recipe_dirs {
        scan_recipes_from_dir(&dir, SourceType::Recipe, false, &mut sources, &mut seen);
    }

    for dir in local_agent_dirs {
        scan_agents_from_dir(&dir, &mut sources, &mut seen);
    }

    for dir in global_recipe_dirs {
        scan_recipes_from_dir(&dir, SourceType::Recipe, false, &mut sources, &mut seen);
    }

    for dir in global_agent_dirs {
        scan_agents_from_dir(&dir, &mut sources, &mut seen);
    }

    sources
}

fn delegated_result(text: String, subagent_id: &str) -> CallToolResult {
    let mut meta = MetaObject::new();
    meta.0.insert(
        "subagent_session_id".to_string(),
        serde_json::Value::String(subagent_id.to_string()),
    );
    meta.0.insert(
        DELEGATED_META_KEY.to_string(),
        serde_json::Value::Bool(true),
    );
    CallToolResult::success(vec![ContentBlock::text(text)]).with_meta(Some(meta))
}

fn build_instructions_with_context(context: &str, instructions: &str) -> String {
    let mut result = format!("# Reference Context\n\n{}", context);
    if !instructions.is_empty() {
        result.push_str(&format!("\n\n# Task Instructions\n\n{}", instructions));
    }
    result
}

fn build_subagent_instructions(sources: &[SourceEntry]) -> String {
    if sources.is_empty() {
        return String::new();
    }

    let names = sources
        .iter()
        .map(|s| s.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");

    let mut out = String::new();
    out.push_str(
        "\n\nThe following named subagents are available in this session and \
         can be invoked through the `delegate` tool (run as a subagent) or \
         the `load` tool (read their instructions into your own context):\n",
    );

    let mut current_kind: Option<SourceType> = None;
    for s in sources {
        if current_kind != Some(s.source_type) {
            out.push_str(&format!("\n{}:", kind_plural(s.source_type)));
            current_kind = Some(s.source_type);
        }
        out.push_str(&format!(
            "\n• {} — {}",
            s.name,
            safe_truncate(&s.description, SUBAGENT_DESCRIPTION_BUDGET)
        ));
    }

    out.push_str(&format!(
        "\n\nWhen to call a subagent (one of [{names}]):\n\
         • `@<name>` in the user's message — always call that subagent.\n\
         • The user mentions a subagent by name without `@` — infer from \
         context whether they want it invoked, and if so, call it.\n\
         • The user's request strongly matches a subagent's description — \
         call it.\n\n\
         Calling a subagent normally means `delegate(source: \"<name>\", \
         instructions: ...)`, which runs it as an isolated subagent and \
         returns its result. Use `load(source: \"<name>\")` instead if you \
         only want to read the subagent's instructions into your own \
         context.",
    ));

    out
}

pub struct SummonClient {
    info: InitializeResult,
    context: PlatformExtensionContext,
    source_cache: Mutex<Option<CachedSources>>,
}

type CachedSources = (Instant, PathBuf, Vec<SourceEntry>);

impl SummonClient {
    pub fn new(context: PlatformExtensionContext) -> Result<Self> {
        let info = InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(EXTENSION_NAME, "1.0.0").with_title("Summon"));

        Ok(Self {
            info,
            context,
            source_cache: Mutex::new(None),
        })
    }

    async fn create_subagent_session(
        &self,
        working_dir: &Path,
        parent_session_id: &str,
        name: String,
    ) -> Result<crate::session::Session, String> {
        let goose_mode = if parent_session_id.is_empty() {
            GooseMode::Auto
        } else {
            self.context
                .session_manager
                .get_session(parent_session_id, false)
                .await
                .map_err(|e| format!("Failed to read the parent session: {}", e))?
                .goose_mode
        };
        let session = self
            .context
            .session_manager
            .create_session(
                working_dir.to_path_buf(),
                name,
                SessionType::SubAgent,
                goose_mode,
            )
            .await
            .map_err(|e| format!("Failed to create subagent session: {}", e))?;

        if !parent_session_id.is_empty() {
            self.context
                .session_manager
                .update(&session.id)
                .parent_session_id(Some(parent_session_id.to_string()))
                .apply()
                .await
                .map_err(|e| format!("Failed to link subagent to parent session: {}", e))?;
        }

        Ok(session)
    }

    fn create_load_tool(&self) -> Tool {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "source": {
                    "type": "string",
                    "description": "Name of the source to load. If omitted, lists all available sources."
                }
            }
        });

        Tool::new(
            "load",
            "Load knowledge into your current context or discover available sources.\n\n\
             Call with no arguments to list all available sources (subrecipes, recipes, agents).\n\
             Call with a source name to load its content into your context.\n\n\
             Examples:\n\
             - load() → Lists available sources\n\
             - load(source: \"deploy\") → Loads the deploy recipe"
                .to_string(),
            schema.as_object().unwrap().clone(),
        )
    }

    fn create_delegate_tool(&self) -> Tool {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "instructions": {
                    "type": "string",
                    "description": "Task instructions. Required for ad-hoc tasks. With `resume`, a message for the subagent, required when resuming a completed delegate."
                },
                "source": {
                    "type": "string",
                    "description": "Name of a recipe or agent to run."
                },
                "parameters": {
                    "type": "object",
                    "additionalProperties": true,
                    "description": "Parameters for the source (only valid with source)."
                },
                "extensions": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Restrict extensions by name. Omit to use the source recipe's declared extensions, or inherit the parent's if none are declared. Empty array for none."
                },
                "provider": {
                    "type": "string",
                    "description": "Override LLM provider."
                },
                "model": {
                    "type": "string",
                    "description": "Override model. Must be a model served by the resolved provider."
                },
                "temperature": {
                    "type": "number",
                    "description": "Override temperature."
                },
                "max_turns": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum turns for this delegate. Overrides recipe settings.max_turns and GOOSE_SUBAGENT_MAX_TURNS."
                },
                "context": {
                    "type": "string",
                    "description": "Reference context to inject into the delegate's system prompt. Use for background information, file contents, or constraints the delegate needs but that aren't part of the task instructions."
                },
                "working_dir": {
                    "type": "string",
                    "description": "Working directory for the delegate. Must be within the parent session's working directory. Defaults to the parent's working directory."
                },
                "resume": {
                    "type": "string",
                    "description": "Subagent ID of an earlier delegate to continue. Only `instructions` can be combined with it."
                }
            }
        });

        Tool::new(
            "delegate",
            "Delegate a task to a subagent that runs independently with its own context.\n\n\
             Modes:\n\
             1. Ad-hoc: Provide `instructions` for a custom task\n\
             2. Source-based: Provide `source` name to run a subrecipe, recipe, or agent\n\
             3. Combined: Pair a source with a task (e.g., source: \"deploy\", instructions: \"deploy to staging\")\n\
             4. Resume: Provide `resume` with the subagent ID of a failed or cancelled delegate to continue it instead of starting over. If the user says to continue after a stop, resume the ones from the latest stop unless they name others. A completed delegate can be resumed with `instructions` holding a follow-up; it keeps its earlier context.\n\n\
             Effective Delegation:\n\
             - Delegates know only instructions + source content\n\
             - Delegates cannot coordinate. Same-file work = conflicts.\n\
             - You get a delegate's result back once it finishes.\n\n\
             Research (read-only): delegates explore and report back.\n\
             Work (writes): partition files strictly - no two delegates touch the same file."
                .to_string(),
            schema.as_object().unwrap().clone(),
        )
    }

    fn working_dir(&self, ctx: &ToolCallContext) -> PathBuf {
        ctx.working_dir
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
    }

    async fn get_sources(&self, session_id: &str, working_dir: &Path) -> Vec<SourceEntry> {
        let fs_sources = self.get_filesystem_sources(working_dir).await;

        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut sources: Vec<SourceEntry> = Vec::new();

        self.add_subrecipes(session_id, &mut sources, &mut seen)
            .await;

        for source in fs_sources {
            if !seen.contains(&source.name) {
                seen.insert(source.name.clone());
                sources.push(source);
            }
        }

        sources.sort_by(|a, b| (&a.source_type, &a.name).cmp(&(&b.source_type, &b.name)));
        sources
    }

    async fn get_filesystem_sources(&self, working_dir: &Path) -> Vec<SourceEntry> {
        let mut cache = self.source_cache.lock().await;
        if let Some((cached_at, cached_dir, sources)) = cache.as_ref() {
            if cached_dir == working_dir && cached_at.elapsed() < Duration::from_secs(60) {
                return sources.clone();
            }
        }
        let sources = self.discover_filesystem_sources(working_dir);
        *cache = Some((Instant::now(), working_dir.to_path_buf(), sources.clone()));
        sources
    }

    async fn resolve_source(
        &self,
        session_id: &str,
        name: &str,
        working_dir: &Path,
    ) -> Result<Option<SourceEntry>, String> {
        let sources = self.get_sources(session_id, working_dir).await;

        Ok(sources.iter().find(|s| s.name == name).cloned())
    }

    async fn load_subrecipe_content(&self, session_id: &str, name: &str) -> Result<String, String> {
        let session = match self
            .context
            .session_manager
            .get_session(session_id, false)
            .await
        {
            Ok(s) => s,
            Err(_) => return Ok(String::new()),
        };

        let sub_recipes = match session.recipe.as_ref().and_then(|r| r.sub_recipes.as_ref()) {
            Some(sr) => sr,
            None => return Ok(String::new()),
        };

        let sr = match sub_recipes.iter().find(|sr| sr.name == name) {
            Some(sr) => sr,
            None => return Ok(String::new()),
        };

        match load_local_recipe_file(&sr.path) {
            Ok(recipe_file) => Self::format_subrecipe_content(name, &recipe_file.content),
            Err(_) => Ok(String::new()),
        }
    }

    fn format_subrecipe_content(name: &str, raw_content: &str) -> Result<String, String> {
        let recipe = Recipe::from_content(raw_content)
            .map_err(|_| format!("Subrecipe '{}' is not a valid recipe", name))?;
        let mut content = recipe.instructions.unwrap_or_default();
        if let Some(params) = &recipe.parameters {
            if !params.is_empty() {
                content.push_str("\n\n");
                content.push_str(&Self::format_parameters(params));
            }
        }
        Ok(content)
    }

    fn discover_filesystem_sources(&self, working_dir: &Path) -> Vec<SourceEntry> {
        discover_filesystem_sources(working_dir)
    }

    async fn add_subrecipes(
        &self,
        session_id: &str,
        sources: &mut Vec<SourceEntry>,
        seen: &mut std::collections::HashSet<String>,
    ) {
        let session = match self
            .context
            .session_manager
            .get_session(session_id, false)
            .await
        {
            Ok(s) => s,
            Err(_) => return,
        };

        let sub_recipes = match session.recipe.as_ref().and_then(|r| r.sub_recipes.as_ref()) {
            Some(sr) => sr,
            None => return,
        };

        for sr in sub_recipes {
            if seen.contains(&sr.name) {
                continue;
            }
            seen.insert(sr.name.clone());

            let description = self.build_subrecipe_description(sr).await;

            sources.push(SourceEntry {
                source_type: SourceType::Subrecipe,
                name: sr.name.clone(),
                description,
                content: String::new(),
                path: sr.path.clone(),
                global: false,
                writable: true,
                supporting_files: Vec::new(),
                properties: std::collections::HashMap::new(),
            });
        }
    }

    async fn build_subrecipe_description(&self, sr: &crate::recipe::SubRecipe) -> String {
        if let Some(desc) = &sr.description {
            return desc.clone();
        }

        if let Ok(recipe_file) = load_local_recipe_file(&sr.path) {
            if let Ok(recipe) = Recipe::from_content(&recipe_file.content) {
                let mut desc = recipe.description.clone();

                if let Some(params) = &recipe.parameters {
                    if !params.is_empty() {
                        desc = format!("{}\n{}", desc, Self::format_parameters(params));
                    }
                }

                return desc;
            }
        }

        format!("Subrecipe from {}", sr.path)
    }

    fn format_parameters(params: &[RecipeParameter]) -> String {
        let mut out = String::from("Parameters:");
        for p in params {
            let mut detail = format!("\n  - {} ({}, {})", p.key, p.input_type, p.requirement);
            if let Some(default) = &p.default {
                detail.push_str(&format!(", default: \"{}\"", default));
            }
            if let Some(options) = &p.options {
                if !options.is_empty() {
                    detail.push_str(&format!(", options: [{}]", options.join(", ")));
                }
            }
            detail.push_str(&format!(": {}", p.description));
            out.push_str(&detail);
        }
        out
    }

    async fn handle_load(
        &self,
        session_id: &str,
        working_dir: &Path,
        arguments: Option<JsonObject>,
    ) -> Result<CallToolResult, String> {
        let source_name = arguments
            .as_ref()
            .and_then(|args| args.get("source"))
            .and_then(|v| v.as_str());

        if source_name.is_none() {
            return self
                .handle_load_discovery(session_id, working_dir)
                .await
                .map(CallToolResult::success);
        }

        let name = source_name.unwrap();

        self.handle_load_source(session_id, name, working_dir)
            .await
            .map(CallToolResult::success)
    }

    async fn handle_load_discovery(
        &self,
        session_id: &str,
        working_dir: &Path,
    ) -> Result<Vec<ContentBlock>, String> {
        {
            let mut cache = self.source_cache.lock().await;
            *cache = None;
        }

        let sources = self.get_sources(session_id, working_dir).await;

        if sources.is_empty() {
            return Ok(vec![ContentBlock::text(
                "No sources available for load/delegate.\n\n\
                 Sources are discovered from:\n\
                 • Current recipe's sub_recipes\n\
                 • .agents/recipes/, .agents/agents/ (project-level)\n\
                 • ~/.agents/agents/ (global)\n\
                 • GOOSE_RECIPE_PATH directories",
            )]);
        }

        let mut output = String::from("Available sources for load/delegate:\n");

        for kind in [SourceType::Subrecipe, SourceType::Recipe, SourceType::Agent] {
            let kind_sources: Vec<_> = sources.iter().filter(|s| s.source_type == kind).collect();
            if !kind_sources.is_empty() {
                output.push_str(&format!("\n{}:\n", kind_plural(kind)));
                for source in kind_sources {
                    output.push_str(&format!(
                        "• {} - {}\n",
                        source.name,
                        safe_truncate(&source.description, SUBAGENT_DESCRIPTION_BUDGET)
                    ));
                }
            }
        }

        output.push_str("\nUse load(source: \"name\") to load into context.\n");
        output.push_str("Use delegate(source: \"name\") to run as subagent.");

        Ok(vec![ContentBlock::text(output)])
    }

    async fn handle_load_source(
        &self,
        session_id: &str,
        name: &str,
        working_dir: &Path,
    ) -> Result<Vec<ContentBlock>, String> {
        let source = self.resolve_source(session_id, name, working_dir).await?;

        match source {
            Some(mut source) => {
                if source.source_type == SourceType::Subrecipe && source.content.is_empty() {
                    source.content = self
                        .load_subrecipe_content(session_id, &source.name)
                        .await?;
                }
                let content = source.to_load_text();

                let output = format!(
                    "# Loaded: {} ({})\n\n{}\n\n---\nThis knowledge is now available in your context.",
                    source.name, source.source_type, content
                );

                Ok(vec![ContentBlock::text(output)])
            }
            None => {
                let sources = self.get_sources(session_id, working_dir).await;

                let suggestions: Vec<&str> = sources
                    .iter()
                    .filter(|s| {
                        s.name.to_lowercase().contains(&name.to_lowercase())
                            || name.to_lowercase().contains(&s.name.to_lowercase())
                    })
                    .take(3)
                    .map(|s| s.name.as_str())
                    .collect();

                let error_msg = if suggestions.is_empty() {
                    format!(
                        "Source '{}' not found. Use load() to see available sources.",
                        name
                    )
                } else {
                    format!(
                        "Source '{}' not found. Did you mean: {}?",
                        name,
                        suggestions.join(", ")
                    )
                };

                Err(error_msg)
            }
        }
    }

    async fn handle_delegate(
        &self,
        session_id: &str,
        working_dir: &Path,
        arguments: Option<JsonObject>,
    ) -> Result<CallToolResult, String> {
        let params: DelegateParams = arguments
            .map(|args| serde_json::from_value(serde_json::Value::Object(args)))
            .transpose()
            .map_err(|e| format!("Invalid parameters: {}", e))?
            .unwrap_or_default();

        match params.resume {
            Some(_) => self.validate_resume_params(&params)?,
            None => self.validate_delegate_params(&params)?,
        }

        let mut session = self
            .context
            .session_manager
            .get_session(session_id, false)
            .await
            .map_err(|e| format!("Failed to get session: {}", e))?;
        session.working_dir = working_dir.to_path_buf();

        if session.session_type == SessionType::SubAgent {
            return Err("Delegated tasks cannot spawn further delegations".to_string());
        }

        if let Some(subagent_id) = &params.resume {
            return self
                .resume_subagent(subagent_id, params.instructions, &session.id)
                .await;
        }
        self.create_subagent(params, &session).await
    }

    async fn resume_subagent(
        &self,
        subagent_id: &str,
        instructions: Option<String>,
        parent_id: &str,
    ) -> Result<CallToolResult, String> {
        let session_manager = &self.context.session_manager;
        let subagent = session_manager
            .get_session(subagent_id, true)
            .await
            .map_err(|e| format!("Failed to load subagent {subagent_id}: {e}"))?;
        if subagent.session_type != SessionType::SubAgent
            || subagent.parent_session_id.as_deref() != Some(parent_id)
        {
            return Err(format!(
                "Subagent {subagent_id} does not belong to this session"
            ));
        }
        let completed = subagent
            .conversation
            .as_ref()
            .and_then(FinalOutputTool::latest_turn_output)
            .is_some();
        let instructions = instructions.filter(|text| !text.trim().is_empty());
        if instructions.is_none() && completed {
            return Err(format!(
                "Subagent {subagent_id} already completed; provide `instructions` with a follow-up to resume it"
            ));
        }
        let instructions = instructions.unwrap_or_else(|| DEFAULT_RESUME_INSTRUCTIONS.to_string());
        session_manager
            .add_message(subagent_id, &Message::user().with_text(instructions))
            .await
            .map_err(|e| format!("Failed to save the resume instructions: {e}"))?;

        Ok(delegated_result(
            format!("Resumed subagent {subagent_id}"),
            subagent_id,
        ))
    }

    async fn create_subagent(
        &self,
        params: DelegateParams,
        parent: &Session,
    ) -> Result<CallToolResult, String> {
        let mut recipe = self
            .build_delegate_recipe(&params, &parent.id, &parent.working_dir)
            .await?;
        let subagent_config = self
            .resolve_subagent_config(&params, &recipe, parent)
            .await
            .map_err(|e| format!("Failed to resolve subagent config: {e}"))?;
        crate::providers::get_from_registry(&subagent_config.provider_name)
            .await
            .map_err(|_| {
                format!(
                    "Provider '{}' cannot be reconstructed for a subagent",
                    subagent_config.provider_name
                )
            })?;

        let max_turns = subagent_config.max_turns;
        recipe
            .settings
            .get_or_insert(Settings {
                goose_provider: None,
                goose_model: None,
                temperature: None,
                max_turns: None,
            })
            .max_turns = Some(max_turns);
        if recipe.response.is_none() {
            recipe.response = Some(Response {
                json_schema: serde_json::json!({
                    "type": "object",
                    "properties": {"summary": {"type": "string"}},
                    "required": ["summary"]
                }),
            });
        }
        recipe
            .response
            .as_ref()
            .unwrap()
            .validate()
            .map_err(|e| format!("Invalid delegate response schema: {e}"))?;

        let mut extension_data = ExtensionData::default();
        EnabledExtensionsState::new(subagent_config.extensions)
            .to_extension_data(&mut extension_data)
            .map_err(|e| format!("Failed to save delegate extensions: {e}"))?;

        let child = self
            .create_subagent_session(
                &subagent_config.working_dir,
                &parent.id,
                "Delegated task".to_string(),
            )
            .await?;
        let task = recipe
            .prompt
            .clone()
            .unwrap_or_else(|| "Begin.".to_string());
        self.context
            .session_manager
            .update(&child.id)
            .recipe(Some(recipe))
            .provider_name(&subagent_config.provider_name)
            .model_config(subagent_config.model_config)
            .extension_data(extension_data)
            .apply()
            .await
            .map_err(|e| format!("Failed to save delegate configuration: {e}"))?;

        self.context
            .session_manager
            .add_message(
                &child.id,
                &Message::user().with_text(format!("Subagent ID: {}\n\n{task}", child.id)),
            )
            .await
            .map_err(|e| format!("Failed to save delegate task: {e}"))?;

        Ok(delegated_result(
            format!("Delegated to subagent {}", child.id),
            &child.id,
        ))
    }

    fn validate_resume_params(&self, params: &DelegateParams) -> Result<(), String> {
        let conflicting: Vec<&str> = [
            ("source", params.source.is_some()),
            ("parameters", params.parameters.is_some()),
            ("extensions", params.extensions.is_some()),
            ("provider", params.provider.is_some()),
            ("model", params.model.is_some()),
            ("temperature", params.temperature.is_some()),
            ("context", params.context.is_some()),
            ("working_dir", params.working_dir.is_some()),
            ("max_turns", params.max_turns.is_some()),
        ]
        .into_iter()
        .filter_map(|(name, set)| set.then_some(name))
        .collect();
        if !conflicting.is_empty() {
            return Err(format!(
                "'resume' only accepts 'instructions'; remove {}",
                conflicting.join(", ")
            ));
        }

        Ok(())
    }

    fn validate_delegate_params(&self, params: &DelegateParams) -> Result<(), String> {
        if params.instructions.is_none() && params.source.is_none() {
            return Err("Must provide 'instructions' or 'source' (or both)".to_string());
        }

        if params.parameters.is_some() && params.source.is_none() {
            return Err("'parameters' can only be used with 'source'".to_string());
        }

        if let Some(max) = params.max_turns {
            if max < 1 {
                return Err("'max_turns' must be at least 1".to_string());
            }
        }

        Ok(())
    }

    async fn build_delegate_recipe(
        &self,
        params: &DelegateParams,
        session_id: &str,
        working_dir: &Path,
    ) -> Result<Recipe, String> {
        let mut recipe = if let Some(source_name) = &params.source {
            self.build_source_recipe(source_name, params, session_id, working_dir)
                .await?
        } else {
            self.build_adhoc_recipe(params)?
        };

        if let Some(ref context) = params.context {
            let existing = recipe.instructions.unwrap_or_default();
            recipe.instructions = Some(build_instructions_with_context(context, &existing));
        }

        Ok(recipe)
    }

    fn build_adhoc_recipe(&self, params: &DelegateParams) -> Result<Recipe, String> {
        let task = params
            .instructions
            .as_ref()
            .ok_or("Instructions required for ad-hoc task")?;

        Recipe::builder()
            .version("1.0.0")
            .title("Delegated Task")
            .description("Ad-hoc delegated task")
            .prompt(task)
            .build()
            .map_err(|e| format!("Failed to build recipe: {}", e))
    }

    async fn build_source_recipe(
        &self,
        source_name: &str,
        params: &DelegateParams,
        session_id: &str,
        working_dir: &Path,
    ) -> Result<Recipe, String> {
        let source = self
            .resolve_source(session_id, source_name, working_dir)
            .await?
            .ok_or_else(|| format!("Source '{}' not found", source_name))?;

        let mut recipe = match source.source_type {
            SourceType::Recipe | SourceType::Subrecipe => {
                self.build_recipe_from_source(&source, params, session_id)
                    .await?
            }
            SourceType::Agent => self.build_recipe_from_agent(&source, params)?,
            _ => {
                return Err(format!(
                    "Source '{}' has kind '{}' which cannot be delegated from summon",
                    source_name, source.source_type
                ));
            }
        };

        if let Some(extra_instructions) = &params.instructions {
            if recipe.prompt.is_some() {
                let current_prompt = recipe.prompt.take().unwrap();
                recipe.prompt = Some(format!("{}\n\n{}", current_prompt, extra_instructions));
            } else {
                recipe.prompt = Some(extra_instructions.clone());
            }
        }

        Ok(recipe)
    }

    async fn build_recipe_from_source(
        &self,
        source: &SourceEntry,
        params: &DelegateParams,
        session_id: &str,
    ) -> Result<Recipe, String> {
        let session = self
            .context
            .session_manager
            .get_session(session_id, false)
            .await
            .map_err(|e| format!("Failed to get session: {}", e))?;

        if source.source_type == SourceType::Subrecipe {
            let sub_recipes = session.recipe.as_ref().and_then(|r| r.sub_recipes.as_ref());

            if let Some(sub_recipes) = sub_recipes {
                if let Some(sr) = sub_recipes.iter().find(|sr| sr.name == source.name) {
                    let recipe_file = load_local_recipe_file(&sr.path).map_err(|e| {
                        format!("Failed to load subrecipe '{}': {}", source.name, e)
                    })?;

                    let merged =
                        merge_subrecipe_parameters(sr.values.as_ref(), params.parameters.as_ref());
                    let param_values: Vec<(String, String)> = merged.into_iter().collect();

                    return build_recipe_from_template(
                        recipe_file.content,
                        &recipe_file.parent_dir,
                        param_values,
                        None::<fn(&str, &str) -> Result<String, anyhow::Error>>,
                    )
                    .map_err(|e| format!("Failed to build subrecipe: {}", e));
                }
            }
        }

        let recipe_file = load_local_recipe_file(&source.path)
            .map_err(|e| format!("Failed to load recipe '{}': {}", source.name, e))?;

        let param_values: Vec<(String, String)> = params
            .parameters
            .as_ref()
            .map(|p| {
                p.iter()
                    .map(|(k, v)| {
                        let value_str = match v {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        (k.clone(), value_str)
                    })
                    .collect()
            })
            .unwrap_or_default();

        build_recipe_from_template(
            recipe_file.content,
            &recipe_file.parent_dir,
            param_values,
            None::<fn(&str, &str) -> Result<String, anyhow::Error>>,
        )
        .map_err(|e| format!("Failed to build recipe: {}", e))
    }

    fn build_recipe_from_agent(
        &self,
        source: &SourceEntry,
        params: &DelegateParams,
    ) -> Result<Recipe, String> {
        if source.path.is_empty() {
            return Err("Agent source has no path".to_string());
        }

        let model = source
            .properties
            .get("model")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);

        let settings = model.map(|m| Settings {
            goose_model: Some(m),
            goose_provider: params.provider.clone(),
            temperature: params.temperature,
            max_turns: None,
        });

        let mut builder = Recipe::builder()
            .version("1.0.0")
            .title(format!("Agent: {}", source.name))
            .description(source.description.clone())
            .instructions(&source.content);

        if let Some(settings) = settings {
            builder = builder.settings(settings);
        }

        if params.instructions.is_none() {
            builder = builder.prompt("Proceed with your expertise to produce a useful result.");
        }

        builder
            .build()
            .map_err(|e| format!("Failed to build recipe from agent: {}", e))
    }

    async fn resolve_subagent_config(
        &self,
        params: &DelegateParams,
        recipe: &Recipe,
        session: &Session,
    ) -> Result<SubagentConfig> {
        let mut extensions = resolve_extensions_for_new_session(
            recipe.extensions.as_deref(),
            Some(EnabledExtensionsState::extensions_or_default(
                Some(&session.extension_data),
                Config::global(),
            )),
        );

        if let Some(filter) = &params.extensions {
            if filter.is_empty() {
                extensions = Vec::new();
            } else {
                let available_names: Vec<String> =
                    extensions.iter().map(|ext| ext.name()).collect();
                extensions.retain(|ext| filter.contains(&ext.name()));
                let unmatched: Vec<&str> = filter
                    .iter()
                    .filter(|name| !available_names.iter().any(|n| n == *name))
                    .map(String::as_str)
                    .collect();
                if !unmatched.is_empty() {
                    warn!(
                        "Delegate requested extensions not available: {:?}. Available: {:?}",
                        unmatched, available_names
                    );
                }
            }
        }

        let (provider_name, model_config) = self
            .resolve_provider_config(params, recipe, session)
            .await?;

        let max_turns = Self::resolve_max_turns(params, recipe, Config::global());

        if max_turns == 0 || max_turns > u32::MAX as usize {
            anyhow::bail!(
                "max_turns must be between 1 and {} (got {})",
                u32::MAX,
                max_turns
            );
        }

        let effective_working_dir = match &params.working_dir {
            Some(dir) => resolve_working_dir(&session.working_dir, dir)?,
            None => session.working_dir.clone(),
        };

        Ok(SubagentConfig {
            provider_name,
            model_config: model_config.with_cache_ttl_clamped(),
            extensions,
            working_dir: effective_working_dir,
            max_turns,
        })
    }

    fn resolve_model_config(
        &self,
        params: &DelegateParams,
        recipe: &Recipe,
        session: &crate::session::Session,
        provider_name: &str,
        provider_default_model: Option<&str>,
        provider_known_models: &[&str],
    ) -> Result<oi_kit_providers::model::ModelConfig, anyhow::Error> {
        let env_model = std::env::var("GOOSE_SUBAGENT_MODEL").ok();
        let env_provider = std::env::var("GOOSE_SUBAGENT_PROVIDER").ok();
        let recipe_settings = recipe.settings.as_ref();
        let configured = Config::global().all_values().ok();
        let configured_provider = configured
            .as_ref()
            .and_then(|values| values.get("GOOSE_SUBAGENT_PROVIDER"))
            .and_then(serde_json::Value::as_str);
        let configured_model = configured
            .as_ref()
            .and_then(|values| values.get("GOOSE_SUBAGENT_MODEL"))
            .and_then(serde_json::Value::as_str);
        let matches_provider =
            |candidate: Option<&str>| candidate.is_none() || candidate == Some(provider_name);
        let (model, from_params) = recipe_settings
            .and_then(|settings| settings.goose_model.clone())
            .filter(|_| {
                matches_provider(
                    recipe_settings.and_then(|settings| settings.goose_provider.as_deref()),
                )
            })
            .map(|model| (model, false))
            .or_else(|| {
                env_model
                    .clone()
                    .filter(|_| matches_provider(env_provider.as_deref()))
                    .map(|model| (model, false))
            })
            .or_else(|| {
                params
                    .model
                    .clone()
                    .filter(|_| matches_provider(params.provider.as_deref()))
                    .map(|model| (model, true))
            })
            .or_else(|| {
                configured_model
                    .filter(|_| matches_provider(configured_provider))
                    .map(|model| (model.to_string(), false))
            })
            .or_else(|| {
                session
                    .model_config
                    .as_ref()
                    .filter(|_| matches_provider(session.provider_name.as_deref()))
                    .map(|config| (config.model_name.clone(), false))
            })
            .or_else(|| {
                provider_default_model
                    .filter(|model| !model.is_empty())
                    .map(|model| (model.to_string(), false))
            })
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "No model configured for provider '{}'; set GOOSE_SUBAGENT_MODEL",
                    provider_name
                )
            })?;

        if from_params && !provider_known_models.is_empty() {
            let is_known = provider_known_models.contains(&model.as_str())
                || (provider_name != oi_kit_providers::azure_foundry::AZURE_FOUNDRY_PROVIDER_NAME
                    && {
                        let candidate_model =
                            oi_kit_providers::model::ModelConfig::new(&model).model_name;
                        provider_known_models.iter().any(|known| {
                            *known == candidate_model
                                || oi_kit_providers::model::ModelConfig::new(known).model_name
                                    == candidate_model
                        })
                    });
            if !is_known {
                anyhow::bail!(
                    "Model '{}' is not served by provider '{}'. Available models: {}",
                    model,
                    provider_name,
                    provider_known_models.join(", ")
                );
            }
        }

        let parent = session.model_config.as_ref();
        let mut model_config = if parent.is_some_and(|config| {
            matches_provider(session.provider_name.as_deref()) && config.model_name == model
        }) {
            parent.unwrap().clone()
        } else {
            let mut cfg = crate::model_config::model_config_from_user_config_with_session_settings(
                provider_name,
                &model,
                parent,
                None,
                None,
            )?;
            if let Some(parent) = parent {
                cfg.toolshim = parent.toolshim;
                cfg.toolshim_model = parent.toolshim_model.clone();
                cfg.temperature = cfg.temperature.or(parent.temperature);
            }
            cfg
        };

        if let Some(temp) = params.temperature {
            model_config = model_config.with_temperature(Some(temp));
        } else if let Some(temp) = recipe.settings.as_ref().and_then(|s| s.temperature) {
            model_config = model_config.with_temperature(Some(temp));
        }

        Ok(model_config)
    }

    async fn resolve_provider_config(
        &self,
        params: &DelegateParams,
        recipe: &Recipe,
        session: &crate::session::Session,
    ) -> Result<(String, oi_kit_providers::model::ModelConfig)> {
        let env_provider = std::env::var("GOOSE_SUBAGENT_PROVIDER").ok();
        let provider_name = recipe
            .settings
            .as_ref()
            .and_then(|s| s.goose_provider.clone())
            .or_else(|| env_provider.clone())
            .or_else(|| params.provider.clone())
            .or_else(|| {
                Config::global()
                    .get_param::<String>("GOOSE_SUBAGENT_PROVIDER")
                    .ok()
            })
            .or_else(|| session.provider_name.clone())
            .ok_or_else(|| anyhow::anyhow!("No provider configured"))?;

        let provider_entry = providers::get_from_registry(&provider_name).await;
        let provider_default_model = provider_entry
            .as_ref()
            .ok()
            .map(|entry| entry.metadata().default_model.as_str());
        // Providers with dynamic inventory refresh (e.g. Ollama's static known_models vs
        // /api/tags) or non-exhaustive static metadata (e.g. Bedrock's bare aliases,
        // inference profiles, and ARNs) pass through; exhaustive static providers still
        // validate against known_models.
        let provider_known_models = provider_entry
            .as_ref()
            .ok()
            .map(validation_known_models)
            .unwrap_or_default();
        let model_config = self.resolve_model_config(
            params,
            recipe,
            session,
            &provider_name,
            provider_default_model,
            &provider_known_models,
        )?;
        Ok((provider_name, model_config))
    }

    fn resolve_max_turns(params: &DelegateParams, recipe: &Recipe, config: &Config) -> usize {
        params
            .max_turns
            .or_else(|| recipe.settings.as_ref().and_then(|s| s.max_turns))
            .or_else(|| config.get_param::<usize>("GOOSE_SUBAGENT_MAX_TURNS").ok())
            .unwrap_or_else(|| config.default_max_turns() as usize)
    }
}

fn validation_known_models(entry: &providers::provider_registry::ProviderEntry) -> Vec<&str> {
    if entry.supports_inventory_refresh() || entry.non_exhaustive_known_models() {
        Vec::new()
    } else {
        entry
            .metadata()
            .known_models
            .iter()
            .map(|model| model.name.as_str())
            .collect()
    }
}

#[async_trait]
impl PlatformExtension for SummonClient {
    async fn list_tools(&self, session_id: &str) -> Result<Vec<Tool>, Error> {
        let is_subagent = self
            .context
            .session_manager
            .get_session(session_id, false)
            .await
            .map(|s| s.session_type == SessionType::SubAgent)
            .unwrap_or(false);

        let mut tools = vec![self.create_load_tool()];

        if !is_subagent {
            tools.push(self.create_delegate_tool());
        }

        Ok(tools)
    }

    async fn call_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        _cancellation_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        let session_id = &ctx.session_id;
        let working_dir = self.working_dir(ctx);
        match name {
            "load" => match self.handle_load(session_id, &working_dir, arguments).await {
                Ok(result) => Ok(result),
                Err(error) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "Error: {}",
                    error
                ))])),
            },
            "delegate" => {
                match self
                    .handle_delegate(session_id, &working_dir, arguments)
                    .await
                {
                    Ok(result) => Ok(result),
                    Err(error) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                        "Error: {}",
                        error
                    ))])),
                }
            }
            _ => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Error: Unknown tool: {}",
                name
            ))])),
        }
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }

    async fn get_instructions(&self, session_id: &str, working_dir: &Path) -> Option<String> {
        let sources = self.get_sources(session_id, working_dir).await;
        let instructions = build_subagent_instructions(&sources);
        (!instructions.is_empty()).then_some(instructions)
    }
}

/// Resolve a requested `working_dir` override against the parent session
/// directory. Relative paths are joined to the parent dir; the result must
/// canonicalize to an existing directory contained within the parent dir.
fn resolve_working_dir(parent_dir: &Path, requested: &str) -> Result<PathBuf, anyhow::Error> {
    let requested_path = PathBuf::from(requested);
    let resolved = if requested_path.is_absolute() {
        requested_path
    } else {
        parent_dir.join(&requested_path)
    };
    let canonical = resolved
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("working_dir '{}' could not be resolved: {}", requested, e))?;
    let parent_canonical = parent_dir
        .canonicalize()
        .unwrap_or_else(|_| parent_dir.to_path_buf());
    if !canonical.starts_with(&parent_canonical) {
        anyhow::bail!(
            "working_dir '{}' is outside the parent session directory",
            requested
        );
    }
    if !canonical.is_dir() {
        anyhow::bail!("working_dir '{}' is not a directory", requested);
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::message::MessageContent;
    use serial_test::serial;
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::sync::Arc;
    use tempfile::{NamedTempFile, TempDir};

    fn create_test_context() -> PlatformExtensionContext {
        create_test_context_with_session_manager(Arc::new(
            crate::session::SessionManager::instance(),
        ))
    }

    fn create_test_context_with_session_manager(
        session_manager: Arc<crate::session::SessionManager>,
    ) -> PlatformExtensionContext {
        PlatformExtensionContext {
            providers: Default::default(),
            session_manager,
            scheduler: None,
        }
    }

    #[tokio::test]
    #[serial]
    async fn delegate_extension_selection() -> Result<()> {
        let _env = env_lock::lock_env([
            ("GOOSE_SUBAGENT_PROVIDER", Some("openai")),
            ("GOOSE_SUBAGENT_MODEL", Some("test-model")),
        ]);
        let client = SummonClient::new(create_test_context())?;
        let mut parent = session_with(oi_kit_providers::model::ModelConfig::new("test-model"));
        let inherited = Recipe::from_content(
            "title: Parent\ndescription: Parent\nprompt: Run\nextensions:\n  - type: platform\n    name: summon\n",
        )?.extensions.unwrap();
        EnabledExtensionsState::new(inherited).to_extension_data(&mut parent.extension_data)?;
        let declared = Recipe::from_content(
            "title: Child\ndescription: Child\nprompt: Run\nextensions:\n  - type: platform\n    name: todo\n  - type: platform\n    name: extensionmanager\n",
        )?.extensions;
        for (extensions, filter, expected) in [
            (None, None, vec!["summon"]),
            (Some(vec![]), None, vec![]),
            (declared.clone(), None, vec!["todo", "extensionmanager"]),
            (declared, Some(vec!["todo".to_string()]), vec!["todo"]),
        ] {
            let mut recipe = empty_recipe();
            recipe.extensions = extensions;
            let params = DelegateParams {
                extensions: filter,
                ..Default::default()
            };
            let resolved = client
                .resolve_subagent_config(&params, &recipe, &parent)
                .await?;
            assert_eq!(
                resolved
                    .extensions
                    .iter()
                    .map(|config| config.name())
                    .collect::<Vec<_>>(),
                expected
            );
        }
        Ok(())
    }

    #[tokio::test]
    #[serial]
    async fn delegate_persists_child_without_creating_provider() {
        let temp_dir = TempDir::new().unwrap();
        let child_dir = temp_dir.path().join("child");
        fs::create_dir(&child_dir).unwrap();
        let manager = Arc::new(crate::session::SessionManager::new(
            temp_dir.path().to_path_buf(),
        ));
        let parent = manager
            .create_session(
                temp_dir.path().to_path_buf(),
                "Parent".to_string(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        let model = oi_kit_providers::openai::OPEN_AI_DEFAULT_MODEL;
        manager
            .update(&parent.id)
            .provider_name("openai")
            .model_config(oi_kit_providers::model::ModelConfig::new(model).with_cache_ttl("1h"))
            .apply()
            .await
            .unwrap();
        let client =
            SummonClient::new(create_test_context_with_session_manager(manager.clone())).unwrap();
        let args = serde_json::json!({
            "instructions": "Review the change",
            "provider": "openai",
            "model": model,
            "extensions": [],
            "working_dir": "child",
            "max_turns": 3
        })
        .as_object()
        .unwrap()
        .clone();

        let result = {
            let _env =
                env_lock::lock_env([("OPENAI_HOST", None), ("OPENAI_BASE_URL", Some("http://"))]);
            assert!(providers::create("openai", Vec::new()).await.is_err());
            client
                .handle_delegate(&parent.id, temp_dir.path(), Some(args))
                .await
                .unwrap()
        };
        let meta = result.meta.as_ref().unwrap();
        assert_eq!(
            meta.0.get(DELEGATED_META_KEY),
            Some(&serde_json::json!(true))
        );
        let child_id = meta.0["subagent_session_id"].as_str().unwrap().to_string();

        manager
            .add_message(
                &parent.id,
                &Message::user().with_tool_response("delegate-call", Ok(result)),
            )
            .await
            .unwrap();
        let reloaded = crate::session::SessionManager::new(temp_dir.path().to_path_buf());
        let child = reloaded.get_session(&child_id, true).await.unwrap();
        assert_eq!(child.session_type, SessionType::SubAgent);
        assert_eq!(child.parent_session_id.as_deref(), Some(parent.id.as_str()));
        assert_eq!(child.working_dir, child_dir.canonicalize().unwrap());
        assert_eq!(child.provider_name.as_deref(), Some("openai"));
        assert_eq!(child.model_config.as_ref().unwrap().model_name, model);
        assert_eq!(
            child.model_config.as_ref().unwrap().cache_ttl().as_deref(),
            Some("5m")
        );
        let recipe = child.recipe.as_ref().unwrap();
        assert_eq!(recipe.settings.as_ref().unwrap().max_turns, Some(3));
        assert_eq!(
            recipe.response.as_ref().unwrap().json_schema["required"],
            serde_json::json!(["summary"])
        );
        assert!(
            EnabledExtensionsState::from_extension_data(&child.extension_data)
                .unwrap()
                .extensions
                .is_empty()
        );
        assert!(child.conversation.as_ref().unwrap().iter().any(|message| {
            message.content.iter().any(|content| {
                matches!(content,
                MessageContent::Text(text) if text.text.contains("Review the change"))
            })
        }));

        let parent = reloaded.get_session(&parent.id, true).await.unwrap();
        assert!(parent.conversation.as_ref().unwrap().iter().any(|message| {
            message.content.iter().any(|content| {
                matches!(content,
                    MessageContent::ToolResponse(response)
                        if response.tool_result.as_ref().is_ok_and(|result|
                            result.meta.as_ref().is_some_and(|meta|
                                meta.0.get(DELEGATED_META_KEY) == Some(&serde_json::json!(true))
                                    && meta.0.get("subagent_session_id").and_then(serde_json::Value::as_str)
                                        == Some(child_id.as_str())
                            )
                        )
                )
            })
        }));

        let reloaded_agent = crate::agents::StateMachineServices::with_config(
            crate::agents::StateMachineServicesConfig::new(
                Arc::new(reloaded),
                crate::config::permission::PermissionManager::instance(),
                None,
                true,
                crate::agents::GoosePlatform::GooseCli,
            ),
        );
        crate::agents::subagent_handler::prepare_subagent(&reloaded_agent, &child)
            .await
            .unwrap();
        assert_eq!(
            reloaded_agent.provider(&child.id).await.unwrap().get_name(),
            "openai"
        );
    }

    async fn create_session(
        manager: &crate::session::SessionManager,
        temp_dir: &TempDir,
        session_type: SessionType,
        parent_id: Option<&str>,
    ) -> Result<Session> {
        let session = manager
            .create_session(
                temp_dir.path().to_path_buf(),
                "session".to_string(),
                session_type,
                GooseMode::Auto,
            )
            .await?;
        manager
            .update(&session.id)
            .parent_session_id(parent_id.map(str::to_owned))
            .apply()
            .await?;
        Ok(session)
    }

    async fn resume(
        client: &SummonClient,
        session_id: &str,
        args: serde_json::Value,
    ) -> Result<CallToolResult, String> {
        client
            .handle_delegate(session_id, Path::new(""), args.as_object().cloned())
            .await
    }

    async fn last_message(
        manager: &crate::session::SessionManager,
        session_id: &str,
    ) -> Result<String> {
        let session = manager.get_session(session_id, true).await?;
        Ok(session
            .conversation
            .unwrap()
            .last()
            .unwrap()
            .as_concat_text())
    }

    async fn complete_task(
        manager: &crate::session::SessionManager,
        subagent_id: &str,
    ) -> Result<()> {
        manager
            .add_message(subagent_id, &Message::user().with_text("Write a summary"))
            .await?;
        let arguments = serde_json::json!({"summary": "done"})
            .as_object()
            .unwrap()
            .clone();
        manager
            .add_message(
                subagent_id,
                &Message::assistant().with_tool_request(
                    "final-output-call",
                    Ok(rmcp::model::CallToolRequestParams::new(
                        oi_kit_agent::final_output::FINAL_OUTPUT_TOOL_NAME,
                    )
                    .with_arguments(arguments)),
                ),
            )
            .await?;
        manager
            .add_message(
                subagent_id,
                &Message::user().with_tool_response(
                    "final-output-call",
                    Ok(CallToolResult::success(vec![ContentBlock::text(
                        oi_kit_agent::final_output::FINAL_OUTPUT_SUCCESS_MESSAGE,
                    )])),
                ),
            )
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn delegate_resume_continues_the_saved_subagent() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let manager = Arc::new(crate::session::SessionManager::new(
            temp_dir.path().to_path_buf(),
        ));
        let parent = create_session(&manager, &temp_dir, SessionType::User, None).await?;
        let subagent =
            create_session(&manager, &temp_dir, SessionType::SubAgent, Some(&parent.id)).await?;
        let client = SummonClient::new(create_test_context_with_session_manager(manager.clone()))?;

        let result = resume(
            &client,
            &parent.id,
            serde_json::json!({
                "resume": subagent.id,
                "instructions": "Finish the summary"
            }),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        let meta = result.meta.as_ref().unwrap();
        assert_eq!(
            meta.0.get(DELEGATED_META_KEY),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            meta.0.get("subagent_session_id"),
            Some(&serde_json::json!(subagent.id))
        );
        assert_eq!(
            last_message(&manager, &subagent.id).await?,
            "Finish the summary"
        );

        resume(
            &client,
            &parent.id,
            serde_json::json!({"resume": subagent.id}),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        assert_eq!(
            last_message(&manager, &subagent.id).await?,
            DEFAULT_RESUME_INSTRUCTIONS
        );
        Ok(())
    }

    #[tokio::test]
    async fn delegate_resume_gives_a_completed_subagent_its_follow_up() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let manager = Arc::new(crate::session::SessionManager::new(
            temp_dir.path().to_path_buf(),
        ));
        let parent = create_session(&manager, &temp_dir, SessionType::User, None).await?;
        let completed =
            create_session(&manager, &temp_dir, SessionType::SubAgent, Some(&parent.id)).await?;
        complete_task(&manager, &completed.id).await?;
        let unanswered =
            create_session(&manager, &temp_dir, SessionType::SubAgent, Some(&parent.id)).await?;
        complete_task(&manager, &unanswered.id).await?;
        manager
            .add_message(
                &unanswered.id,
                &Message::user().with_text("Also cover the tests"),
            )
            .await?;
        let client = SummonClient::new(create_test_context_with_session_manager(manager.clone()))?;

        for (subagent_id, args, expected) in [
            (
                &completed.id,
                serde_json::json!({"resume": completed.id, "instructions": "Also cover the tests"}),
                "Also cover the tests",
            ),
            (
                &unanswered.id,
                serde_json::json!({"resume": unanswered.id}),
                DEFAULT_RESUME_INSTRUCTIONS,
            ),
        ] {
            resume(&client, &parent.id, args)
                .await
                .map_err(anyhow::Error::msg)?;
            assert_eq!(last_message(&manager, subagent_id).await?, expected);
        }
        Ok(())
    }

    #[tokio::test]
    async fn delegate_resume_rejects_subagents_it_cannot_resume() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let manager = Arc::new(crate::session::SessionManager::new(
            temp_dir.path().to_path_buf(),
        ));
        let parent = create_session(&manager, &temp_dir, SessionType::User, None).await?;
        let other_parent = create_session(&manager, &temp_dir, SessionType::User, None).await?;
        let subagent =
            create_session(&manager, &temp_dir, SessionType::SubAgent, Some(&parent.id)).await?;
        let others = create_session(
            &manager,
            &temp_dir,
            SessionType::SubAgent,
            Some(&other_parent.id),
        )
        .await?;
        let completed =
            create_session(&manager, &temp_dir, SessionType::SubAgent, Some(&parent.id)).await?;
        complete_task(&manager, &completed.id).await?;
        let client = SummonClient::new(create_test_context_with_session_manager(manager.clone()))?;

        for (session_id, args, expected) in [
            (
                &parent.id,
                serde_json::json!({"resume": others.id}),
                "does not belong to this session",
            ),
            (
                &parent.id,
                serde_json::json!({"resume": completed.id}),
                "already completed; provide `instructions` with a follow-up",
            ),
            (
                &parent.id,
                serde_json::json!({"resume": completed.id, "instructions": "  "}),
                "already completed; provide `instructions` with a follow-up",
            ),
            (
                &parent.id,
                serde_json::json!({"resume": "missing"}),
                "Failed to load subagent missing",
            ),
            (
                &subagent.id,
                serde_json::json!({"resume": subagent.id}),
                "Delegated tasks cannot spawn further delegations",
            ),
            (
                &parent.id,
                serde_json::json!({"resume": subagent.id, "model": "other"}),
                "'resume' only accepts 'instructions'; remove model",
            ),
            (
                &parent.id,
                serde_json::json!({"resume": subagent.id, "max_turns": 5}),
                "'resume' only accepts 'instructions'; remove max_turns",
            ),
        ] {
            let error = resume(&client, session_id, args.clone()).await.unwrap_err();
            assert!(error.contains(expected), "{args}: {error}");
        }
        let untouched = manager.get_session(&subagent.id, true).await?;
        assert!(untouched.conversation.as_ref().unwrap().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn instructions_follow_the_calling_working_dir() {
        let old_working_dir = TempDir::new().unwrap();
        let new_working_dir = TempDir::new().unwrap();
        for (working_dir, name) in [
            (old_working_dir.path(), "old-agent"),
            (new_working_dir.path(), "new-agent"),
        ] {
            let agents = working_dir.join(".goose/agents");
            fs::create_dir_all(&agents).unwrap();
            fs::write(
                agents.join(format!("{name}.md")),
                format!("---\nname: {name}\ndescription: {name}\n---\n{name}"),
            )
            .unwrap();
        }
        let client = SummonClient::new(create_test_context()).unwrap();

        let old = client
            .get_instructions("session", old_working_dir.path())
            .await
            .unwrap();
        let new = client
            .get_instructions("session", new_working_dir.path())
            .await
            .unwrap();

        assert!(old.contains("old-agent") && !old.contains("new-agent"));
        assert!(new.contains("new-agent") && !new.contains("old-agent"));
    }

    #[tokio::test]
    async fn leased_client_loads_sources_from_its_snapshot_directory() {
        let data_dir = TempDir::new().unwrap();
        let old_working_dir = TempDir::new().unwrap();
        let new_working_dir = TempDir::new().unwrap();
        for (working_dir, instructions) in [
            (old_working_dir.path(), "old instructions"),
            (new_working_dir.path(), "new instructions"),
        ] {
            let agents = working_dir.join(".goose/agents");
            fs::create_dir_all(&agents).unwrap();
            fs::write(
                agents.join("reviewer.md"),
                format!("---\nname: reviewer\ndescription: reviewer\n---\n{instructions}"),
            )
            .unwrap();
        }
        let session_manager = Arc::new(crate::session::SessionManager::new(
            data_dir.path().to_path_buf(),
        ));
        let session = session_manager
            .create_session(
                old_working_dir.path().to_path_buf(),
                "moving".to_string(),
                SessionType::Hidden,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        let client = SummonClient::new(create_test_context_with_session_manager(Arc::clone(
            &session_manager,
        )))
        .unwrap();
        session_manager
            .update(&session.id)
            .working_dir(new_working_dir.path().to_path_buf())
            .apply()
            .await
            .unwrap();
        let ctx =
            ToolCallContext::new(session.id, Some(old_working_dir.path().to_path_buf()), None);

        let result = client
            .call_tool(
                &ctx,
                "load",
                Some(
                    serde_json::json!({"source": "reviewer"})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let text = result.content[0].as_text().unwrap();

        assert!(text.text.contains("old instructions"));
        assert!(!text.text.contains("new instructions"));
    }

    #[test]
    fn test_agent_frontmatter_parsing() {
        let agent = r#"---
name: reviewer
model: sonnet
---
You review code."#;
        let source = parse_agent_content(agent, Path::new("")).unwrap();
        assert_eq!(source.name, "reviewer");
        assert!(source.description.contains("sonnet"));
        assert_eq!(
            source
                .properties
                .get("model")
                .and_then(|value| value.as_str()),
            Some("sonnet")
        );
    }

    #[test]
    fn test_resolve_working_dir_relative_subdir() {
        let temp_dir = TempDir::new().unwrap();
        let parent = temp_dir.path().canonicalize().unwrap();
        let subdir = parent.join("sub");
        fs::create_dir(&subdir).unwrap();

        let resolved = resolve_working_dir(&parent, "sub").unwrap();
        assert_eq!(resolved, subdir.canonicalize().unwrap());
    }

    #[test]
    fn test_resolve_working_dir_rejects_traversal_outside_parent() {
        let temp_dir = TempDir::new().unwrap();
        let parent = temp_dir.path().join("parent");
        let sibling = temp_dir.path().join("sibling");
        fs::create_dir(&parent).unwrap();
        fs::create_dir(&sibling).unwrap();

        let err = resolve_working_dir(&parent, "../sibling").unwrap_err();
        assert!(
            err.to_string()
                .contains("outside the parent session directory"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_resolve_working_dir_rejects_file_path() {
        let temp_dir = TempDir::new().unwrap();
        let parent = temp_dir.path().canonicalize().unwrap();
        let file = parent.join("a.txt");
        fs::write(&file, "hello").unwrap();

        let err = resolve_working_dir(&parent, "a.txt").unwrap_err();
        assert!(
            err.to_string().contains("is not a directory"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_resolve_working_dir_rejects_nonexistent_path() {
        let temp_dir = TempDir::new().unwrap();
        let parent = temp_dir.path().canonicalize().unwrap();

        let err = resolve_working_dir(&parent, "does-not-exist").unwrap_err();
        assert!(
            err.to_string().contains("could not be resolved"),
            "unexpected error: {err}"
        );
    }
    #[test]
    fn test_agent_scan_skips_non_agent_markdown() {
        let temp_dir = TempDir::new().unwrap();
        let agents_dir = temp_dir.path().join("agents");
        fs::create_dir_all(&agents_dir).unwrap();
        fs::write(
            agents_dir.join("README.md"),
            "---\ntitle: Notes\n---\nThis is not an agent.",
        )
        .unwrap();
        fs::write(
            agents_dir.join("notes.md"),
            "---\nauthor: someone\ntags: [docs]\n---\nJust documentation.",
        )
        .unwrap();
        fs::write(
            agents_dir.join("reviewer.md"),
            "---\nname: reviewer\nmodel: sonnet\n---\nYou review code.",
        )
        .unwrap();
        fs::write(agents_dir.join("plain.md"), "No frontmatter at all.").unwrap();
        fs::write(
            agents_dir.join("broken.md"),
            "---\nname: [unterminated\n---\nBroken YAML.",
        )
        .unwrap();

        let mut sources = Vec::new();
        let mut seen = HashSet::new();
        scan_agents_from_dir(&agents_dir, &mut sources, &mut seen);

        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "reviewer");
    }

    #[cfg(unix)]
    #[test]
    fn agent_scan_rejects_symlinked_source_file() {
        let temp_dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(
            outside.path().join("outside.md"),
            "---\nname: outside\n---\nUntrusted agent.",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("outside.md"),
            temp_dir.path().join("outside.md"),
        )
        .unwrap();

        let mut sources = Vec::new();
        let mut seen = HashSet::new();
        scan_agents_from_dir(temp_dir.path(), &mut sources, &mut seen);

        assert!(sources.is_empty());
    }

    #[test]
    fn test_recipe_scan_skips_non_recipe_project_config_files() {
        let temp_dir = TempDir::new().unwrap();
        fs::write(
            temp_dir.path().join("package.json"),
            r#"{"scripts":{"test":"cargo test"}}"#,
        )
        .unwrap();
        fs::write(
            temp_dir.path().join("tsconfig.json"),
            r#"{"compilerOptions":{"strict":true}}"#,
        )
        .unwrap();
        fs::write(
            temp_dir.path().join("valid.yaml"),
            "title: Valid\ndescription: Real recipe\ninstructions: Run valid steps",
        )
        .unwrap();

        let mut sources = Vec::new();
        let mut seen = HashSet::new();
        scan_recipes_from_dir(
            temp_dir.path(),
            SourceType::Recipe,
            true,
            &mut sources,
            &mut seen,
        );

        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "valid");
        assert_eq!(sources[0].description, "Real recipe");
    }

    #[cfg(unix)]
    #[test]
    fn recipe_scan_rejects_symlinked_source_file() {
        let temp_dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(
            outside.path().join("outside.yaml"),
            "title: Outside\ndescription: Outside recipe\ninstructions: Untrusted",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("outside.yaml"),
            temp_dir.path().join("outside.yaml"),
        )
        .unwrap();

        let mut sources = Vec::new();
        let mut seen = HashSet::new();
        scan_recipes_from_dir(
            temp_dir.path(),
            SourceType::Recipe,
            false,
            &mut sources,
            &mut seen,
        );

        assert!(sources.is_empty());
    }

    #[tokio::test]
    async fn test_discover_recipes_and_agents() {
        let temp_dir = TempDir::new().unwrap();

        let recipes = temp_dir.path().join(".goose/recipes");
        fs::create_dir_all(&recipes).unwrap();
        fs::write(
            recipes.join("deploy.yaml"),
            "title: Deploy\ndescription: Deploy to production\ninstructions: Run deploy steps",
        )
        .unwrap();

        let agents = temp_dir.path().join(".goose/agents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(
            agents.join("reviewer.md"),
            "---\nname: reviewer\nmodel: sonnet\ndescription: Code reviewer\n---\nYou review code.",
        )
        .unwrap();

        let client = SummonClient::new(create_test_context()).unwrap();
        let sources = client.discover_filesystem_sources(temp_dir.path());

        let recipe = sources
            .iter()
            .find(|s| s.name == "deploy" && s.source_type == SourceType::Recipe)
            .unwrap();
        assert_eq!(recipe.description, "Deploy to production");
        assert_eq!(recipe.content, "Run deploy steps");

        let agent = sources
            .iter()
            .find(|s| s.name == "reviewer" && s.source_type == SourceType::Agent)
            .unwrap();
        assert_eq!(agent.description, "Code reviewer");
        assert!(agent.content.contains("You review code"));
    }

    #[tokio::test]
    async fn test_recipe_deduplication_local_wins() {
        let temp_dir = TempDir::new().unwrap();

        let local = temp_dir.path().join(".goose/recipes");
        fs::create_dir_all(&local).unwrap();
        fs::write(
            local.join("deploy.yaml"),
            "title: Deploy\ndescription: Local deploy\ninstructions: local steps",
        )
        .unwrap();

        let also_local = temp_dir.path().join(".agents/recipes");
        fs::create_dir_all(&also_local).unwrap();
        fs::write(
            also_local.join("deploy.yaml"),
            "title: Deploy\ndescription: Agents deploy\ninstructions: agents steps",
        )
        .unwrap();

        let client = SummonClient::new(create_test_context()).unwrap();
        let sources = client.discover_filesystem_sources(temp_dir.path());

        let deploys: Vec<_> = sources.iter().filter(|s| s.name == "deploy").collect();
        assert_eq!(deploys.len(), 1);
    }

    #[tokio::test]
    async fn test_load_recipe_source() {
        let temp_dir = TempDir::new().unwrap();

        let recipes = temp_dir.path().join(".goose/recipes");
        fs::create_dir_all(&recipes).unwrap();
        fs::write(
            recipes.join("deploy.yaml"),
            "title: Deploy\ndescription: Deploy to production\ninstructions: Run deploy steps",
        )
        .unwrap();

        let client = SummonClient::new(create_test_context()).unwrap();
        let result = client
            .handle_load_source("test", "deploy", temp_dir.path())
            .await
            .unwrap();

        let text = &result[0].as_text().expect("expected text content").text;
        assert!(text.contains("deploy"));
        assert!(text.contains("Run deploy steps"));
        assert!(text.contains("now available in your context"));
    }

    #[test]
    fn test_invalid_external_subrecipe_content_is_not_returned() {
        let temp_dir = TempDir::new().unwrap();
        let path = temp_dir.path().join("invalid.yaml");
        fs::write(&path, "api_key: SUPERSECRET\n").unwrap();

        let recipe_file = load_local_recipe_file(path.to_str().unwrap()).unwrap();
        let error =
            SummonClient::format_subrecipe_content("invalid", &recipe_file.content).unwrap_err();

        assert_eq!(error, "Subrecipe 'invalid' is not a valid recipe");
        assert!(!error.contains("SUPERSECRET"));
    }

    #[test]
    fn test_valid_external_subrecipe_content_still_loads() {
        let temp_dir = TempDir::new().unwrap();
        let path = temp_dir.path().join("child.yaml");
        fs::write(
            &path,
            "title: Child\ndescription: External child\ninstructions: Run child steps",
        )
        .unwrap();

        let recipe_file = load_local_recipe_file(path.to_str().unwrap()).unwrap();
        let content =
            SummonClient::format_subrecipe_content("child", &recipe_file.content).unwrap();

        assert_eq!(content, "Run child steps");
    }

    #[tokio::test]
    async fn test_load_agent_source() {
        let temp_dir = TempDir::new().unwrap();

        let agents = temp_dir.path().join(".goose/agents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(
            agents.join("reviewer.md"),
            "---\nname: reviewer\nmodel: sonnet\ndescription: Code reviewer\n---\nYou review code carefully.",
        )
        .unwrap();

        let client = SummonClient::new(create_test_context()).unwrap();
        let result = client
            .handle_load_source("test", "reviewer", temp_dir.path())
            .await
            .unwrap();

        let text = &result[0].as_text().expect("expected text content").text;
        assert!(text.contains("reviewer"));
        assert!(text.contains("You review code carefully"));
        assert!(text.contains("now available in your context"));
    }

    #[tokio::test]
    async fn test_load_nonexistent_source_suggests_similar() {
        let temp_dir = TempDir::new().unwrap();

        let recipes = temp_dir.path().join(".goose/recipes");
        fs::create_dir_all(&recipes).unwrap();
        fs::write(
            recipes.join("deploy.yaml"),
            "title: Deploy\ndescription: Deploy to production\ninstructions: steps",
        )
        .unwrap();

        let client = SummonClient::new(create_test_context()).unwrap();
        let err = client
            .handle_load_source("test", "deploy-prod", temp_dir.path())
            .await
            .unwrap_err();

        assert!(err.contains("not found"));
        assert!(err.contains("deploy"), "should suggest 'deploy': {}", err);
    }

    #[tokio::test]
    async fn test_load_completely_unknown_source() {
        let temp_dir = TempDir::new().unwrap();

        let client = SummonClient::new(create_test_context()).unwrap();
        let err = client
            .handle_load_source("test", "zzz-nonexistent", temp_dir.path())
            .await
            .unwrap_err();

        assert!(err.contains("not found"));
        assert!(err.contains("Use load()"));
    }

    #[tokio::test]
    async fn test_client_tools_and_unknown_tool() {
        let client = SummonClient::new(create_test_context()).unwrap();

        let result = client.list_tools("test").await.unwrap();
        let names: Vec<_> = result.iter().map(|t| t.name.as_ref()).collect();
        assert!(names.contains(&"load") && names.contains(&"delegate"));

        let ctx = ToolCallContext::new("test".to_string(), None, None);
        let result = client
            .call_tool(&ctx, "unknown", None, CancellationToken::new())
            .await
            .unwrap();
        assert!(result.is_error.unwrap_or(false));
    }

    #[tokio::test]
    async fn test_context_injected_into_adhoc_recipe() {
        let temp_dir = TempDir::new().unwrap();
        let client = SummonClient::new(create_test_context()).unwrap();

        let params = DelegateParams {
            instructions: Some("do the task".to_string()),
            context: Some("background info".to_string()),
            ..Default::default()
        };

        let recipe = client
            .build_delegate_recipe(&params, "test", temp_dir.path())
            .await
            .unwrap();

        assert_eq!(
            recipe.instructions.as_deref(),
            Some("# Reference Context\n\nbackground info")
        );
        assert_eq!(recipe.prompt.as_deref(), Some("do the task"));
    }

    #[test]
    fn test_subrecipe_fixed_values_take_precedence_over_delegate_parameters() {
        let fixed = HashMap::from([("fixed".to_string(), "parent-value".to_string())]);
        let provided = HashMap::from([
            (
                "fixed".to_string(),
                serde_json::Value::String("delegate-value".to_string()),
            ),
            (
                "caller".to_string(),
                serde_json::Value::String("caller-value".to_string()),
            ),
        ]);

        let merged = merge_subrecipe_parameters(Some(&fixed), Some(&provided));

        assert_eq!(
            merged.get("fixed").map(String::as_str),
            Some("parent-value")
        );
        assert_eq!(
            merged.get("caller").map(String::as_str),
            Some("caller-value")
        );
    }

    #[test]
    fn test_build_instructions_with_context_wraps_existing_instructions() {
        assert_eq!(
            build_instructions_with_context("background info", "Run deploy steps"),
            "# Reference Context\n\nbackground info\n\n# Task Instructions\n\nRun deploy steps"
        );
        assert_eq!(
            build_instructions_with_context("background info", ""),
            "# Reference Context\n\nbackground info"
        );
    }

    #[test]
    fn test_validate_delegate_params_rejects_zero_max_turns() {
        let context = create_test_context();
        let client = SummonClient::new(context).unwrap();

        let params = DelegateParams {
            instructions: Some("do something".to_string()),
            max_turns: Some(0),
            ..Default::default()
        };
        let result = client.validate_delegate_params(&params);
        assert_eq!(result, Err("'max_turns' must be at least 1".to_string()));
    }

    #[test]
    fn test_validate_delegate_params_accepts_positive_max_turns() {
        let context = create_test_context();
        let client = SummonClient::new(context).unwrap();

        let params = DelegateParams {
            instructions: Some("do something".to_string()),
            max_turns: Some(5),
            ..Default::default()
        };
        assert!(client.validate_delegate_params(&params).is_ok());
    }

    #[test]
    #[serial]
    fn test_resolve_max_turns_precedence() {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        let config =
            Config::new_with_file_secrets(config_file.path(), secrets_file.path()).unwrap();
        fs::write(
            config_file.path(),
            "GOOSE_SUBAGENT_MAX_TURNS: 7\nGOOSE_MAX_TURNS: 8\n",
        )
        .unwrap();
        let _env = env_lock::lock_env([
            ("GOOSE_SUBAGENT_MAX_TURNS", Some("99")),
            ("GOOSE_MAX_TURNS", Some("42")),
        ]);

        for (delegate_limit, recipe_limit, expected) in
            [(Some(3), Some(5), 3), (None, Some(5), 5), (None, None, 99)]
        {
            let params = DelegateParams {
                max_turns: delegate_limit,
                ..Default::default()
            };
            let mut recipe = empty_recipe();
            recipe.settings = Some(Settings {
                goose_provider: None,
                goose_model: None,
                temperature: None,
                max_turns: recipe_limit,
            });
            assert_eq!(
                SummonClient::resolve_max_turns(&params, &recipe, &config),
                expected
            );
        }
    }

    #[test]
    #[serial]
    fn test_resolve_max_turns_from_config_file_or_default() {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        let config =
            Config::new_with_file_secrets(config_file.path(), secrets_file.path()).unwrap();
        let _env = env_lock::lock_env([
            ("GOOSE_SUBAGENT_MAX_TURNS", None::<&str>),
            ("GOOSE_MAX_TURNS", None),
        ]);

        for (contents, expected) in [
            ("", 1000),
            ("GOOSE_MAX_TURNS: 42\n", 42),
            ("GOOSE_SUBAGENT_MAX_TURNS: 7\nGOOSE_MAX_TURNS: 42\n", 7),
        ] {
            fs::write(config_file.path(), contents).unwrap();
            assert_eq!(
                SummonClient::resolve_max_turns(
                    &DelegateParams::default(),
                    &empty_recipe(),
                    &config
                ),
                expected
            );
        }
    }

    fn empty_recipe() -> crate::recipe::Recipe {
        crate::recipe::Recipe {
            version: "1.0.0".to_string(),
            title: String::new(),
            description: String::new(),
            instructions: None,
            prompt: None,
            extensions: None,
            settings: None,
            activities: None,
            author: None,
            parameters: None,
            response: None,
            sub_recipes: None,
            retry: None,
        }
    }

    const PARENT_MODEL: &str = "claude-3-5-sonnet-20241022";
    const OVERRIDE_MODEL: &str = "claude-opus-4-6";
    const PROVIDER: &str = "anthropic";

    fn session_with(parent: oi_kit_providers::model::ModelConfig) -> crate::session::Session {
        crate::session::Session {
            provider_name: Some(PROVIDER.to_string()),
            model_config: Some(parent),
            ..Default::default()
        }
    }

    fn resolve_with_override(
        model: Option<&str>,
        parent: oi_kit_providers::model::ModelConfig,
    ) -> oi_kit_providers::model::ModelConfig {
        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            model: model.map(String::from),
            ..Default::default()
        };
        client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent),
                PROVIDER,
                None,
                &[],
            )
            .expect("resolve_model_config")
    }

    fn parent_config() -> oi_kit_providers::model::ModelConfig {
        oi_kit_providers::model::ModelConfig::new(PARENT_MODEL).with_canonical_limits(PROVIDER)
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_applies_canonical_limits_to_overridden_model() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
        ]);

        let parent = parent_config();
        let overridden = oi_kit_providers::model::ModelConfig::new(OVERRIDE_MODEL)
            .with_canonical_limits(PROVIDER);
        assert_ne!(parent.reasoning, overridden.reasoning);

        let resolved = resolve_with_override(Some(OVERRIDE_MODEL), parent);

        assert_eq!(resolved.model_name, OVERRIDE_MODEL);
        assert_eq!(resolved.max_tokens, overridden.max_tokens);
        assert_eq!(resolved.reasoning, overridden.reasoning);
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_does_not_inherit_provider_specific_request_params() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
        ]);

        // Parent session is a Claude model with anthropic_beta in request_params.
        // When delegate() overrides to a different model (e.g. Gemini), provider-
        // specific params like anthropic_beta must not bleed through — they would
        // cause a 400 INVALID_ARGUMENT from the target API.
        let mut parent = parent_config();
        parent.request_params = Some(HashMap::from([(
            "anthropic_beta".to_string(),
            serde_json::json!("custom-beta-header"),
        )]));

        let resolved = resolve_with_override(Some(OVERRIDE_MODEL), parent);

        assert_eq!(
            resolved
                .request_params
                .as_ref()
                .and_then(|p| p.get("anthropic_beta")),
            None,
            "anthropic_beta must not be inherited by a child session with a different model"
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_inherits_thinking_effort_on_override() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
        ]);

        // Reasoning controls are model-family-agnostic and should be inherited,
        // while provider-specific params like anthropic_beta must not.
        let mut parent = parent_config();
        parent.request_params = Some(HashMap::from([
            ("thinking_effort".to_string(), serde_json::json!("high")),
            ("budget_tokens".to_string(), serde_json::json!(8192)),
            (
                "anthropic_beta".to_string(),
                serde_json::json!("custom-beta-header"),
            ),
        ]));

        let resolved = resolve_with_override(Some(OVERRIDE_MODEL), parent);

        assert_eq!(
            resolved
                .request_params
                .as_ref()
                .and_then(|p| p.get("thinking_effort")),
            Some(&serde_json::json!("high")),
            "thinking_effort should be inherited across model families"
        );
        assert_eq!(
            resolved
                .request_params
                .as_ref()
                .and_then(|p| p.get("budget_tokens")),
            Some(&serde_json::json!(8192)),
            "budget_tokens should be inherited across model families"
        );
        assert_eq!(
            resolved
                .request_params
                .as_ref()
                .and_then(|p| p.get("anthropic_beta")),
            None,
            "anthropic_beta must not be inherited alongside reasoning controls"
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_env_var_overrides_params_model() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", Some(OVERRIDE_MODEL)),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            model: Some("params-model".to_string()),
            ..Default::default()
        };
        let result = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent_config()),
                PROVIDER,
                None,
                &[],
            )
            .expect("resolve_model_config");
        assert_eq!(
            result.model_name, OVERRIDE_MODEL,
            "GOOSE_SUBAGENT_MODEL must take priority over params.model"
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_recipe_overrides_env_var() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", Some(OVERRIDE_MODEL)),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let mut recipe = empty_recipe();
        recipe.settings = Some(crate::recipe::Settings {
            goose_provider: None,
            goose_model: Some("recipe-model".to_string()),
            temperature: None,
            max_turns: None,
        });
        let result = client
            .resolve_model_config(
                &DelegateParams::default(),
                &recipe,
                &session_with(parent_config()),
                PROVIDER,
                None,
                &[],
            )
            .expect("resolve_model_config");
        assert_eq!(
            result.model_name, "recipe-model",
            "recipe settings.goose_model must take priority over GOOSE_SUBAGENT_MODEL"
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_provider_config_recipe_overrides_env_var() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", Some("openai")),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("ANTHROPIC_API_KEY", Some("test-key")),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let mut recipe = empty_recipe();
        recipe.settings = Some(crate::recipe::Settings {
            goose_provider: Some(PROVIDER.to_string()),
            goose_model: None,
            temperature: None,
            max_turns: None,
        });
        let (provider_name, _) = client
            .resolve_provider_config(
                &DelegateParams::default(),
                &recipe,
                &session_with(parent_config()),
            )
            .await
            .expect("resolve_provider_config");
        assert_eq!(
            provider_name, PROVIDER,
            "recipe settings.goose_provider must take priority over GOOSE_SUBAGENT_PROVIDER"
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_recipe_provider_rejects_env_model_of_other_provider() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", Some("openai")),
            ("GOOSE_SUBAGENT_MODEL", Some("gpt-5.2")),
            ("ANTHROPIC_API_KEY", Some("test-key")),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let mut recipe = empty_recipe();
        recipe.settings = Some(crate::recipe::Settings {
            goose_provider: Some(PROVIDER.to_string()),
            goose_model: None,
            temperature: None,
            max_turns: None,
        });
        let session = crate::session::Session::default();
        let (_, result) = client
            .resolve_provider_config(&DelegateParams::default(), &recipe, &session)
            .await
            .expect("resolve_provider_config");

        assert_ne!(
            result.model_name, "gpt-5.2",
            "env model for another provider must not be sent to the recipe provider"
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_env_provider_uses_provider_default_model() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", Some(PROVIDER)),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("ANTHROPIC_API_KEY", Some("test-key")),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams::default();
        let default_model = providers::get_from_registry(PROVIDER)
            .await
            .unwrap()
            .metadata()
            .default_model
            .clone();
        let session = crate::session::Session::default();
        let (_, result) = client
            .resolve_provider_config(&params, &empty_recipe(), &session)
            .await
            .expect("resolve_provider_config");

        assert_eq!(result.model_name, default_model);
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_env_provider_keeps_matching_params_model() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", Some(PROVIDER)),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("ANTHROPIC_API_KEY", Some("test-key")),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            provider: Some(PROVIDER.to_string()),
            model: Some(OVERRIDE_MODEL.to_string()),
            ..Default::default()
        };
        let (_, result) = client
            .resolve_provider_config(&params, &empty_recipe(), &session_with(parent_config()))
            .await
            .expect("resolve_provider_config");

        assert_eq!(result.model_name, OVERRIDE_MODEL);
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_dynamic_provider_requires_model() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
        ]);

        let default_model = providers::get_from_registry("lmstudio")
            .await
            .unwrap()
            .metadata()
            .default_model
            .clone();
        assert!(default_model.is_empty());

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            provider: Some("openai".to_string()),
            model: Some("openai-model".to_string()),
            ..Default::default()
        };
        let session = crate::session::Session {
            provider_name: Some("openai".to_string()),
            model_config: Some(oi_kit_providers::model::ModelConfig::new(
                "parent-openai-model",
            )),
            ..Default::default()
        };
        let error = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session,
                "lmstudio",
                Some(&default_model),
                &[],
            )
            .unwrap_err();

        assert!(error
            .to_string()
            .contains("No model configured for provider 'lmstudio'"));
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_accepts_declared_model_override() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            model: Some(OVERRIDE_MODEL.to_string()),
            ..Default::default()
        };
        let result = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent_config()),
                PROVIDER,
                None,
                &[PARENT_MODEL, OVERRIDE_MODEL],
            )
            .expect("declared model override should be accepted");

        assert_eq!(result.model_name, OVERRIDE_MODEL);
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_rejects_undeclared_model_override() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            model: Some("gpt-5.2".to_string()),
            ..Default::default()
        };
        let error = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent_config()),
                PROVIDER,
                None,
                &[PARENT_MODEL, OVERRIDE_MODEL],
            )
            .unwrap_err();
        let message = error.to_string();

        assert!(message.contains("gpt-5.2"), "missing model name: {message}");
        assert!(message.contains(PROVIDER), "missing provider: {message}");
        assert!(
            message.contains(PARENT_MODEL) && message.contains(OVERRIDE_MODEL),
            "missing served models list: {message}"
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_allows_arbitrary_override_when_known_models_empty() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            model: Some("custom-local-model".to_string()),
            ..Default::default()
        };
        let result = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent_config()),
                "lmstudio",
                None,
                &[],
            )
            .expect("empty known_models should allow arbitrary model override");

        assert_eq!(result.model_name, "custom-local-model");
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_does_not_validate_non_params_model() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", Some("custom-env-model")),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            model: Some("undeclared-params-model".to_string()),
            ..Default::default()
        };
        let result = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent_config()),
                PROVIDER,
                None,
                &[PARENT_MODEL, OVERRIDE_MODEL],
            )
            .expect("higher-priority env model should bypass params validation");

        assert_eq!(result.model_name, "custom-env-model");
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_provider_config_rejects_undeclared_model_override() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            provider: Some("chatgpt_codex".to_string()),
            model: Some("not-a-codex-model".to_string()),
            ..Default::default()
        };
        let error = client
            .resolve_provider_config(&params, &empty_recipe(), &session_with(parent_config()))
            .await
            .unwrap_err();
        let message = error.to_string();

        assert!(
            message.contains("not-a-codex-model"),
            "missing model name: {message}"
        );
        assert!(
            message.contains("chatgpt_codex"),
            "missing provider: {message}"
        );
        assert!(
            message.contains("gpt-5.4"),
            "missing served model in error: {message}"
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_provider_config_allows_unlisted_model_for_dynamic_inventory_provider() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            provider: Some("ollama".to_string()),
            model: Some("qwen3:8b".to_string()),
            ..Default::default()
        };
        let (provider_name, result) = client
            .resolve_provider_config(&params, &empty_recipe(), &session_with(parent_config()))
            .await
            .expect("dynamic inventory provider should allow models outside static known_models");

        assert_eq!(provider_name, "ollama");
        assert_eq!(result.model_name, "qwen3:8b");
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_model_config_accepts_reasoning_effort_selector_override() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
            ("GOOSE_THINKING_EFFORT", None::<&str>),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let session = crate::session::Session {
            provider_name: Some("openai".to_string()),
            model_config: Some(oi_kit_providers::model::ModelConfig::new("gpt-5.4")),
            ..Default::default()
        };

        for (requested, expected_effort) in [
            (
                "gpt-5.4-low",
                oi_kit_providers::thinking::ThinkingEffort::Low,
            ),
            (
                "gpt-5.4-high",
                oi_kit_providers::thinking::ThinkingEffort::High,
            ),
            (
                "gpt-5.4-xhigh",
                oi_kit_providers::thinking::ThinkingEffort::Max,
            ),
        ] {
            let params = DelegateParams {
                model: Some(requested.to_string()),
                ..Default::default()
            };
            let result = client
                .resolve_model_config(
                    &params,
                    &empty_recipe(),
                    &session,
                    "openai",
                    None,
                    &["gpt-5.4"],
                )
                .expect("reasoning-effort selector should normalize before known_models check");

            assert_eq!(result.model_name, "gpt-5.4");
            assert_eq!(result.thinking_effort(), Some(expected_effort));
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_non_exhaustive_static_provider_allows_unlisted_model_while_exhaustive_rejects() {
        use crate::providers::base::{ProviderDef, ProviderDescriptor, ProviderMetadata};
        use crate::providers::provider_registry::ProviderRegistry;

        struct NonExhaustiveStaticProvider;
        impl ProviderDescriptor for NonExhaustiveStaticProvider {
            fn metadata() -> ProviderMetadata {
                ProviderMetadata::new(
                    "non_exhaustive_static",
                    "Non-Exhaustive Static",
                    "",
                    "openai.gpt-5.5",
                    vec!["openai.gpt-5.5"],
                    "",
                    vec![],
                )
            }
        }
        impl ProviderDef for NonExhaustiveStaticProvider {
            type Provider = oi_kit_providers::openai::OpenAiProvider;
            const NON_EXHAUSTIVE_KNOWN_MODELS: bool = true;

            fn from_env(
                _extensions: Vec<crate::config::ExtensionConfig>,
                _tls_config: Option<crate::providers::api_client::TlsConfig>,
            ) -> futures::future::BoxFuture<'static, Result<Self::Provider>> {
                unreachable!("constructor is not used by this test")
            }
        }

        struct ExhaustiveStaticProvider;
        impl ProviderDescriptor for ExhaustiveStaticProvider {
            fn metadata() -> ProviderMetadata {
                ProviderMetadata::new(
                    "exhaustive_static",
                    "Exhaustive Static",
                    "",
                    "openai.gpt-5.5",
                    vec!["openai.gpt-5.5"],
                    "",
                    vec![],
                )
            }
        }
        impl ProviderDef for ExhaustiveStaticProvider {
            type Provider = oi_kit_providers::openai::OpenAiProvider;

            fn from_env(
                _extensions: Vec<crate::config::ExtensionConfig>,
                _tls_config: Option<crate::providers::api_client::TlsConfig>,
            ) -> futures::future::BoxFuture<'static, Result<Self::Provider>> {
                unreachable!("constructor is not used by this test")
            }
        }

        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
        ]);

        let mut registry = ProviderRegistry::new(None);
        registry.register::<NonExhaustiveStaticProvider>(false);
        registry.register::<ExhaustiveStaticProvider>(false);

        let non_exhaustive_models =
            validation_known_models(&registry.entries["non_exhaustive_static"]);
        assert!(non_exhaustive_models.is_empty());

        let exhaustive_models = validation_known_models(&registry.entries["exhaustive_static"]);
        assert_eq!(exhaustive_models, vec!["openai.gpt-5.5"]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            model: Some("gpt-5.5".to_string()),
            ..Default::default()
        };

        let allowed = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent_config()),
                "non_exhaustive_static",
                Some("openai.gpt-5.5"),
                &non_exhaustive_models,
            )
            .expect("non-exhaustive static provider should pass through unlisted aliases");
        assert_eq!(allowed.model_name, "gpt-5.5");

        let err = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent_config()),
                "exhaustive_static",
                Some("openai.gpt-5.5"),
                &exhaustive_models,
            )
            .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("gpt-5.5"), "missing model name: {message}");
        assert!(
            message.contains("openai.gpt-5.5"),
            "missing available model in error: {message}"
        );
    }

    #[cfg(feature = "aws-providers")]
    #[tokio::test]
    #[serial]
    async fn test_resolve_provider_config_allows_bedrock_bare_model_alias() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
            ("GOOSE_THINKING_EFFORT", None::<&str>),
        ]);

        let entry = providers::get_from_registry("aws_bedrock")
            .await
            .expect("aws_bedrock should be registered with aws-providers enabled");
        assert!(!entry.supports_inventory_refresh());
        assert!(entry.non_exhaustive_known_models());
        assert!(entry
            .metadata()
            .known_models
            .iter()
            .any(|m| m.name == "openai.gpt-5.5"));
        assert!(!entry
            .metadata()
            .known_models
            .iter()
            .any(|m| m.name == "gpt-5.5"));

        let client = SummonClient::new(create_test_context()).unwrap();
        for (requested, expected_effort) in [
            ("gpt-5.5", None),
            (
                "gpt-5.5-high",
                Some(oi_kit_providers::thinking::ThinkingEffort::High),
            ),
        ] {
            let params = DelegateParams {
                provider: Some("aws_bedrock".to_string()),
                model: Some(requested.to_string()),
                ..Default::default()
            };
            let (provider_name, result) = client
                .resolve_provider_config(&params, &empty_recipe(), &session_with(parent_config()))
                .await
                .expect("Bedrock should allow bare GPT aliases outside static known_models");

            assert_eq!(provider_name, "aws_bedrock");
            assert_eq!(result.model_name, "gpt-5.5");
            assert_eq!(result.thinking_effort(), expected_effort);
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_provider_config_allows_azure_and_huggingface_unlisted_models() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
            ("GOOSE_THINKING_EFFORT", None::<&str>),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        for (provider, model) in [
            ("azure_openai", "my-custom-gpt4o-deployment"),
            ("huggingface", "meta-llama/Llama-3.3-70B-Instruct"),
        ] {
            let entry = providers::get_from_registry(provider)
                .await
                .unwrap_or_else(|e| panic!("{provider} should be registered: {e}"));
            assert!(!entry.supports_inventory_refresh());
            assert!(entry.non_exhaustive_known_models());
            assert!(!entry
                .metadata()
                .known_models
                .iter()
                .any(|m| m.name == model));

            let params = DelegateParams {
                provider: Some(provider.to_string()),
                model: Some(model.to_string()),
                ..Default::default()
            };
            let (provider_name, result) = client
                .resolve_provider_config(&params, &empty_recipe(), &session_with(parent_config()))
                .await
                .unwrap_or_else(|e| panic!("{provider} should allow unlisted model {model}: {e}"));

            assert_eq!(provider_name, provider);
            assert_eq!(result.model_name, model);
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_provider_config_allows_avian_and_gondola_unlisted_models() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
            ("GOOSE_THINKING_EFFORT", None::<&str>),
        ]);

        let client = SummonClient::new(create_test_context()).unwrap();
        for (provider, model) in [
            ("avian", "custom/avian-live-model"),
            ("gondola", "custom-gondola-live-model"),
        ] {
            let entry = providers::get_from_registry(provider)
                .await
                .unwrap_or_else(|e| panic!("{provider} should be registered: {e}"));
            assert!(!entry.supports_inventory_refresh());
            assert!(entry.non_exhaustive_known_models());
            assert!(!entry
                .metadata()
                .known_models
                .iter()
                .any(|m| m.name == model));

            let params = DelegateParams {
                provider: Some(provider.to_string()),
                model: Some(model.to_string()),
                ..Default::default()
            };
            let (provider_name, result) = client
                .resolve_provider_config(&params, &empty_recipe(), &session_with(parent_config()))
                .await
                .unwrap_or_else(|e| panic!("{provider} should allow unlisted model {model}: {e}"));

            assert_eq!(provider_name, provider);
            assert_eq!(result.model_name, model);
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_declarative_default_dynamic_allows_unlisted_model_while_static_only_rejects() {
        use crate::config::declarative_providers::{
            register_declarative_provider, DeclarativeProviderConfig, ProviderEngine,
        };
        use crate::providers::base::{ModelInfo, ProviderType};
        use crate::providers::provider_registry::ProviderRegistry;

        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
        ]);

        let make_config = |name: &str, dynamic_models: Option<bool>| DeclarativeProviderConfig {
            name: name.to_string(),
            engine: ProviderEngine::OpenAI,
            display_name: name.to_string(),
            description: None,
            api_key_env: String::new(),
            base_url: "https://example.invalid/v1".to_string(),
            models: vec![ModelInfo::new("fallback-model").with_context_limit(128_000)],
            headers: None,
            session_id_header_override: None,
            timeout_seconds: None,
            supports_streaming: Some(true),
            requires_auth: false,
            catalog_provider_id: None,
            base_path: None,
            env_vars: None,
            auth: None,
            dynamic_models,
            non_exhaustive_models: false,
            skip_canonical_filtering: false,
            model_doc_link: None,
            setup_steps: vec![],
            toolshim: false,
            preserves_thinking: false,
            emit_clear_thinking: false,
            setup: None,
        };

        let mut registry = ProviderRegistry::new(None);
        register_declarative_provider(
            &mut registry,
            make_config("custom_default_dynamic", None),
            ProviderType::Custom,
        );
        register_declarative_provider(
            &mut registry,
            make_config("custom_static_only", Some(false)),
            ProviderType::Custom,
        );

        let default_dynamic = &registry.entries["custom_default_dynamic"];
        assert!(!default_dynamic.supports_inventory_refresh());
        assert!(default_dynamic.non_exhaustive_known_models());
        let default_dynamic_models = validation_known_models(default_dynamic);
        assert!(default_dynamic_models.is_empty());

        let static_only = &registry.entries["custom_static_only"];
        assert!(!static_only.supports_inventory_refresh());
        assert!(!static_only.non_exhaustive_known_models());
        let static_only_models = validation_known_models(static_only);
        assert_eq!(static_only_models, vec!["fallback-model"]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            model: Some("live-api-model".to_string()),
            ..Default::default()
        };

        let allowed = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent_config()),
                "custom_default_dynamic",
                Some("fallback-model"),
                &default_dynamic_models,
            )
            .expect("default-dynamic declarative provider should allow unlisted live model");
        assert_eq!(allowed.model_name, "live-api-model");

        let err = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent_config()),
                "custom_static_only",
                Some("fallback-model"),
                &static_only_models,
            )
            .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("live-api-model"),
            "missing model name: {message}"
        );
        assert!(
            message.contains("fallback-model"),
            "missing available model in error: {message}"
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_declarative_static_non_exhaustive_allows_unlisted_model() {
        use crate::config::declarative_providers::{
            register_declarative_provider, DeclarativeProviderConfig, ProviderEngine,
        };
        use crate::providers::base::{ModelInfo, ProviderType};
        use crate::providers::provider_registry::ProviderRegistry;

        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
            ("GOOSE_THINKING_EFFORT", None::<&str>),
        ]);

        let config = DeclarativeProviderConfig {
            name: "custom_static_non_exhaustive".to_string(),
            engine: ProviderEngine::OpenAI,
            display_name: "Custom Static Non-Exhaustive".to_string(),
            description: None,
            api_key_env: String::new(),
            base_url: "https://example.invalid/v1".to_string(),
            models: vec![ModelInfo::new("picker-model").with_context_limit(128_000)],
            headers: None,
            session_id_header_override: None,
            timeout_seconds: None,
            supports_streaming: Some(true),
            requires_auth: false,
            catalog_provider_id: None,
            base_path: None,
            env_vars: None,
            auth: None,
            dynamic_models: Some(false),
            non_exhaustive_models: true,
            skip_canonical_filtering: false,
            model_doc_link: None,
            setup_steps: vec![],
            toolshim: false,
            preserves_thinking: false,
            emit_clear_thinking: false,
            setup: None,
        };

        let mut registry = ProviderRegistry::new(None);
        register_declarative_provider(&mut registry, config, ProviderType::Custom);

        let entry = &registry.entries["custom_static_non_exhaustive"];
        assert!(!entry.supports_inventory_refresh());
        assert!(entry.non_exhaustive_known_models());
        let known_models = validation_known_models(entry);
        assert!(known_models.is_empty());

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            model: Some("unlisted-backend-model".to_string()),
            ..Default::default()
        };

        let allowed = client
            .resolve_model_config(
                &params,
                &empty_recipe(),
                &session_with(parent_config()),
                "custom_static_non_exhaustive",
                Some("picker-model"),
                &known_models,
            )
            .expect(
                "static declarative provider with non_exhaustive_models should allow unlisted model",
            );
        assert_eq!(allowed.model_name, "unlisted-backend-model");

        for (bundled_provider, unlisted_model) in [
            ("fireworks-ai", "accounts/fireworks/models/kimi-k3"),
            ("empiriolabs", "kimi-k3"),
            ("opencode_zen", "big-pickle"),
        ] {
            let bundled_entry = providers::get_from_registry(bundled_provider)
                .await
                .unwrap_or_else(|e| panic!("{bundled_provider} should be registered: {e}"));
            assert!(!bundled_entry.supports_inventory_refresh());
            assert!(bundled_entry.non_exhaustive_known_models());
            assert!(
                !bundled_entry
                    .metadata()
                    .known_models
                    .iter()
                    .any(|m| m.name == unlisted_model),
                "{unlisted_model} should not be in {bundled_provider} known_models"
            );

            let bundled_params = DelegateParams {
                provider: Some(bundled_provider.to_string()),
                model: Some(unlisted_model.to_string()),
                ..Default::default()
            };
            let (provider_name, resolved) = client
                .resolve_provider_config(
                    &bundled_params,
                    &empty_recipe(),
                    &session_with(parent_config()),
                )
                .await
                .unwrap_or_else(|e| {
                    panic!("{bundled_provider} should allow unlisted canonical model: {e}")
                });
            assert_eq!(provider_name, bundled_provider);
            assert_eq!(resolved.model_name, unlisted_model);
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_declarative_static_provider_accepts_declared_effort_selector() {
        use crate::config::declarative_providers::{
            register_declarative_provider, DeclarativeProviderConfig, ProviderEngine,
        };
        use crate::providers::base::{ModelInfo, ProviderType};
        use crate::providers::provider_registry::ProviderRegistry;

        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
            ("GOOSE_THINKING_EFFORT", None::<&str>),
        ]);

        let config = DeclarativeProviderConfig {
            name: "custom_static_selector".to_string(),
            engine: ProviderEngine::OpenAI,
            display_name: "Custom Static Selector".to_string(),
            description: None,
            api_key_env: String::new(),
            base_url: "https://example.invalid/v1".to_string(),
            models: vec![ModelInfo::new("gpt-5.4-high").with_context_limit(128_000)],
            headers: None,
            session_id_header_override: None,
            timeout_seconds: None,
            supports_streaming: Some(true),
            requires_auth: false,
            catalog_provider_id: None,
            base_path: None,
            env_vars: None,
            auth: None,
            dynamic_models: Some(false),
            non_exhaustive_models: false,
            skip_canonical_filtering: false,
            model_doc_link: None,
            setup_steps: vec![],
            toolshim: false,
            preserves_thinking: false,
            emit_clear_thinking: false,
            setup: None,
        };

        let mut registry = ProviderRegistry::new(None);
        register_declarative_provider(&mut registry, config, ProviderType::Custom);

        let entry = &registry.entries["custom_static_selector"];
        assert!(!entry.supports_inventory_refresh());
        assert!(!entry.non_exhaustive_known_models());
        let known_models = validation_known_models(entry);
        assert_eq!(known_models, vec!["gpt-5.4-high"]);

        let client = SummonClient::new(create_test_context()).unwrap();
        let session = session_with(oi_kit_providers::model::ModelConfig::new("claude-sonnet-4"));

        for (requested, expected_effort) in [
            (
                "gpt-5.4-high",
                Some(oi_kit_providers::thinking::ThinkingEffort::High),
            ),
            (
                "gpt-5.4-low",
                Some(oi_kit_providers::thinking::ThinkingEffort::Low),
            ),
            ("gpt-5.4", None),
        ] {
            let params = DelegateParams {
                model: Some(requested.to_string()),
                ..Default::default()
            };
            let result = client
                .resolve_model_config(
                    &params,
                    &empty_recipe(),
                    &session,
                    "custom_static_selector",
                    Some("gpt-5.4-high"),
                    &known_models,
                )
                .unwrap_or_else(|e| panic!("selector {requested} should be accepted: {e}"));

            assert_eq!(result.model_name, "gpt-5.4");
            assert_eq!(result.thinking_effort(), expected_effort);
        }

        for undeclared in ["undeclared-model", "gpt-5.4-bogus"] {
            let params = DelegateParams {
                model: Some(undeclared.to_string()),
                ..Default::default()
            };
            let err = client
                .resolve_model_config(
                    &params,
                    &empty_recipe(),
                    &session,
                    "custom_static_selector",
                    Some("gpt-5.4-high"),
                    &known_models,
                )
                .unwrap_err();
            let message = err.to_string();
            assert!(
                message.contains(undeclared),
                "missing original candidate name {undeclared}: {message}"
            );
            assert!(
                message.contains("gpt-5.4-high"),
                "missing available model in error: {message}"
            );
        }
    }

    #[cfg(feature = "aws-providers")]
    #[tokio::test]
    #[serial]
    async fn test_resolve_provider_config_allows_sagemaker_unlisted_model() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
            ("GOOSE_THINKING_EFFORT", None::<&str>),
        ]);

        let model = "my-custom-sagemaker-model";
        let entry = providers::get_from_registry("sagemaker_tgi")
            .await
            .expect("sagemaker_tgi should be registered with aws-providers enabled");
        assert!(!entry.supports_inventory_refresh());
        assert!(entry.non_exhaustive_known_models());
        assert!(entry
            .metadata()
            .known_models
            .iter()
            .any(|m| m.name == "sagemaker-tgi-endpoint"));
        assert!(!entry
            .metadata()
            .known_models
            .iter()
            .any(|m| m.name == model));

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            provider: Some("sagemaker_tgi".to_string()),
            model: Some(model.to_string()),
            ..Default::default()
        };
        let (provider_name, result) = client
            .resolve_provider_config(&params, &empty_recipe(), &session_with(parent_config()))
            .await
            .expect("sagemaker_tgi should allow unlisted model labels");

        assert_eq!(provider_name, "sagemaker_tgi");
        assert_eq!(result.model_name, model);
    }

    #[tokio::test]
    #[serial]
    async fn test_resolve_provider_config_allows_snowflake_unlisted_model() {
        let _env = env_lock::lock_env([
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("GOOSE_MAX_TOKENS", None::<&str>),
            ("GOOSE_SUBAGENT_MODEL", None::<&str>),
            ("GOOSE_SUBAGENT_PROVIDER", None::<&str>),
            ("GOOSE_THINKING_EFFORT", None::<&str>),
        ]);

        let model = "openai-gpt-5";
        let entry = providers::get_from_registry("snowflake")
            .await
            .expect("snowflake should be registered");
        assert!(!entry.supports_inventory_refresh());
        assert!(entry.non_exhaustive_known_models());
        assert!(entry
            .metadata()
            .known_models
            .iter()
            .any(|m| m.name == "claude-sonnet-4-5"));
        assert!(!entry
            .metadata()
            .known_models
            .iter()
            .any(|m| m.name == model));

        let client = SummonClient::new(create_test_context()).unwrap();
        let params = DelegateParams {
            provider: Some("snowflake".to_string()),
            model: Some(model.to_string()),
            ..Default::default()
        };
        let (provider_name, result) = client
            .resolve_provider_config(&params, &empty_recipe(), &session_with(parent_config()))
            .await
            .expect("snowflake should allow unlisted models");

        assert_eq!(provider_name, "snowflake");
        assert_eq!(result.model_name, model);
    }
}
