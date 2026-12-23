use crate::{
    agents::{
        state_machine::messages_since_kickoff, AgentEvent, SessionConfig, StateMachineServices,
    },
    conversation::message::{ActionRequiredData, Message, MessageContent},
    prompt_template::render_template,
    session::extension_data::{EnabledExtensionsState, ExtensionState},
    session::{Session, SessionManager, SessionType},
};
use anyhow::{anyhow, Result};
use futures::stream::BoxStream;
use futures::StreamExt;
use oi_kit_agent::final_output::{FinalOutputTool, FINAL_OUTPUT_TOOL_NAME};
use oi_kit_agent::subagent::{SubagentOutcome, SubagentUpdate};
#[expect(deprecated)]
use rmcp::model::{LoggingLevel, LoggingMessageNotificationParam};
use rmcp::model::{Notification, ServerNotification};
use serde::Serialize;
use std::future::Future;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use tracing::Instrument;

#[derive(Serialize)]
pub struct SubagentPromptContext {
    pub max_turns: usize,
    pub tool_count: usize,
    pub available_tools: String,
}

pub(crate) async fn prepare_subagent(
    services: &StateMachineServices,
    session: &Session,
) -> Result<SessionConfig> {
    let session_id = &session.id;
    if session.session_type != SessionType::SubAgent {
        return Err(anyhow!("Session {session_id} is not a subagent"));
    }
    let recipe = session
        .recipe
        .as_ref()
        .ok_or_else(|| anyhow!("Subagent {session_id} has no saved recipe"))?;
    let max_turns = recipe
        .settings
        .as_ref()
        .and_then(|settings| settings.max_turns)
        .ok_or_else(|| anyhow!("Subagent {session_id} has no saved turn limit"))?;
    let provider_name = session
        .provider_name
        .as_deref()
        .ok_or_else(|| anyhow!("Subagent {session_id} has no saved provider"))?;
    let model_config = session
        .model_config
        .as_ref()
        .ok_or_else(|| anyhow!("Subagent {session_id} has no saved model"))?;
    session
        .extension_data
        .get_extension_state(
            EnabledExtensionsState::EXTENSION_NAME,
            EnabledExtensionsState::VERSION,
        )
        .ok_or_else(|| anyhow!("Subagent {session_id} has no saved extension selection"))?;

    services
        .switch_provider(session_id, provider_name, model_config.clone())
        .await?;

    let subagent_prompt = build_subagent_prompt(services, max_turns, session_id).await?;
    services
        .session_manager
        .update(session_id)
        .system_prompt_override(Some(subagent_prompt))
        .apply()
        .await?;
    Ok(SessionConfig {
        id: session_id.to_string(),
        schedule_id: None,
        max_turns: Some(max_turns as u32),
    })
}

#[derive(Clone)]
pub(crate) struct ForegroundSubagentRunner {
    services: Arc<StateMachineServices>,
}

impl ForegroundSubagentRunner {
    pub(crate) fn new(services: Arc<StateMachineServices>) -> Self {
        Self { services }
    }

    fn session_manager(&self) -> &SessionManager {
        &self.services.session_manager
    }

    pub(crate) async fn load(&self, subagent_id: &str) -> Result<Session> {
        self.session_manager().get_session(subagent_id, true).await
    }

