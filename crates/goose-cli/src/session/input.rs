use super::completion::GooseCompleter;
use super::paste::{
    read_paste_aware_input, PasteAwareEnterHandler, PasteCaptureHandler, PasteState,
};
use super::{CompletionCache, HintStatus};
use anyhow::Result;
use goose::agents::CustomSlashCommand;
use goose::config::{Config, GooseMode};
use rustyline::Editor;
use shlex;
use std::collections::HashMap;
use std::sync::Arc;
use strum::VariantNames;

/// Slash-command names the CLI itself intercepts in `handle_slash_command`,
/// or the runtime treats as builtin. Custom commands carrying these names
/// are never suggested or listed — CLI interception wins over dispatch.
///
/// Half-shadowed families (`/extension`, `/builtin`, `/mode` intercept only
/// with a trailing argument) are reserved wholesale: offering a custom
/// command that only works argument-less would be misleading, and the
/// with-argument interception cannot be un-done.
pub(crate) const CLI_RESERVED_COMMANDS: &[&str] = &[
    "exit",
    "quit",
    "?",
    "help",
    "t",
    "r",
    "extension",
    "builtin",
    "mode",
    "model",
    "new",
    "rename",
    "edit",
];

/// Single authority for "is this name off-limits to custom commands", shared
/// by tab completion and the help listing.
pub(crate) fn is_cli_reserved(name: &str) -> bool {
    let normalized = goose::slash_commands::util::normalize_command_name(name);
    CLI_RESERVED_COMMANDS.contains(&normalized.as_str())
        || goose::slash_commands::slash_command::is_builtin_command(&normalized)
}

#[derive(Debug)]
pub enum InputResult {
    Message(String),
    Exit,
    AddExtension(String),
    AddBuiltin(String),
    ToggleTheme,
    SelectTheme(String),
    Retry,
    ListPrompts(Option<String>),
    PromptCommand(PromptCommandOptions),
    GooseMode(String),
    Model(ModelCommandOptions),
    Clear,
    New,
    Rename(String),
    Compact,
    ToggleFullToolOutput,
    Edit(Option<String>),
    ListSkills,
    LoadSkills(Vec<String>),
}

#[derive(Debug)]
pub struct PromptCommandOptions {
    pub name: String,
    pub info: bool,
    pub arguments: HashMap<String, String>,
}

#[derive(Debug, Default)]
pub struct ModelCommandOptions {
    pub provider: Option<String>,
    pub model: Option<String>,
}

struct CtrlCHandler {
    completion_cache: Arc<std::sync::RwLock<CompletionCache>>,
}

impl CtrlCHandler {
    fn new(completion_cache: Arc<std::sync::RwLock<CompletionCache>>) -> Self {
        Self { completion_cache }
    }
}

impl rustyline::ConditionalEventHandler for CtrlCHandler {
    /// Handle Ctrl+C to clear the line if text is entered, otherwise check if we should exit.
    fn handle(
        &self,
        _event: &rustyline::Event,
        _n: u16,
        _positive: bool,
        ctx: &rustyline::EventContext,
    ) -> Option<rustyline::Cmd> {
        if !ctx.line().is_empty() {
            // Clear the line if there's text
            let mut cache = self.completion_cache.write().unwrap();
            cache.hint_status = HintStatus::Default;
            Some(rustyline::Cmd::Kill(rustyline::Movement::WholeBuffer))
        } else {
            let mut cache = self.completion_cache.write().unwrap();

            if cache.hint_status == HintStatus::MaybeExit {
                return Some(rustyline::Cmd::Interrupt);
            }

            cache.hint_status = HintStatus::MaybeExit;
            drop(cache);

            Some(rustyline::Cmd::Repaint)
        }
    }
}

/// The Ctrl-modified character that inserts a newline instead of submitting the
/// prompt. Configurable via `GOOSE_CLI_NEWLINE_KEY`, defaulting to `j` (Ctrl+J).
/// Characters already bound to other actions are rejected: `m` (Ctrl+M is Enter)
/// and `c` (Ctrl+C interrupts), both of which would otherwise shadow the paste
/// and interrupt handlers.
pub fn get_newline_key() -> char {
    Config::global()
        .get_param::<String>("GOOSE_CLI_NEWLINE_KEY")
        .ok()
        .and_then(|s| s.chars().next())
        .map(|c| c.to_ascii_lowercase())
        .filter(|c| !matches!(c, 'm' | 'c'))
        .unwrap_or('j')
}

