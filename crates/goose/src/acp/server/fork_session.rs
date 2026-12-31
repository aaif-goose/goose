use super::*;

impl AcpConnection {
    #[allow(dead_code)]
    pub(super) async fn handle_fork_session(
        &self,
        cx: &ConnectionTo<Client>,
        args: ForkSessionRequest,
    ) -> Result<ForkSessionResponse, agent_client_protocol::Error> {
        let conversation_before = conversation_before_from_meta(args.meta.as_ref())?;
        let source_session_id = &*args.session_id.0;

        let source = self
            .services
            .session_manager
            .get_session(source_session_id, false)
            .await
            .internal_err()?;

        // Resolve and validate the effective cwd before copying anything, so a
        // bad request cannot leave a stray "(copy)" session in the store.
        let cwd = effective_session_cwd(self.session_cwd.as_deref(), &args.cwd);
        validate_absolute_cwd(&cwd)?;

        let fork_name = if source.name.trim().is_empty() {
            "(copy)".to_string()
        } else {
            format!("{} (copy)", source.name)
        };

        let new_session = self
            .services
            .session_manager
            .copy_session(source_session_id, fork_name)
            .await
            .internal_err()?;
        let new_session_id = new_session.id.clone();

        match self
            .finish_fork_session_setup(
                cx,
                &new_session_id,
                conversation_before,
                cwd,
                args.mcp_servers,
            )
            .await
        {
            Ok(response) => Ok(response),
            Err(error) => {
                self.cleanup_failed_fork_session(&new_session_id).await;
                Err(error)
            }
        }
    }

    async fn finish_fork_session_setup(
        &self,
        cx: &ConnectionTo<Client>,
        new_session_id: &str,
        conversation_before: Option<i64>,
        cwd: PathBuf,
        mcp_servers: Vec<McpServer>,
    ) -> Result<ForkSessionResponse, agent_client_protocol::Error> {
        if let Some(conversation_before) = conversation_before {
            self.services
                .session_manager
                .truncate_conversation(new_session_id, conversation_before)
                .await
                .internal_err()?;
        }

        let new_session = self
            .services
            .session_manager
            .get_session(new_session_id, true)
            .await
            .internal_err()?;

        let goose_session = self
            .prepare_session_for_activation(new_session.clone(), cwd, mcp_servers, true)
            .await?;

        let extension_results = self.prepare_acp_session(cx, &goose_session).await?;
        self.register_acp_session(goose_session.id.clone()).await;
        if let Backend::Provider(provider) = self
            .services
            .backend(&goose_session.id)
            .await
            .internal_err_ctx("Failed to get provider while forking ACP session")?
        {
            resume_saved_provider_session(&provider, goose_session.conversation.as_ref()).await;
        }
        let effort_support = agent_thinking_effort_support(&self.services, &goose_session.id).await;

        let acp_session_id = SessionId::new(new_session_id.to_string());
        let mut meta = session_meta(&goose_session);
        if let Ok(v) = serde_json::to_value(&extension_results) {
            meta.insert("extensionResults".to_string(), v);
        }

        let (mode_state, config_options) =
            build_session_setup_config(&self.provider_inventory, &goose_session, &effort_support)
                .await?;

        let mut response = ForkSessionResponse::new(acp_session_id)
            .modes(mode_state)
            .meta(meta);

        if let Some(co) = config_options {
            response = response.config_options(co);
        }
        Ok(response)
    }

    async fn cleanup_failed_fork_session(&self, session_id: &str) {
        if let Err(error) = self
            .services
            .session_manager
            .delete_session(session_id)
            .await
        {
            tracing::warn!(
                session_id,
                %error,
                "Failed to delete session during fork-session cleanup"
            );
        }
        self.services.release_session(session_id).await;
    }
}