    pub(crate) fn spawn(
        &self,
        subagent: Session,
        tool_call_id: String,
        cancel: CancellationToken,
    ) -> BoxStream<'static, SubagentUpdate> {
        let (to_parent, from_subagent) = mpsc::unbounded_channel();
        spawn_run(
            self.clone().run(subagent, tool_call_id, cancel, to_parent),
            from_subagent,
        )
    }

    async fn run_to_end(
        &self,
        subagent: &Session,
        tool_call_id: &str,
        cancel: CancellationToken,
        to_parent: &mpsc::UnboundedSender<ForwardedUpdate>,
    ) -> Result<()> {
        let parent_id = subagent
            .parent_session_id
            .as_deref()
            .ok_or_else(|| anyhow!("Subagent {} has no parent", subagent.id))?;
        let session_config = prepare_subagent(&self.services, subagent).await?;
        let mut events = self
            .services
            .run_subagent_turn(session_config, cancel)
            .await?;
        while let Some(event) = events.next().await {
            if let AgentEvent::Message(message) = event? {
                for content in &message.content {
                    if let Some(notification) = create_tool_notification(content, &subagent.id) {
                        let _ = to_parent.send(ForwardedUpdate::Notification(
                            tool_call_id.to_string(),
                            notification,
                        ));
                    }
                }
                if asks_for_a_decision(&message) {
                    let _ = to_parent.send(ForwardedUpdate::Message(forwarded(
                        message,
                        parent_id,
                        &subagent.id,
                        self.session_manager(),
                    )));
                }
            }
        }
        Ok(())
    }

    async fn run(
        self,
        subagent: Session,
        tool_call_id: String,
        cancel: CancellationToken,
        to_parent: mpsc::UnboundedSender<ForwardedUpdate>,
    ) -> SubagentOutcome {
        let ending = SubagentEnding {
            services: Arc::clone(&self.services),
            subagent_id: subagent.id.clone(),
            ended: false,
        };
        let run_result = self
            .run_to_end(&subagent, &tool_call_id, cancel.clone(), &to_parent)
            .await;
        ending.end().await;
        let stopped = cancel.is_cancelled();
        let subagent = match self.session_manager().get_session(&subagent.id, true).await {
            Ok(subagent) => subagent,
            Err(error) => return SubagentOutcome::Failed(error.to_string()),
        };
        let conversation = subagent.conversation.as_ref();
        let latest_turn = conversation
            .and_then(|conversation| messages_since_kickoff(conversation).ok())
            .unwrap_or_default();
        if let Some(output) = FinalOutputTool::successful_output(latest_turn) {
            return SubagentOutcome::Completed(output);
        }
        if stopped {
            return SubagentOutcome::Cancelled;
        }
        if let Err(error) = run_result {
            return SubagentOutcome::Failed(error.to_string());
        }
        SubagentOutcome::Failed(failure_reason(latest_turn))
    }
}

enum ForwardedUpdate {
    Message(Message),
    Notification(String, ServerNotification),
}

impl From<ForwardedUpdate> for SubagentUpdate {
    fn from(update: ForwardedUpdate) -> Self {
        match update {
            ForwardedUpdate::Message(message) => SubagentUpdate::ToParent(message),
            ForwardedUpdate::Notification(request_id, notification) => {
                SubagentUpdate::Notification(request_id, notification)
            }
        }
    }
}

fn spawn_run(
    run: impl Future<Output = SubagentOutcome> + Send + 'static,
    mut from_subagent: mpsc::UnboundedReceiver<ForwardedUpdate>,
) -> BoxStream<'static, SubagentUpdate> {
    let task = AbortOnDropHandle::new(tokio::spawn(run.in_current_span()));
    Box::pin(async_stream::stream! {
        while let Some(update) = from_subagent.recv().await {
            yield update.into();
        }
        yield SubagentUpdate::Finished(
            task.await
                .unwrap_or_else(|error| SubagentOutcome::Failed(error.to_string())),
        );
    })
}

/// Aborting the parent's turn drops a running subagent's task, so the session is also ended
/// from `Drop`.
struct SubagentEnding {
    services: Arc<StateMachineServices>,
    subagent_id: String,
    ended: bool,
}

impl SubagentEnding {
    async fn end(mut self) {
        end_subagent(&self.services, &self.subagent_id).await;
        self.ended = true;
    }
}

impl Drop for SubagentEnding {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let services = Arc::clone(&self.services);
        let subagent_id = std::mem::take(&mut self.subagent_id);
        runtime.spawn(async move { end_subagent(&services, &subagent_id).await });
    }
}

async fn end_subagent(services: &StateMachineServices, subagent_id: &str) {
    services.release_session(subagent_id).await;
    services
        .emit_hook(crate::hooks::HookEvent::SessionEnd, subagent_id)
        .await;
}

