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
