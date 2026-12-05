use anyhow::Result;

use super::calculator_extension::{value, ADD};
use super::pipeline::MessageKind::{Agent, Error};
use super::test_pipeline;
use crate::agents::state_machine::ops_completion_check::ANNOUNCED_STEP_MESSAGE;
use crate::agents::state_machine::ops_loop_guard::repeated_call_message;
use crate::conversation::message::MessageContent;
use oi_kit_agent::max_turns::MAX_TURNS_MESSAGE;

#[tokio::test]
async fn loop_guard_refuses_a_call_whose_result_stopped_changing() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("spin").call(ADD, value(0));
    api.on("Loop guard")
        .reply("Blocked: adding zero never changes the total.");

    let result = pipeline.run(["spin"]).await?;

    let executed = result
        .conversation()
        .messages()
        .iter()
        .flat_map(|message| &message.content)
        .filter(|content| {
            matches!(content, MessageContent::ToolResponse(response)
                if response.tool_result.as_ref().is_ok_and(|result| result.is_error != Some(true)))
        })
        .count();
    assert_eq!(executed, 3);
    assert_eq!(api.call_count(), 5);
    assert!(api.calls()[4].input_contains(&repeated_call_message(ADD, 3)));
    result.assert_message(-1, Agent, "Blocked: adding zero never changes the total.");
    Ok(())
}

#[tokio::test]
async fn loop_guard_allows_repeated_calls_whose_results_change() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_max_turns(8);
    api.on("count up").call(ADD, value(1));

    let result = pipeline.run(["count up"]).await?;

    assert_eq!(pipeline.calculator_total(), 8);
    result.assert_message(-1, Error, MAX_TURNS_MESSAGE);
    Ok(())
}

#[tokio::test]
async fn an_announced_but_untaken_step_gets_one_nudge() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("fix the bug")
        .reply("I found the bug in the parser. Let me fix it now.");
    api.on("about to take another step")
        .reply("Let me also double check the tests.");

    let result = pipeline.run(["fix the bug"]).await?;

    assert_eq!(api.call_count(), 2);
    assert!(api.calls()[1].input_contains(ANNOUNCED_STEP_MESSAGE));
    result.assert_message(-1, Agent, "Let me also double check the tests.");
    let nudge = result
        .conversation()
        .messages()
        .iter()
        .find(|message| message.as_concat_text() == ANNOUNCED_STEP_MESSAGE)
        .expect("the nudge is persisted");
    assert!(!nudge.is_user_visible());
    assert!(nudge.is_agent_visible());
    Ok(())
}

#[tokio::test]
async fn a_final_report_ends_the_turn_without_a_nudge() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    api.on("what is two plus two").reply("Four.");

    let result = pipeline.run(["what is two plus two"]).await?;

    assert_eq!(api.call_count(), 1);
    result.assert_message(-1, Agent, "Four.");
    Ok(())
}

#[tokio::test]
async fn the_last_turns_ask_for_a_status_report() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let pipeline = pipeline.with_max_turns(10);
    api.on("keep going").call(ADD, value(1));

    pipeline.run(["keep going"]).await?;

    let calls = api.calls();
    assert_eq!(calls.len(), 10);
    assert!(!calls[7].input_contains("Do not start new work"));
    assert!(calls[8].input_contains("Only 2 turn(s) remain"));
    assert!(calls[9].input_contains("Only 1 turn(s) remain"));
    Ok(())
}
