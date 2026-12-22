use super::*;
use crate::acp::response_builder::slash_command_to_available_command;

impl AcpConnection {
    pub(super) async fn on_list_slash_commands(
        &self,
        req: ListSlashCommandsRequest,
    ) -> Result<ListSlashCommandsResponse, agent_client_protocol::Error> {
        let Some(session_id) = req
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|session_id| !session_id.is_empty())
        else {
            return Ok(ListSlashCommandsResponse::default());
        };
        let session = self
            .services
            .session_manager
            .get_session(session_id, false)
            .await
            .map_err(|_| {
                agent_client_protocol::Error::resource_not_found(Some(session_id.to_string()))
                    .data(format!("Session not found: {session_id}"))
            })?;
        let commands = self
            .services
            .commands_for_session(&session, None)
            .await
            .internal_err_ctx("Failed to list session commands")?;

        Ok(ListSlashCommandsResponse {
            available_commands: commands
                .into_iter()
                .map(slash_command_to_available_command)
                .collect(),
        })
    }
}
