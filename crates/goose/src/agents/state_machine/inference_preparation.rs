//! Goose-specific inference request preparation.

use crate::agents::tool_snapshot::ToolSnapshot;
use crate::agents::PromptManager;
use crate::agents::StateMachineServices;
use crate::config::GooseMode;
use crate::session::Session;
use crate::tool_inspection::ToolInspectionManager;
use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::inference::{InferenceRequestPreparer, PreparedInferenceRequest};
use oi_kit_agent::operation::{messages_since_kickoff, InferenceInput};
use oi_kit_providers::conversation::message::Message;
use oi_kit_providers::conversation::Conversation;
use rmcp::model::Role;
use std::sync::{Arc, Mutex as StdMutex};

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplyPromptKey {
    session_id: String,
    user_kickoff: Option<(usize, Option<String>)>,
    compaction_summary: Option<(usize, Option<String>)>,
    retry_attempt: Option<(usize, u64)>,
}

#[derive(Clone, Debug)]
pub(crate) struct SystemPromptSnapshot {
    key: ReplyPromptKey,
    system_prompt: String,
}

#[cfg(test)]
impl SystemPromptSnapshot {
    pub(crate) fn for_test(session_id: &str, system_prompt: &str) -> Self {
        Self {
            key: ReplyPromptKey {
                session_id: session_id.to_string(),
                user_kickoff: None,
                compaction_summary: None,
                retry_attempt: None,
            },
            system_prompt: system_prompt.to_string(),
        }
    }

    pub(crate) fn system_prompt(&self) -> &str {
        &self.system_prompt
    }
}

fn reply_prompt_key(session: &Session, conversation: &Conversation) -> ReplyPromptKey {
    let messages = conversation.messages();
    let user_kickoff = messages
        .iter()
        .rposition(|m| {
            m.role == Role::User
                && !m.is_tool_response()
                && !m.metadata.steer
                && !m.is_turn_context()
                && !m.is_compaction_summary()
                && m.is_user_visible()
        })
        .map(|idx| (idx, messages[idx].id.clone()));
    let compaction_summary = messages
        .iter()
        .rposition(|m| m.is_compaction_summary() && m.is_agent_visible())
        .map(|idx| (idx, messages[idx].id.clone()));
    let retry_attempt = messages.iter().enumerate().rev().find_map(|(idx, m)| {
        m.metadata
            .operation_note("retry", "attempts")
            .and_then(serde_json::Value::as_u64)
            .map(|attempt| (idx, attempt))
    });
    ReplyPromptKey {
        session_id: session.id.clone(),
        user_kickoff,
        compaction_summary,
        retry_attempt,
    }
}

pub struct GooseInferenceRequestPreparer<'a> {
    pub(crate) services: Arc<StateMachineServices>,
    pub(crate) tool_snapshot: Arc<StdMutex<Option<Arc<ToolSnapshot>>>>,
    pub(crate) system_prompt_snapshot: Arc<StdMutex<Option<SystemPromptSnapshot>>>,
    pub(crate) tool_inspection_manager: &'a ToolInspectionManager,
    pub(crate) context_limit: usize,
}

