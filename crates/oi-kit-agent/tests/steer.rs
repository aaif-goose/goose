use std::collections::VecDeque;
use std::sync::Arc;

use anyhow::Result;
use oi_kit_agent::operation::{Emitter, Operation, OperationResult, COMPLETED, SUBMITTED, TURN};
use oi_kit_agent::steer::{SteerOperation, SteerQueue};
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

async fn steered(kickoff: Message, queue: &SteerQueue) -> Result<Vec<String>> {
    let (tx, _rx) = mpsc::unbounded_channel();
    let emit = Emitter::new(tx, CancellationToken::new());
    let conversation = Conversation::new_unvalidated([kickoff]);
    let operation = SteerOperation::new(queue.clone());
    let result: OperationResult<Message> = operation.run(&(), &conversation, &emit).await?;
    Ok(match result {
        OperationResult::Applied(result) => {
            result.effects.iter().map(Message::as_concat_text).collect()
        }
        OperationResult::NotApplicable => Vec::new(),
    })
}

#[cfg_attr(not(target_arch = "wasm32"), tokio::test)]
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
async fn a_queued_message_waits_for_a_whole_turn_that_produced_nothing() -> Result<()> {
    let queue: SteerQueue = Arc::new(Mutex::new(VecDeque::from([
        Message::user().with_text("and then this")
    ])));

    let mut running = Message::user().with_text("go");
    running
        .metadata
        .set_operation_note(TURN, SUBMITTED, json!(true));
    assert!(steered(running.clone(), &queue).await?.is_empty());
    assert_eq!(queue.lock().await.len(), 1);

    let mut done = running;
    done.metadata
        .set_operation_note(TURN, COMPLETED, json!("end_turn"));
    assert_eq!(steered(done, &queue).await?, ["and then this"]);
    assert!(queue.lock().await.is_empty());
    Ok(())
}
