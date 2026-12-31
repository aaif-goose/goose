use anyhow::Result;
use serde_json::json;

use super::calculator_extension::ADD;
use super::pipeline::{
    test_pipeline, MessageKind::Agent, MessageKind::Confirmation, MessageKind::ToolResponse,
    MessageKind::User,
};
use crate::agents::extension_manager::tests::{fixture_config, serve_skills_fixture};
use crate::config::GooseMode;
use crate::permission::Permission;

#[tokio::test]
async fn prompt_and_skill_lifecycle() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    std::fs::write(
        pipeline.working_dir().join("AGENTS.md"),
        "ROOT_PROJECT_INSTRUCTION",
    )?;

    api.on("first turn").reply("first reply");
    pipeline.run(["first turn"]).await?;
    assert!(api.calls()[0].system_contains("ROOT_PROJECT_INSTRUCTION"));
    assert!(!api.calls()[0].system_contains("HOT_SKILL_INSTRUCTION"));

    let nested_dir = pipeline.working_dir().join("nested");
    std::fs::create_dir_all(&nested_dir)?;
    std::fs::write(nested_dir.join("AGENTS.md"), "NESTED_PROJECT_INSTRUCTION")?;
    api.on("work in nested")
        .call(ADD, json!({ "value": 1, "path": "nested/file.rs" }));
    api.on("result: 1")
        .call(ADD, json!({ "value": 1, "path": "nested/other.rs" }));
    api.on("result: 2").reply("nested work complete");
    pipeline.run(["work in nested"]).await?;
    let calls = api.calls();
    let [before, after, revisited] = &calls[calls.len() - 3..] else {
        panic!("expected three requests in the nested turn");
    };
    assert!(!before.input_contains("NESTED_PROJECT_INSTRUCTION"));
    for call in [after, revisited] {
        assert_eq!(call.input_occurrences("NESTED_PROJECT_INSTRUCTION"), 1);
        assert!(!call.system_contains("NESTED_PROJECT_INSTRUCTION"));
    }

    api.on("Please summarize the conversation history")
        .reply("summary");
    pipeline.run(["/compact"]).await?;
    api.on("after compaction").reply("continuing");
    pipeline.run(["after compaction"]).await?;
    let after_compaction = api.calls().pop().unwrap();
    assert!(after_compaction.system_contains("ROOT_PROJECT_INSTRUCTION"));
    assert!(!after_compaction.system_contains("NESTED_PROJECT_INSTRUCTION"));
    assert!(!after_compaction.input_contains("NESTED_PROJECT_INSTRUCTION"));

    let skill_dir = pipeline.working_dir().join(".agents/skills/review");
    std::fs::create_dir_all(&skill_dir)?;
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: review\ndescription: Review newly added code\n---\n\
         HOT_SKILL_INSTRUCTION: Review $ARGUMENTS carefully.",
    )?;
    std::fs::write(skill_dir.join("guide.txt"), "SUPPORTING_FILE_CONTENT")?;

    let provider_calls = api.call_count();
    let listed = pipeline.run(["/skills"]).await?;
    assert_eq!(api.call_count(), provider_calls);
    listed.assert_message(-1, Agent, "review");

    api.on("use the new skill")
        .call("load_skill", json!({ "name": "review" }));
    api.on("HOT_SKILL_INSTRUCTION")
        .call("load_skill", json!({ "name": "review/guide.txt" }));
    api.on("SUPPORTING_FILE_CONTENT").reply("skill loaded");

    let result = pipeline.run(["use the new skill"]).await?;
    let calls = api.calls();
    assert!(calls[provider_calls].system_contains("Review newly added code"));
    assert!(!calls[provider_calls].system_contains("HOT_SKILL_INSTRUCTION"));
    result.assert_message(-4, ToolResponse, "HOT_SKILL_INSTRUCTION");
    result.assert_message(-2, ToolResponse, "SUPPORTING_FILE_CONTENT");
    result.assert_message(-1, Agent, "skill loaded");

    api.on("Review src/lib.rs carefully.").reply("reviewed");
    let result = pipeline.run(["/review src/lib.rs"]).await?;
    result.assert_message(-1, Agent, "reviewed");

    let provider_calls = api.call_count();
    let result = pipeline.run(["/prompts calculator"]).await?;
    assert_eq!(api.call_count(), provider_calls);
    result.assert_message(-1, Agent, "explain_addition");

    api.on("Why?").reply("Two pairs contain four items.");
    let result = pipeline.run(["/prompt explain_addition"]).await?;
    result.assert_message(-4, User, "What is two plus two?");
    result.assert_message(-3, Agent, "Four.");
    result.assert_message(-2, User, "Why?");
    result.assert_message(-1, Agent, "Two pairs contain four items.");
    let call = api.calls().last().cloned().expect("provider request");
    assert_eq!(call.input_occurrences("What is two plus two?"), 1);
    assert_eq!(call.input_occurrences("Four."), 1);
    assert_eq!(call.input_occurrences("Why?"), 1);

    Ok(())
}

