//! Adds hint files from directories the model's tool calls have touched.
//!
//! Hints discovered mid-session are emitted as agent-only, user-hidden
//! conversation messages carrying a `subdirectory_hints` operation note rather
//! than mutating the top-level system prompt (`Message[0]`). This keeps the
//! system prompt prefix byte-stable for KV prompt caching and preserves
//! deduplication across session resume (#10330).

use std::collections::HashSet;

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_providers::conversation::unanswered_tool_requests;

use crate::agents::state_machine::{
    applied, messages_since_kickoff, not_applicable, Emitter, GooseEffect, Operation,
    OperationResult,
};
use crate::conversation::message::{Message, MessageContent, MessageMetadata};
use crate::conversation::Conversation;
use crate::hints::load_hints::SubdirectoryHintTracker;
use crate::session::Session;

const OPERATION_NAME: &str = "subdirectory_hints";
const HINT_KEY_NOTE: &str = "key";

pub struct SubdirectoryHintOperation;

fn delivered_hint_keys(conversation: &Conversation) -> HashSet<String> {
    conversation
        .messages()
        .iter()
        .filter(|message| message.is_agent_visible())
        .filter_map(|message| {
            message
                .metadata
                .operation_note(OPERATION_NAME, HINT_KEY_NOTE)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

#[async_trait]
impl Operation<Session, GooseEffect> for SubdirectoryHintOperation {
    fn name(&self) -> &'static str {
        OPERATION_NAME
    }

    async fn run(
        &self,
        session: &Session,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<GooseEffect>> {
        if oi_kit_agent::compaction::awaits_compaction_reply(conversation) {
            return not_applicable();
        }

        // Wait until all pending tool calls in the active turn have their
        // responses so a hint carrier never splits an active tool pair, while
        // ignoring orphaned requests from earlier kickoffs.
        let turn_messages = messages_since_kickoff(conversation)?;
        if unanswered_tool_requests(turn_messages).next().is_some() {
            return not_applicable();
        }

        let already_delivered = delivered_hint_keys(conversation);
        let mut hints = SubdirectoryHintTracker::new();
        for message in conversation
            .messages()
            .iter()
            .filter(|message| message.is_agent_visible())
        {
            for content in &message.content {
                if let MessageContent::ToolRequest(request) = content {
                    if let Ok(tool_call) = &request.tool_call {
                        hints.record_tool_arguments(&tool_call.arguments, &session.working_dir);
                    }
                }
            }
        }

        let new_hints: Vec<(String, String)> = hints
            .load_new_hints(&session.working_dir)
            .into_iter()
            .filter(|(key, _)| !already_delivered.contains(key))
            .collect();
        if new_hints.is_empty() {
            return not_applicable();
        }

        let effects = new_hints
            .into_iter()
            .map(|(key, content)| {
                let mut msg = Message::user()
                    .with_text(content)
                    .with_metadata(MessageMetadata::agent_only());
                msg.metadata.turn_context = true;
                msg.metadata.set_operation_note(
                    OPERATION_NAME,
                    HINT_KEY_NOTE,
                    serde_json::Value::String(key),
                );
                GooseEffect::from(emit.message(msg))
            })
            .collect::<Vec<_>>();
        applied(effects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hints::GOOSE_HINTS_FILENAME;
    use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
    use tempfile::TempDir;

    #[tokio::test]
    async fn injects_subdirectory_hints_as_agent_only_message_and_deduplicates_across_resume() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path().to_path_buf();
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join(GOOSE_HINTS_FILENAME), "nested directory rule").unwrap();

        let session = Session {
            working_dir: root,
            ..Session::default()
        };
        let mut args = serde_json::Map::new();
        args.insert(
            "path".to_string(),
            serde_json::Value::String("nested/lib.rs".to_string()),
        );
        let tool_req = Message::assistant().with_tool_request(
            "call-1",
            Ok(CallToolRequestParams::new("text_editor").with_arguments(args)),
        );
        let tool_resp = Message::user().with_tool_response(
            "call-1",
            Ok(CallToolResult::success(vec![ContentBlock::text("ok")])),
        );

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter::new(tx, tokio_util::sync::CancellationToken::new());
        let op = SubdirectoryHintOperation;

        let kickoff = Message::user().with_text("read nested/lib.rs");
        // While tool request is unanswered, do not inject yet.
        let pending_conv = Conversation::new_unvalidated([kickoff.clone(), tool_req.clone()]);
        assert!(matches!(
            op.run(&session, &pending_conv, &emit).await.unwrap(),
            OperationResult::NotApplicable
        ));

        // Once tool response is present, emit exactly one agent-only hint message.
        let answered_conv =
            Conversation::new_unvalidated([kickoff.clone(), tool_req.clone(), tool_resp.clone()]);
        let OperationResult::Applied(step) = op.run(&session, &answered_conv, &emit).await.unwrap()
        else {
            panic!("expected SubdirectoryHintOperation to apply");
        };
        assert_eq!(step.effects.len(), 1);
        let GooseEffect::Conversation(oi_kit_agent::operation::ConversationEffect::AppendMessage(
            carrier,
        )) = &step.effects[0]
        else {
            panic!("expected AppendMessage effect");
        };
        assert!(carrier.is_agent_visible());
        assert!(!carrier.is_user_visible());
        assert!(carrier.is_turn_context());
        assert!(carrier.as_concat_text().contains("nested directory rule"));

        // Simulating a resumed session with the persisted conversation: must not re-inject.
        let resumed_conv =
            Conversation::new_unvalidated([kickoff, tool_req, tool_resp, carrier.clone()]);
        assert!(matches!(
            op.run(&session, &resumed_conv, &emit).await.unwrap(),
            OperationResult::NotApplicable
        ));
    }

    #[tokio::test]
    async fn defers_hints_while_awaiting_compaction_reply_and_ignores_stale_orphans() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path().to_path_buf();
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join(GOOSE_HINTS_FILENAME), "nested directory rule").unwrap();

        let session = Session {
            working_dir: root,
            ..Session::default()
        };
        let mut args = serde_json::Map::new();
        args.insert(
            "path".to_string(),
            serde_json::Value::String("nested/lib.rs".to_string()),
        );
        let stale_orphan_req = Message::assistant().with_tool_request(
            "stale-orphan",
            Ok(CallToolRequestParams::new("view").with_arguments(serde_json::Map::new())),
        );
        let kickoff = Message::user().with_text("new turn");
        let tool_req = Message::assistant().with_tool_request(
            "call-1",
            Ok(CallToolRequestParams::new("view").with_arguments(args)),
        );
        let tool_resp = Message::user().with_tool_response(
            "call-1",
            Ok(CallToolResult::success(vec![ContentBlock::text("ok")])),
        );

        let op = SubdirectoryHintOperation;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter::new(tx, tokio_util::sync::CancellationToken::new());

        // Stale orphan from an earlier kickoff must not block hint delivery in the active turn.
        let conv_with_stale_orphan = Conversation::new_unvalidated([
            stale_orphan_req.clone(),
            kickoff.clone(),
            tool_req.clone(),
            tool_resp.clone(),
        ]);
        assert!(matches!(
            op.run(&session, &conv_with_stale_orphan, &emit)
                .await
                .unwrap(),
            OperationResult::Applied(_)
        ));

        // An in-band compaction request awaiting a reply must defer hint delivery.
        let mut compaction_req = Message::user()
            .with_text("summarize")
            .with_metadata(MessageMetadata::agent_only());
        compaction_req.metadata.set_operation_note(
            "compaction",
            "request",
            serde_json::Value::Bool(true),
        );
        let conv_awaiting_compaction =
            Conversation::new_unvalidated([kickoff, tool_req, tool_resp, compaction_req]);
        assert!(matches!(
            op.run(&session, &conv_awaiting_compaction, &emit)
                .await
                .unwrap(),
            OperationResult::NotApplicable
        ));
    }
}
