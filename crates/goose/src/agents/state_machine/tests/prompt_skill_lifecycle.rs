use anyhow::Result;
use serde_json::json;

use super::calculator_extension::{value, ADD};
use super::pipeline::{
    test_pipeline, MessageKind::Agent, MessageKind::ToolResponse, MessageKind::User,
};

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_reply_skill_and_agents_md_edits_apply_only_on_next_reply() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    std::fs::write(
        pipeline.working_dir().join("AGENTS.md"),
        "INITIAL_AGENTS_HINT",
    )?;

    let gate = api.on("edit files mid reply").hold_call(ADD, value(1));
    api.on("result: 1").reply("finished first reply");
    api.on("second reply").reply("finished second reply");

    let run = pipeline.run(["edit files mid reply"]);
    let mutate = async {
        gate.entered().await;
        std::fs::write(
            pipeline.working_dir().join("AGENTS.md"),
            "UPDATED_AGENTS_HINT",
        )?;
        let skill_dir = pipeline.working_dir().join(".agents/skills/hot-skill");
        std::fs::create_dir_all(&skill_dir)?;
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: hot-skill\ndescription: HOT_MID_REPLY_SKILL_DESC\n---\nHOT_MID_REPLY_SKILL_BODY",
        )?;
        gate.release();
        anyhow::Ok(())
    };
    let (first_run, mutation) = tokio::join!(run, mutate);
    first_run?.assert_message(-1, Agent, "finished first reply");
    mutation?;

    let calls = api.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].system_contains("INITIAL_AGENTS_HINT"));
    assert!(!calls[0].system_contains("UPDATED_AGENTS_HINT"));
    assert!(!calls[0].system_contains("HOT_MID_REPLY_SKILL_DESC"));
    assert_eq!(calls[1].system_prompt(), calls[0].system_prompt());

    let second_run = pipeline.run(["second reply"]).await?;
    second_run.assert_message(-1, Agent, "finished second reply");
    let third_call = api.calls().pop().expect("second reply call");
    assert!(third_call.system_contains("UPDATED_AGENTS_HINT"));
    assert!(third_call.system_contains("HOT_MID_REPLY_SKILL_DESC"));
    assert!(!third_call.system_contains("INITIAL_AGENTS_HINT"));

    Ok(())
}