/// Determine whether the editor should be used for every prompt.
///
/// When `goose_prompt_editor` is configured, defaults to `true` (backward compat).
/// Users can override by explicitly setting `goose_prompt_editor_always` to `false`.
/// When no editor is configured, defaults to `false`.
fn should_use_editor_always(
    prompt_editor: Option<&str>,
    editor_always_override: Option<bool>,
) -> bool {
    let has_editor = prompt_editor.map(|s| !s.is_empty()).unwrap_or(false);
    editor_always_override.unwrap_or(has_editor)
}

pub fn get_input(
    editor: &mut Editor<GooseCompleter, rustyline::history::DefaultHistory>,
    conversation_messages: Option<&Vec<String>>,
) -> Result<InputResult> {
    let config = Config::global();
    let prompt_editor = config.get_goose_prompt_editor().ok().flatten();
    let editor_always_override = config.get_goose_prompt_editor_always().ok().flatten();
    let editor_always = should_use_editor_always(prompt_editor.as_deref(), editor_always_override);

    if editor_always {
        if let Ok(Some(editor_cmd)) = config.get_goose_prompt_editor() {
            if !editor_cmd.is_empty() {
                let messages = extract_recent_messages(conversation_messages);
                let message_refs: Vec<&str> = messages.iter().map(|s| s.as_str()).collect();
                let (message, has_meaningful_content) =
                    crate::session::editor::get_editor_input(&editor_cmd, &message_refs, None)?;

                if has_meaningful_content {
                    editor.add_history_entry(message.as_str())?;
                    return Ok(InputResult::Message(message));
                }
                // Empty editor content — fall through to inline prompt
            }
        }
    }

    let completion_cache = editor
        .helper()
        .map(|h| h.completion_cache.clone())
        .ok_or_else(|| anyhow::anyhow!("Editor helper not set"))?;

    let paste_state = Arc::new(std::sync::RwLock::new(PasteState::default()));

    editor.bind_sequence(
        rustyline::Event::Any,
        rustyline::EventHandler::Conditional(Box::new(PasteCaptureHandler::new(
            paste_state.clone(),
        ))),
    );

    editor.bind_sequence(
        rustyline::KeyEvent(rustyline::KeyCode::Enter, rustyline::Modifiers::NONE),
        rustyline::EventHandler::Conditional(Box::new(PasteAwareEnterHandler::new(
            paste_state.clone(),
        ))),
    );

    editor.bind_sequence(
        rustyline::KeyEvent(rustyline::KeyCode::Char('m'), rustyline::Modifiers::CTRL),
        rustyline::EventHandler::Conditional(Box::new(PasteAwareEnterHandler::new(
            paste_state.clone(),
        ))),
    );

    editor.bind_sequence(
        rustyline::KeyEvent(
            rustyline::KeyCode::Char(get_newline_key()),
            rustyline::Modifiers::CTRL,
        ),
        rustyline::EventHandler::Simple(rustyline::Cmd::Newline),
    );

    editor.bind_sequence(
        rustyline::KeyEvent(rustyline::KeyCode::Char('c'), rustyline::Modifiers::CTRL),
        rustyline::EventHandler::Conditional(Box::new(CtrlCHandler::new(completion_cache.clone()))),
    );

    let input = match read_paste_aware_input(editor, paste_state) {
        Ok(text) => text,
        Err(e) => match e {
            rustyline::error::ReadlineError::Interrupted => return Ok(InputResult::Exit),
            rustyline::error::ReadlineError::Eof => return Ok(InputResult::Exit),
            _ => return Err(e.into()),
        },
    };

    // Add valid input to history (history saving to file is handled in the Session::interactive method)
    if !input.trim().is_empty() {
        editor.add_history_entry(input.as_str())?;
    }

    // Handle non-slash commands first
    if !input.starts_with('/') {
        let trimmed = input.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("exit")
            || trimmed.eq_ignore_ascii_case("quit")
        {
            return Ok(if trimmed.is_empty() {
                InputResult::Retry
            } else {
                InputResult::Exit
            });
        }
        return Ok(InputResult::Message(trimmed.to_string()));
    }

    // Handle slash commands. Read the listing only now that readline has
    // returned: the shared cache may have been refreshed (background loader or
    // TTL re-check) while the prompt was open, and no lock is held across the
    // blocking prompt either way.
    let custom_commands = completion_cache.read().unwrap().custom_commands.clone();
    match handle_slash_command(&input, &custom_commands) {
        Some(result) => Ok(result),
        None => Ok(InputResult::Message(input.trim().to_string())),
    }
}