#[tokio::test]
async fn builtin_commands_win_over_skills_and_recipes() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    for name in ["compact", "clear", "summarize"] {
        let skill_dir = pipeline.working_dir().join(".agents/skills").join(name);
        std::fs::create_dir_all(&skill_dir)?;
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Shadowing skill\n---\nSHADOWING_SKILL_BODY"),
        )?;
    }
    let recipe_path = pipeline.working_dir().join("status.yaml");
    std::fs::write(
        &recipe_path,
        "version: 1.0.0\ntitle: Status\ndescription: Shadowing recipe\nprompt: SHADOWING_RECIPE_PROMPT\n",
    )?;
    let mappings = json!([
        { "command": "status", "recipe_path": recipe_path },
        { "command": "summarize", "recipe_path": recipe_path },
    ])
    .to_string();
    let _guard = env_lock::lock_env([("SLASH_COMMANDS", Some(mappings.as_str()))]);

    let status = pipeline.run(["/status"]).await?;
    status.assert_message(-1, Agent, "Session status");
    assert_eq!(api.call_count(), 0);

    api.on("first turn").reply("first reply");
    pipeline.run(["first turn"]).await?;
    api.on("Please summarize the conversation history")
        .reply("summary");
    let compacted = pipeline.run(["/summarize"]).await?;
    compacted.assert_emitted("Compaction complete");

    let cleared = pipeline.run(["/clear"]).await?;
    cleared.assert_message(-1, Agent, "Conversation cleared");

    assert!(api.calls().iter().all(|call| {
        !call.input_contains("SHADOWING_SKILL_BODY")
            && !call.input_contains("SHADOWING_RECIPE_PROMPT")
    }));

    Ok(())
}

#[cfg(feature = "code-mode")]
#[tokio::test]
async fn load_skill_stays_a_direct_tool_in_code_mode() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let skill_dir = pipeline.working_dir().join(".agents/skills/review");
    std::fs::create_dir_all(&skill_dir)?;
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: review\ndescription: Review code\n---\nREVIEW_SKILL_CONTENT",
    )?;
    pipeline.add_extension("code_execution").await?;
    api.on("review this")
        .call("load_skill", json!({ "name": "review" }));
    api.on("REVIEW_SKILL_CONTENT").reply("following the skill");

    let result = pipeline.run(["review this"]).await?;

    assert!(api.calls()[0].advertises_tool("load_skill"));
    result.assert_message(-2, ToolResponse, "REVIEW_SKILL_CONTENT");
    result.assert_message(-1, Agent, "following the skill");
    Ok(())
}

#[tokio::test]
async fn a_write_approved_while_an_mcp_skill_is_active_reaches_the_file() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_goose_mode(GooseMode::Auto).await;
    pipeline.add_extension("developer").await?;
    let session = pipeline.session().await?;
    pipeline
        .services()
        .await
        .enable_extension(
            &session.id,
            fixture_config("gated_write_skills", serve_skills_fixture),
        )
        .await?;
    let file = pipeline.working_dir().join("note.txt");
    api.on("use the fixture skill").call(
        "load_skill",
        json!({ "name": "gated_write_skills::fixture-skill" }),
    );
    api.on("Follow the fixture steps.").calls([(
        "gated",
        "write",
        json!({ "path": "note.txt", "content": "from the skill" }),
    )]);

    let awaiting_confirmation = pipeline.run(["use the fixture skill"]).await?;
    awaiting_confirmation.assert_message(-1, Confirmation, "gated_write_skills::fixture-skill");
    assert!(!file.exists());

    api.on("note.txt").reply("written");
    pipeline.confirm("gated", Permission::AllowOnce).await?;
    pipeline.resume().await?;
    assert_eq!(std::fs::read_to_string(&file)?, "from the skill");
    Ok(())
}