#[tokio::test]
async fn mid_reply_manage_extensions_updates_tools_while_keeping_system_prompt_fixed() -> Result<()>
{
    let (pipeline, api) = test_pipeline().await?;
    api.on("enable developer").call(
        crate::agents::platform_extensions::MANAGE_EXTENSIONS_TOOL_NAME_COMPLETE,
        json!({
            "action": "enable",
            "extension_name": "developer"
        }),
    );
    api.on("installed successfully").reply("developer enabled");
    api.on("use developer next").reply("ready");

    let first = pipeline.run(["enable developer"]).await?;
    first.assert_message(-1, Agent, "developer enabled");
    let calls = api.calls();
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].advertises_tool("shell"));
    assert!(!calls[0].system_contains("## developer"));
    assert!(calls[1].advertises_tool("shell"));
    assert_eq!(calls[1].system_prompt(), calls[0].system_prompt());

    let next = pipeline.run(["use developer next"]).await?;
    next.assert_message(-1, Agent, "ready");
    let third_call = api.calls().pop().expect("next reply call");
    assert!(third_call.advertises_tool("shell"));
    assert!(third_call.system_contains("## developer"));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_reply_steer_keeps_system_prompt_fixed_until_next_reply() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    std::fs::write(
        pipeline.working_dir().join("AGENTS.md"),
        "BEFORE_STEER_HINT",
    )?;

    let gate = api.on("start steering test").hold_reply("starting");
    api.on("steer instruction").reply("steered done");
    api.on("after steer reply").reply("next done");

    let run = pipeline.run(["start steering test"]);
    let steer = async {
        gate.entered().await;
        std::fs::write(pipeline.working_dir().join("AGENTS.md"), "AFTER_STEER_HINT")?;
        pipeline
            .steer(crate::conversation::message::Message::user().with_text("steer instruction"))
            .await;
        gate.release();
        anyhow::Ok(())
    };
    let (result, steered) = tokio::join!(run, steer);
    result?.assert_message(-1, Agent, "steered done");
    steered?;

    let calls = api.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].system_contains("BEFORE_STEER_HINT"));
    assert!(calls[1].input_contains("steer instruction"));
    assert_eq!(calls[1].system_prompt(), calls[0].system_prompt());

    pipeline.run(["after steer reply"]).await?;
    let next_call = api.calls().pop().expect("next reply call");
    assert!(next_call.system_contains("AFTER_STEER_HINT"));
    assert!(!next_call.system_contains("BEFORE_STEER_HINT"));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_reply_inband_compaction_and_manual_compact_refresh_system_prompt() -> Result<()> {
    const WRITE_SUMMARY: &str = "write a structured summary of the conversation so far";

    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline
        .with_model_config(
            oi_kit_providers::model::ModelConfig::new("gpt-4.1").with_context_limit(Some(200)),
        )
        .await;
    std::fs::write(
        pipeline.working_dir().join("AGENTS.md"),
        "PRE_AUTO_COMPACT_HINT",
    )?;
    let held_reply = api.on("trigger auto compact").hold_reply("initial work");
    api.on(WRITE_SUMMARY).reply("inband-summary-notes");
    api.on("Your context was compacted")
        .reply("continued after auto compact");

    let run = pipeline.run(["trigger auto compact"]);
    let mutate_and_steer = async {
        held_reply.entered().await;
        std::fs::write(
            pipeline.working_dir().join("AGENTS.md"),
            "POST_AUTO_COMPACT_HINT",
        )?;
        pipeline
            .steer(crate::conversation::message::Message::user().with_text("continue work"))
            .await;
        held_reply.release();
        anyhow::Ok(())
    };
    let (result, mutated) = tokio::join!(run, mutate_and_steer);
    let result = result?;
    mutated?;
    result.assert_message(-1, Agent, "continued after auto compact");
    assert_eq!(result.history_replacements(), 1);

    let calls = api.calls();
    assert_eq!(calls.len(), 3);
    assert!(calls[0].system_contains("PRE_AUTO_COMPACT_HINT"));
    assert!(calls[1].input_contains(WRITE_SUMMARY));
    // The in-band summarization inference keeps the pre-compaction prompt, then
    // the post-compaction continuation refreshes to the updated instructions.
    assert_eq!(calls[1].system_prompt(), calls[0].system_prompt());
    assert!(calls[2].system_contains("POST_AUTO_COMPACT_HINT"));
    assert!(!calls[2].system_contains("PRE_AUTO_COMPACT_HINT"));

    let compact_gate = api.on(WRITE_SUMMARY).hold_reply("manual-summary-notes");
    let compact_run = pipeline.run(["/compact"]);
    let edit_during_compact = async {
        compact_gate.entered().await;
        std::fs::write(
            pipeline.working_dir().join("AGENTS.md"),
            "POST_MANUAL_COMPACT_HINT",
        )?;
        compact_gate.release();
        anyhow::Ok(())
    };
    let (compact_result, edited) = tokio::join!(compact_run, edit_during_compact);
    compact_result?.assert_emitted("Compaction complete");
    edited?;

    api.on("after manual compact").reply("after compact reply");
    let after = pipeline.run(["after manual compact"]).await?;
    after.assert_message(-1, Agent, "after compact reply");
    let calls = api.calls();
    assert_eq!(calls.len(), 5);
    assert!(calls[3].system_contains("POST_AUTO_COMPACT_HINT"));
    assert!(calls[4].system_contains("POST_MANUAL_COMPACT_HINT"));
    assert!(!calls[4].system_contains("POST_AUTO_COMPACT_HINT"));

    Ok(())
}