fn handle_slash_command(
    input: &str,
    custom_commands: &[CustomSlashCommand],
) -> Option<InputResult> {
    let input = input.trim();

    // Command prefix constants
    const CMD_PROMPTS: &str = "/prompts ";
    const CMD_PROMPT: &str = "/prompt";
    const CMD_PROMPT_WITH_SPACE: &str = "/prompt ";
    const CMD_EXTENSION: &str = "/extension ";
    const CMD_BUILTIN: &str = "/builtin ";
    const CMD_MODE: &str = "/mode ";
    const CMD_MODEL: &str = "/model";
    const CMD_MODEL_WITH_SPACE: &str = "/model ";
    const CMD_CLEAR: &str = "/clear";
    const CMD_NEW: &str = "/new";
    const CMD_RENAME: &str = "/rename";
    const CMD_COMPACT: &str = "/compact";
    const CMD_SUMMARIZE_DEPRECATED: &str = "/summarize";
    const CMD_EDIT: &str = "/edit";
    const CMD_EDIT_WITH_SPACE: &str = "/edit ";
    const CMD_SKILLS: &str = "/skills";

    match input {
        "/exit" | "/quit" => Some(InputResult::Exit),
        "/?" | "/help" => {
            print_help(custom_commands);
            print_editor_help();
            Some(InputResult::Retry)
        }
        "/t" => Some(InputResult::ToggleTheme),
        s if s.starts_with("/t ") => {
            let t = s
                .strip_prefix("/t ")
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            if ["light", "dark", "ansi"].contains(&t.as_str()) {
                Some(InputResult::SelectTheme(t))
            } else {
                println!(
                    "Theme Unavailable: {} Available themes are: light, dark, ansi",
                    t
                );
                Some(InputResult::Retry)
            }
        }
        "/prompts" => Some(InputResult::ListPrompts(None)),
        s if s.starts_with(CMD_PROMPTS) => {
            // Parse arguments for /prompts command
            let args = s.strip_prefix(CMD_PROMPTS).unwrap_or_default();
            parse_prompts_command(args)
        }
        s if s.starts_with(CMD_PROMPT) => {
            if s == CMD_PROMPT {
                // No arguments case
                Some(InputResult::PromptCommand(PromptCommandOptions {
                    name: String::new(), // Empty name will trigger the error message in the rendering
                    info: false,
                    arguments: HashMap::new(),
                }))
            } else if let Some(stripped) = s.strip_prefix(CMD_PROMPT_WITH_SPACE) {
                // Has arguments case
                parse_prompt_command(stripped)
            } else {
                // Handle invalid cases like "/promptxyz"
                None
            }
        }
        s if s.starts_with(CMD_EXTENSION) => Some(InputResult::AddExtension(
            s.get(CMD_EXTENSION.len()..).unwrap_or("").to_string(),
        )),
        s if s.starts_with(CMD_BUILTIN) => Some(InputResult::AddBuiltin(
            s.get(CMD_BUILTIN.len()..).unwrap_or("").to_string(),
        )),
        s if s.starts_with(CMD_MODE) => Some(InputResult::GooseMode(
            s.get(CMD_MODE.len()..).unwrap_or("").to_string(),
        )),
        s if s == CMD_MODEL => Some(InputResult::Model(ModelCommandOptions::default())),
        s if s.starts_with(CMD_MODEL_WITH_SPACE) => {
            let rest = s
                .get(CMD_MODEL_WITH_SPACE.len()..)
                .unwrap_or("")
                .trim()
                .to_string();
            if rest.is_empty() {
                Some(InputResult::Model(ModelCommandOptions::default()))
            } else if let Some(after_flag) = rest.strip_prefix("--provider ") {
                let parts: Vec<&str> = after_flag.split_whitespace().collect();
                let provider = parts.first().map(|s| s.to_string());
                let model = parts
                    .get(1..)
                    .filter(|parts| !parts.is_empty())
                    .map(|parts| parts.join(" "));
                Some(InputResult::Model(ModelCommandOptions { provider, model }))
            } else if rest == "--provider" {
                Some(InputResult::Model(ModelCommandOptions {
                    provider: Some(String::new()),
                    model: None,
                }))
            } else {
                Some(InputResult::Model(ModelCommandOptions {
                    provider: None,
                    model: Some(rest),
                }))
            }
        }
        s if s == CMD_CLEAR => Some(InputResult::Clear),
        s if s == CMD_NEW => Some(InputResult::New),
        s if s == CMD_RENAME || s.starts_with(&format!("{CMD_RENAME} ")) => {
            let name = s.get(CMD_RENAME.len()..).unwrap_or("").trim();
            if name.is_empty() {
                println!("Usage: /rename <name>");
                Some(InputResult::Retry)
            } else {
                Some(InputResult::Rename(name.to_string()))
            }
        }
        s if s == CMD_COMPACT => Some(InputResult::Compact),
        // Match "/skills" exactly or "/skills " with args - avoids matching e.g. "/skillsextra"
        s if s == CMD_SKILLS || s.starts_with(&format!("{CMD_SKILLS} ")) => {
            let args = s.get(CMD_SKILLS.len()..).unwrap_or("").trim();
            if args.is_empty() {
                Some(InputResult::ListSkills)
            } else {
                let names: Vec<String> = args.split_whitespace().map(String::from).collect();
                Some(InputResult::LoadSkills(names))
            }
        }
        s if s == CMD_SUMMARIZE_DEPRECATED => {
            println!("{}", console::style("⚠️  Note: /summarize has been renamed to /compact and will be removed in a future release.").yellow());
            Some(InputResult::Compact)
        }
        "/r" => Some(InputResult::ToggleFullToolOutput),
        s if s == CMD_EDIT => Some(InputResult::Edit(None)),
        s if s.starts_with(CMD_EDIT_WITH_SPACE) => {
            let prefill = s
                .strip_prefix(CMD_EDIT_WITH_SPACE)
                .unwrap_or_default()
                .trim();
            if prefill.is_empty() {
                Some(InputResult::Edit(None))
            } else {
                Some(InputResult::Edit(Some(prefill.to_string())))
            }
        }
        _ => None,
    }
}

