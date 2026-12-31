//! Lean state-machine introspection of the custom slash commands a session
//! can dispatch.
//!
//! The CLI needs to list and complete the recipe- and skill-based slash
//! commands without running a turn. Rather than reaching for the source
//! helpers directly (which drifts from what the machine actually dispatches),
//! this builds a throwaway state machine carrying only the command-bearing
//! operations and aggregates its [`Command`]s — the same objects
//! `SlashCommandOperation` dispatches from, so the listing has one source of
//! truth.
//!
//! The operation list mirrors the production machines built in
//! `state_machine_builder`:
//!
//! - Native (provider) sessions get `RecipeOperation` then `SkillOperation`,
//!   matching the dispatch order where the skills operation is moved last so
//!   recipes win name collisions.
//! - Agent-backed sessions get `RecipeOperation` only, because
//!   `build_agent_state_machine` wires no skills operation. Which machine a
//!   session gets is decided by [`StateMachineServices::runs_on_agent`], a
//!   side-effect-free backend-kind check; `StateMachineServices::backend`
//!   must not be used here because constructing the backend can start an
//!   agent.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use tokio_util::sync::CancellationToken;

use crate::agents::execute_commands::slash_commands_enabled;
use crate::agents::state_machine::{
    Command, GooseEffect, GooseSkillSource, Operation, RecipeOperation, SkillOperation,
    StateMachine, Step, NO_SKILLS_HELP,
};
use crate::agents::StateMachineServices;
use crate::session::Session;
use crate::slash_commands::recipe_slash_command::{recipe_entry, runnable_recipes};
use crate::slash_commands::slash_command::is_builtin_command;
use crate::slash_commands::util::normalize_command_name;

/// A custom slash command offered by config-defined recipes or installed
/// skills, with everything the CLI surfaces (completion, help) need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomSlashCommand {
    pub name: String,
    pub aliases: Vec<String>,
    pub description: String,
    pub input_hint: Option<String>,
}

/// Lists the custom slash commands `session` can dispatch, resolved the way
/// dispatch resolves them: first match wins, builtins excluded, and recipes
/// whose files no longer parse skipped.
///
/// Returns an empty list when slash commands are disabled
/// (`GOOSE_SLASH_COMMANDS_ENABLED=false`).
pub async fn list_custom_slash_commands(
    session: &Session,
    services: &Arc<StateMachineServices>,
) -> Result<Vec<CustomSlashCommand>> {
    if !slash_commands_enabled() {
        return Ok(Vec::new());
    }
    let agent_backed = services.runs_on_agent(session).await;
    let machine = StateMachine::new(
        custom_command_operations(agent_backed, services),
        CancellationToken::new(),
    );
    let commands = machine.commands(session).await?;
    Ok(resolve_custom_commands(commands))
}

/// The command-bearing operations for a session's machine kind, in dispatch
/// precedence order. Crate-visible so tests can assert the selection mirrors
/// `state_machine_builder`'s two production machines.
pub(crate) fn custom_command_operations(
    agent_backed: bool,
    services: &Arc<StateMachineServices>,
) -> Vec<Step<'static, Session, GooseEffect>> {
    let mut operations: Vec<Arc<dyn Operation<Session, GooseEffect>>> = vec![Arc::new(
        RecipeOperation::new(Arc::clone(services), !agent_backed),
    )];
    if !agent_backed {
        operations.push(Arc::new(
            SkillOperation::new(Arc::new(GooseSkillSource)).with_no_skills_help(NO_SKILLS_HELP),
        ));
    }
    operations.into_iter().map(Step::Operation).collect()
}

