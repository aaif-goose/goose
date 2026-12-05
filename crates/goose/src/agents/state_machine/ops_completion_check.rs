//! Checks a finished turn for two common ways an autonomous coding turn ends
//! too early, and sends the agent back to work once for each:
//!
//! - files were changed but nothing was run after the last change, so the
//!   change was never built or tested;
//! - the final message announces a next step ("Let me run the tests:") that
//!   the agent then never took.
//!
//! Everything is derived from the persisted conversation, and each reason
//! nudges at most once per user request, so a model that disagrees can always
//! end its turn.

use anyhow::Result;
use async_trait::async_trait;
use rmcp::model::Role;

use crate::agents::state_machine::{
    applied, ends_turn, messages_since_kickoff, not_applicable, Emitter, Operation, OperationResult,
};
use crate::conversation::message::{Message, MessageContent};
use crate::conversation::Conversation;

const NUDGE: &str = "nudge";
const UNVERIFIED_CHANGES: &str = "unverified_changes";
const ANNOUNCED_STEP: &str = "announced_step";

const MODIFYING_TOOLS: &[&str] = &["write", "edit", "apply_patch", "str_replace"];
const RUNNING_TOOLS: &[&str] = &["shell"];

pub(crate) const UNVERIFIED_CHANGES_MESSAGE: &str = "Before you finish: you changed files during \
this task but have not run anything since the last change, so the change has not been checked. \
If a build, test, linter or type check applies to what you changed, run the narrowest relevant one \
now and fix any failure it reports. If no check applies or none can be run, say so explicitly. \
Then give your final answer: what was done, how it was verified, and anything that remains.";

pub(crate) const ANNOUNCED_STEP_MESSAGE: &str = "Your last message says you are about to take \
another step, but your turn ended without taking it. If the task is not finished, continue now \
with your tools. If you need something from the user, ask one clear question. Otherwise give your \
final answer: what was done, how it was verified, and anything that remains.";

pub struct CompletionCheckOperation {
    enabled: bool,
}

impl CompletionCheckOperation {
    pub fn new(enabled: bool) -> Self {
        Self { enabled }
    }
}

fn base_tool_name(name: &str) -> &str {
    name.rsplit("__").next().unwrap_or(name)
}

fn is_successful_response(messages: &[Message], request_id: &str) -> bool {
    messages.iter().any(|message| {
        message.content.iter().any(|content| match content {
            MessageContent::ToolResponse(response) if response.id == request_id => response
                .tool_result
                .as_ref()
                .is_ok_and(|result| result.is_error != Some(true)),
            _ => false,
        })
    })
}

/// Whether a file-changing tool succeeded with no command run after it.
fn has_unverified_changes(messages: &[Message]) -> bool {
    let mut unverified = false;
    for message in messages {
        for content in &message.content {
            let MessageContent::ToolRequest(request) = content else {
                continue;
            };
            let Ok(call) = &request.tool_call else {
                continue;
            };
            let tool = base_tool_name(&call.name);
            if RUNNING_TOOLS.contains(&tool) {
                unverified = false;
            } else if MODIFYING_TOOLS.contains(&tool)
                && is_successful_response(messages, &request.id)
            {
                unverified = true;
            }
        }
    }
    unverified
}

fn final_assistant_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .take_while(|message| message.role == Role::Assistant)
        .filter(|message| message.is_agent_visible())
        .map(|message| message.as_concat_text())
        .find(|text| !text.trim().is_empty())
        .unwrap_or_default()
}

const LEADING_FILLER: &[&str] = &[
    "now", "next", "then", "first", "okay", "ok", "so", "alright", "great", "good",
];
const STEP_OPENERS: &[&str] = &[
    "let me ",
    "let's ",
    "i'll ",
    "i will ",
    "i'm going to ",
    "i am going to ",
    "i need to ",
    "going to ",
];
const NOT_A_STEP: &[&str] = &[
    "let me know",
    "if you",
    "you'd like",
    "you would like",
    "you want",
    "your ",
    "wait for",
    "waiting for",
];

fn strip_leading_filler(mut sentence: &str) -> &str {
    loop {
        let trimmed = sentence.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
        let next = LEADING_FILLER.iter().find_map(|word| {
            trimmed
                .strip_prefix(word)
                .filter(|rest| rest.starts_with([',', ' ']))
        });
        match next {
            Some(rest) => sentence = rest,
            None => return trimmed,
        }
    }
}

