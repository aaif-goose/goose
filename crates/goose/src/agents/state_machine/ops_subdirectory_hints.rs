//! Adds hint files from directories the model's tool calls have touched.

use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;
use rmcp::model::{Annotations, ContentBlock, Role, TextContent};

use crate::agents::state_machine::{GooseEffect, Operation};
use crate::conversation::message::{Message, MessageContent};
use crate::conversation::Conversation;
use crate::hints::{hint_files_for_tool_call, read_subdirectory_hints};
use crate::session::Session;
use crate::utils::sanitize_unicode_tags;

const FILES_NOTE: &str = "files";

pub struct SubdirectoryHintOperation;

#[async_trait]
impl Operation<Session, GooseEffect> for SubdirectoryHintOperation {
    fn name(&self) -> &'static str {
        "subdirectory_hints"
    }

    async fn amend_tool_results(
        &self,
        session: &Session,
        conversation: &Conversation,
        results: &mut Message,
    ) -> Result<()> {
        let answered: HashSet<&str> = results
            .content
            .iter()
            .filter_map(MessageContent::as_tool_response)
            .map(|response| response.id.as_str())
            .collect();
        let visible = || {
            conversation
                .messages()
                .iter()
                .filter(|message| message.is_agent_visible())
        };

        let mut files: Vec<PathBuf> = Vec::new();
        for request in visible()
            .flat_map(|message| &message.content)
            .filter_map(MessageContent::as_tool_request)
            .filter(|request| answered.contains(request.id.as_str()))
        {
            if let Ok(tool_call) = &request.tool_call {
                for file in
                    hint_files_for_tool_call(tool_call.arguments.as_ref(), &session.working_dir)
                {
                    if !files.contains(&file) {
                        files.push(file);
                    }
                }
            }
        }
        let delivered: HashSet<PathBuf> = visible()
            .filter_map(|message| self.message_meta(message, FILES_NOTE)?.as_array())
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .map(PathBuf::from)
            .collect();
        files.retain(|file| !delivered.contains(file));
        if files.is_empty() {
            return Ok(());
        }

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
        let hints = sanitize_unicode_tags(&read_subdirectory_hints(&files, &session.working_dir));
        result.content.push(ContentBlock::Text(
            TextContent::new(format!(
                "<subdirectory-hints>\n{hints}\n</subdirectory-hints>"
            ))
            .with_annotations(Annotations::default().with_audience(vec![Role::Assistant])),
        ));
        let files: Vec<_> = files
            .iter()
            .map(|file| file.to_string_lossy().into_owned())
            .collect();
        self.set_message_meta(results, FILES_NOTE, files.into());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::{CallToolRequestParams, CallToolResult};
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn each_hint_file_reaches_the_model_once_and_never_the_user() -> Result<()> {
        let project = tempfile::tempdir()?;
        std::fs::create_dir_all(project.path().join("a/b"))?;
        std::fs::write(project.path().join("a/b/AGENTS.md"), "INNER_RULE")?;
        let session = Session {
            working_dir: project.path().to_path_buf(),
            ..Default::default()
        };
        let arguments = json!({ "path": "a/b/file.rs" });
        let call = |id: &str| {
            Message::assistant().with_tool_request(
                id,
                Ok(CallToolRequestParams::new("read")
                    .with_arguments(arguments.as_object().unwrap().clone())),
            )
        };
        let results =
            |id: &str| Message::user().with_tool_response(id, Ok(CallToolResult::success(vec![])));
        let hints = SubdirectoryHintOperation;

        let mut first = results("1");
        let conversation = Conversation::new_unvalidated([call("1")]);
        hints
            .amend_tool_results(&session, &conversation, &mut first)
            .await?;
        assert!(serde_json::to_string(&first.agent_visible_content())?.contains("INNER_RULE"));
        assert!(!serde_json::to_string(&first.user_visible_content())?.contains("INNER_RULE"));

        std::fs::write(project.path().join("a/AGENTS.md"), "OUTER_RULE")?;
        let mut second = results("2");
        let conversation = Conversation::new_unvalidated([call("1"), first, call("2")]);
        hints
            .amend_tool_results(&session, &conversation, &mut second)
            .await?;
        let second = serde_json::to_string(&second)?;
        assert!(second.contains("OUTER_RULE"));
        assert!(!second.contains("INNER_RULE"));
        Ok(())
    }
}