fn resolve_custom_commands(
    commands: Vec<Command<'_, Session, GooseEffect>>,
) -> Vec<CustomSlashCommand> {
    // Keep the FIRST mapping per name: dispatch takes the first matching
    // command, and duplicate names are possible because
    // `set_recipe_slash_command` dedupes by path rather than by name.
    let mut recipe_paths: HashMap<String, PathBuf> = HashMap::new();
    for (name, path) in runnable_recipes() {
        recipe_paths.entry(name).or_insert(path);
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut resolved = Vec::new();
    for command in commands {
        let name = normalize_command_name(&command.name);
        // Insert into `seen` before any skipping: the first operation to
        // claim a name wins, mirroring dispatch's first-match-wins. A
        // same-named skill must not resurface after its shadowing recipe is
        // dropped below, because dispatch would run the recipe, not the
        // skill.
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        if is_builtin_command(&name) {
            continue;
        }
        // A recipe file that exists but no longer parses still resolves at
        // dispatch, to a validation error. The ACP listing skips those; so
        // does this one — don't advertise commands that only fail.
        if recipe_paths
            .get(&name)
            .is_some_and(|path| recipe_entry(path).is_none())
        {
            continue;
        }
        let mut aliases = Vec::new();
        for alias in &command.aliases {
            let normalized = normalize_command_name(alias);
            if !normalized.is_empty() && normalized != name && !aliases.contains(&normalized) {
                aliases.push(normalized);
            }
        }
        resolved.push(CustomSlashCommand {
            name,
            aliases,
            description: command.description,
            input_hint: command.input_hint,
        });
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use oi_kit_agent::operation::OperationResult;

    async fn never_dispatched() -> Result<OperationResult<GooseEffect>> {
        unreachable!("listing commands never runs their actions")
    }

    fn dummy_command(name: &str, description: &str) -> Command<'static, Session, GooseEffect> {
        Command::new(name, description, |_call| Box::pin(never_dispatched()))
    }

    #[test]
    fn dedupe_keeps_first_and_skips_builtins() {
        let _guard = env_lock::lock_env([("SLASH_COMMANDS", Some("[]"))]);

        let mut shadowed_skill = dummy_command("dup-name", "skill loses to recipe");
        shadowed_skill.input_hint = Some("from skill".to_string());
        let commands = vec![
            dummy_command("dup-name", "recipe wins"),
            shadowed_skill,
            dummy_command("skills", "builtin list command"),
            dummy_command("compact", "builtin"),
            dummy_command("summarize", "builtin alias of compact"),
            dummy_command("my-recipe", "kept"),
        ];

        let resolved = resolve_custom_commands(commands);
        let names: Vec<&str> = resolved.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["dup-name", "my-recipe"]);
        assert_eq!(resolved[0].description, "recipe wins");
        assert_eq!(resolved[0].input_hint, None);
    }

    #[test]
    fn aliases_are_normalized_and_deduped() {
        let _guard = env_lock::lock_env([("SLASH_COMMANDS", Some("[]"))]);

        let mut command = dummy_command("greet", "described");
        command.aliases.push("/Hey".to_string());
        command.aliases.push("hey".to_string());
        command.aliases.push("/".to_string());

        let resolved = resolve_custom_commands(vec![command]);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].aliases, ["hey"]);
    }

    #[test]
    fn invalid_recipe_is_skipped_and_cannot_be_rescued_by_skill() {
        let tmp = tempfile::tempdir().unwrap();
        let broken = tmp.path().join("broken.yaml");
        std::fs::write(&broken, "not: [a valid recipe").unwrap();
        let mappings = serde_json::to_string(&[serde_json::json!({
            "command": "broken-cmd",
            "recipe_path": broken.to_string_lossy(),
        })])
        .unwrap();
        let _guard = env_lock::lock_env([("SLASH_COMMANDS", Some(mappings.as_str()))]);

        // The recipe claims the name first; the same-named skill must not
        // take over the slot, because dispatch would run the broken recipe.
        let commands = vec![
            dummy_command("broken-cmd", ""),
            dummy_command("broken-cmd", "skill shadowed by broken recipe"),
            dummy_command("healthy-cmd", "unaffected"),
        ];

        let resolved = resolve_custom_commands(commands);
        let names: Vec<&str> = resolved.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["healthy-cmd"]);
    }

    fn mappings(mappings: &[(&str, &std::path::Path)]) -> String {
        serde_json::to_string(
            &mappings
                .iter()
                .map(|(command, path)| {
                    serde_json::json!({
                        "command": command,
                        "recipe_path": path.to_string_lossy(),
                    })
                })
                .collect::<Vec<_>>(),
        )
        .unwrap()
    }

    #[test]
    fn duplicate_name_first_valid_is_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let valid = tmp.path().join("dup-first.yaml");
        let malformed = tmp.path().join("dup-second.yaml");
        std::fs::write(
            &valid,
            "version: 1.0.0\ntitle: Dup\ndescription: Dup recipe\nprompt: Do the thing\n",
        )
        .unwrap();
        std::fs::write(&malformed, "not: [a valid recipe").unwrap();
        let env = mappings(&[("zzz-dup-cmd", &valid), ("zzz-dup-cmd", &malformed)]);
        let _guard = env_lock::lock_env([("SLASH_COMMANDS", Some(env.as_str()))]);

        // Dispatch runs the first mapping, which is valid, so the malformed
        // shadow must not drop the command from the listing.
        let resolved = resolve_custom_commands(vec![dummy_command("zzz-dup-cmd", "first")]);
        let names: Vec<&str> = resolved.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["zzz-dup-cmd"]);
    }

    #[test]
    fn duplicate_name_first_invalid_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let malformed = tmp.path().join("dup-first.yaml");
        let valid = tmp.path().join("dup-second.yaml");
        std::fs::write(&malformed, "not: [a valid recipe").unwrap();
        std::fs::write(
            &valid,
            "version: 1.0.0\ntitle: Dup\ndescription: Dup recipe\nprompt: Do the thing\n",
        )
        .unwrap();
        let env = mappings(&[("zzz-dup-cmd", &malformed), ("zzz-dup-cmd", &valid)]);
        let _guard = env_lock::lock_env([("SLASH_COMMANDS", Some(env.as_str()))]);

        // Dispatch runs the first mapping, which fails validation, so the
        // command must not be advertised even though a later one parses.
        let resolved = resolve_custom_commands(vec![dummy_command("zzz-dup-cmd", "first")]);
        assert!(resolved.is_empty());
    }
}