fn forwarded(
    mut message: Message,
    parent_id: &str,
    subagent_id: &str,
    session_manager: &SessionManager,
) -> Message {
    for content in &mut message.content {
        if let MessageContent::ActionRequired(action) = content {
            if let ActionRequiredData::ToolConfirmation { id, .. }
            | ActionRequiredData::Elicitation { id, .. } = &mut action.data
            {
                *id = session_manager
                    .action_required()
                    .forward(parent_id, subagent_id, id);
            }
        }
    }
    message
}

fn asks_for_a_decision(message: &Message) -> bool {
    message.content.iter().any(|content| {
        matches!(
            content,
            MessageContent::ActionRequired(action)
                if matches!(
                    action.data,
                    ActionRequiredData::ToolConfirmation { .. }
                        | ActionRequiredData::Elicitation { .. }
                )
        )
    })
}

fn failure_reason(messages: &[Message]) -> String {
    let Some(last) = messages.last() else {
        return "stopped without final output".to_string();
    };
    if let Some(error) = last.error() {
        return error.message.clone();
    }
    if let Some(error) = last.error_kind() {
        return format!("{error:?}");
    }
    let last_text = last.as_concat_text();
    if last_text.is_empty() {
        "stopped without final output".to_string()
    } else {
        last_text
    }
}

pub const SUBAGENT_TOOL_REQUEST_TYPE: &str = "subagent_tool_request";

#[expect(deprecated)]
fn create_tool_notification(
    content: &MessageContent,
    subagent_id: &str,
) -> Option<ServerNotification> {
    let MessageContent::ToolRequest(req) = content else {
        return None;
    };
    let tool_call = req.tool_call.as_ref().ok()?;
    if tool_call.name == FINAL_OUTPUT_TOOL_NAME {
        return None;
    }

    Some(ServerNotification::LoggingMessageNotification(
        Notification::new(
            LoggingMessageNotificationParam::new(
                LoggingLevel::Info,
                serde_json::json!({
                    "type": SUBAGENT_TOOL_REQUEST_TYPE,
                    "subagent_id": subagent_id,
                    "tool_call": {
                        "name": tool_call.name,
                        "arguments": tool_call.arguments
                    }
                }),
            )
            .with_logger(format!("subagent:{subagent_id}")),
        ),
    ))
}

