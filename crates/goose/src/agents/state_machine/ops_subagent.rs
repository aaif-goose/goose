use async_trait::async_trait;
use futures::future;
use futures::stream::{self, BoxStream, StreamExt};
use oi_kit_agent::final_output::FinalOutputTool;
use oi_kit_agent::subagent::{SubagentOutcome, SubagentRunner, SubagentUpdate};
use rmcp::model::Role;
use tokio_util::sync::CancellationToken;

use crate::agents::state_machine::Emitter;
use crate::agents::subagent_handler::ForegroundSubagentRunner;
use crate::conversation::message::{Message, MessageContent, SystemNotificationType};
use crate::session::{Session, SessionType};
use crate::utils::safe_truncate;

// Predates background subagents' removal and lives on in session histories, where older
// histories still hold background delegations marked `false`.
pub(crate) const DELEGATED_META_KEY: &str = "foreground_subagent";
const TASK_SNIPPET_CHARS: usize = 160;

fn inline_notice(text: String) -> Message {
    Message::assistant().with_system_notification(SystemNotificationType::InlineMessage, text)
}

fn start_notice(subagent_id: &str, task: Option<&str>) -> String {
    let snippet = task
        .map(|task| {
            let task = task.split_whitespace().collect::<Vec<_>>().join(" ");
            format!(" ({})", safe_truncate(&task, TASK_SNIPPET_CHARS))
        })
        .unwrap_or_default();
    format!("Running subagent {subagent_id}{snippet}")
}

fn is_resume(subagent: &Session) -> bool {
    subagent.conversation.as_ref().is_some_and(|conversation| {
        conversation
            .messages()
            .iter()
            .filter(|message| {
                message.role == Role::User
                    && !message.is_tool_response()
                    && message.is_user_visible()
            })
            .count()
            > 1
    })
}

fn finished_notice(
    subagent_id: &str,
    outcome: &SubagentOutcome,
    show_output: bool,
) -> Option<String> {
    let notice = match outcome {
        SubagentOutcome::Completed(output) if show_output => {
            format!(
                "Subagent {subagent_id} completed\n\n{}",
                readable_output(output)
            )
        }
        SubagentOutcome::Completed(_) => format!("Subagent {subagent_id} completed"),
        SubagentOutcome::Failed(reason) => format!(
            "Subagent {subagent_id} failed: {}",
            reason.lines().next().unwrap_or_default()
        ),
        SubagentOutcome::Cancelled => return None,
    };
    Some(notice)
}

fn ended(outcome: SubagentOutcome) -> BoxStream<'static, SubagentUpdate> {
    Box::pin(stream::once(future::ready(SubagentUpdate::Finished(
        outcome,
    ))))
}

fn delegated_subagents(content: &[MessageContent]) -> impl Iterator<Item = (&str, &str)> {
    content.iter().filter_map(|content| {
        let MessageContent::ToolResponse(response) = content else {
            return None;
        };
        let result = response.tool_result.as_ref().ok()?;
        let meta = result.meta.as_ref()?;
        if result.is_error == Some(true)
            || meta.0.get(DELEGATED_META_KEY) != Some(&serde_json::Value::Bool(true))
        {
            return None;
        }
        let subagent_id = meta.0.get("subagent_session_id")?.as_str()?;
        Some((response.id.as_str(), subagent_id))
    })
}

fn delegated_tool_call_id(parent_session: &Session, subagent_session_id: &str) -> String {
    parent_session
        .conversation
        .as_ref()
        .and_then(|conversation| {
            conversation.messages().iter().rev().find_map(|message| {
                delegated_subagents(&message.content)
                    .filter(|(_, id)| *id == subagent_session_id)
                    .map(|(tool_call_id, _)| tool_call_id.to_owned())
                    .last()
            })
        })
        .unwrap_or_else(|| subagent_session_id.to_string())
}

fn readable_output(output: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(output) {
        Ok(serde_json::Value::Object(fields)) if fields.len() == 1 => fields
            .get("summary")
            .and_then(serde_json::Value::as_str)
            .map_or_else(|| output.to_string(), str::to_owned),
        _ => output.to_string(),
    }
}

