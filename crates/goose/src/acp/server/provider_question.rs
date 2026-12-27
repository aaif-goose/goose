use super::*;
use crate::providers::codex::CODEX_PROVIDER_NAME;
use crate::providers::is_acp_provider;
use oi_kit_providers::thinking::ThinkingEffort;

fn agent_provider_error(provider_id: &str) -> agent_client_protocol::Error {
    agent_client_protocol::Error::invalid_params().data(format!(
        "{provider_id} runs its own agent with tools, so it cannot answer a single question"
    ))
}

impl AcpConnection {
    pub(super) async fn on_ask_provider_question(
        &self,
        req: ProviderQuestionRequest,
    ) -> Result<ProviderQuestionResponse, agent_client_protocol::Error> {
        // `codex` starts the Codex CLI but does not report that it manages its own context.
        if is_acp_provider(&req.provider_id) || req.provider_id == CODEX_PROVIDER_NAME {
            return Err(agent_provider_error(&req.provider_id));
        }
        let (provider_id, model_config) = crate::model_config::resolve_provider_and_model_config(
            self.config()?,
            Some(req.provider_id),
            req.model_id,
            None,
        )
        .await
        .invalid_params_err()?;
        let provider = match self
            .create_backend(&provider_id)
            .await
            .internal_err_ctx("Failed to initialize provider")?
        {
            crate::agents::provider_manager::Backend::Provider(provider) => provider,
            crate::agents::provider_manager::Backend::Agent(_) => {
                return Err(agent_provider_error(&provider_id))
            }
        };
        if provider.manages_own_context() {
            return Err(agent_provider_error(&provider_id));
        }

        let model_config = model_config
            .with_thinking_effort(ThinkingEffort::Medium)
            .with_prompt_cache_disabled();
        let (message, _) = crate::session_context::with_session_id(
            Some(uuid::Uuid::new_v4().to_string()),
            provider.complete(
                &model_config,
                &req.instructions,
                &[Message::user().with_text(req.text)],
                &[],
            ),
        )
        .await
        .internal_err()?;

        let answer: String = message
            .content
            .iter()
            .filter_map(MessageContent::as_text)
            .collect();
        if answer.trim().is_empty() {
            return Err(
                agent_client_protocol::Error::internal_error().data("The answer has no text")
            );
        }
        Ok(ProviderQuestionResponse {
            answer,
            model_id: model_config.model_name,
        })
    }
}