fn parse_prompts_command(args: &str) -> Option<InputResult> {
    let parts: Vec<String> = shlex::split(args).unwrap_or_default();

    // Look for --extension flag
    for i in 0..parts.len() {
        if parts[i] == "--extension" && i + 1 < parts.len() {
            // Return the extension name that follows the flag
            return Some(InputResult::ListPrompts(Some(parts[i + 1].clone())));
        }
    }

    // If we got here, there was no valid --extension flag
    Some(InputResult::ListPrompts(None))
}

fn parse_prompt_command(args: &str) -> Option<InputResult> {
    let parts: Vec<String> = shlex::split(args).unwrap_or_default();

    // set name to empty and error out in the rendering
    let mut options = PromptCommandOptions {
        name: parts.first().cloned().unwrap_or_default(),
        info: false,
        arguments: HashMap::new(),
    };

    // handle info at any point in the command
    if parts.iter().any(|part| part == "--info") {
        options.info = true;
    }

    // Parse remaining arguments
    let mut i = 1;

    while i < parts.len() {
        let part = &parts[i];

        // Skip flag arguments
        if part == "--info" {
            i += 1;
            continue;
        }

        // Process key=value pairs - removed redundant contains check
        if let Some((key, value)) = part.split_once('=') {
            options.arguments.insert(key.to_string(), value.to_string());
        }

        i += 1;
    }

    Some(InputResult::PromptCommand(options))
}

