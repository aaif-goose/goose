use anyhow::Result;
use tokio_util::sync::CancellationToken;

use super::pipeline::{self, test_pipeline, MessageKind::Agent};
use crate::conversation::message::Message;

const SUMMARIZE_HISTORY: &str = "Please summarize the conversation history";
const WRITE_SUMMARY: &str = "write a structured summary of the conversation so far";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_is_fifo_during_inference_and_survives_compaction() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let first_response = api.on("paint it").hold_reply("starting");
    api.on("then make it matte").reply("followed both changes");

    let run = pipeline.run(["paint it"]);
    let steer = async {
        first_response.entered().await;
        pipeline
            .steer(Message::user().with_text("first use blue"))
            .await;
        pipeline
            .steer(Message::user().with_text("then make it matte"))
            .await;
        first_response.release();
    };
    let (result, ()) = tokio::join!(run, steer);
    let result = result?;

    result.assert_message(-1, Agent, "followed both changes");
    let messages = result.conversation().messages();
    let first = messages
        .iter()
        .position(|message| message.as_concat_text() == "first use blue")
        .expect("first steer was persisted");
    let second = messages
        .iter()
        .position(|message| message.as_concat_text() == "then make it matte")
        .expect("second steer was persisted");
    assert!(first < second);
    assert!(messages[first].metadata.steer);
    assert!(messages[second].metadata.steer);
    assert!(!pipeline.has_pending_steers().await);
    let calls = api.calls();
    assert!(calls[1].input_contains("first use blue"));
    assert!(calls[1].input_contains("then make it matte"));

    // Break the filler up so the streamed reply isn't stopped as a repetition loop.
    let large_response: String =
        (1..=(pipeline.context_limit() as f64 * pipeline::COMPACTION_THRESHOLD * 1.01) as usize)
            .map(|i| if i % 900 == 0 { '-' } else { 'x' })
            .collect();
    let held_response = api.on("continue near the limit").hold_reply(large_response);
    api.on(SUMMARIZE_HISTORY).reply("steered work summarized");
    api.on(WRITE_SUMMARY).reply("steered work summarized");
    api.on("Your context was compacted")
        .reply("continued after steering compaction");

    let run = pipeline.run(["continue near the limit"]);
    let steer = async {
        held_response.entered().await;
        pipeline
            .steer(Message::user().with_text("redirect before compaction"))
            .await;
        held_response.release();
    };
    let (result, ()) = tokio::join!(run, steer);
    let result = result?;

    result.assert_message(-1, Agent, "continued after steering compaction");
    assert_eq!(result.history_replacements(), 1);
    assert!(!pipeline.has_pending_steers().await);
    let calls = api.calls();
    assert!(calls.iter().any(|call| {
        call.input_contains(SUMMARIZE_HISTORY) || call.input_contains(WRITE_SUMMARY)
    }));
    let continuation = calls.last().expect("continuation request");
    assert!(continuation.input_contains("steered work summarized"));
    assert!(continuation.input_contains("redirect before compaction"));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repetition_stop_keeps_queued_steering_for_the_next_turn() -> Result<()> {
    const STEERS: [&str; 2] = ["first use blue", "then make it matte"];

    let (pipeline, api) = test_pipeline().await?;
    let looping_response = api.on("paint it").hold_reply("again ".repeat(400));
    api.on("carry on").reply("followed both changes");

    let run = pipeline.run(["paint it"]);
    let steer = async {
        looping_response.entered().await;
        for text in STEERS {
            pipeline.steer(Message::user().with_text(text)).await;
        }
        looping_response.release();
    };
    let (stopped, ()) = tokio::join!(run, steer);
    let stopped = stopped?;

    // The turn ends without another request, and nothing is left in the queue to discard.
    assert_eq!(api.call_count(), 1);
    assert!(!pipeline.has_pending_steers().await);

    // Both messages are saved once, in order, after the notice.
    let messages = stopped.conversation().messages();
    let notice = messages
        .iter()
        .position(|message| {
            message
                .content
                .iter()
                .filter_map(|content| content.as_system_notification())
                .any(|notification| notification.msg.contains("kept repeating"))
        })
        .expect("the repetition notice was persisted");
    let after_notice = &messages[notice + 1..];
    assert_eq!(
        after_notice
            .iter()
            .map(|message| message.as_concat_text())
            .collect::<Vec<_>>(),
        STEERS
    );
    assert!(after_notice.iter().all(|message| message.metadata.steer));

    // The model sees them on the next turn.
    let resumed = pipeline.run(["carry on"]).await?;
    resumed.assert_message(-1, Agent, "followed both changes");
    let calls = api.calls();
    assert_eq!(calls.len(), 2);
    for text in STEERS {
        assert!(calls[1].input_contains(text));
        assert_eq!(
            resumed
                .conversation()
                .messages()
                .iter()
                .filter(|message| message.as_concat_text() == text)
                .count(),
            1
        );
    }

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_preserves_queued_steering_for_resume() -> Result<()> {
    let (pipeline, api) = test_pipeline().await?;
    let held_response = api
        .on("cancel current work")
        .hold_reply("current work finished");
    api.on("use the queued direction")
        .reply("queued direction applied");
    let cancel = CancellationToken::new();

    let run = pipeline.run_with_cancel("cancel current work", cancel.clone());
    let steer = async {
        held_response.entered().await;
        pipeline
            .steer(Message::user().with_text("use the queued direction"))
            .await;
        cancel.cancel();
        held_response.release();
    };
    let (cancelled, ()) = tokio::join!(run, steer);
    let cancelled = cancelled?;
    assert!(pipeline.has_pending_steers().await);
    assert!(!cancelled
        .conversation()
        .messages()
        .iter()
        .any(|message| message.as_concat_text() == "use the queued direction"));

    let resumed = pipeline.resume().await?;
    resumed.assert_message(-1, Agent, "queued direction applied");
    assert!(!pipeline.has_pending_steers().await);
    let steers = resumed
        .conversation()
        .messages()
        .iter()
        .filter(|message| message.as_concat_text() == "use the queued direction")
        .collect::<Vec<_>>();
    assert_eq!(steers.len(), 1);
    assert!(steers[0].metadata.steer);
    assert!(api
        .calls()
        .last()
        .expect("resumed inference request")
        .input_contains("use the queued direction"));

    Ok(())
}
