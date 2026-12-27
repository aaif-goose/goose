//! Runs session diagnostics and feeds repair context back into the turn.

use std::sync::Arc;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use rmcp::model::Role;

use crate::acp::AgentSession;
use crate::agents::state_machine::{
    applied, messages_since_kickoff, yielded_with, Command, ConversationEffect, Emitter,
    GooseEffect, Operation, OperationResult,
};
use crate::conversation::message::Message;
use crate::conversation::Conversation;
use crate::session::{Session, SessionManager};

pub struct DoctorOperation {
    session_manager: Arc<SessionManager>,
    agent: Option<Arc<AgentSession>>,
}

fn agent_report(agent: &AgentSession) -> String {
    let snapshot = agent.agent.snapshot();
    let mut lines = vec![
        format!("**Agent `{}` is connected**\n", agent.name),
        format!(
            "- Command: `{}`",
            std::iter::once(agent.config.command.to_string_lossy().into_owned())
                .chain(agent.config.args.iter().cloned())
                .collect::<Vec<_>>()
                .join(" ")
        ),
        format!(
            "- Agent session: `{}`",
            snapshot.session_id.unwrap_or_default()
        ),
        format!("- goose mode: {}", agent.goose_mode()),
    ];
    let mut options = snapshot.config_options;
    if let Some(modes) = snapshot.modes {
        lines.push(format!(
            "- Agent mode: {} (offers {})",
            modes.current,
            ids(&modes.available)
        ));
        options.retain(|option| option.category.as_deref() != Some("mode"));
    }
    lines.extend(options.iter().map(|option| {
        format!(
            "- {}: {} (offers {})",
            option.name,
            option.current,
            ids(&option.values)
        )
    }));
    if snapshot.context_size > 0 {
        lines.push(format!(
            "- Context: {} / {} tokens",
            snapshot.context_used, snapshot.context_size
        ));
    }
    lines.join("\n")
}

fn ids(choices: &[(String, String)]) -> String {
    let ids: Vec<&str> = choices.iter().map(|(id, _)| id.as_str()).collect();
    ids.join(", ")
}

impl DoctorOperation {
    pub fn new(session_manager: Arc<SessionManager>, agent: Option<Arc<AgentSession>>) -> Self {
        Self {
            session_manager,
            agent,
        }
    }

    async fn doctor(
        &self,
        session: &Session,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<GooseEffect>> {
        let command_message = messages_since_kickoff(conversation)?
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("doctor command conversation has no kickoff message"))?;
        let message_id = command_message
            .id
            .clone()
            .ok_or_else(|| anyhow!("Persisted slash command message has no id"))?;
        let result = match &self.agent {
            Some(agent) => Message::assistant().with_text(agent_report(agent)),
            None => match crate::doctor::run(&self.session_manager, session).await {
                Ok(message) => message,
                Err(error) => Message::assistant().with_text(error.to_string()),
            },
        };

        if result.role == Role::Assistant {
            let command_message = command_message.with_visibility(true, false);
            let result = result.with_visibility(true, false);
            emit.message(command_message);
            let result = emit.message(result);
            return yielded_with([
                ConversationEffect::SetMessageVisibility {
                    message_id,
                    user_visible: true,
                    agent_visible: false,
                }
                .into(),
                result.into(),
            ]);
        }

        applied([
            ConversationEffect::SetMessageVisibility {
                message_id,
                user_visible: true,
                agent_visible: false,
            }
            .into(),
            result.with_visibility(false, true).into(),
        ])
    }
}

#[async_trait]
impl Operation<Session, GooseEffect> for DoctorOperation {
    fn name(&self) -> &'static str {
        "doctor"
    }

    async fn commands(&self, _session: &Session) -> Result<Vec<Command<'_, Session, GooseEffect>>> {
        Ok(vec![Command::new(
            "doctor",
            "Check that your PatBeam setup is working",
            move |call| Box::pin(self.doctor(call.session, call.conversation, call.emit)),
        )])
    }
}