fn help_text(custom_commands: &[CustomSlashCommand]) -> String {
    let modes = GooseMode::VARIANTS.join(", ");
    let newline_key = get_newline_key().to_ascii_uppercase();
    let additional_builtin_help = additional_builtin_help();
    let additional_builtin_help = if additional_builtin_help.is_empty() {
        String::new()
    } else {
        format!("{additional_builtin_help}\n")
    };
    let custom_commands_help = custom_commands_help(custom_commands);
    let custom_commands_help = if custom_commands_help.is_empty() {
        String::new()
    } else {
        format!("{custom_commands_help}\n")
    };

    format!(
        "Available commands:
/exit or /quit - Exit the session
/t - Toggle Light/Dark/Ansi theme
/t <name> - Set theme directly (light, dark, ansi)
/r - Toggle full tool output display (show complete tool parameters without truncation)
/extension <command> - Add a stdio extension (format: ENV1=val1 command args...)
/builtin <names> - Add builtin extensions by name (comma-separated)
/prompts [--extension <name>] - List all available prompts, optionally filtered by extension
/prompt <n> [--info] [key=value...] - Get prompt info or execute a prompt
/mode <name> - Set the goose mode to use ({modes})
/model [name] - Show the current model, or switch models for this session while keeping the same provider
/model --provider <name> [model] - Switch to a different provider (optionally specifying a model)
/compact - Compact the current conversation to reduce context length while preserving key information.
{additional_builtin_help}/status - Show session status: session ID, model, provider, mode, and token usage.
/edit [text] - Open your prompt editor to compose a message. Optionally pre-fill with text.
               Uses $GOOSE_PROMPT_EDITOR, $VISUAL, or $EDITOR (in that order).
/skills - List available skills or enable skills by name (usage: /skills [<name>...])
/? or /help - Display this help message
/clear - Clears the current chat history
/new - Start a fresh session in this process, keeping the current provider, model and extensions
/rename <name> - Rename the current session
{custom_commands_help}
Navigation:
Enter - Send message
Ctrl+{newline_key} - Add a newline (configurable via GOOSE_CLI_NEWLINE_KEY)
Ctrl+C - Clear current line if text is entered, otherwise exit the session
Up/Down arrows - Navigate through command history
GOOSE_CLI_BELL=true - Ring the terminal bell when goose finishes a turn or needs approval"
    )
}

