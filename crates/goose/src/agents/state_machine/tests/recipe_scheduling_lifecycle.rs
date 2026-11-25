use anyhow::Result;
use oi_kit_agent::max_turns::MAX_TURNS_MESSAGE;
use serde_json::json;

#[cfg(feature = "scheduler")]
use super::dummy_api::DummyApi;
use super::dummy_api::ProviderFeatures;
#[cfg(feature = "scheduler")]
use super::pipeline::test_pipeline_with_scheduler;
#[cfg(feature = "scheduler")]
use super::pipeline::MessageKind::ToolResponse;
use super::pipeline::{test_pipeline, test_pipeline_with, MessageKind::Agent, MessageKind::Error};
use crate::agents::extension::ExtensionConfig;
#[cfg(feature = "scheduler")]
use crate::agents::platform_extensions::scheduler::MANAGE_SCHEDULE_TOOL_NAME_COMPLETE;
use crate::agents::types::{RetryConfig, SuccessCheck};
use crate::conversation::message::Message;
#[cfg(feature = "tree-sitter")]
use crate::recipe::build_recipe::build_recipe_from_template;
use crate::recipe::{Recipe, Response, SubRecipe};
use oi_kit_agent::final_output::FINAL_OUTPUT_CONTINUATION_MESSAGE;
use oi_kit_agent::final_output::FINAL_OUTPUT_TOOL_NAME;

#[tokio::test]
async fn slash_recipe_extensions_remain_available_in_the_session() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    pipeline.remove_extension("todo").await?;
    let recipe_path = pipeline.working_dir().join("extension-repro.yaml");
    std::fs::write(
        &recipe_path,
        r#"
version: 1.0.0
title: Extension repro
description: Load Todo through a recipe command
prompt: Run the extension recipe
extensions:
  - type: platform
    name: todo
"#,
    )?;
    let mappings =
        json!([{ "command": "extension-repro", "recipe_path": recipe_path }]).to_string();
    let _guard = env_lock::lock_env([("SLASH_COMMANDS", Some(mappings.as_str()))]);
    api.on("Run the extension recipe").reply("recipe complete");
    let result = pipeline.run(["/extension-repro"]).await?;
    result.assert_message(-1, Agent, "recipe complete");
    let call = api.calls().last().cloned().unwrap();
    assert!(call.advertises_tool("todo__todo_write"));
    assert!(call.advertises_tool(super::calculator_extension::ADD));

    api.on("write a note after the recipe")
        .call("todo__todo_write", json!({ "content": "still available" }));
    api.on("Updated (").reply("note saved");
    let result = pipeline.run(["write a note after the recipe"]).await?;
    result.assert_message(-1, Agent, "note saved");
    Ok(())
}

#[tokio::test]
async fn slash_recipe_extension_failure_is_reported_before_applying_the_recipe() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let recipe_path = pipeline.working_dir().join("broken-extension.json");
    std::fs::write(
        &recipe_path,
        json!({
            "title": "Broken extension",
            "description": "Report a recipe extension startup failure",
            "prompt": "This recipe should not run",
            "extensions": [{
                "type": "stdio",
                "name": "missing-server",
                "cmd": pipeline.working_dir().join("missing-mcp-binary"),
                "args": [],
                "timeout": 1
            }]
        })
        .to_string(),
    )?;
    let mappings =
        json!([{ "command": "broken-extension", "recipe_path": recipe_path }]).to_string();
    let _guard = env_lock::lock_env([("SLASH_COMMANDS", Some(mappings.as_str()))]);

    let result = pipeline.run(["/broken-extension"]).await?;

    result.assert_message(
        -1,
        Agent,
        "Could not load recipe extension 'missing-server'",
    );
    assert_eq!(api.call_count(), 0);
    assert!(result.session.recipe.is_none());
    Ok(())
}

