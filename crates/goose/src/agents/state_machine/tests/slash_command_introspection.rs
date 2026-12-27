//! Parity and gating tests for the lean slash-command introspection machine
//! used by the CLI listing (`crate::agents::slash_command_introspection`).

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use tokio_util::sync::CancellationToken;

use super::pipeline::test_pipeline;
use crate::agents::slash_command_introspection::{
    custom_command_operations, list_custom_slash_commands,
};
use crate::agents::state_machine::Step;
use crate::slash_commands::recipe_slash_command::{recipe_entry, runnable_recipes};
use crate::slash_commands::slash_command::is_builtin_command;
use crate::slash_commands::util::normalize_command_name;

/// Writes the recipe (via `SLASH_COMMANDS`) and skill fixtures both the
/// helper and the production machine enumerate. Returns the env guard; it
/// must outlive every assertion because both sides read config at call time.
fn write_fixtures(pipeline: &super::pipeline::TestPipeline) -> Result<env_lock::EnvGuard<'static>> {
    let recipe_path = pipeline.working_dir().join("parity-recipe.yaml");
    std::fs::write(
        &recipe_path,
        "version: 1.0.0\ntitle: Parity\ndescription: A parity recipe\n\
         prompt: Do parity things with {{ target }}\n\
         parameters:\n  - key: target\n    input_type: string\n    requirement: required\n    description: What to target\n",
    )?;
    let mappings = serde_json::to_string(&[serde_json::json!({
        "command": "parity-recipe",
        "recipe_path": recipe_path.to_string_lossy(),
    })])?;
    let guard = env_lock::lock_env([
        ("SLASH_COMMANDS", Some(mappings.as_str())),
        ("GOOSE_SLASH_COMMANDS_ENABLED", Some("true")),
    ]);

    let skill_dir = pipeline.working_dir().join(".agents/skills/parity-skill");
    std::fs::create_dir_all(&skill_dir)?;
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: parity-skill\ndescription: A parity skill\nargument-hint: <thing>\n---\n\
         Do parity skill things with $ARGUMENTS.",
    )?;
    Ok(guard)
}

#[tokio::test]
async fn listing_matches_what_the_production_machine_dispatches() -> Result<()> {
    let (pipeline, _api) = test_pipeline().await?;
    let _guard = write_fixtures(&pipeline)?;

    let session = pipeline
        .session_manager
        .get_session(&pipeline.session_id, false)
        .await?;
    let listed = list_custom_slash_commands(&session, pipeline.services().await).await?;

    // The raw aggregation order of the production machine puts the skills
    // step before the recipe step, unlike dispatch order (skills moved
    // last), so this compares resolved sets, not precedence; collision
    // precedence is covered by the helper's own unit tests.
    let machine = pipeline.machine(CancellationToken::new()).await;
    let raw = machine.commands(&session).await?;

    let invalid_recipes: Vec<String> = runnable_recipes()
        .into_iter()
        .filter(|(_, path)| recipe_entry(path).is_none())
        .map(|(name, _)| name)
        .collect();
    let mut expected: HashMap<String, (String, Option<String>)> = HashMap::new();
    for command in &raw {
        let name = normalize_command_name(&command.name);
        if name.is_empty() || is_builtin_command(&name) || invalid_recipes.contains(&name) {
            continue;
        }
        expected
            .entry(name)
            .or_insert((command.description.clone(), command.input_hint.clone()));
    }

    // The fixtures must actually appear, or the parity check is vacuous.
    let listed_names: HashSet<&str> = listed.iter().map(|command| command.name.as_str()).collect();
    assert!(listed_names.contains("parity-recipe"));
    assert!(listed_names.contains("parity-skill"));

    let expected_names: HashSet<&str> = expected.keys().map(String::as_str).collect();
    assert_eq!(listed_names, expected_names);
    for command in &listed {
        let (description, input_hint) = &expected[command.name.as_str()];
        assert_eq!(
            &command.description, description,
            "description of {}",
            command.name
        );
        assert_eq!(
            &command.input_hint, input_hint,
            "input hint of {}",
            command.name
        );
    }
    Ok(())
}

#[tokio::test]
async fn listing_is_empty_when_slash_commands_are_disabled() -> Result<()> {
    let (pipeline, _api) = test_pipeline().await?;
    let _guard = env_lock::lock_env([("GOOSE_SLASH_COMMANDS_ENABLED", Some("false"))]);

    let session = pipeline
        .session_manager
        .get_session(&pipeline.session_id, false)
        .await?;
    let listed = list_custom_slash_commands(&session, pipeline.services().await).await?;
    assert!(listed.is_empty());
    Ok(())
}

#[tokio::test]
async fn skills_are_discovered_from_the_session_working_dir() -> Result<()> {
    let (pipeline, _api) = test_pipeline().await?;
    let _guard = env_lock::lock_env([("GOOSE_SLASH_COMMANDS_ENABLED", Some("true"))]);

    // The pipeline's working dir is a tempdir, not the process CWD, so this
    // goes red if the listing ever regresses to process-CWD discovery.
    let skill_dir = pipeline.working_dir().join(".agents/skills/session-local");
    std::fs::create_dir_all(&skill_dir)?;
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: session-local\ndescription: Found via session working dir\n---\nBody.",
    )?;

    let session = pipeline
        .session_manager
        .get_session(&pipeline.session_id, false)
        .await?;
    let listed = list_custom_slash_commands(&session, pipeline.services().await).await?;
    assert!(
        listed.iter().any(|command| command.name == "session-local"),
        "skill under session.working_dir must be listed: {listed:?}"
    );
    Ok(())
}

#[tokio::test]
async fn operation_selection_mirrors_the_production_machines() -> Result<()> {
    let (pipeline, _api) = test_pipeline().await?;
    let services = pipeline.services().await;
    let operation_names = |agent_backed: bool| -> Vec<String> {
        custom_command_operations(agent_backed, services)
            .iter()
            .map(|step| match step {
                Step::Operation(operation) => operation.name().to_string(),
                Step::Inference(_) => "<inference>".to_string(),
            })
            .collect()
    };

    // Native sessions dispatch recipes then skills; agent-backed sessions
    // (build_agent_state_machine) wire no skills operation.
    assert_eq!(operation_names(false), ["recipe", "skills"]);
    assert_eq!(operation_names(true), ["recipe"]);
    Ok(())
}