#[async_trait]
impl InferenceRequestPreparer<Session> for GooseInferenceRequestPreparer<'_> {
    async fn prepare_session(&self, session: &Session) -> Result<Option<Session>> {
        let (session, lease) = self.services.current_session_snapshot(session).await?;
        *self
            .tool_snapshot
            .lock()
            .expect("tool snapshot unavailable") = Some(Arc::new(lease));
        Ok(Some(session))
    }

    async fn prepare(
        &self,
        session: &Session,
        conversation: &Conversation,
        input: InferenceInput,
    ) -> Result<PreparedInferenceRequest> {
        #[cfg(feature = "code-mode")]
        let code_execution_mode = self
            .tool_snapshot
            .lock()
            .expect("tool snapshot unavailable")
            .as_ref()
            .is_some_and(|lease| {
                lease.is_enabled(crate::agents::platform_extensions::code_execution::EXTENSION_NAME)
            });
        #[cfg(not(feature = "code-mode"))]
        let code_execution_mode = false;

        let goose_mode = session.goose_mode;
        if goose_mode == GooseMode::SmartApprove {
            self.tool_inspection_manager
                .apply_tool_annotations(&input.tools);
        }
        let tools =
            crate::agents::reply_parts::prepare_inference_tools(input.tools, code_execution_mode);
        let key = reply_prompt_key(session, conversation);
        let cached_prompt = self
            .system_prompt_snapshot
            .lock()
            .expect("system prompt snapshot unavailable")
            .as_ref()
            .filter(|cached| cached.key == key)
            .map(|cached| cached.system_prompt.clone());
        let system_prompt = match cached_prompt {
            Some(system_prompt) => system_prompt,
            None => {
                let system_prompt = PromptManager::new().build_system_prompt(
                    session,
                    input.prompt_parts,
                    goose_mode,
                )?;
                *self
                    .system_prompt_snapshot
                    .lock()
                    .expect("system prompt snapshot unavailable") = Some(SystemPromptSnapshot {
                    key,
                    system_prompt: system_prompt.clone(),
                });
                system_prompt
            }
        };
        let turn = messages_since_kickoff(conversation)?;
        let turn_start = turn
            .first()
            .and_then(|message| chrono::DateTime::from_timestamp(message.created, 0))
            .map(|timestamp| timestamp.with_timezone(&chrono::Local))
            .unwrap_or_else(chrono::Local::now);
        let last = turn
            .iter()
            .rev()
            .find(|message| message.is_turn_context())
            .map(Message::as_concat_text);
        let context_limit = Some(self.context_limit);
        let additional_messages = crate::agents::moim::turn_context_event(
            &session.working_dir,
            context_limit,
            input.moim_parts,
            turn_start,
        )
        .filter(|event| Some(event.as_concat_text()) != last)
        .into_iter()
        .collect();
        Ok(PreparedInferenceRequest {
            system_prompt,
            tools,
            additional_messages,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::message::MessageMetadata;
    use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, Tool};
    use serde_json::json;

    fn test_session(id: &str, working_dir: std::path::PathBuf) -> Session {
        Session {
            id: id.to_string(),
            working_dir,
            goose_mode: GooseMode::Approve,
            ..Session::default()
        }
    }

    fn test_tool(name: &str) -> Tool {
        Tool::new(
            name.to_string(),
            format!("{name} tool"),
            Arc::new(rmcp::object!({ "type": "object" })),
        )
    }

    #[test]
    fn reply_prompt_key_stays_stable_within_reply_and_ignores_agent_only_kickoff() {
        let session = test_session("session-1", std::path::PathBuf::from("/tmp"));
        let mut messages = vec![Message::user().with_id("u1").with_text("start task")];
        let initial = reply_prompt_key(&session, &Conversation::new_unvalidated(messages.clone()));
        assert_eq!(initial.user_kickoff, Some((0, Some("u1".to_string()))));
        assert_eq!(initial.compaction_summary, None);
        assert_eq!(initial.retry_attempt, None);

        messages.push(
            Message::user()
                .with_id("tc1")
                .with_text("<turn-context>ctx</turn-context>")
                .with_metadata(MessageMetadata::agent_only().with_turn_context()),
        );
        messages.push(
            Message::assistant()
                .with_id("a1")
                .with_tool_request("call-1", Ok(CallToolRequestParams::new("calculator__add"))),
        );
        messages.push(Message::user().with_id("tr1").with_tool_response(
            "call-1",
            Ok(CallToolResult::success(vec![ContentBlock::text("result")])),
        ));
        messages.push(
            Message::user()
                .with_id("steer-1")
                .with_text("also check edge cases")
                .with_steer(),
        );
        messages.push(
            Message::user()
                .with_id("goal-nudge")
                .with_text("Goal nudge")
                .agent_only(),
        );
        messages.push(
            Message::assistant()
                .with_id("notice-1")
                .with_text("notice")
                .user_only(),
        );
        // In-band compaction hides the user kickoff from the agent while keeping user_visible=true
        // and adds an agent-only compaction request.
        messages[0].metadata.agent_visible = false;
        messages.push(
            Message::user()
                .with_id("compact-req")
                .with_text("write a structured summary")
                .agent_only(),
        );

        let same_reply = reply_prompt_key(&session, &Conversation::new_unvalidated(messages));
        assert_eq!(same_reply, initial);

        // Agent-only kickoff turns do not fall back to is_agent_visible().
        let agent_only_conv = Conversation::new_unvalidated([Message::user()
            .with_id("subagent-kickoff")
            .with_text("delegated task")
            .agent_only()]);
        let agent_only_key = reply_prompt_key(&session, &agent_only_conv);
        assert_eq!(agent_only_key.user_kickoff, None);
    }

    #[test]
    fn reply_prompt_key_invalidates_on_kickoff_compaction_retry_and_session() {
        let session = test_session("session-1", std::path::PathBuf::from("/tmp"));
        let mut messages = vec![
            Message::user().with_id("u1").with_text("first"),
            Message::assistant().with_id("a1").with_text("reply"),
        ];
        let base = reply_prompt_key(&session, &Conversation::new_unvalidated(messages.clone()));

        // Archived (non-agent-visible) compaction summaries do not affect the key.
        messages.push(
            Message::user()
                .with_id("archived-sum")
                .with_text("old summary")
                .with_metadata(MessageMetadata::invisible().with_compaction_summary()),
        );
        assert_eq!(
            reply_prompt_key(&session, &Conversation::new_unvalidated(messages.clone())),
            base
        );

        // Agent-visible compaction summary invalidates the key.
        messages.push(
            Message::user()
                .with_id("sum-1")
                .with_text("summary 1")
                .with_metadata(MessageMetadata::agent_only().with_compaction_summary()),
        );
        let after_compact =
            reply_prompt_key(&session, &Conversation::new_unvalidated(messages.clone()));
        assert_ne!(after_compact, base);
        assert_eq!(
            after_compact.compaction_summary,
            Some((3, Some("sum-1".to_string())))
        );

        // A retry attempt note on an earlier message (tested across all `messages`, not only
        // `messages_since_kickoff`) invalidates the key.
        messages[0]
            .metadata
            .set_operation_note("retry", "attempts", json!(1));
        messages.push(Message::user().with_id("u2").with_text("second"));
        let with_new_kickoff_and_retry =
            reply_prompt_key(&session, &Conversation::new_unvalidated(messages.clone()));
        assert_ne!(with_new_kickoff_and_retry, after_compact);
        assert_eq!(
            with_new_kickoff_and_retry.user_kickoff,
            Some((4, Some("u2".to_string())))
        );
        assert_eq!(with_new_kickoff_and_retry.retry_attempt, Some((0, 1)));

        messages[0]
            .metadata
            .set_operation_note("retry", "attempts", json!(2));
        let next_retry =
            reply_prompt_key(&session, &Conversation::new_unvalidated(messages.clone()));
        assert_ne!(next_retry, with_new_kickoff_and_retry);
        assert_eq!(next_retry.retry_attempt, Some((0, 2)));

        let other_session = test_session("session-2", std::path::PathBuf::from("/tmp"));
        let other_key = reply_prompt_key(&other_session, &Conversation::new_unvalidated(messages));
        assert_ne!(other_key, next_retry);
    }

    #[tokio::test]
    async fn prepare_caches_system_prompt_per_reply_with_dynamic_tools_and_moim() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("AGENTS.md"), "HINT_V1")?;
        let services = StateMachineServices::for_tool_tests(dir.path().to_path_buf());
        let inspection_manager = ToolInspectionManager::new();
        let snapshot = Arc::default();
        let preparer = GooseInferenceRequestPreparer {
            services,
            tool_snapshot: Arc::default(),
            system_prompt_snapshot: Arc::clone(&snapshot),
            tool_inspection_manager: &inspection_manager,
            context_limit: 128_000,
        };

        let mut session = test_session("sess-prepare", dir.path().to_path_buf());
        session.system_prompt_override = Some("mode={{ goose_mode }}".to_string());
        let mut messages = vec![Message::user().with_id("u1").with_text("first")];

        let first = preparer
            .prepare(
                &session,
                &Conversation::new_unvalidated(messages.clone()),
                InferenceInput {
                    tools: vec![test_tool("tool_alpha")],
                    prompt_parts: vec![("recipe".to_string(), "RECIPE_V1".to_string())],
                    moim_parts: vec!["MOIM_V1".to_string()],
                },
            )
            .await?;
        assert!(first.system_prompt.contains("mode=approve"));
        assert!(first.system_prompt.contains("HINT_V1"));
        assert!(first.system_prompt.contains("RECIPE_V1"));
        assert_eq!(
            first
                .tools
                .iter()
                .map(|t| t.name.as_ref())
                .collect::<Vec<_>>(),
            ["tool_alpha"]
        );
        assert!(first.additional_messages[0]
            .as_concat_text()
            .contains("MOIM_V1"));

        // Mutate disk hints, prompt parts, tools, moim, and goose_mode within the same reply.
        std::fs::write(dir.path().join("AGENTS.md"), "HINT_V2")?;
        session.goose_mode = GooseMode::Auto;
        messages.extend(first.additional_messages.clone());
        messages.push(
            Message::assistant()
                .with_id("a1")
                .with_tool_request("c1", Ok(CallToolRequestParams::new("tool_alpha"))),
        );
        messages.push(Message::user().with_id("tr1").with_tool_response(
            "c1",
            Ok(CallToolResult::success(vec![ContentBlock::text("ok")])),
        ));
        messages.push(
            Message::user()
                .with_id("steer-1")
                .with_text("keep going")
                .with_steer(),
        );

        let second = preparer
            .prepare(
                &session,
                &Conversation::new_unvalidated(messages.clone()),
                InferenceInput {
                    tools: vec![test_tool("tool_beta")],
                    prompt_parts: vec![("recipe".to_string(), "RECIPE_V2".to_string())],
                    moim_parts: vec!["MOIM_V2".to_string()],
                },
            )
            .await?;
        assert_eq!(second.system_prompt, first.system_prompt);
        assert!(!second.system_prompt.contains("HINT_V2"));
        assert!(!second.system_prompt.contains("RECIPE_V2"));
        assert_eq!(
            second
                .tools
                .iter()
                .map(|t| t.name.as_ref())
                .collect::<Vec<_>>(),
            ["tool_beta"]
        );
        assert!(second.additional_messages[0]
            .as_concat_text()
            .contains("MOIM_V2"));

        // Invalidating the key (compaction summary or new kickoff) rebuilds.
        messages.push(
            Message::user()
                .with_id("sum-1")
                .with_text("summary")
                .with_metadata(MessageMetadata::agent_only().with_compaction_summary()),
        );
        let third = preparer
            .prepare(
                &session,
                &Conversation::new_unvalidated(messages.clone()),
                InferenceInput {
                    tools: vec![test_tool("tool_beta")],
                    prompt_parts: vec![("recipe".to_string(), "RECIPE_V2".to_string())],
                    moim_parts: vec!["MOIM_V3".to_string()],
                },
            )
            .await?;
        assert!(third.system_prompt.contains("mode=auto"));
        assert!(third.system_prompt.contains("HINT_V2"));
        assert!(third.system_prompt.contains("RECIPE_V2"));

        std::fs::write(dir.path().join("AGENTS.md"), "HINT_V3")?;
        messages.push(Message::user().with_id("u2").with_text("next reply"));
        let fourth = preparer
            .prepare(
                &session,
                &Conversation::new_unvalidated(messages),
                InferenceInput {
                    tools: Vec::new(),
                    prompt_parts: Vec::new(),
                    moim_parts: Vec::new(),
                },
            )
            .await?;
        assert!(fourth.system_prompt.contains("HINT_V3"));
        assert!(!fourth.system_prompt.contains("HINT_V2"));

        Ok(())
    }

    #[tokio::test]
    async fn prepare_does_not_cache_system_prompt_on_render_error() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let services = StateMachineServices::for_tool_tests(dir.path().to_path_buf());
        let inspection_manager = ToolInspectionManager::new();
        let snapshot = Arc::default();
        let preparer = GooseInferenceRequestPreparer {
            services,
            tool_snapshot: Arc::default(),
            system_prompt_snapshot: Arc::clone(&snapshot),
            tool_inspection_manager: &inspection_manager,
            context_limit: 128_000,
        };

        let mut session = test_session("sess-err", dir.path().to_path_buf());
        session.system_prompt_override = Some("{{ unclosed".to_string());
        let conv = Conversation::new_unvalidated([Message::user().with_id("u1").with_text("hi")]);

        assert!(preparer
            .prepare(&session, &conv, InferenceInput::default())
            .await
            .is_err());
        assert!(snapshot.lock().unwrap().is_none());

        session.system_prompt_override = Some("recovered".to_string());
        let prepared = preparer
            .prepare(&session, &conv, InferenceInput::default())
            .await?;
        assert_eq!(prepared.system_prompt, "recovered");
        assert!(snapshot.lock().unwrap().is_some());
        Ok(())
    }
}