async fn build_subagent_prompt(
    services: &StateMachineServices,
    max_turns: usize,
    session_id: &str,
) -> Result<String> {
    let mut tool_names: Vec<_> = services
        .list_tools(session_id, None)
        .await?
        .into_iter()
        .filter(super::reply_parts::is_tool_visible_to_model)
        .map(|t| t.name.to_string())
        .collect();
    tool_names.sort_unstable();
    render_template(
        "subagent_system.md",
        &SubagentPromptContext {
            max_turns,
            tool_count: tool_names.len(),
            available_tools: tool_names.join(", "),
        },
    )
    .map_err(|e| anyhow!("Failed to render subagent system prompt: {}", e))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures::StreamExt;
    use oi_kit_agent::final_output::FINAL_OUTPUT_TOOL_NAME;
    use oi_kit_agent::subagent::{SubagentOutcome, SubagentUpdate};
    use rmcp::model::{CallToolRequestParams, ServerNotification};
    use serde_json::json;
    use tokio::sync::{mpsc, oneshot};

    use super::{
        create_tool_notification, failure_reason, spawn_run, ForwardedUpdate,
        SUBAGENT_TOOL_REQUEST_TYPE,
    };
    use crate::conversation::message::{Message, MessageContent, MessageErrorKind};

    #[tokio::test]
    async fn dropping_a_started_run_aborts_its_task() {
        let (alive, aborted) = oneshot::channel::<()>();
        let (to_parent, from_subagent) = mpsc::unbounded_channel();
        let run = spawn_run(
            async move {
                let _alive = alive;
                let _to_parent = to_parent;
                std::future::pending::<SubagentOutcome>().await
            },
            from_subagent,
        );

        drop(run);

        let ended = tokio::time::timeout(Duration::from_secs(5), aborted).await;
        assert!(ended.expect("the task was not aborted").is_err());
    }

    #[tokio::test]
    async fn a_run_reports_what_it_forwarded_then_its_outcome() {
        let (to_parent, from_subagent) = mpsc::unbounded_channel();
        let tool_request = MessageContent::tool_request(
            "req1",
            Ok(CallToolRequestParams::new("developer__shell")),
        );
        let notification =
            create_tool_notification(&tool_request, "session_1").expect("expected notification");
        let run = spawn_run(
            async move {
                to_parent
                    .send(ForwardedUpdate::Notification(
                        "delegate-1".to_string(),
                        notification,
                    ))
                    .unwrap();
                to_parent
                    .send(ForwardedUpdate::Message(
                        Message::assistant().with_text("may I run cargo test?"),
                    ))
                    .unwrap();
                SubagentOutcome::Completed("done".to_string())
            },
            from_subagent,
        );

        let updates: Vec<_> = run.collect().await;

        assert!(matches!(
            updates.as_slice(),
            [
                SubagentUpdate::Notification(request_id, _),
                SubagentUpdate::ToParent(_),
                SubagentUpdate::Finished(SubagentOutcome::Completed(_))
            ] if request_id == "delegate-1"
        ));
    }

    #[tokio::test]
    async fn a_panicking_run_is_reported_as_failed() {
        let (to_parent, from_subagent) = mpsc::unbounded_channel::<ForwardedUpdate>();
        let run = spawn_run(
            async move {
                let _to_parent = to_parent;
                panic!("subagent crashed")
            },
            from_subagent,
        );

        let updates: Vec<_> = run.collect().await;

        assert!(matches!(
            updates.as_slice(),
            [SubagentUpdate::Finished(SubagentOutcome::Failed(_))]
        ));
    }

    #[test]
    #[expect(deprecated)]
    fn create_tool_notification_for_tool_request() {
        let tool_call = CallToolRequestParams::new("developer__shell")
            .with_arguments(json!({"command": "ls"}).as_object().unwrap().clone());
        let content = MessageContent::tool_request("req1", Ok(tool_call));
        let notification =
            create_tool_notification(&content, "session_1").expect("expected notification");

        let ServerNotification::LoggingMessageNotification(log_notif) = notification else {
            panic!("expected logging notification");
        };
        assert_eq!(
            log_notif.params.logger.as_deref(),
            Some("subagent:session_1")
        );
        assert_eq!(
            log_notif.params.data,
            json!({
                "type": SUBAGENT_TOOL_REQUEST_TYPE,
                "subagent_id": "session_1",
                "tool_call": {
                    "name": "developer__shell",
                    "arguments": { "command": "ls" }
                }
            })
        );
    }

    #[test]
    fn create_tool_notification_ignores_non_tool_request_and_final_output() {
        assert!(create_tool_notification(&MessageContent::text("hello"), "session_1").is_none());
        let final_output = MessageContent::tool_request(
            "req2",
            Ok(CallToolRequestParams::new(FINAL_OUTPUT_TOOL_NAME)),
        );
        assert!(create_tool_notification(&final_output, "session_1").is_none());
    }

    #[test]
    fn failure_reason_describes_how_the_subagent_stopped() {
        let cases = [
            (vec![], "stopped without final output".to_string()),
            (
                vec![Message::assistant().with_text("")],
                "stopped without final output".to_string(),
            ),
            (
                vec![Message::assistant().with_text("I gave up")],
                "I gave up".to_string(),
            ),
            (
                vec![Message::assistant()
                    .with_error(MessageErrorKind::ResourceExhausted, "turn budget exhausted")],
                "turn budget exhausted".to_string(),
            ),
        ];
        for (messages, expected) in cases {
            assert_eq!(failure_reason(&messages), expected);
        }
    }
}