#[cfg(feature = "tree-sitter")]
#[tokio::test]
async fn inherited_recipe_parameters_instructions_and_extensions_reach_inference() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let parent = pipeline.working_dir().join("parent.yaml");
    let child = pipeline.working_dir().join("child.yaml");
    std::fs::write(
        &parent,
        r#"
version: 1.0.0
title: Parent
description: Parent recipe
instructions: Follow the inherited workflow exactly.
prompt: |
  Plan work for {{ date }} with {{ detail }} detail.
  {% block task %}Use the parent task.{% endblock %}
parameters:
  - key: date
    input_type: string
    requirement: required
    description: Date to plan
  - key: detail
    input_type: string
    requirement: optional
    description: Desired detail
    default: brief
extensions:
  - type: platform
    name: analyze
    description: Analyze code
    display_name: Analyze
    bundled: true
    available_tools: []
"#,
    )?;
    std::fs::write(
        &child,
        r#"
{% extends "parent.yaml" %}
{% block task %}Use the child task.{% endblock %}
"#,
    )?;

    let recipe = build_recipe_from_template(
        std::fs::read_to_string(child)?,
        pipeline.working_dir(),
        vec![("date".to_string(), "Friday".to_string())],
        None::<fn(&str, &str) -> Result<String>>,
    )?;
    let prompt = [recipe.instructions.as_deref(), recipe.prompt.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n");
    pipeline.set_recipe(recipe).await?;
    api.on("Use the child task.").reply("planned");

    let result = pipeline.run([prompt.as_str()]).await?;
    result.assert_message(-1, Agent, "planned");
    let call = &api.calls()[0];
    assert!(call.input_contains("Follow the inherited workflow exactly."));
    assert!(call.input_contains("Plan work for Friday with brief detail."));
    assert!(call.input_contains("Use the child task."));
    assert!(call.advertises_tool("analyze"));

    Ok(())
}

#[tokio::test]
async fn recipe_delegation_respects_child_turn_limit() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    pipeline.remove_extension("todo").await?;
    let host = api.uri();
    let _guard = env_lock::lock_env([
        ("OPENAI_API_KEY", Some("fake-openai-no-keyring")),
        ("OPENAI_HOST", Some(host.as_str())),
        ("OPENAI_BASE_PATH", Some("chat/completions")),
        ("OPENAI_CUSTOM_HEADERS", Some("")),
    ]);
    let child_path = pipeline.working_dir().join("bounded-child.yaml");
    std::fs::write(
        &child_path,
        r#"
version: 1.0.0
title: Bounded child
description: Stops after one turn
prompt: Keep taking actions
extensions:
  - type: platform
    name: todo
settings:
  max_turns: 1
"#,
    )?;
    let recipe = Recipe::builder()
        .title("Delegating recipe")
        .description("Delegates bounded work")
        .prompt("Delegate the bounded child")
        .extensions(vec![ExtensionConfig::Platform {
            name: "summon".to_string(),
            description: "Delegate work".to_string(),
            display_name: None,
            bundled: None,
            available_tools: vec![],
        }])
        .sub_recipes(vec![SubRecipe {
            name: "bounded".to_string(),
            path: child_path.to_string_lossy().into_owned(),
            values: None,
            sequential_when_repeated: false,
            description: None,
        }])
        .build()
        .expect("valid recipe");
    pipeline.set_recipe(recipe).await?;
    api.on("Delegate the bounded child")
        .call("delegate", json!({ "source": "bounded" }));
    api.on("Keep taking actions")
        .unadvertised_call("keep_working", json!({}));
    let failure = format!("failed: {MAX_TURNS_MESSAGE}");
    api.on(&failure).reply("child stopped on time");

    let result = pipeline.run(["Delegate the bounded child"]).await?;
    assert_eq!(api.call_count(), 3);
    let calls = api.calls();
    assert!(!calls[0].advertises_tool("todo__todo_write"));
    assert!(calls[1].advertises_tool("todo__todo_write"));
    assert!(!calls[2].advertises_tool("todo__todo_write"));
    let delivery = result
        .conversation()
        .messages()
        .iter()
        .find(|message| {
            message.is_agent_visible()
                && !message.is_user_visible()
                && message.as_concat_text().contains(&failure)
        })
        .expect("child turn-limit failure is delivered to the parent LLM");
    assert_eq!(delivery.role, rmcp::model::Role::User);
    result.assert_message(-1, Agent, "child stopped on time");

    Ok(())
}

