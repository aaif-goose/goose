use super::*;
use std::path::PathBuf;

impl AcpConnection {
    pub(super) async fn on_list_slash_commands(
        &self,
        req: ListSlashCommandsRequest,
    ) -> Result<ListSlashCommandsResponse, agent_client_protocol::Error> {
        let session = match req
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|session_id| !session_id.is_empty())
        {
            Some(session_id) => Some(
                self.services
                    .session_manager
                    .get_session(session_id, false)
                    .await
                    .map_err(|_| {
                        agent_client_protocol::Error::resource_not_found(Some(
                            session_id.to_string(),
                        ))
                        .data(format!("Session not found: {}", session_id))
                    })?,
            ),
            None => None,
        };
        let cwd = req
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or(session.as_ref().map(|session| session.working_dir.clone()));
        // Asking for the list does not start an agent that is not running.
        let agent_commands = match &session {
            Some(session) if self.services.runs_on_agent(session).await => Some(
                self.services
                    .providers
                    .pinned(session)
                    .await
                    .as_ref()
                    .and_then(Backend::agent)
                    .map(|agent| agent.agent.snapshot().commands)
                    .unwrap_or_default(),
            ),
            _ => None,
        };

        Ok(ListSlashCommandsResponse {
            available_commands: crate::acp::response_builder::available_commands(
                cwd.as_deref(),
                agent_commands,
            ),
        })
    }
}
