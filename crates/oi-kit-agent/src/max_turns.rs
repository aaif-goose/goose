//! Ends the turn when the agent has used its autonomous turn budget.

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_provider_types::conversation::message::{Message, MessageErrorKind};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::maybe_send::{MaybeSend, MaybeSync};

use crate::operation::{
    assistant_turn_count, ends_turn, messages_since_kickoff, not_applicable, yielded, yielded_with,
    Emitter, Operation, OperationResult,
};

const OPERATION_NAME: &str = "max_turns";

pub const MAX_TURNS_MESSAGE: &str = "I've reached the maximum number of actions I can do without user input. Would you like me to continue?";

pub struct MaxTurnsOperation {
    max_turns: u32,
}

fn turn_budget_part(turns_taken: u32, max_turns: u32) -> Option<String> {
    if max_turns == 0 || turns_taken.saturating_mul(2) < max_turns {
        return None;
    }

    let budget = format!("<turn-budget>{turns_taken}/{max_turns} used</turn-budget>");
    let remaining = max_turns.saturating_sub(turns_taken);
    if remaining > wrap_up_threshold(max_turns) {
        return Some(budget);
    }
    Some(format!("{budget}\n{}", wrap_up_instruction(remaining)))
}

/// The last turns are reserved for reporting, so the work done so far is not
/// lost when the budget runs out mid-task.
fn wrap_up_threshold(max_turns: u32) -> u32 {
    (max_turns / 10).clamp(2, 5)
}

pub fn wrap_up_instruction(remaining: u32) -> String {
    format!(
        "Only {remaining} turn(s) remain before you must stop. Do not start new work. Finish or \
         safely abandon the current step, then give your final answer now (if a final output \
         tool is available, call it) as a status report: what is done, what is verified, what \
         remains unfinished, and the exact next step to resume from."
    )
}

impl MaxTurnsOperation {
    pub fn new(max_turns: u32) -> Self {
        Self { max_turns }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<S, E> Operation<S, E> for MaxTurnsOperation
where
    S: MaybeSend + MaybeSync + 'static,
    E: From<Message> + MaybeSend + 'static,
{
    fn name(&self) -> &'static str {
        OPERATION_NAME
    }

    async fn moim_parts(&self, _session: &S, conversation: &Conversation) -> Result<Vec<String>> {
        let turns_taken = assistant_turn_count(messages_since_kickoff(conversation)?);
        Ok(turn_budget_part(turns_taken, self.max_turns)
            .into_iter()
            .collect())
    }

    async fn run(
        &self,
        _session: &S,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let messages = messages_since_kickoff(conversation)?;
        if messages.last().and_then(Message::error_kind)
            == Some(MessageErrorKind::ResourceExhausted)
        {
            return yielded();
        }
        if ends_turn(messages) || assistant_turn_count(messages) < self.max_turns {
            return not_applicable();
        }

        let message =
            Message::assistant().with_error(MessageErrorKind::ResourceExhausted, MAX_TURNS_MESSAGE);
        let message = emit.message(message);
        yielded_with([message.into()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_is_hidden_during_the_first_half() {
        assert_eq!(turn_budget_part(4, 10), None);
        assert_eq!(turn_budget_part(4, 0), None);
    }

    #[test]
    fn budget_is_shown_without_wrap_up_mid_run() {
        assert_eq!(
            turn_budget_part(50, 100),
            Some("<turn-budget>50/100 used</turn-budget>".to_string())
        );
    }

    #[test]
    fn last_turns_ask_for_a_status_report() {
        let part = turn_budget_part(96, 100).unwrap();
        assert!(part.starts_with("<turn-budget>96/100 used</turn-budget>\n"));
        assert!(part.contains("Only 4 turn(s) remain"));
        assert!(part.contains("what remains unfinished"));

        let part = turn_budget_part(8, 10).unwrap();
        assert!(part.contains("Only 2 turn(s) remain"));
        assert!(!turn_budget_part(7, 10).unwrap().contains("remain"));
    }
}
