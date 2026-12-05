//! Stops the agent from re-running a tool call that has already returned the
//! same result several times in a row.
//!
//! The decision is derived only from the persisted conversation, so a pipeline
//! rebuilt from storage blocks exactly the calls the original would have.
//! Matching on the result as well as the call keeps legitimate repetition
//! (re-running tests after an edit, stateful tools) working: only a call whose
//! outcome has stopped changing is refused.

use std::collections::HashMap;

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::tool_call_state::pending_tool_requests;
use rmcp::model::{CallToolResult, ContentBlock};

use crate::agents::state_machine::{
    applied, messages_since_kickoff, not_applicable, Emitter, Operation, OperationResult,
};
use crate::conversation::message::{Message, MessageContent, ToolRequest};
use crate::conversation::Conversation;

pub const DEFAULT_MAX_IDENTICAL_TOOL_CALLS: u32 = 3;

pub struct LoopGuardOperation {
    max_identical: u32,
}

impl LoopGuardOperation {
    /// `max_identical` is how many identical call/result pairs may run back to
    /// back before the next identical call is refused; 0 disables the guard.
    pub fn new(max_identical: u32) -> Self {
        Self { max_identical }
    }
}

fn call_signature(request: &ToolRequest) -> Option<String> {
    let call = request.tool_call.as_ref().ok()?;
    let arguments = call
        .arguments
        .as_ref()
        .map(|arguments| serde_json::Value::Object(arguments.clone()))
        .unwrap_or(serde_json::Value::Null);
    Some(format!("{}\u{0}{}", call.name, arguments))
}

/// The completed calls of the turn, oldest first, as (call, result) signatures.
fn completed_calls(messages: &[Message]) -> Vec<(String, String)> {
    let mut results: HashMap<&str, String> = HashMap::new();
    for message in messages {
        for content in &message.content {
            if let MessageContent::ToolResponse(response) = content {
                let result =
                    serde_json::to_string(&response.tool_result.as_ref().ok()).unwrap_or_default();
                let error = response
                    .tool_result
                    .as_ref()
                    .err()
                    .map(|error| error.to_string())
                    .unwrap_or_default();
                results.insert(response.id.as_str(), format!("{result}\u{0}{error}"));
            }
        }
    }

    let mut calls = Vec::new();
    for message in messages {
        for content in &message.content {
            let MessageContent::ToolRequest(request) = content else {
                continue;
            };
            let (Some(call), Some(result)) =
                (call_signature(request), results.get(request.id.as_str()))
            else {
                continue;
            };
            calls.push((call, result.clone()));
        }
    }
    calls
}

/// How many times `call` ran most recently back to back with an unchanged result.
fn trailing_identical_runs(history: &[(String, String)], call: &str) -> u32 {
    let mut runs = 0;
    let mut expected_result: Option<&str> = None;
    for (previous_call, result) in history.iter().rev() {
        if previous_call != call {
            break;
        }
        match expected_result {
            None => expected_result = Some(result),
            Some(expected) if expected != result => break,
            Some(_) => {}
        }
        runs += 1;
    }
    runs
}

pub(crate) fn repeated_call_message(tool: &str, runs: u32) -> String {
    format!(
        "Loop guard: `{tool}` was not run. It has already been called {runs} times in a row with \
         these exact arguments and returned the same result every time, so running it again will \
         not produce new information.\n\
         Change your approach: re-read the last result and the error it reports, try different \
         arguments or a different tool, or make the change the result is asking for. If you are \
         blocked and cannot make progress, stop and report what is blocking you and what you tried."
    )
}

#[async_trait]
impl<S, E> Operation<S, E> for LoopGuardOperation
where
    S: Send + Sync + 'static,
    E: From<Message> + Send + 'static,
{
    fn name(&self) -> &'static str {
        "loop_guard"
    }

    async fn run(
        &self,
        _session: &S,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        if self.max_identical == 0 {
            return not_applicable();
        }
        let messages = messages_since_kickoff(conversation)?;
        let pending: Vec<&ToolRequest> = pending_tool_requests(messages).collect();
        if pending.is_empty() {
            return not_applicable();
        }

        let history = completed_calls(messages);
        let mut refusals = Message::user();
        for request in pending {
            let Some(signature) = call_signature(request) else {
                continue;
            };
            let runs = trailing_identical_runs(&history, &signature);
            if runs < self.max_identical {
                continue;
            }
            let tool = request
                .tool_call
                .as_ref()
                .map(|call| call.name.to_string())
                .unwrap_or_default();
            tracing::warn!(tool = %tool, runs, "loop guard refused a repeated tool call");
            refusals.add_tool_response_with_metadata(
                request.id.clone(),
                Ok(CallToolResult::error(vec![ContentBlock::text(
                    repeated_call_message(&tool, runs),
                )])),
                request.metadata.as_ref(),
            );
        }

        if refusals.content.is_empty() {
            return not_applicable();
        }
        applied([E::from(emit.message(refusals))])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(call: &str, result: &str) -> (String, String) {
        (call.to_string(), result.to_string())
    }

    #[test]
    fn counts_only_the_trailing_run_with_an_unchanged_result() {
        let history = vec![
            pair("a", "1"),
            pair("b", "x"),
            pair("b", "x"),
            pair("b", "x"),
        ];
        assert_eq!(trailing_identical_runs(&history, "b"), 3);
        assert_eq!(trailing_identical_runs(&history, "a"), 0);
    }

    #[test]
    fn a_changed_result_resets_the_run() {
        let history = vec![pair("b", "x"), pair("b", "x"), pair("b", "y")];
        assert_eq!(trailing_identical_runs(&history, "b"), 1);
    }

    #[test]
    fn another_call_in_between_resets_the_run() {
        let history = vec![pair("b", "x"), pair("b", "x"), pair("c", "z")];
        assert_eq!(trailing_identical_runs(&history, "b"), 0);
    }
}