fn additional_builtin_help() -> String {
    const DOCUMENTED_BUILTINS: &[&str] =
        &["prompts", "prompt", "compact", "clear", "skills", "status"];

    goose::agents::execute_commands::list_commands()
        .iter()
        .filter(|command| !DOCUMENTED_BUILTINS.contains(&command.name))
        .map(|command| format!("/{} - {}", command.name, command.description))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Lists the custom slash commands the session dispatches but the static
/// help above does not document. The listing arrives already resolved and
/// gated (see `goose::agents::list_custom_slash_commands`); this only filters
/// CLI-reserved names and renders.
fn custom_commands_help(custom_commands: &[CustomSlashCommand]) -> String {
    let lines: Vec<String> = custom_commands
        .iter()
        .filter(|command| !is_cli_reserved(&command.name))
        .map(format_custom_command)
        .collect();

    if lines.is_empty() {
        return String::new();
    }
    format!("Custom commands:\n{}\n", lines.join("\n"))
}

fn format_custom_command(command: &CustomSlashCommand) -> String {
    const MAX_DESCRIPTION_LEN: usize = 100;
    let first_line = command.description.lines().next().unwrap_or("").trim();
    let description = if first_line.chars().count() > MAX_DESCRIPTION_LEN {
        let truncated: String = first_line.chars().take(MAX_DESCRIPTION_LEN - 3).collect();
        format!("{truncated}...")
    } else {
        first_line.to_string()
    };
    let hint = command
        .input_hint
        .as_deref()
        .map(|hint| format!(" {hint}"))
        .unwrap_or_default();

    if description.is_empty() {
        format!("/{}{}", command.name, hint)
    } else {
        format!("/{}{} - {}", command.name, hint, description)
    }
}

fn print_help(custom_commands: &[CustomSlashCommand]) {
    println!("{}", help_text(custom_commands));
}

/// Extract recent messages for editor context
pub(super) fn extract_recent_messages(conversation_messages: Option<&Vec<String>>) -> Vec<String> {
    match conversation_messages {
        Some(messages) => {
            // Return the messages in reverse chronological order (newest first)
            messages.clone()
        }
        None => Vec::new(),
    }
}

/// Print help information about editor input
fn print_editor_help() {
    println!(
        "Editor Input:
  /edit opens your configured editor for composing prompts.
  Use '/edit some text' to pre-fill the editor with initial text.
  Previous conversation is included as markdown headings for context.
  Configure editor: goose configure set goose_prompt_editor \"vim\"
  Falls back to $VISUAL or $EDITOR if goose_prompt_editor is not set.
  When goose_prompt_editor is set, the editor is used for every prompt by default.
  To use inline prompts with on-demand /edit: goose configure set goose_prompt_editor_always false"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-local shim: slash-command interception with no custom commands.
    fn slash(input: &str) -> Option<InputResult> {
        handle_slash_command(input, &[])
    }

    #[test]
    fn test_slash() {
        // Test exit commands
        assert!(matches!(slash("/exit"), Some(InputResult::Exit)));
        assert!(matches!(slash("/quit"), Some(InputResult::Exit)));

        // Test help commands
        assert!(matches!(slash("/help"), Some(InputResult::Retry)));
        assert!(matches!(slash("/?"), Some(InputResult::Retry)));

        // Test theme toggle
        assert!(matches!(slash("/t"), Some(InputResult::ToggleTheme)));

        // Test full tool output toggle
        assert!(matches!(
            slash("/r"),
            Some(InputResult::ToggleFullToolOutput)
        ));

        // Test extension command
        if let Some(InputResult::AddExtension(cmd)) = slash("/extension foo bar") {
            assert_eq!(cmd, "foo bar");
        } else {
            panic!("Expected AddExtension");
        }

        // Test builtin command
        if let Some(InputResult::AddBuiltin(names)) = slash("/builtin dev,git") {
            assert_eq!(names, "dev,git");
        } else {
            panic!("Expected AddBuiltin");
        }

        // Test model command
        assert!(matches!(
            slash("/model"),
            Some(InputResult::Model(ModelCommandOptions {
                provider: None,
                model: None
            }))
        ));
        assert!(matches!(
            slash("/model   "),
            Some(InputResult::Model(ModelCommandOptions {
                provider: None,
                model: None
            }))
        ));
        if let Some(InputResult::Model(ModelCommandOptions { provider, model })) =
            slash("/model gpt-4.1")
        {
            assert_eq!(model.as_deref(), Some("gpt-4.1"));
            assert!(provider.is_none());
        } else {
            panic!("Expected Model");
        }

        if let Some(InputResult::Model(ModelCommandOptions { provider, model })) =
            slash("/model --provider anthropic")
        {
            assert_eq!(provider.as_deref(), Some("anthropic"));
            assert!(model.is_none());
        } else {
            panic!("Expected Model with provider");
        }

        if let Some(InputResult::Model(ModelCommandOptions { provider, model })) =
            slash("/model --provider anthropic claude-sonnet-4")
        {
            assert_eq!(provider.as_deref(), Some("anthropic"));
            assert_eq!(model.as_deref(), Some("claude-sonnet-4"));
        } else {
            panic!("Expected Model with provider and model");
        }

        if let Some(InputResult::Model(ModelCommandOptions { provider, model })) =
            slash("/model --provider")
        {
            assert_eq!(provider.as_deref(), Some(""));
            assert!(model.is_none());
        } else {
            panic!("Expected Model with empty provider");
        }

        if let Some(InputResult::Model(ModelCommandOptions { provider, model })) =
            slash("/model --provider ")
        {
            assert_eq!(provider.as_deref(), Some(""));
            assert!(model.is_none());
        } else {
            panic!("Expected Model with empty provider (trailing space)");
        }

        if let Some(InputResult::Model(ModelCommandOptions { provider, model })) =
            slash("/model --provider   anthropic    claude-sonnet-4")
        {
            assert_eq!(provider.as_deref(), Some("anthropic"));
            assert_eq!(model.as_deref(), Some("claude-sonnet-4"));
        } else {
            panic!("Expected Model with extra whitespace handled");
        }

        // Test unknown commands
        assert!(slash("/unknown").is_none());
    }

    #[test]
    fn test_handle_slash_command_new() {
        assert!(matches!(slash("/new"), Some(InputResult::New)));
    }

    #[test]
    fn test_handle_slash_command_rename() {
        assert!(matches!(
            slash("/rename  My work "),
            Some(InputResult::Rename(name)) if name == "My work"
        ));
        assert!(matches!(slash("/rename"), Some(InputResult::Retry)));
        assert!(matches!(slash("/rename   "), Some(InputResult::Retry)));
        assert!(slash("/renamex").is_none());
    }

    #[test]
    fn help_lists_builtin_agent_commands() {
        let help = help_text(&[]);

        for command in goose::agents::execute_commands::list_commands() {
            assert!(
                help.contains(&format!("/{}", command.name)),
                "help output should list /{}",
                command.name
            );
        }
    }

    #[test]
    fn help_lists_custom_commands_with_hints_and_skips_reserved() {
        let commands = vec![
            CustomSlashCommand {
                name: "zzz-help-command".to_string(),
                aliases: vec![],
                description: "A custom recipe command".to_string(),
                input_hint: Some("<target>".to_string()),
            },
            CustomSlashCommand {
                name: "help".to_string(),
                aliases: vec![],
                description: "Shadow attempt".to_string(),
                input_hint: None,
            },
            CustomSlashCommand {
                name: "plain".to_string(),
                aliases: vec![],
                description: String::new(),
                input_hint: None,
            },
        ];

        let help = help_text(&commands);
        assert!(help.contains("/zzz-help-command <target> - A custom recipe command"));
        assert!(help.contains("/plain\n"));
        assert!(!help.contains("Shadow attempt"));
    }

    #[test]
    fn intercepted_names_are_all_reserved() {
        // Guard: every name handle_slash_command intercepts must also be
        // reserved, so a custom command can never be silently shadowed by
        // CLI interception while still being advertised by completion/help.
        let mut names: Vec<String> = CLI_RESERVED_COMMANDS
            .iter()
            .map(|name| name.to_string())
            .collect();
        names.extend(
            goose::agents::execute_commands::list_commands()
                .iter()
                .map(|command| command.name.to_string()),
        );
        names.push("summarize".to_string());
        names.push("zzz-unreserved-sentinel".to_string());

        for name in &names {
            for input in [format!("/{}", name), format!("/{} some-arg", name)] {
                if slash(&input).is_some() {
                    assert!(
                        is_cli_reserved(name),
                        "/{name} is intercepted by the CLI but not reserved"
                    );
                }
            }
        }
    }

    #[test]
    fn test_prompts_command() {
        // Test basic prompts command
        if let Some(InputResult::ListPrompts(extension)) = slash("/prompts") {
            assert!(extension.is_none());
        } else {
            panic!("Expected ListPrompts");
        }

        // Test prompts with extension filter
        if let Some(InputResult::ListPrompts(extension)) = slash("/prompts --extension test") {
            assert_eq!(extension, Some("test".to_string()));
        } else {
            panic!("Expected ListPrompts with extension");
        }
    }

    #[test]
    fn test_prompt_command() {
        // Test basic prompt info command
        if let Some(InputResult::PromptCommand(opts)) = slash("/prompt test-prompt --info") {
            assert_eq!(opts.name, "test-prompt");
            assert!(opts.info);
            assert!(opts.arguments.is_empty());
        } else {
            panic!("Expected PromptCommand");
        }

        // Test prompt with arguments
        if let Some(InputResult::PromptCommand(opts)) =
            slash("/prompt test-prompt arg1=val1 arg2=val2")
        {
            assert_eq!(opts.name, "test-prompt");
            assert!(!opts.info);
            assert_eq!(opts.arguments.len(), 2);
            assert_eq!(opts.arguments.get("arg1"), Some(&"val1".to_string()));
            assert_eq!(opts.arguments.get("arg2"), Some(&"val2".to_string()));
        } else {
            panic!("Expected PromptCommand");
        }
    }

    // Test whitespace handling
    #[test]
    fn test_whitespace_handling() {
        // Leading/trailing whitespace in extension command
        if let Some(InputResult::AddExtension(cmd)) = slash("  /extension foo bar  ") {
            assert_eq!(cmd, "foo bar");
        } else {
            panic!("Expected AddExtension");
        }

        // Leading/trailing whitespace in builtin command
        if let Some(InputResult::AddBuiltin(names)) = slash("  /builtin dev,git  ") {
            assert_eq!(names, "dev,git");
        } else {
            panic!("Expected AddBuiltin");
        }
    }

    // Test prompt with no arguments
    #[test]
    fn test_prompt_no_args() {
        // Test just "/prompt" with no arguments
        if let Some(InputResult::PromptCommand(opts)) = slash("/prompt") {
            assert_eq!(opts.name, "");
            assert!(!opts.info);
            assert!(opts.arguments.is_empty());
        } else {
            panic!("Expected PromptCommand");
        }

        // Test invalid prompt command
        assert!(slash("/promptxyz").is_none());
    }

    // Test quoted arguments
    #[test]
    fn test_quoted_arguments() {
        // Test prompt with quoted arguments
        if let Some(InputResult::PromptCommand(opts)) =
            slash(r#"/prompt test-prompt arg1="value with spaces" arg2="another value""#)
        {
            assert_eq!(opts.name, "test-prompt");
            assert_eq!(opts.arguments.len(), 2);
            assert_eq!(
                opts.arguments.get("arg1"),
                Some(&"value with spaces".to_string())
            );
            assert_eq!(
                opts.arguments.get("arg2"),
                Some(&"another value".to_string())
            );
        } else {
            panic!("Expected PromptCommand");
        }

        // Test prompt with mixed quoted and unquoted arguments
        if let Some(InputResult::PromptCommand(opts)) =
            slash(r#"/prompt test-prompt simple=value quoted="value with \"nested\" quotes""#)
        {
            assert_eq!(opts.name, "test-prompt");
            assert_eq!(opts.arguments.len(), 2);
            assert_eq!(opts.arguments.get("simple"), Some(&"value".to_string()));
            assert_eq!(
                opts.arguments.get("quoted"),
                Some(&r#"value with "nested" quotes"#.to_string())
            );
        } else {
            panic!("Expected PromptCommand");
        }
    }

    // Test invalid arguments
    #[test]
    fn test_invalid_arguments() {
        // Test prompt with invalid arguments
        if let Some(InputResult::PromptCommand(opts)) =
            slash(r#"/prompt test-prompt valid=value invalid_arg another_invalid"#)
        {
            assert_eq!(opts.name, "test-prompt");
            assert_eq!(opts.arguments.len(), 1);
            assert_eq!(opts.arguments.get("valid"), Some(&"value".to_string()));
            // Invalid arguments are ignored but logged
        } else {
            panic!("Expected PromptCommand");
        }
    }

    #[test]
    fn recipe_command_is_not_builtin() {
        assert!(slash("/recipe").is_none());
        assert!(slash("/recipe recipe.yaml").is_none());
    }

    // --- should_use_editor_always tests ---

    #[test]
    fn test_editor_always_defaults_true_when_prompt_editor_set() {
        assert!(should_use_editor_always(Some("vim"), None));
    }

    #[test]
    fn test_editor_always_defaults_false_when_no_prompt_editor() {
        assert!(!should_use_editor_always(None, None));
    }

    #[test]
    fn test_editor_always_defaults_false_when_prompt_editor_empty() {
        assert!(!should_use_editor_always(Some(""), None));
    }

    #[test]
    fn test_editor_always_explicit_false_overrides_default() {
        // Even with a prompt editor configured, explicit false wins
        assert!(!should_use_editor_always(Some("vim"), Some(false)));
    }

    #[test]
    fn test_editor_always_explicit_true_without_editor() {
        // Explicit true works even without a prompt editor configured
        assert!(should_use_editor_always(None, Some(true)));
    }

    #[test]
    fn test_editor_always_explicit_true_with_editor() {
        assert!(should_use_editor_always(Some("vim"), Some(true)));
    }

    #[test]
    fn test_editor_always_explicit_false_without_editor() {
        assert!(!should_use_editor_always(None, Some(false)));
    }

    #[test]
    fn test_edit_command() {
        // Test /edit with no arguments
        assert!(matches!(slash("/edit"), Some(InputResult::Edit(None))));

        // Test /edit with prefill text
        if let Some(InputResult::Edit(Some(text))) = slash("/edit fix the login bug") {
            assert_eq!(text, "fix the login bug");
        } else {
            panic!("Expected Edit with prefill text");
        }

        // Test /edit with only whitespace after command
        assert!(matches!(slash("/edit   "), Some(InputResult::Edit(None))));

        // Test /editfoo is not a valid command
        assert!(slash("/editfoo").is_none());
    }

    #[test]
    fn test_skill_command() {
        // Test with a single skill name
        let Some(InputResult::LoadSkills(names)) = slash("/skills coding") else {
            panic!("Expected LoadSkills, got {:?}", slash("/skills coding"));
        };
        assert_eq!(names, vec!["coding"]);

        // Test with multiple skill names
        let Some(InputResult::LoadSkills(names)) = slash("/skills coding insight") else {
            panic!(
                "Expected LoadSkills, got {:?}",
                slash("/skills coding insight")
            );
        };
        assert_eq!(names, vec!["coding", "insight"]);

        // Test with extra whitespace
        let Some(InputResult::LoadSkills(names)) = slash("/skills  my-skill  ") else {
            panic!(
                "Expected LoadSkills, got {:?}",
                slash("/skills  my-skill  ")
            );
        };
        assert_eq!(names, vec!["my-skill"]);

        // Test with no name: ListSkills
        assert!(matches!(slash("/skills"), Some(InputResult::ListSkills)));

        // Test with only whitespace after /skills: ListSkills
        assert!(matches!(slash("/skills   "), Some(InputResult::ListSkills)));
    }
}