#[tokio::test]
async fn final_output_beside_delegate_is_not_shown_before_the_subagent_runs() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_max_turns(2);
    let host = api.uri();
    let _guard = env_lock::lock_env([
        ("OPENAI_API_KEY", Some("fake-openai-no-keyring")),
        ("OPENAI_HOST", Some(host.as_str())),
        ("OPENAI_BASE_PATH", Some("chat/completions")),
        ("OPENAI_CUSTOM_HEADERS", Some("")),
    ]);
    let recipe = Recipe::builder()
        .title("Structured delegation")
        .description("Delegates, then returns structured output")
        .prompt("Research and summarize")
        .response(Response {
            json_schema: json!({
                "type": "object",
                "properties": { "result": { "type": "string" } },
                "required": ["result"]
            }),
        })
        .extensions(vec![ExtensionConfig::Platform {
            name: "summon".to_string(),
            description: "Delegate work".to_string(),
            display_name: None,
            bundled: None,
            available_tools: vec![],
        }])
        .build()
        .expect("valid recipe");
    pipeline.set_recipe(recipe).await?;
    api.on("Research and summarize").calls([
        (
            "call_delegate",
            "delegate",
            json!({ "instructions": "Find the answer", "max_turns": 1 }),
        ),
        (
            "call_early_output",
            FINAL_OUTPUT_TOOL_NAME,
            json!({ "result": "early" }),
        ),
    ]);
    api.on("Find the answer")
        .call(FINAL_OUTPUT_TOOL_NAME, json!({ "summary": "found it" }));
    api.on("found it")
        .call(FINAL_OUTPUT_TOOL_NAME, json!({ "result": "final" }));

    let result = pipeline.run(["Research and summarize"]).await?;
    assert_eq!(api.call_count(), 3);
    let shown_outputs: Vec<String> = result
        .conversation()
        .messages()
        .iter()
        .filter(|message| message.role == rmcp::model::Role::Assistant && message.is_user_visible())
        .map(|message| message.as_concat_text())
        .filter(|text| text.contains("\"result\""))
        .collect();
    assert_eq!(shown_outputs, vec![r#"{"result":"final"}"#.to_string()]);
    result.assert_message(-1, Agent, r#"{"result":"final"}"#);

    Ok(())
}

#[tokio::test]
async fn final_output_nudge_goes_in_before_a_queued_steer() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let recipe = Recipe::builder()
        .title("Structured answer")
        .description("Returns structured output")
        .prompt("Research the topic")
        .response(Response {
            json_schema: json!({
                "type": "object",
                "properties": { "result": { "type": "string" } },
                "required": ["result"]
            }),
        })
        .build()
        .expect("valid recipe");
    pipeline.set_recipe(recipe).await?;
    pipeline
        .steer(Message::user().with_text("then be brief"))
        .await;
    api.on("Research the topic").reply("draft");
    api.on(FINAL_OUTPUT_CONTINUATION_MESSAGE)
        .call(FINAL_OUTPUT_TOOL_NAME, json!({ "result": "done" }));
    api.on("then be brief")
        .call(FINAL_OUTPUT_TOOL_NAME, json!({ "result": "brief" }));

    let result = pipeline.run(["Research the topic"]).await?;

    assert_eq!(api.call_count(), 3);
    let messages = result.conversation().messages();
    let position = |text: &str| {
        messages
            .iter()
            .position(|message| message.as_concat_text().contains(text))
            .unwrap_or_else(|| panic!("{text} was persisted"))
    };
    assert!(position(FINAL_OUTPUT_CONTINUATION_MESSAGE) < position("then be brief"));
    result.assert_message(-1, Agent, r#"{"result":"brief"}"#);
    Ok(())
}

#[tokio::test]
async fn recipe_retry_and_final_output_run_to_completion() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("do the thing").reply("attempt");
    let recipe = Recipe::builder()
        .title("retry test")
        .description("retry test")
        .prompt("do the thing")
        .retry(RetryConfig {
            max_retries: 1,
            checks: vec![SuccessCheck::Shell {
                command: "exit 1".to_string(),
            }],
            on_failure: None,
            timeout_seconds: None,
            on_failure_timeout_seconds: None,
        })
        .build()
        .expect("valid recipe");
    pipeline.set_recipe(recipe).await?;

    let (_pipeline, exhausted, _) = pipeline
        .run_reconstructing_each_step("do the thing")
        .await?;
    assert_eq!(exhausted.history_replacements(), 1);
    assert_eq!(api.call_count(), 2);
    exhausted.assert_message(-1, Error, "Maximum retry attempts (1) exceeded");

    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_max_turns(2);
    api.on("compute the answer").reply("thinking about it");
    api.on(FINAL_OUTPUT_CONTINUATION_MESSAGE)
        .call(FINAL_OUTPUT_TOOL_NAME, json!({ "result": "42" }));
    let recipe = Recipe::builder()
        .title("Structured output")
        .description("Return structured output")
        .instructions("Compute the answer")
        .response(Response {
            json_schema: json!({
                "type": "object",
                "properties": { "result": { "type": "string" } },
                "required": ["result"]
            }),
        })
        .build()
        .expect("valid recipe");
    pipeline.set_recipe(recipe).await?;

    let completed = pipeline.run(["compute the answer"]).await?;
    assert_eq!(api.call_count(), 2);
    assert!(api.calls()[0].advertises_tool(FINAL_OUTPUT_TOOL_NAME));
    assert!(api.calls()[1].advertises_tool(FINAL_OUTPUT_TOOL_NAME));
    completed.assert_message(-1, Agent, r#"{"result":"42"}"#);

    Ok(())
}

#[tokio::test]
async fn empty_responses_hand_the_turn_to_recipe_operations() -> Result<()> {
    let shows_empty_fallback = |conversation: &crate::conversation::Conversation| {
        conversation.iter().any(|message| {
            message.is_user_visible() && message.as_concat_text().contains("empty response")
        })
    };
    let retry = |check: &str| RetryConfig {
        max_retries: 1,
        checks: vec![SuccessCheck::Shell {
            command: check.to_string(),
        }],
        on_failure: None,
        timeout_seconds: None,
        on_failure_timeout_seconds: None,
    };

    let (pipeline, api) = test_pipeline().await?;
    api.on("compute the answer").reply("");
    api.on(FINAL_OUTPUT_CONTINUATION_MESSAGE)
        .call(FINAL_OUTPUT_TOOL_NAME, json!({ "result": "42" }));
    let recipe = Recipe::builder()
        .title("Structured output")
        .description("Return structured output")
        .instructions("Compute the answer")
        .response(Response {
            json_schema: json!({
                "type": "object",
                "properties": { "result": { "type": "string" } },
                "required": ["result"]
            }),
        })
        .build()
        .expect("valid recipe");
    pipeline.set_recipe(recipe).await?;
    let nudged = pipeline.run(["compute the answer"]).await?;
    nudged.assert_message(-1, Agent, r#"{"result":"42"}"#);
    assert!(!shows_empty_fallback(nudged.conversation()));

    let (pipeline, api) = test_pipeline().await?;
    api.on("check the work").reply("");
    let recipe = Recipe::builder()
        .title("passing retry")
        .description("passing retry")
        .prompt("check the work")
        .retry(retry("true"))
        .build()
        .expect("valid recipe");
    pipeline.set_recipe(recipe).await?;
    let calls_before = api.call_count();
    let passed = pipeline.run(["check the work"]).await?;
    assert_eq!(api.call_count() - calls_before, 1);
    assert!(!shows_empty_fallback(passed.conversation()));

    let (pipeline, api) = test_pipeline().await?;
    api.on("never succeed").reply("");
    let recipe = Recipe::builder()
        .title("failing retry")
        .description("failing retry")
        .prompt("never succeed")
        .retry(retry("exit 1"))
        .build()
        .expect("valid recipe");
    pipeline.set_recipe(recipe).await?;
    let (_pipeline, exhausted, _) = pipeline
        .run_reconstructing_each_step("never succeed")
        .await?;
    exhausted.assert_message(-1, Error, "Maximum retry attempts (1) exceeded");
    assert!(!shows_empty_fallback(exhausted.conversation()));

    Ok(())
}

#[cfg(feature = "code-mode")]
#[tokio::test]
async fn code_mode_advertises_and_accepts_final_output() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let recipe = Recipe::builder()
        .title("Structured output")
        .description("Return structured output")
        .instructions("Compute the answer")
        .response(Response {
            json_schema: json!({
                "type": "object",
                "properties": { "result": { "type": "string" } },
                "required": ["result"]
            }),
        })
        .build()
        .expect("valid recipe");
    pipeline.set_recipe(recipe).await?;
    pipeline.add_extension("code_execution").await?;
    api.on("compute the answer")
        .call(FINAL_OUTPUT_TOOL_NAME, json!({ "result": "42" }));

    let result = pipeline.run(["compute the answer"]).await?;

    assert_eq!(api.call_count(), 1);
    assert!(api.calls()[0].advertises_tool("execute_javascript"));
    assert!(api.calls()[0].system_contains("You MUST use the `final_output` tool"));
    assert!(api.calls()[0].advertises_tool(FINAL_OUTPUT_TOOL_NAME));
    result.assert_message(-1, Agent, r#"{"result":"42"}"#);

    Ok(())
}

#[tokio::test]
async fn structured_output_fails_fast_when_provider_manages_own_context() -> Result<()> {
    let (pipeline, api) = test_pipeline_with(ProviderFeatures {
        manages_own_context: true,
        ..ProviderFeatures::default()
    })
    .await?;
    let pipeline = pipeline.with_provider_name("context-owning-test").await?;
    api.on("compute the answer").reply("thinking about it");
    api.on(FINAL_OUTPUT_CONTINUATION_MESSAGE)
        .call(FINAL_OUTPUT_TOOL_NAME, json!({ "result": "42" }));
    let recipe = Recipe::builder()
        .title("Structured output")
        .description("Return structured output")
        .instructions("Compute the answer")
        .response(Response {
            json_schema: json!({
                "type": "object",
                "properties": { "result": { "type": "string" } },
                "required": ["result"]
            }),
        })
        .build()
        .expect("valid recipe");
    pipeline.set_recipe(recipe).await?;

    let result = pipeline.run(["compute the answer"]).await?;
    result.assert_message(-1, Agent, "provider `context-owning-test` can't support it");
    assert!(
        api.calls()
            .iter()
            .all(|call| !call.input_contains(FINAL_OUTPUT_CONTINUATION_MESSAGE)),
        "must fail fast without ever entering the continuation-nudge loop"
    );

    Ok(())
}

#[cfg(feature = "scheduler")]
#[tokio::test]
async fn scheduler_is_advertised_only_when_configured_and_manages_jobs() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("can I schedule work?").reply("not here");

    pipeline.run(["can I schedule work?"]).await?;
    assert!(!api.calls()[0].advertises_tool(MANAGE_SCHEDULE_TOOL_NAME_COMPLETE));

    let (pipeline, api, scheduler) = test_pipeline_with_scheduler().await?;
    let recipe_path = pipeline.working_dir().join("scheduled.yaml");
    std::fs::write(
        &recipe_path,
        "version: 1.0.0\n\
         title: Scheduled task\n\
         description: A scheduled task\n\
         prompt: Do the scheduled work\n\
         extensions: []\n",
    )?;
    let recipe_path = recipe_path.to_string_lossy();

    api.on("create a schedule").call(
        MANAGE_SCHEDULE_TOOL_NAME_COMPLETE,
        json!({
            "action": "create",
            "recipe_path": recipe_path,
            "cron_expression": "0 9 * * *"
        }),
    );
    api.on("Successfully created scheduled job")
        .reply("schedule created");

    let created = pipeline.run(["create a schedule"]).await?;
    created.assert_message(-2, ToolResponse, "Successfully created scheduled job");
    created.assert_message(-1, Agent, "schedule created");
    assert!(api.calls()[0].advertises_tool(MANAGE_SCHEDULE_TOOL_NAME_COMPLETE));
    let jobs = scheduler.list_scheduled_jobs().await;
    assert_eq!(jobs.len(), 1);
    let job_id = jobs[0].id.clone();
    pipeline.set_schedule_id(job_id.clone()).await?;

    api.on("list schedules").call(
        MANAGE_SCHEDULE_TOOL_NAME_COMPLETE,
        json!({ "action": "list" }),
    );
    api.on("Scheduled Jobs").reply("one schedule");

    let listed = pipeline.run(["list schedules"]).await?;
    listed.assert_message(-2, ToolResponse, r#""cron": "0 9 * * *""#);
    listed.assert_message(-1, Agent, "one schedule");
    let scheduled_sessions = scheduler.sessions(&job_id, 1).await?;
    assert_eq!(scheduled_sessions.len(), 1);
    assert_eq!(
        scheduled_sessions[0].1.message_count,
        listed
            .conversation()
            .messages()
            .iter()
            .filter(|message| message.is_user_visible())
            .count()
    );
    api.on("list scheduled runs").call(
        MANAGE_SCHEDULE_TOOL_NAME_COMPLETE,
        json!({ "action": "sessions", "job_id": job_id }),
    );
    api.on("Sessions for job")
        .reply("the scheduled run was persisted");

    let sessions = pipeline.run(["list scheduled runs"]).await?;
    sessions.assert_message(-2, ToolResponse, "Messages:");
    sessions.assert_message(-1, Agent, "the scheduled run was persisted");

    api.on("create a broken schedule").call(
        MANAGE_SCHEDULE_TOOL_NAME_COMPLETE,
        json!({
            "action": "create",
            "recipe_path": recipe_path,
            "cron_expression": "not a cron expression"
        }),
    );
    api.on("Failed to create job").reply("schedule rejected");

    let rejected = pipeline.run(["create a broken schedule"]).await?;
    rejected.assert_message(-2, ToolResponse, "Invalid cron");
    rejected.assert_message(-1, Agent, "schedule rejected");

    let empty_recipe_path = pipeline.working_dir().join("empty.yaml");
    std::fs::write(
        &empty_recipe_path,
        "version: 1.0.0\n\
         title: Empty scheduled task\n\
         description: Nothing to run\n",
    )?;
    api.on("schedule an empty recipe").call(
        MANAGE_SCHEDULE_TOOL_NAME_COMPLETE,
        json!({
            "action": "create",
            "recipe_path": empty_recipe_path,
            "cron_expression": "0 9 * * *"
        }),
    );
    api.on("Recipe must specify").reply("empty recipe rejected");

    let rejected = pipeline.run(["schedule an empty recipe"]).await?;
    rejected.assert_message(-2, ToolResponse, "Recipe must specify");
    rejected.assert_message(-1, Agent, "empty recipe rejected");

    let host = api.uri();
    let _guard = env_lock::lock_env([
        ("GOOSE_PROVIDER", Some("openai")),
        ("OPENAI_BASE_PATH", Some("chat/completions")),
        ("GOOSE_MODEL", Some("gpt-4o")),
        ("OPENAI_API_KEY", Some("fake-openai-no-keyring")),
        ("OPENAI_HOST", Some(host.as_str())),
        ("OPENAI_CUSTOM_HEADERS", Some("")),
    ]);
    api.on("Do the scheduled work").reply("scheduled work done");
    let run_id = scheduler.run_now(&job_id).await?;
    let run = pipeline.session_manager.get_session(&run_id, true).await?;
    assert_eq!(
        run.conversation
            .expect("the run has a conversation")
            .messages()
            .last()
            .map(Message::as_concat_text)
            .as_deref(),
        Some("scheduled work done")
    );
    assert!(!pipeline.services().await.tracks_confirmations_for(&run_id));

    Ok(())
}

#[tokio::test]
async fn invalid_final_output_schema_stops_before_inference() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let recipe = Recipe::builder()
        .title("Invalid output")
        .description("Invalid output")
        .instructions("This must not reach inference")
        .response(Response {
            json_schema: json!({}),
        })
        .build()
        .expect("recipe shape is otherwise valid");
    pipeline.set_recipe(recipe).await?;

    let error = match pipeline.run(["start"]).await {
        Ok(_) => panic!("invalid schema must be rejected"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("empty json_schema"));
    assert_eq!(api.call_count(), 0);

    Ok(())
}

#[tokio::test]
async fn boolean_final_output_schema_stops_before_inference() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let recipe = Recipe::builder()
        .title("Boolean output schema")
        .description("Boolean output schema")
        .instructions("This must not reach inference")
        .response(Response {
            json_schema: json!(true),
        })
        .build()
        .expect("recipe shape is otherwise valid");
    pipeline.set_recipe(recipe).await?;

    let error = match pipeline.run(["start"]).await {
        Ok(_) => panic!("boolean schema must be rejected"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("json_schema must be an object"));
    assert_eq!(api.call_count(), 0);

    Ok(())
}

#[cfg(feature = "scheduler")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduled_run_attaches_recipe_to_session_before_inference() -> Result<()> {
    let api = DummyApi::start(ProviderFeatures::default()).await;
    let gate = api
        .on("Reply while the response gate is held.")
        .hold_reply("done");
    let host = api.uri();
    let _guard = env_lock::lock_env([
        ("GOOSE_PROVIDER", Some("openai")),
        ("OPENAI_BASE_PATH", Some("chat/completions")),
        ("GOOSE_MODEL", Some("gpt-4o")),
        ("OPENAI_API_KEY", Some("fake-openai-no-keyring")),
        ("OPENAI_HOST", Some(host.as_str())),
        ("OPENAI_CUSTOM_HEADERS", Some("")),
    ]);

    let temp_dir = tempfile::tempdir()?;
    let recipe_path = temp_dir.path().join("scheduled.yaml");
    std::fs::write(
        &recipe_path,
        r#"version: 1.0.0
title: Ordering guard
description: Scheduled recipe with a sub-recipe
prompt: Reply while the response gate is held.
extensions: []
sub_recipes:
  - name: check_calendar
    path: ./check_calendar.yaml
"#,
    )?;
    std::fs::write(
        temp_dir.path().join("check_calendar.yaml"),
        r#"version: 1.0.0
title: Check calendar
description: Sub-recipe
prompt: check
"#,
    )?;

    let session_manager = std::sync::Arc::new(crate::session::SessionManager::new(
        temp_dir.path().to_path_buf(),
    ));
    let scheduler = crate::scheduler::Scheduler::new(
        temp_dir.path().join("schedule.json"),
        session_manager.clone(),
    )
    .await?;
    let _services = crate::agents::StateMachineServices::with_config(
        crate::agents::StateMachineServicesConfig::new(
            session_manager.clone(),
            crate::config::permission::PermissionManager::instance(),
            Some(scheduler.clone()),
            true,
            crate::agents::GoosePlatform::GooseCli,
        ),
    );
    let job = crate::scheduler::ScheduledJob {
        id: "ordering_guard".to_string(),
        source: recipe_path.to_string_lossy().into_owned(),
        cron: "0 0 0 1 1 *".to_string(),
        last_run: None,
        last_run_status: None,
        currently_running: false,
        paused: false,
        current_session_id: None,
        process_start_time: None,
        parameters: vec![],
        recipe_base_dir: None,
    };
    scheduler.add_scheduled_job(job, true).await?;

    let mut run = tokio::spawn({
        let scheduler = scheduler.clone();
        async move { scheduler.run_now("ordering_guard").await }
    });

    tokio::select! {
        () = gate.entered() => {}
        result = &mut run => panic!("run ended before inference began: {result:?}"),
        () = tokio::time::sleep(std::time::Duration::from_secs(60)) => {
            panic!("inference request never arrived")
        }
    }
    let sampled = async {
        let sessions = session_manager
            .list_sessions_by_types(&[crate::session::SessionType::Scheduled])
            .await?;
        session_manager.get_session(&sessions[0].id, false).await
    }
    .await;
    gate.release();
    let session = sampled?;

    let recipe = session
        .recipe
        .expect("recipe must be attached to the session before inference begins");
    assert_eq!(recipe.title, "Ordering guard");
    let sub_recipes = recipe
        .sub_recipes
        .expect("attached recipe must keep its sub_recipes block");
    assert_eq!(sub_recipes.len(), 1);
    assert_eq!(sub_recipes[0].name, "check_calendar");

    run.await??;

    Ok(())
}

#[cfg(feature = "scheduler")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_now_finishes_the_run_after_its_caller_is_dropped() -> Result<()> {
    let api = DummyApi::start(ProviderFeatures::default()).await;
    let gate = api.on("Hold the dropped run.").hold_reply("done");
    let host = api.uri();
    let _guard = env_lock::lock_env([
        ("GOOSE_PROVIDER", Some("openai")),
        ("OPENAI_BASE_PATH", Some("chat/completions")),
        ("GOOSE_MODEL", Some("gpt-4o")),
        ("OPENAI_API_KEY", Some("fake-openai-no-keyring")),
        ("OPENAI_HOST", Some(host.as_str())),
        ("OPENAI_CUSTOM_HEADERS", Some("")),
    ]);

    let temp_dir = tempfile::tempdir()?;
    let recipe_path = temp_dir.path().join("dropped.yaml");
    std::fs::write(
        &recipe_path,
        r#"version: 1.0.0
title: Dropped caller
description: Scheduled recipe whose caller stops waiting
prompt: Hold the dropped run.
extensions: []
"#,
    )?;

    let session_manager = std::sync::Arc::new(crate::session::SessionManager::new(
        temp_dir.path().to_path_buf(),
    ));
    let scheduler = crate::scheduler::Scheduler::new(
        temp_dir.path().join("schedule.json"),
        session_manager.clone(),
    )
    .await?;
    let _services = crate::agents::StateMachineServices::with_config(
        crate::agents::StateMachineServicesConfig::new(
            session_manager.clone(),
            crate::config::permission::PermissionManager::instance(),
            Some(scheduler.clone()),
            true,
            crate::agents::GoosePlatform::GooseCli,
        ),
    );
    let job = crate::scheduler::ScheduledJob {
        id: "dropped_caller".to_string(),
        source: recipe_path.to_string_lossy().into_owned(),
        cron: "0 0 0 1 1 *".to_string(),
        last_run: None,
        last_run_status: None,
        currently_running: false,
        paused: false,
        current_session_id: None,
        process_start_time: None,
        parameters: vec![],
        recipe_base_dir: None,
    };
    scheduler.add_scheduled_job(job, true).await?;

    let run = tokio::spawn({
        let scheduler = scheduler.clone();
        async move { scheduler.run_now("dropped_caller").await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(60), gate.entered())
        .await
        .expect("inference request never arrived");
    run.abort();
    assert!(run.await.is_err_and(|e| e.is_cancelled()));
    gate.release();

    let job = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let job = scheduler
                .list_scheduled_jobs()
                .await
                .into_iter()
                .find(|job| job.id == "dropped_caller")
                .expect("job is still scheduled");
            if !job.currently_running {
                break job;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("dropping the run_now caller left the job marked running");
    assert_eq!(
        job.last_run_status,
        Some(crate::scheduler::ScheduleRunStatus::Succeeded)
    );

    Ok(())
}