#[async_trait]
impl SubagentRunner<Session> for ForegroundSubagentRunner {
    fn requested_subagent_session_ids(
        &self,
        parent_session: &Session,
        message: &Message,
    ) -> Vec<String> {
        if parent_session.session_type == SessionType::SubAgent {
            return Vec::new();
        }
        delegated_subagents(&message.content)
            .map(|(_, id)| id.to_owned())
            .collect()
    }

    async fn start(
        &self,
        parent_session: &Session,
        subagent_session_id: &str,
        cancel: CancellationToken,
    ) -> BoxStream<'static, SubagentUpdate> {
        let subagent = match self.load(subagent_session_id).await {
            Ok(subagent) => subagent,
            Err(error) => return ended(SubagentOutcome::Failed(error.to_string())),
        };
        if subagent.session_type != SessionType::SubAgent
            || subagent.parent_session_id.as_deref() != Some(parent_session.id.as_str())
        {
            return ended(SubagentOutcome::Failed(
                "it does not belong to this session".to_string(),
            ));
        }
        if let Some(output) = subagent
            .conversation
            .as_ref()
            .and_then(FinalOutputTool::latest_turn_output)
        {
            return ended(SubagentOutcome::Completed(output));
        }
        let notice = if is_resume(&subagent) {
            format!("Resuming subagent {subagent_session_id}")
        } else {
            let task = subagent
                .recipe
                .as_ref()
                .and_then(|recipe| recipe.prompt.as_deref());
            start_notice(subagent_session_id, task)
        };
        let notice = SubagentUpdate::ToParent(inline_notice(notice));
        let tool_call_id = delegated_tool_call_id(parent_session, subagent_session_id);
        Box::pin(stream::once(future::ready(notice)).chain(self.spawn(
            subagent,
            tool_call_id,
            cancel,
        )))
    }

    fn on_subagent_finished(
        &self,
        subagent_session_id: &str,
        outcome: &SubagentOutcome,
        remaining: usize,
        emit: &Emitter,
    ) {
        let show_output = remaining > 0 || emit.cancel_token().is_cancelled();
        if let Some(notice) = finished_notice(subagent_session_id, outcome, show_output) {
            emit.message(inline_notice(notice));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use anyhow::Result;
    use oi_kit_agent::events::AgentEvent;
    use oi_kit_agent::subagent::SubagentOperation;
    use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, MetaObject};
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    use super::*;
    use crate::agents::state_machine::{
        ConversationEffect, GooseEffect, Operation, OperationResult, RunStatus,
    };
    use crate::config::GooseMode;
    use crate::conversation::Conversation;
    use crate::session::SessionManager;
    use oi_kit_agent::final_output::{FINAL_OUTPUT_SUCCESS_MESSAGE, FINAL_OUTPUT_TOOL_NAME};
    use oi_kit_agent::machine::EffectHandler;

    const OPERATION_NAME: &str = "foreground_subagent";
    const DELIVERED: &str = "delivered";

    struct Fixture {
        temp_dir: TempDir,
        manager: Arc<SessionManager>,
        parent_id: String,
        subagent_id: String,
    }

    impl Fixture {
        fn runner(&self) -> ForegroundSubagentRunner {
            let mut config = crate::agents::StateMachineServicesConfig::new(
                self.manager.clone(),
                crate::config::permission::PermissionManager::instance(),
                None,
                true,
                crate::agents::GoosePlatform::GooseCli,
            );
            config.hooks = Some(crate::hooks::HookManager::default());
            ForegroundSubagentRunner::new(crate::agents::StateMachineServices::with_config(config))
        }

        fn operation(&self) -> SubagentOperation<Session> {
            SubagentOperation::new(Arc::new(self.runner()))
        }
    }

    async fn fixture() -> Result<Fixture> {
        let temp_dir = TempDir::new()?;
        let manager = Arc::new(SessionManager::new(temp_dir.path().to_path_buf()));
        let parent = manager
            .create_session(
                temp_dir.path().to_path_buf(),
                "parent".to_string(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await?;
        manager
            .add_message(&parent.id, &Message::user().with_text("delegate"))
            .await?;
        let subagent_id = add_delegated_subagent(&manager, &temp_dir, &parent.id).await?;
        Ok(Fixture {
            temp_dir,
            manager,
            parent_id: parent.id,
            subagent_id,
        })
    }

    async fn add_delegated_subagent(
        manager: &SessionManager,
        temp_dir: &TempDir,
        parent_id: &str,
    ) -> Result<String> {
        let subagent = manager
            .create_session(
                temp_dir.path().to_path_buf(),
                "subagent".to_string(),
                SessionType::SubAgent,
                GooseMode::Auto,
            )
            .await?;
        manager
            .update(&subagent.id)
            .parent_session_id(Some(parent_id.to_string()))
            .apply()
            .await?;
        manager
            .add_message(&subagent.id, &Message::user().with_text("Write a summary"))
            .await?;
        manager
            .add_message(parent_id, &delegate_message(&subagent.id))
            .await?;
        Ok(subagent.id)
    }

    fn delegate_result(subagent_id: &str, foreground: bool) -> CallToolResult {
        let mut meta = MetaObject::new();
        meta.0.insert(
            DELEGATED_META_KEY.to_string(),
            serde_json::Value::Bool(foreground),
        );
        meta.0.insert(
            "subagent_session_id".to_string(),
            serde_json::Value::String(subagent_id.to_string()),
        );
        CallToolResult::success(vec![ContentBlock::text(format!(
            "Delegated to subagent {subagent_id}"
        ))])
        .with_meta(Some(meta))
    }

    fn delegate_message(subagent_id: &str) -> Message {
        Message::user().with_tool_response(
            format!("delegate-{subagent_id}"),
            Ok(delegate_result(subagent_id, true)),
        )
    }

    fn hidden_texts(conversation: &Conversation) -> Vec<String> {
        conversation
            .messages()
            .iter()
            .filter(|message| !message.is_user_visible())
            .inspect(|message| assert!(message.is_agent_visible()))
            .map(Message::as_concat_text)
            .collect()
    }

    async fn run_step(
        operation: &SubagentOperation<Session>,
        manager: &SessionManager,
        session_id: &str,
        emit: &Emitter,
    ) -> Result<(Session, OperationResult<GooseEffect>)> {
        let session = manager.get_session(session_id, true).await?;
        let conversation = session.conversation.as_ref().unwrap();
        let result =
            Operation::<Session, GooseEffect>::run(operation, &session, conversation, emit).await?;
        Ok((session, result))
    }

    fn delivery_effects(result: OperationResult<GooseEffect>) -> Vec<GooseEffect> {
        let OperationResult::Applied(step) = result else {
            panic!("expected the operation to apply");
        };
        assert_eq!(step.status, RunStatus::Continuing);
        step.effects
    }

    fn delivered(effect: &GooseEffect) -> &str {
        let GooseEffect::Conversation(ConversationEffect::AppendMessage(message)) = effect else {
            panic!("expected a subagent delivery");
        };
        message
            .metadata
            .operation_note(OPERATION_NAME, DELIVERED)
            .and_then(serde_json::Value::as_str)
            .expect("the result message records its subagent")
    }

    #[tokio::test]
    async fn a_message_starts_its_successful_foreground_delegations() -> Result<()> {
        let fixture = fixture().await?;
        let mut failed_delegate = delegate_result("failed", true);
        failed_delegate.is_error = Some(true);
        let mixed = Message::user()
            .with_tool_response("a", Ok(delegate_result("first", true)))
            .with_tool_response("b", Ok(delegate_result("background", false)))
            .with_tool_response("c", Ok(failed_delegate))
            .with_tool_response(
                "d",
                Ok(CallToolResult::success(vec![ContentBlock::text("done")])),
            );
        let mut parent = fixture
            .manager
            .get_session(&fixture.parent_id, false)
            .await?;
        let runner = fixture.runner();

        assert_eq!(
            runner.requested_subagent_session_ids(&parent, &mixed),
            ["first"]
        );
        assert_eq!(
            runner.requested_subagent_session_ids(&parent, &delegate_message("second")),
            ["second"]
        );
        assert!(runner
            .requested_subagent_session_ids(&parent, &Message::user().with_text("delegate"))
            .is_empty());
        parent.session_type = SessionType::SubAgent;
        assert!(runner
            .requested_subagent_session_ids(&parent, &mixed)
            .is_empty());
        Ok(())
    }

    async fn save_final_output(manager: &SessionManager, subagent_id: &str) -> Result<()> {
        let arguments = serde_json::json!({"summary": "done"})
            .as_object()
            .unwrap()
            .clone();
        manager
            .add_message(
                subagent_id,
                &Message::assistant().with_tool_request(
                    "final-output-call",
                    Ok(CallToolRequestParams::new(FINAL_OUTPUT_TOOL_NAME)
                        .with_arguments(arguments)),
                ),
            )
            .await?;
        manager
            .add_message(
                subagent_id,
                &Message::user().with_tool_response(
                    "final-output-call",
                    Ok(CallToolResult::success(vec![ContentBlock::text(
                        FINAL_OUTPUT_SUCCESS_MESSAGE,
                    )])),
                ),
            )
            .await?;
        Ok(())
    }

    fn notices(rx: &mut mpsc::UnboundedReceiver<AgentEvent>) -> Vec<String> {
        let mut notices = Vec::new();
        while let Ok(event) = rx.try_recv() {
            let AgentEvent::Message(message) = event else {
                continue;
            };
            for content in message.content {
                if let MessageContent::SystemNotification(notification) = content {
                    assert_eq!(
                        notification.notification_type,
                        SystemNotificationType::InlineMessage
                    );
                    notices.push(notification.msg);
                }
            }
        }
        notices
    }

    #[tokio::test]
    async fn saved_outputs_show_results_only_while_other_subagents_wait() -> Result<()> {
        let fixture = fixture().await?;
        save_final_output(&fixture.manager, &fixture.subagent_id).await?;
        let second_subagent_id =
            add_delegated_subagent(&fixture.manager, &fixture.temp_dir, &fixture.parent_id).await?;
        save_final_output(&fixture.manager, &second_subagent_id).await?;
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel.clone());
        let operation = fixture.operation();

        for (expected_id, expected_notice) in [
            (
                &fixture.subagent_id,
                format!("Subagent {} completed\n\ndone", fixture.subagent_id),
            ),
            (
                &second_subagent_id,
                format!("Subagent {second_subagent_id} completed"),
            ),
        ] {
            let (parent, result) =
                run_step(&operation, &fixture.manager, &fixture.parent_id, &emit).await?;
            let mut effects = delivery_effects(result);
            assert_eq!(effects.len(), 1);
            assert_eq!(delivered(&effects[0]), expected_id);
            assert_eq!(notices(&mut rx), vec![expected_notice]);
            fixture
                .manager
                .apply_effects(&parent, &mut effects, &emit)
                .await?;
        }
        Ok(())
    }

    #[test]
    fn readable_output_unwraps_only_the_default_summary() {
        assert_eq!(readable_output(r#"{"summary":"a poem"}"#), "a poem");
        assert_eq!(
            readable_output(r#"{"summary":"a poem","score":3}"#),
            r#"{"summary":"a poem","score":3}"#
        );
        assert_eq!(
            readable_output(r#"{"result":"done"}"#),
            r#"{"result":"done"}"#
        );
    }

    #[tokio::test]
    async fn failed_subagent_emits_start_and_failure_notices() -> Result<()> {
        let fixture = fixture().await?;
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel.clone());
        let operation = fixture.operation();
        let (_, result) = run_step(&operation, &fixture.manager, &fixture.parent_id, &emit).await?;
        let effects = delivery_effects(result);
        assert_eq!(effects.len(), 1);
        assert_eq!(delivered(&effects[0]), fixture.subagent_id);

        let reason = format!("Subagent {} has no saved recipe", fixture.subagent_id);
        assert_eq!(
            notices(&mut rx),
            vec![
                format!("Running subagent {}", fixture.subagent_id),
                format!("Subagent {} failed: {reason}", fixture.subagent_id),
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn stop_shows_the_output_of_the_last_finished_subagent() -> Result<()> {
        let fixture = fixture().await?;
        let cancel = CancellationToken::new();
        cancel.cancel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel);

        fixture.runner().on_subagent_finished(
            &fixture.subagent_id,
            &SubagentOutcome::Completed(r#"{"summary":"done"}"#.to_string()),
            0,
            &emit,
        );

        assert_eq!(
            notices(&mut rx),
            [format!(
                "Subagent {} completed\n\ndone",
                fixture.subagent_id
            )]
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_subagent_ended_by_stop_is_cancelled_not_failed() -> Result<()> {
        let fixture = fixture().await?;
        let cancel = CancellationToken::new();
        cancel.cancel();
        let parent = fixture
            .manager
            .get_session(&fixture.parent_id, false)
            .await?;
        let updates: Vec<_> = fixture
            .runner()
            .start(&parent, &fixture.subagent_id, cancel)
            .await
            .collect()
            .await;
        assert!(matches!(
            updates.last(),
            Some(SubagentUpdate::Finished(SubagentOutcome::Cancelled))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn a_completed_subagent_given_a_follow_up_runs_again() -> Result<()> {
        let fixture = fixture().await?;
        save_final_output(&fixture.manager, &fixture.subagent_id).await?;
        fixture
            .manager
            .add_message(
                &fixture.subagent_id,
                &Message::user().with_text("Also cover the tests"),
            )
            .await?;
        let parent = fixture
            .manager
            .get_session(&fixture.parent_id, false)
            .await?;
        let updates: Vec<_> = fixture
            .runner()
            .start(&parent, &fixture.subagent_id, CancellationToken::new())
            .await
            .collect()
            .await;
        let Some(SubagentUpdate::ToParent(notice)) = updates.first() else {
            panic!("expected a start notice");
        };
        assert!(matches!(
            notice.content.as_slice(),
            [MessageContent::SystemNotification(notification)]
                if notification.msg == format!("Resuming subagent {}", fixture.subagent_id)
        ));
        assert!(matches!(
            updates.last(),
            Some(SubagentUpdate::Finished(SubagentOutcome::Failed(reason)))
                if reason.contains("has no saved recipe")
        ));
        Ok(())
    }

    #[tokio::test]
    async fn subagents_of_another_session_are_reported_without_running() -> Result<()> {
        let fixture = fixture().await?;
        let copy = fixture
            .manager
            .copy_session(&fixture.parent_id, "copy".to_string())
            .await?;
        fixture
            .manager
            .add_message(&copy.id, &delegate_message("missing-subagent"))
            .await?;
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel.clone());
        let operation = fixture.operation();

        for _ in 0..2 {
            let (copy, result) = run_step(&operation, &fixture.manager, &copy.id, &emit).await?;
            fixture
                .manager
                .apply_effects(&copy, &mut delivery_effects(result), &emit)
                .await?;
        }

        let (copy, result) = run_step(&operation, &fixture.manager, &copy.id, &emit).await?;
        assert!(matches!(result, OperationResult::NotApplicable));
        let hidden = hidden_texts(copy.conversation.as_ref().unwrap());
        assert_eq!(
            hidden[0],
            format!(
                "Subagent {} failed: it does not belong to this session",
                fixture.subagent_id
            )
        );
        assert!(hidden[1].starts_with("Subagent missing-subagent failed: "));
        assert!(notices(&mut rx)
            .iter()
            .all(|notice| !notice.starts_with("Running subagent")));
        Ok(())
    }

    #[test]
    fn start_notice_includes_a_single_line_task_snippet() {
        assert_eq!(
            start_notice(
                "s1",
                Some("Review the auth\nchanges in the login flow and report back")
            ),
            "Running subagent s1 (Review the auth changes in the login flow and report back)"
        );
    }

    #[tokio::test]
    async fn delegated_tool_call_id_tracks_the_latest_delegate_call() -> Result<()> {
        let fixture = fixture().await?;
        let parent = fixture
            .manager
            .get_session(&fixture.parent_id, true)
            .await?;
        assert_eq!(
            delegated_tool_call_id(&parent, &fixture.subagent_id),
            format!("delegate-{}", fixture.subagent_id)
        );

        fixture
            .manager
            .add_message(
                &fixture.parent_id,
                &Message::user().with_tool_response(
                    "delegate-resumed",
                    Ok(delegate_result(&fixture.subagent_id, true)),
                ),
            )
            .await?;
        let parent = fixture
            .manager
            .get_session(&fixture.parent_id, true)
            .await?;
        assert_eq!(
            delegated_tool_call_id(&parent, &fixture.subagent_id),
            "delegate-resumed"
        );
        Ok(())
    }
}