/// Whether the text ends by announcing an action rather than by reporting.
pub(crate) fn announces_next_step(text: &str) -> bool {
    let Some(last_line) = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
    else {
        return false;
    };
    if last_line.starts_with("```") || last_line.starts_with('|') {
        return false;
    }
    let last_line = last_line
        .trim_start_matches(['-', '*', '#', '>'])
        .trim()
        .to_lowercase();
    if last_line.contains('?') || NOT_A_STEP.iter().any(|phrase| last_line.contains(phrase)) {
        return false;
    }

    let body = last_line.trim_end_matches(['.', '!', ':', '…']);
    let sentence = body
        .rsplit(['.', '!', ';'])
        .map(str::trim)
        .find(|sentence| !sentence.is_empty())
        .unwrap_or(body);
    let sentence = strip_leading_filler(sentence);
    let opens_a_step = STEP_OPENERS.iter().any(|opener| {
        sentence.strip_prefix(opener).is_some_and(|rest| {
            !["not ", "never ", "no "]
                .iter()
                .any(|negation| rest.starts_with(negation))
        })
    });
    opens_a_step
        || (last_line.ends_with(':') && last_line.len() <= 200 && !last_line.contains("**"))
}

#[async_trait]
impl<S, E> Operation<S, E> for CompletionCheckOperation
where
    S: Send + Sync + 'static,
    E: From<Message> + Send + 'static,
{
    fn name(&self) -> &'static str {
        "completion_check"
    }

    async fn run(
        &self,
        _session: &S,
        conversation: &Conversation,
        _emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        if !self.enabled {
            return not_applicable();
        }
        let messages = messages_since_kickoff(conversation)?;
        if !ends_turn(messages) {
            return not_applicable();
        }
        let nudged = |reason: &str| {
            messages.iter().any(|message| {
                Operation::<S, E>::message_meta(self, message, NUDGE)
                    .and_then(serde_json::Value::as_str)
                    == Some(reason)
            })
        };

        let nudge = if !nudged(UNVERIFIED_CHANGES) && has_unverified_changes(messages) {
            Some((UNVERIFIED_CHANGES, UNVERIFIED_CHANGES_MESSAGE))
        } else if !nudged(ANNOUNCED_STEP) && announces_next_step(&final_assistant_text(messages)) {
            Some((ANNOUNCED_STEP, ANNOUNCED_STEP_MESSAGE))
        } else {
            None
        };
        let Some((reason, text)) = nudge else {
            return not_applicable();
        };

        let mut message = Message::user().with_text(text).agent_only();
        Operation::<S, E>::set_message_meta(
            self,
            &mut message,
            NUDGE,
            serde_json::Value::String(reason.to_string()),
        );
        applied([E::from(message)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_announced_but_untaken_steps() {
        for text in [
            "I found the bug in parser.rs. Let me fix it now.",
            "The build failed.\n\nNow let me run the tests:",
            "Next, I'll update the call sites.",
            "I'm going to add a regression test",
            "Checking the remaining modules:",
        ] {
            assert!(announces_next_step(text), "{text:?}");
        }
    }

    #[test]
    fn reports_and_questions_are_not_steps() {
        for text in [
            "All tests pass. The fix is in parser.rs.",
            "Let me know if you'd like any changes.",
            "Should I also update the docs?",
            "I'll wait for your confirmation before deleting anything.",
            "## Summary\n- Fixed the parser\n- Added tests",
            "Here is the result:\n```\nok\n```",
            "",
            "**Files changed:**",
            "I will not retry it",
            "I'll never touch that file again.",
        ] {
            assert!(!announces_next_step(text), "{text:?}");
        }
    }

    fn call(id: &str, tool: &str) -> Message {
        Message::assistant().with_tool_request(
            id,
            Ok(rmcp::model::CallToolRequestParams::new(tool.to_string())),
        )
    }

    fn result(id: &str, is_error: bool) -> Message {
        let content = vec![rmcp::model::ContentBlock::text("out")];
        let result = if is_error {
            rmcp::model::CallToolResult::error(content)
        } else {
            rmcp::model::CallToolResult::success(content)
        };
        Message::user().with_tool_response(id, Ok(result))
    }

    #[test]
    fn a_successful_edit_without_a_later_command_is_unverified() {
        let messages = [
            call("1", "shell"),
            result("1", false),
            call("2", "edit"),
            result("2", false),
        ];
        assert!(has_unverified_changes(&messages));
    }

    #[test]
    fn a_command_after_the_last_edit_counts_as_verification() {
        let messages = [
            call("1", "write"),
            result("1", false),
            call("2", "developer__shell"),
            result("2", true),
        ];
        assert!(!has_unverified_changes(&messages));
    }

    #[test]
    fn failed_edits_and_read_only_work_need_no_verification() {
        assert!(!has_unverified_changes(&[
            call("1", "edit"),
            result("1", true)
        ]));
        assert!(!has_unverified_changes(&[
            call("1", "tree"),
            result("1", false)
        ]));
        assert!(!has_unverified_changes(&[]));
    }

    #[test]
    fn strips_extension_prefixes() {
        assert_eq!(base_tool_name("developer__shell"), "shell");
        assert_eq!(base_tool_name("edit"), "edit");
    }
}
