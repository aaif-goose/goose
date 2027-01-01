use std::collections::HashSet;

use oi_kit_agent::command::Command;

use super::util::normalize_command_name;
use crate::agents::state_machine::GooseEffect;
use crate::session::Session;

pub(crate) fn resolve_commands(
    mut commands: Vec<Command<'_, Session, GooseEffect>>,
    manages_own_context: bool,
) -> Vec<Command<'_, Session, GooseEffect>> {
    commands.sort_by_key(|command| {
        match command.meta.get("commandType").and_then(|v| v.as_str()) {
            Some("Recipe") => 1,
            Some("Skill") => 2,
            _ => 0,
        }
    });

    let mut claimed = HashSet::new();
    if manages_own_context {
        // These names belong to Goose's context-management commands even in
        // sessions where the provider owns context and disables those commands.
        claimed.extend(["compact", "summarize", "clear"].map(str::to_string));
    }

    commands.retain_mut(|command| {
        command.name = normalize_command_name(&command.name);
        if command.name.is_empty() || !claimed.insert(command.name.clone()) {
            return false;
        }
        command.aliases.retain_mut(|alias| {
            *alias = normalize_command_name(alias);
            !alias.is_empty() && claimed.insert(alias.clone())
        });
        true
    });
    commands
}
