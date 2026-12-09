//! Adds hint files from directories the model's tool calls have touched.
//!
//! Hints join the conversation inside a tool result. Nothing already sent to
//! the provider changes, so its prompt cache survives the discovery, and the
//! hints reach the model the way any tool output does.

use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;
use rmcp::model::{Annotations, ContentBlock, Role, TextContent};

use crate::agents::state_machine::{GooseEffect, Operation};
use crate::conversation::message::{Message, MessageContent};
use crate::conversation::Conversation;
use crate::hints::load_hints::SubdirectoryHintTracker;
use crate::session::Session;
use crate::utils::sanitize_unicode_tags;

const DIRECTORIES_NOTE: &str = "directories";

pub struct SubdirectoryHintOperation;

impl SubdirectoryHintOperation {
    /// Each directory the model's tool calls have touched whose hints no tool
    /// result carries yet.
    ///
    /// Compaction hides tool calls along with their results, so a directory's
    /// hints return the next time the model works in it.
    fn undelivered_hints(
        &self,
        session: &Session,
        conversation: &Conversation,
    ) -> Vec<(PathBuf, String)> {
        let visible = || {
            conversation
                .messages()
                .iter()
                .filter(|message| message.is_agent_visible())
        };

        let mut tracker = SubdirectoryHintTracker::new();
        visible()
            .filter_map(|message| self.message_meta(message, DIRECTORIES_NOTE)?.as_array())
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .for_each(|directory| tracker.record_directory(PathBuf::from(directory)));
        tracker.load_new_hints(&session.working_dir);

        for request in visible()
            .flat_map(|message| &message.content)
            .filter_map(MessageContent::as_tool_request)
        {
            if let Ok(tool_call) = &request.tool_call {
                tracker.record_tool_arguments(&tool_call.arguments, &session.working_dir);
            }
        }
        tracker.load_new_hints(&session.working_dir)
    }
}

fn hint_content(hints: &str) -> ContentBlock {
    let hints = sanitize_unicode_tags(hints);
    ContentBlock::Text(
        TextContent::new(format!(
            "<subdirectory-hints>\n{hints}\n</subdirectory-hints>"
        ))
        .with_annotations(Annotations::default().with_audience(vec![Role::Assistant])),
    )
}

#[async_trait]
impl Operation<Session, GooseEffect> for SubdirectoryHintOperation {
    fn name(&self) -> &'static str {
        "subdirectory_hints"
    }

    /// The first result carries the hints. With none to carry them, they wait
    /// for the next tool results.
    async fn amend_tool_results(
        &self,
        session: &Session,
        conversation: &Conversation,
        results: &mut Message,
    ) -> Result<()> {
        let Some(result) = results
            .content
            .iter_mut()
            .find_map(|content| match content {
                MessageContent::ToolResponse(response) => response.tool_result.as_mut().ok(),
                _ => None,
            })
        else {
            return Ok(());
        };
        let hints = self.undelivered_hints(session, conversation);
        if hints.is_empty() {
            return Ok(());
        }
        result
            .content
            .extend(hints.iter().map(|(_, hints)| hint_content(hints)));
        let directories: Vec<_> = hints
            .into_iter()
            .map(|(directory, _)| directory.to_string_lossy().into_owned())
            .collect();
        self.set_message_meta(results, DIRECTORIES_NOTE, directories.into());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::{CallToolRequestParams, CallToolResult};
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn hints_reach_the_model_once_and_never_the_user() -> Result<()> {
        let project = tempfile::tempdir()?;
        std::fs::create_dir(project.path().join("nested"))?;
        std::fs::write(project.path().join("nested/AGENTS.md"), "NESTED_RULE")?;
        let session = Session {
            working_dir: project.path().to_path_buf(),
            ..Default::default()
        };
        let arguments = json!({ "path": "nested/file.rs" });
        let call = Message::assistant().with_tool_request(
            "call",
            Ok(CallToolRequestParams::new("read")
                .with_arguments(arguments.as_object().unwrap().clone())),
        );
        let results =
            || Message::user().with_tool_response("call", Ok(CallToolResult::success(vec![])));
        let hints = SubdirectoryHintOperation;

        let mut first = results();
        let conversation = Conversation::new_unvalidated([call.clone()]);
        hints
            .amend_tool_results(&session, &conversation, &mut first)
            .await?;
        assert!(serde_json::to_string(&first.agent_visible_content())?.contains("NESTED_RULE"));
        assert!(!serde_json::to_string(&first.user_visible_content())?.contains("NESTED_RULE"));

        let mut second = results();
        let conversation = Conversation::new_unvalidated([call.clone(), first, call]);
        hints
            .amend_tool_results(&session, &conversation, &mut second)
            .await?;
        assert!(!serde_json::to_string(&second)?.contains("NESTED_RULE"));
        Ok(())
    }
}
