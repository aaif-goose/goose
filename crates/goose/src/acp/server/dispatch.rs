use super::*;

impl HandleDispatchFrom<Client> for AcpConnectionHandler {
    fn describe_chain(&self) -> impl std::fmt::Debug {
        "goose-acp"
    }

    fn handle_dispatch_from(
        &mut self,
        message: Dispatch,
        cx: ConnectionTo<Client>,
    ) -> impl std::future::Future<Output = Result<Handled<Dispatch>, agent_client_protocol::Error>> + Send
    {
        let connection = self.connection.clone();

        // The MatchDispatchFrom chain produces an ~85KB async state machine.
        // Box::pin moves it to the heap so it doesn't overflow the tokio worker stack.
        Box::pin(async move {
            // Capture the connection handle so handlers can lazily activate
            // sessions that exist on disk but were never activated via
            // new_session/load_session on this connection. Set-once per
            // connection; the result is ignored on later requests.
            let _ = connection.client_cx.set(cx.clone());
            connection.start_thinking_effort_update_forwarder(&cx).await;

            // InitializeRequest runs inline: it sets connection-scoped state
            // that later handlers read with defaults, so a pipelined
            // NewSessionRequest must not race ahead of it.
            MatchDispatchFrom::new(message, &cx)
                .if_request(
                    |req: InitializeRequest, responder: Responder<InitializeResponse>| async {
                        responder.respond_with_result(connection.on_initialize(req).await)
                    },
                )
                .await
                .if_request(
                    |_req: AuthenticateRequest, responder: Responder<AuthenticateResponse>| async {
                        responder.respond(AuthenticateResponse::new())
                    },
                )
                .await
                .if_request(
                    |req: NewSessionRequest, responder: Responder<NewSessionResponse>| async {
                        let connection = connection.clone();
                        let cx_clone = cx.clone();
                        cx.spawn(async move {
                            match connection.on_new_session(&cx_clone, req).await {
                                Ok(response) => {
                                    let session_id = response.session_id.0.to_string();
                                    responder.respond(response)?;
                                    let session_setup =
                                        connection.prepare_session_setup_by_id(&session_id).await;
                                    if let Err(error) = session_setup.and_then(|(session, totals, context_limit)| {
                                        send_session_setup_notifications(
                                            &cx_clone,
                                            &session,
                                            &totals,
                                            context_limit,
                                            connection.supports_goose_custom_notifications(),
                                        )
                                    }) {
                                        tracing::warn!(
                                            session_id = %session_id,
                                            error = ?error,
                                            "Failed to send ACP session setup notifications"
                                        );
                                    }
                                }
                                Err(error) => {
                                    responder.respond_with_error(error)?;
                                }
                            }
                            Ok(())
                        })?;
                        Ok(())
                    },
                )
                .await
                .if_request(
                    |req: LoadSessionRequest, responder: Responder<LoadSessionResponse>| async {
                        let connection = connection.clone();
                        let cx_clone = cx.clone();
                        cx.spawn(async move {
                            let session_id = req.session_id.0.to_string();
                            let config = connection.lock_config(&session_id).await;
                            match connection.on_load_session(&cx_clone, req).await {
                                Ok(response) => {
                                    responder.respond(response)?;
                                    drop(config);
                                    let session_setup =
                                        connection.prepare_session_setup_by_id(&session_id).await;
                                    if let Err(error) = session_setup.and_then(
                                        |(session, totals, context_limit)| {
                                            send_session_setup_notifications(
                                                &cx_clone,
                                                &session,
                                                &totals,
                                                context_limit,
                                                connection.supports_goose_custom_notifications(),
                                            )
                                        },
                                    ) {
                                        tracing::warn!(
                                            session_id = %session_id,
                                            error = ?error,
                                            "Failed to send ACP session setup notifications"
                                        );
                                    }
                                }
                                Err(e) => {
                                    tracing::error!(
                                        session_id = %session_id,
                                        error = ?e,
                                        "ACP load_session failed"
                                    );
                                    responder.respond_with_error(e)?;
                                }
                            }
                            Ok(())
                        })?;
                        Ok(())
                    },
                )
                .await
                .if_request(
                    |req: PromptRequest, responder: Responder<PromptResponse>| async {
                        let connection = connection.clone();
                        let cx_clone = cx.clone();
                        cx.spawn(async move {
                            match connection.on_prompt(&cx_clone, req).await {
                                Ok(response) => {
                                    responder.respond(response)?;
                                }
                                Err(e) => {
                                    responder.respond_with_error(e)?;
                                }
                            }
                            Ok(())
                        })?;
                        Ok(())
                    },
                )
                .await
                .if_notification(|notif: CancelNotification| async {
                    let connection = connection.clone();
                    connection.on_cancel(notif).await?;
                    Ok(())
                })
                .await
                // set_config_option (SACP 11) and set_mode; custom _goose/* in otherwise.
                .if_request({
                    let connection = connection.clone();
                    let cx = cx.clone();
                    |req: SetSessionConfigOptionRequest, responder: Responder<SetSessionConfigOptionResponse>| async move {
                        let cx_spawn = cx.clone();
                        cx.spawn(async move {
                            let cx = cx_spawn;
                            let value_id = match req.value.as_value_id() {
                                Some(value_id) => value_id.clone(),
                                None => {
                                    responder.respond_with_error(
                                        agent_client_protocol::Error::invalid_params().data("Expected a value ID")
                                    )?;
                                    return Ok(());
                                }
                            };
                            let session_id = req.session_id.clone();
                            let config_id = req.config_id.0.to_string();
                            let config = connection.lock_config(&session_id.0).await;
                            match config_id.as_ref() {
                                "provider" => {
                                    Config::global().invalidate_secrets_cache();
                                    match connection.update_provider(&session_id.0, Some(&value_id.0), None).await {
                                        Ok(_) => {}
                                        Err(e) => { responder.respond_with_error(e)?; return Ok(()); }
                                    }
                                }
                                "mode" => {
                                    match connection.on_set_mode(&session_id.0, &value_id.0).await {
                                        Ok(_) => {}
                                        Err(e) => { responder.respond_with_error(e)?; return Ok(()); }
                                    }
                                }
                                "model" => {
                                    match connection.update_provider(&session_id.0, None, Some(&value_id.0)).await {
                                        Ok(_) => {}
                                        Err(e) => { responder.respond_with_error(e)?; return Ok(()); }
                                    }
                                }
                                "thinking_effort" => {
                                    match connection.on_set_thinking_effort(&session_id.0, &value_id.0).await {
                                        Ok(_) => {}
                                        Err(e) => { responder.respond_with_error(e)?; return Ok(()); }
                                    }
                                }
                                other => {
                                    responder.respond_with_error(
                                        agent_client_protocol::Error::invalid_params().data(format!("Unsupported config option: {}", other))
                                    )?;
                                    return Ok(());
                                }
                            }
                            // Respond immediately using the current provider inventory snapshot.
                            let (notification, config_options) = match connection.build_config_update(&session_id).await {
                                Ok(update) => update,
                                Err(e) => {
                                    warn!(
                                        session_id = %session_id.0,
                                        config_id = %config_id,
                                        error = ?e,
                                        "failed to build config update after config change"
                                    );
                                    responder.respond_with_error(e)?;
                                    return Ok(());
                                }
                            };
                            cx.send_notification(notification)?;
                            responder.respond(SetSessionConfigOptionResponse::new(config_options))?;
                            drop(config);

                            if config_id == "provider" {
                                if let Ok(plan) = connection.provider_inventory.plan_refresh_jobs(&[value_id.0.to_string()]).await {
                                    let jobs = connection.spawn_provider_inventory_refresh_jobs(&plan);
                                    if !jobs.is_empty() {
                                        futures::future::join_all(jobs).await;
                                        let _config = connection.lock_config(&session_id.0).await;
                                        if let Ok((update, _)) = connection.build_config_update(&session_id).await {
                                            let _ = cx.send_notification(update);
                                        }
                                    }
                                }
                            }

                            Ok(())
                        })?;
                        Ok(())
                    }
                })
                .await
                .if_request({
                    let connection = connection.clone();
                    let cx = cx.clone();
                    |req: SetSessionModeRequest, responder: Responder<SetSessionModeResponse>| async move {
                        let cx_spawn = cx.clone();
                        cx.spawn(async move {
                            let cx = cx_spawn;
                            let session_id = req.session_id.clone();
                            let mode_id = req.mode_id.clone();
                            let _config = connection.lock_config(&session_id.0).await;
                            match connection.on_set_mode(&session_id.0, &mode_id.0).await {
                                Ok(resp) => {
                                    // Notify before responding so clients see the mode update before block_task unblocks.
                                    cx.send_notification(SessionNotification::new(
                                        session_id,
                                        SessionUpdate::CurrentModeUpdate(
                                            CurrentModeUpdate::new(mode_id),
                                        ),
                                    ))?;
                                    responder.respond(resp)?;
                                }
                                Err(e) => {
                                    responder.respond_with_error(e)?;
                                }
                            }
                            Ok(())
                        })?;
                        Ok(())
                    }
                })
                .await
                .if_request({
                    let connection = connection.clone();
                    let cx = cx.clone();
                    |req: ListSessionsRequest, responder: Responder<ListSessionsResponse>| async move {
                        cx.spawn(async move {
                            match connection.on_list_sessions(req).await {
                                Ok(response) => responder.respond(response)?,
                                Err(e) => responder.respond_with_error(e)?,
                            }
                            Ok(())
                        })?;
                        Ok(())
                    }
                })
                .await
                .if_request({
                    let connection = connection.clone();
                    let cx = cx.clone();
                    |req: DeleteSessionRequest, responder: Responder<DeleteSessionResponse>| async move {
                        cx.spawn(async move {
                            match connection.on_delete_session(req).await {
                                Ok(response) => responder.respond(response)?,
                                Err(e) => responder.respond_with_error(e)?,
                            }
                            Ok(())
                        })?;
                        Ok(())
                    }
                })
                .await
                .if_request({
                    let connection = connection.clone();
                    let cx = cx.clone();
                    |req: CloseSessionRequest, responder: Responder<CloseSessionResponse>| async move {
                        cx.spawn(async move {
                            let _config = connection.lock_config(&req.session_id.0).await;
                            match connection.on_close_session(&req.session_id.0).await {
                                Ok(response) => responder.respond(response)?,
                                Err(e) => responder.respond_with_error(e)?,
                            }
                            Ok(())
                        })?;
                        Ok(())
                    }
                })
                .await
                .if_request({
                    let connection = connection.clone();
                    let cx = cx.clone();
                    |req: ForkSessionRequest, responder: Responder<ForkSessionResponse>| async move {
                        let cx_spawn = cx.clone();
                        cx.spawn(async move {
                            match connection.on_fork_session(&cx_spawn, req).await {
                                Ok(response) => {
                                    let session_id = response.session_id.0.to_string();
                                    responder.respond(response)?;
                                    let session_setup =
                                        connection.prepare_session_setup_by_id(&session_id).await;
                                    if let Err(error) = session_setup.and_then(|(session, totals, context_limit)| {
                                        send_session_setup_notifications(
                                            &cx_spawn,
                                            &session,
                                            &totals,
                                            context_limit,
                                            connection.supports_goose_custom_notifications(),
                                        )
                                    }) {
                                        tracing::warn!(
                                            session_id = %session_id,
                                            error = ?error,
                                            "Failed to send ACP forked session setup notifications"
                                        );
                                    }
                                }
                                Err(error) => {
                                    responder.respond_with_error(error)?;
                                }
                            }
                            Ok(())
                        })?;
                        Ok(())
                    }
                })
                .await
                .otherwise({
                    let connection = connection.clone();
                    let cx = cx.clone();
                    |message: Dispatch| async move {
                        match message {
                            Dispatch::Request(req, responder) => {
                                let request_cx = cx.clone();
                                cx.spawn(async move {
                                    match connection
                                        .dispatch_custom_request(
                                            &request_cx,
                                            &req.method,
                                            req.params,
                                        )
                                        .await
                                    {
                                        Ok(json) => responder.respond(json)?,
                                        Err(e) => responder.respond_with_error(e)?,
                                    }
                                    Ok(())
                                })?;
                                Ok(())
                            }
                            Dispatch::Response(result, router) => {
                                debug!(method = %router.method(), id = %router.id(), ok = result.is_ok(), "routing response");
                                router.route_with_result(result)?;
                                Ok(())
                            }
                            Dispatch::Notification(notif) => {
                                debug!(method = %notif.method, "unhandled notification");
                                Ok(())
                            }
                        }
                    }
                })
                .await
                .map(|()| Handled::Yes)
        })
    }
}