fn conversation_before_from_meta(
    meta: Option<&Meta>,
) -> Result<Option<i64>, agent_client_protocol::Error> {
    let Some(value) = meta.and_then(|meta| meta.get("conversationBefore")) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }

    value.as_i64().map(Some).ok_or_else(|| {
        agent_client_protocol::Error::invalid_params()
            .data("conversationBefore must be an integer timestamp")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta_with_conversation_before(value: serde_json::Value) -> Meta {
        let mut meta = Meta::new();
        meta.insert("conversationBefore".to_string(), value);
        meta
    }

    #[test]
    fn conversation_before_from_meta_returns_none_when_absent() {
        assert_eq!(conversation_before_from_meta(None).unwrap(), None);
        assert_eq!(
            conversation_before_from_meta(Some(&Meta::new())).unwrap(),
            None
        );
    }

    #[test]
    fn conversation_before_from_meta_treats_null_as_absent() {
        let meta = meta_with_conversation_before(serde_json::Value::Null);

        assert_eq!(conversation_before_from_meta(Some(&meta)).unwrap(), None);
    }

    #[test]
    fn conversation_before_from_meta_reads_integer_timestamp() {
        let meta = meta_with_conversation_before(serde_json::json!(1_718_000_000));

        assert_eq!(
            conversation_before_from_meta(Some(&meta)).unwrap(),
            Some(1_718_000_000)
        );
    }

    #[test]
    fn conversation_before_from_meta_rejects_non_integer_timestamp() {
        for value in [
            serde_json::json!("1718000000"),
            serde_json::json!(1718000000.5),
            serde_json::json!(true),
            serde_json::json!({ "created": 1718000000 }),
        ] {
            assert!(
                conversation_before_from_meta(Some(&meta_with_conversation_before(value))).is_err()
            );
        }
    }

    #[tokio::test]
    async fn failed_fork_cleans_up_copied_session() {
        use agent_client_protocol::schema::v1::{McpServer, McpServerSse};
        use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

        let root = tempfile::tempdir().unwrap();
        let services = StateMachineServices::with_config(acp_services_config(
            Arc::new(SessionManager::new(root.path().to_path_buf())),
            root.path().to_path_buf(),
            true,
            GoosePlatform::GooseCli,
        ));
        let live_voice = Arc::new(LiveVoiceService::from_config(services.runtime.runs.clone()));
        let provider_factory: AcpProviderFactory = Arc::new(|_provider_name| {
            Box::pin(async { Err(anyhow::anyhow!("unused provider factory")) })
        });
        let server = Arc::new(
            AcpConnection::new(AcpConnectionOptions {
                provider_factory,
                builtin_selection: AcpBuiltinSelection::default(),
                config_dir: root.path().to_path_buf(),
                services,
                additional_source_roots: Vec::new(),
                session_cwd: None,
                live_voice,
            })
            .await
            .unwrap(),
        );
        let source = server
            .services
            .session_manager
            .create_session(
                root.path().to_path_buf(),
                "Fork source".to_string(),
                SessionType::Acp,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        server
            .services
            .session_manager
            .update(&source.id)
            .provider_name("openai".to_string())
            .model_config(oi_kit_providers::model::ModelConfig::new("gpt-4o"))
            .apply()
            .await
            .unwrap();
        server
            .services
            .session_manager
            .add_message(&source.id, &Message::user().with_text("hello"))
            .await
            .unwrap();

        let (client_read, server_write) = tokio::io::duplex(64 * 1024);
        let (server_read, client_write) = tokio::io::duplex(64 * 1024);
        let client = tokio::spawn(async move {
            Client
                .builder()
                .connect_to(ByteStreams::new(
                    client_write.compat_write(),
                    client_read.compat(),
                ))
                .await
        });

        let server_clone = Arc::clone(&server);
        let source_id = source.id.clone();
        let cwd = root.path().to_path_buf();
        SacpAgent
            .builder()
            .name("fork-cleanup-test")
            .connect_with(
                ByteStreams::new(server_write.compat_write(), server_read.compat()),
                async move |cx: ConnectionTo<Client>| {
                    let req =
                        ForkSessionRequest::new(SessionId::new(source_id), cwd).mcp_servers(vec![
                            McpServer::Sse(McpServerSse::new(
                                "unsupported-sse",
                                "https://example.com/sse",
                            )),
                        ]);
                    let err = server_clone
                        .handle_fork_session(&cx, req)
                        .await
                        .expect_err("unsupported SSE MCP server should fail fork setup");
                    assert_eq!(err.code, agent_client_protocol::ErrorCode::InvalidParams);
                    Ok(())
                },
            )
            .await
            .unwrap();
        client.await.unwrap().unwrap();

        let remaining = server
            .services
            .session_manager
            .list_sessions_by_types(&[SessionType::Acp])
            .await
            .unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, source.id);
    }
}
