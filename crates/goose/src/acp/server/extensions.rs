use super::*;
use crate::agents::extension::Envs;
use crate::config::extensions::{get_extension_by_name_with_config, ExtensionEntry};
use agent_client_protocol::schema::v1::{HttpHeader, McpServer, McpServerHttp, McpServerStdio};
use std::collections::HashSet;

impl AcpConnection {
    pub(super) async fn on_add_session_extension(
        &self,
        req: AddSessionExtensionRequest,
    ) -> Result<EmptyResponse, agent_client_protocol::Error> {
        let session_id = &req.session_id;
        let config = resolve_session_extension(Config::global(), req.extension)?;
        self.open_session(&req.session_id).await?;
        self.services
            .enable_extension(session_id, config)
            .await
            .internal_err()?;
        Ok(EmptyResponse {})
    }

    pub(super) async fn on_remove_session_extension(
        &self,
        req: RemoveSessionExtensionRequest,
    ) -> Result<EmptyResponse, agent_client_protocol::Error> {
        let session_id = &req.session_id;
        self.open_session(&req.session_id).await?;
        let removed = self
            .services
            .extension_manager
            .disable(session_id, &req.extension_key)
            .await
            .internal_err()?;
        if !removed {
            return Err(agent_client_protocol::Error::invalid_params()
                .data(format!("Extension '{}' not found", req.extension_key)));
        }
        Ok(EmptyResponse {})
    }

    pub(super) async fn on_get_config_extensions(
        &self,
    ) -> Result<GetConfigExtensionsResponse, agent_client_protocol::Error> {
        let extensions = crate::config::extensions::get_all_extensions()
            .into_iter()
            .filter(|ext| {
                !crate::agents::platform_extensions::is_hidden_extension(&ext.config.name())
            })
            .collect::<Vec<_>>();
        let warnings = crate::config::extensions::get_warnings();
        let extensions = extensions
            .into_iter()
            .map(config_entry_to_goose_entry)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        Ok(GetConfigExtensionsResponse {
            extensions,
            warnings,
        })
    }

    #[cfg(feature = "mcp-connection-test")]
    pub(super) async fn on_test_config_extension(
        &self,
        req: TestConfigExtensionRequest,
    ) -> Result<TestConfigExtensionResponse, agent_client_protocol::Error> {
        use crate::agents::extension::TransportConfig;
        use crate::config::extensions::apply_saved_settings_for_edit;
        use crate::oauth::scope_set;
        use oi_kit_agent::mcp::ConnectionTestError;

        let mut config = goose_extension_to_config_without_secrets(req.extension)?;
        let ExtensionConfig::External(transport) = &mut config else {
            return Err(agent_client_protocol::Error::invalid_params()
                .data("Only MCP extensions can be tested"));
        };
        let saved_transport = req.config_key.as_deref().and_then(|key| {
            let updated_env_keys: Vec<_> = req.env_overrides.keys().map(String::as_str).collect();
            apply_saved_settings_for_edit(Config::global(), transport, key, &updated_env_keys)
        });
        let mut use_stored_grant = false;
        let (stored_env, env_keys) = match (transport, saved_transport.as_ref()) {
            (
                TransportConfig::StreamableHttp {
                    name,
                    uri,
                    socket,
                    headers,
                    env_keys,
                    envs,
                    client_id,
                    client_secret_key,
                    scopes,
                    ..
                },
                Some(TransportConfig::StreamableHttp {
                    name: saved_name,
                    uri: saved_uri,
                    socket: saved_socket,
                    headers: saved_headers,
                    env_keys: saved_keys,
                    client_id: saved_client_id,
                    client_secret_key: saved_client_secret_key,
                    scopes: saved_scopes,
                    ..
                }),
            ) if uri == saved_uri && socket == saved_socket => {
                use_stored_grant = name == saved_name
                    && socket.is_none()
                    && headers == saved_headers
                    && env_keys == saved_keys
                    && client_id == saved_client_id
                    && client_secret_key == saved_client_secret_key
                    && scope_set(scopes) == scope_set(saved_scopes)
                    && req.env_overrides.is_empty()
                    && !headers
                        .keys()
                        .any(|h| h.eq_ignore_ascii_case("authorization"));
                (envs, env_keys)
            }
            (
                TransportConfig::Stdio { envs, env_keys, .. }
                | TransportConfig::StreamableHttp { envs, env_keys, .. },
                _,
            ) => (envs, env_keys),
        };
        let mut values = stored_env.get_env();
        values.extend(req.env_overrides.into_iter().map(|(key, draft)| {
            // Saved secret references prefer inherited environment values.
            let value = if env_keys.contains(&key) {
                std::env::var(key.to_uppercase()).unwrap_or(draft)
            } else {
                draft
            };
            (key, value)
        }));
        *stored_env = Envs::new(values);
        let client = client_context(
            &self.services.goose_platform,
            self.client_mcp_host_info.get().cloned(),
        );
        Ok(
            match self
                .services
                .extension_manager
                .test_connection(&config, &client, use_stored_grant)
                .await
            {
                Ok(version) => TestConfigExtensionResponse::Connected {
                    protocol_version: version.to_string(),
                },
                Err(ConnectionTestError::SignInRequired) => {
                    TestConfigExtensionResponse::SignInRequired
                }
                Err(ConnectionTestError::Failed(message)) => {
                    TestConfigExtensionResponse::Failed { message }
                }
            },
        )
    }

    pub(super) async fn on_add_config_extension(
        &self,
        req: AddConfigExtensionRequest,
    ) -> Result<EmptyResponse, agent_client_protocol::Error> {
        let conversion = goose_extension_to_config(req.extension)?;

        Config::global()
            .set_secret_values(&conversion.secret_updates)
            .internal_err_ctx("Failed to save extension env secrets")?;

        let updated_env_keys: Vec<_> = req
            .updated_env_keys
            .iter()
            .map(String::as_str)
            .chain(
                conversion
                    .secret_updates
                    .iter()
                    .map(|(key, _)| key.as_str()),
            )
            .collect();
        crate::config::extensions::set_extension_preserving_transport_settings(
            Config::global(),
            ExtensionEntry {
                enabled: req.enabled,
                config: conversion.config,
            },
            req.config_key.as_deref(),
            &updated_env_keys,
        );
        Ok(EmptyResponse {})
    }

    pub(super) async fn on_remove_config_extension(
        &self,
        req: RemoveConfigExtensionRequest,
    ) -> Result<EmptyResponse, agent_client_protocol::Error> {
        crate::config::extensions::remove_extension(&req.config_key);
        Ok(EmptyResponse {})
    }

    pub(super) async fn on_set_config_extension_enabled(
        &self,
        req: SetConfigExtensionEnabledRequest,
    ) -> Result<EmptyResponse, agent_client_protocol::Error> {
        let updated =
            crate::config::extensions::set_extension_enabled(&req.config_key, req.enabled);
        if !updated {
            return Err(agent_client_protocol::Error::invalid_params()
                .data(format!("Extension '{}' not found", req.config_key)));
        }

        Ok(EmptyResponse {})
    }

    pub(super) async fn on_get_session_extensions(
        &self,
        req: GetSessionExtensionsRequest,
    ) -> Result<GetSessionExtensionsResponse, agent_client_protocol::Error> {
        let session_id = &req.session_id;
        let session = self
            .services
            .session_manager
            .get_session(session_id, false)
            .await
            .internal_err()?;

        let extensions = EnabledExtensionsState::extensions_or_default(
            Some(&session.extension_data),
            crate::config::Config::global(),
        );

        Ok(GetSessionExtensionsResponse {
            extensions: session_configs_to_entries(extensions)?,
        })
    }
}

fn session_configs_to_entries(
    configs: Vec<ExtensionConfig>,
) -> Result<Vec<SessionExtensionEntry>, agent_client_protocol::Error> {
    let mut extension_keys = HashSet::with_capacity(configs.len());
    let mut entries = Vec::with_capacity(configs.len());
    for config in configs {
        let extension_key = config.key();
        if !extension_keys.insert(extension_key.clone()) {
            return Err(agent_client_protocol::Error::internal_error()
                .data(format!("Duplicate session extension key '{extension_key}'")));
        }
        if let Some(extension) = config_to_goose_extension(&config)? {
            entries.push(SessionExtensionEntry {
                extension,
                extension_key,
            });
        }
    }
    Ok(entries)
}

fn config_to_goose_extension(
    config: &ExtensionConfig,
) -> Result<Option<GooseExtension>, agent_client_protocol::Error> {
    let extension = match config {
        ExtensionConfig::Builtin {
            name,
            description,
            display_name,
            timeout,
            bundled,
            available_tools,
        } => GooseExtension::Builtin {
            name: name.clone(),
            description: empty_string_to_none(description),
            display_name: display_name.clone(),
            timeout: *timeout,
            bundled: *bundled,
            available_tools: available_tools_to_wire(available_tools),
        },
        ExtensionConfig::Platform {
            name,
            description,
            display_name,
            bundled,
            available_tools,
        } => GooseExtension::Platform {
            name: name.clone(),
            description: empty_string_to_none(description),
            display_name: display_name.clone(),
            bundled: *bundled,
            available_tools: available_tools_to_wire(available_tools),
        },
        ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
            name,
            description,
            cmd,
            args,
            env_keys,
            timeout,
            bundled,
            available_tools,
            ..
        }) => GooseExtension::Mcp {
            server: Box::new(McpServer::Stdio(
                McpServerStdio::new(name, cmd).args(args.clone()),
            )),
            env_keys: env_keys.clone(),
            description: empty_string_to_none(description),
            timeout: *timeout,
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: *bundled,
            available_tools: available_tools_to_wire(available_tools),
        },
        ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            name,
            description,
            uri,
            env_keys,
            headers,
            timeout,
            socket,
            client_id,
            client_secret_key,
            scopes,
            bundled,
            available_tools,
            ..
        }) => {
            let headers = headers
                .iter()
                .map(|(key, value)| HttpHeader::new(key, value))
                .collect();
            GooseExtension::Mcp {
                server: Box::new(McpServer::Http(
                    McpServerHttp::new(name, uri).headers(headers),
                )),
                env_keys: env_keys.clone(),
                description: empty_string_to_none(description),
                timeout: *timeout,
                socket: socket.clone(),
                client_id: client_id.clone(),
                client_secret_key: client_secret_key.clone(),
                scopes: scopes.clone(),
                bundled: *bundled,
                available_tools: available_tools_to_wire(available_tools),
            }
        }
    };
    Ok(Some(extension))
}

struct ConfigExtensionConversion {
    config: ExtensionConfig,
    secret_updates: Vec<(String, serde_json::Value)>,
}

fn goose_extension_to_config(
    extension: GooseExtension,
) -> Result<ConfigExtensionConversion, agent_client_protocol::Error> {
    let mut secret_updates = Vec::new();
    let config = match extension {
        GooseExtension::Builtin {
            name,
            description,
            display_name,
            timeout,
            bundled,
            available_tools,
        } => ExtensionConfig::Builtin {
            name,
            description: description.unwrap_or_default(),
            display_name,
            timeout,
            bundled,
            available_tools: available_tools.unwrap_or_default(),
        },
        GooseExtension::Platform {
            name,
            description,
            display_name,
            bundled,
            available_tools,
        } => ExtensionConfig::Platform {
            name,
            description: description.unwrap_or_default(),
            display_name,
            bundled,
            available_tools: available_tools.unwrap_or_default(),
        },
        GooseExtension::Mcp {
            server,
            env_keys,
            description,
            timeout,
            socket,
            client_id,
            client_secret_key,
            scopes,
            bundled,
            available_tools,
        } => match *server {
            McpServer::Stdio(stdio) => {
                if socket.is_some() {
                    return Err(agent_client_protocol::Error::invalid_params()
                        .data("socket is only supported for streamable_http MCP extensions"));
                }
                if client_id.is_some() || client_secret_key.is_some() || !scopes.is_empty() {
                    return Err(agent_client_protocol::Error::invalid_params().data(
                        "OAuth client fields are only supported for streamable_http MCP extensions",
                    ));
                }
                let mut env_keys = env_keys;
                for env in stdio.env {
                    if !env_keys.contains(&env.name) {
                        env_keys.push(env.name.clone());
                    }
                    secret_updates.push((env.name, serde_json::Value::String(env.value)));
                }
                ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
                    name: stdio.name,
                    description: description.unwrap_or_default(),
                    cmd: stdio.command.to_string_lossy().to_string(),
                    args: stdio.args,
                    envs: Envs::default(),
                    env_keys,
                    timeout,
                    cwd: None,
                    bundled,
                    available_tools: available_tools.unwrap_or_default(),
                })
            }
            McpServer::Http(http) => ExtensionConfig::External(
                oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                    name: http.name,
                    description: description.unwrap_or_default(),
                    uri: http.url,
                    envs: Envs::default(),
                    env_keys,
                    headers: http
                        .headers
                        .into_iter()
                        .map(|header| (header.name, header.value))
                        .collect(),
                    timeout,
                    socket,
                    client_id,
                    client_secret_key,
                    scopes,
                    bundled,
                    available_tools: available_tools.unwrap_or_default(),
                },
            ),
            McpServer::Sse(_) => {
                return Err(agent_client_protocol::Error::invalid_params()
                    .data("SSE is unsupported, migrate to streamable_http"));
            }
            _ => {
                return Err(
                    agent_client_protocol::Error::invalid_params().data("unsupported MCP server")
                );
            }
        },
    };
    Ok(ConfigExtensionConversion {
        config,
        secret_updates,
    })
}

fn goose_extension_to_config_without_secrets(
    extension: GooseExtension,
) -> Result<ExtensionConfig, agent_client_protocol::Error> {
    let conversion = goose_extension_to_config(extension)?;
    if !conversion.secret_updates.is_empty() {
        return Err(agent_client_protocol::Error::invalid_params().data(
            "extension env values must be passed via envKeys referencing stored secrets, not inline env",
        ));
    }
    Ok(conversion.config)
}

fn resolve_session_extension(
    config: &Config,
    extension: GooseExtension,
) -> Result<ExtensionConfig, agent_client_protocol::Error> {
    let requested = goose_extension_to_config_without_secrets(extension)?;
    if requested.external().is_none() {
        return Ok(requested);
    }

    let Some(configured) = get_extension_by_name_with_config(config, &requested.name()) else {
        return Ok(requested);
    };
    let Some(wire_config) = config_to_goose_extension(&configured)? else {
        return Ok(requested);
    };
    // A same-name client request may specify a different command or endpoint.
    // Only a matching public config can recover the omitted server fields.
    if goose_extension_to_config_without_secrets(wire_config)? == requested {
        Ok(configured.without_literal_envs())
    } else {
        Ok(requested)
    }
}

pub(super) fn goose_extensions_to_configs(
    config: &Config,
    extensions: Vec<GooseExtension>,
) -> Result<Vec<ExtensionConfig>, agent_client_protocol::Error> {
    extensions
        .into_iter()
        .map(|extension| resolve_session_extension(config, extension))
        .collect()
}

fn config_entry_to_goose_entry(
    entry: ExtensionEntry,
) -> Result<Option<GooseExtensionEntry>, agent_client_protocol::Error> {
    let config_key = entry.config.key();
    let Some(extension) = config_to_goose_extension(&entry.config)? else {
        return Ok(None);
    };
    Ok(Some(GooseExtensionEntry {
        extension,
        enabled: entry.enabled,
        config_key: Some(config_key),
    }))
}

fn empty_string_to_none(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn available_tools_to_wire(available_tools: &[String]) -> Option<Vec<String>> {
    if available_tools.is_empty() {
        None
    } else {
        Some(available_tools.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::extension::Envs;
    use agent_client_protocol::schema::v1::{McpServer, McpServerSse};
    use std::collections::HashMap;

    fn builtin_config(name: &str) -> ExtensionConfig {
        ExtensionConfig::Builtin {
            name: name.to_string(),
            description: String::new(),
            display_name: None,
            timeout: None,
            bundled: None,
            available_tools: Vec::new(),
        }
    }

    #[test]
    fn session_entries_preserve_backend_distinct_unicode_keys() {
        let entries =
            session_configs_to_entries(vec![builtin_config("\u{130}"), builtin_config("i\u{307}")])
                .expect("backend-distinct keys should be listed");

        assert_eq!(entries[0].extension_key, "_");
        assert_eq!(entries[1].extension_key, "i_");
    }

    #[test]
    fn session_entries_reject_duplicate_authoritative_keys() {
        let result = session_configs_to_entries(vec![builtin_config("a.b"), builtin_config("a/b")]);

        assert!(result.is_err());
    }

    #[test]
    fn builtin_config_converts_to_goose_builtin_extension() {
        let config = ExtensionConfig::Builtin {
            name: "developer".to_string(),
            description: "Developer tools".to_string(),
            display_name: Some("Developer".to_string()),
            timeout: Some(30),
            bundled: Some(true),
            available_tools: vec!["shell".to_string()],
        };

        let extension = config_to_goose_extension(&config)
            .expect("conversion should succeed")
            .expect("builtin should be supported");

        let GooseExtension::Builtin {
            name,
            description,
            display_name,
            timeout,
            bundled,
            available_tools,
        } = extension
        else {
            panic!("expected builtin extension");
        };

        assert_eq!(name, "developer");
        assert_eq!(description.as_deref(), Some("Developer tools"));
        assert_eq!(display_name.as_deref(), Some("Developer"));
        assert_eq!(timeout, Some(30));
        assert_eq!(bundled, Some(true));
        assert_eq!(available_tools, Some(vec!["shell".to_string()]));
    }

    #[test]
    fn platform_config_converts_to_goose_platform_extension() {
        let config = ExtensionConfig::Platform {
            name: "todo".to_string(),
            description: "Todo tools".to_string(),
            display_name: Some("Todo".to_string()),
            bundled: Some(true),
            available_tools: vec!["write_todos".to_string()],
        };

        let extension = config_to_goose_extension(&config)
            .expect("conversion should succeed")
            .expect("platform should be supported");

        let GooseExtension::Platform {
            name,
            description,
            display_name,
            bundled,
            available_tools,
        } = extension
        else {
            panic!("expected platform extension");
        };

        assert_eq!(name, "todo");
        assert_eq!(description.as_deref(), Some("Todo tools"));
        assert_eq!(display_name.as_deref(), Some("Todo"));
        assert_eq!(bundled, Some(true));
        assert_eq!(available_tools, Some(vec!["write_todos".to_string()]));
    }

    #[test]
    fn stdio_config_converts_to_goose_mcp_extension_without_literal_envs() {
        let config = ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
            name: "test-stdio".to_string(),
            description: "Test stdio".to_string(),
            cmd: "test-command".to_string(),
            args: vec!["--flag".to_string(), "value".to_string()],
            envs: Envs::new(HashMap::from([(
                "SECRET_TOKEN".to_string(),
                "literal-secret".to_string(),
            )])),
            env_keys: vec!["SECRET_TOKEN".to_string()],
            timeout: Some(42),
            cwd: None,
            bundled: None,
            available_tools: vec!["run".to_string()],
        });

        let extension = config_to_goose_extension(&config)
            .expect("conversion should succeed")
            .expect("stdio should be supported");

        let GooseExtension::Mcp {
            server,
            env_keys,
            description,
            timeout,
            socket,
            client_id,
            client_secret_key,
            scopes,
            bundled,
            available_tools,
        } = extension
        else {
            panic!("expected mcp extension");
        };

        assert_eq!(env_keys, vec!["SECRET_TOKEN"]);
        assert_eq!(description.as_deref(), Some("Test stdio"));
        assert_eq!(timeout, Some(42));
        assert_eq!(socket, None);
        assert_eq!(client_id, None);
        assert_eq!(client_secret_key, None);
        assert!(scopes.is_empty());
        assert_eq!(bundled, None);
        assert_eq!(available_tools, Some(vec!["run".to_string()]));

        let McpServer::Stdio(stdio) = *server else {
            panic!("expected stdio server");
        };

        assert_eq!(stdio.name, "test-stdio");
        assert_eq!(stdio.command.to_string_lossy(), "test-command");
        assert_eq!(stdio.args, vec!["--flag", "value"]);
        assert!(stdio.env.is_empty(), "literal envs should not be exposed");
    }

    #[test]
    fn streamable_http_config_converts_to_goose_mcp_extension_without_literal_envs() {
        let config =
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
                name: "test-http".to_string(),
                description: "Test HTTP".to_string(),
                uri: "https://example.com/mcp".to_string(),
                envs: Envs::new(HashMap::from([(
                    "API_TOKEN".to_string(),
                    "literal-secret".to_string(),
                )])),
                env_keys: vec!["API_TOKEN".to_string()],
                headers: HashMap::from([(
                    "Authorization".to_string(),
                    "Bearer ${API_TOKEN}".to_string(),
                )]),
                timeout: Some(99),
                socket: Some("@egress.sock".to_string()),
                client_id: Some("registered-client".to_string()),
                client_secret_key: Some("OAUTH_CLIENT_SECRET".to_string()),
                scopes: vec!["scope.read".to_string()],
                bundled: None,
                available_tools: vec!["fetch".to_string()],
            });

        let extension = config_to_goose_extension(&config)
            .expect("conversion should succeed")
            .expect("streamable http should be supported");

        let GooseExtension::Mcp {
            server,
            env_keys,
            description,
            timeout,
            socket,
            client_id,
            client_secret_key,
            scopes,
            bundled,
            available_tools,
        } = extension
        else {
            panic!("expected mcp extension");
        };

        assert_eq!(env_keys, vec!["API_TOKEN"]);
        assert_eq!(description.as_deref(), Some("Test HTTP"));
        assert_eq!(timeout, Some(99));
        assert_eq!(socket.as_deref(), Some("@egress.sock"));
        assert_eq!(client_id.as_deref(), Some("registered-client"));
        assert_eq!(client_secret_key.as_deref(), Some("OAUTH_CLIENT_SECRET"));
        assert_eq!(scopes, vec!["scope.read"]);
        assert_eq!(bundled, None);
        assert_eq!(available_tools, Some(vec!["fetch".to_string()]));

        let McpServer::Http(http) = *server else {
            panic!("expected http server");
        };

        assert_eq!(http.name, "test-http");
        assert_eq!(http.url, "https://example.com/mcp");
        assert_eq!(http.headers.len(), 1);
        assert_eq!(http.headers[0].name, "Authorization");
        assert_eq!(http.headers[0].value, "Bearer ${API_TOKEN}");
    }

    #[test]
    fn goose_mcp_stdio_extension_converts_to_config_without_literal_envs() {
        let extension = GooseExtension::Mcp {
            server: Box::new(McpServer::Stdio(
                McpServerStdio::new("test-stdio", "test-command")
                    .args(vec!["--flag".to_string(), "value".to_string()]),
            )),
            env_keys: vec!["SECRET_TOKEN".to_string()],
            description: Some("Test stdio".to_string()),
            timeout: Some(42),
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: Some(true),
            available_tools: Some(vec!["run".to_string()]),
        };

        let conversion = goose_extension_to_config(extension).expect("conversion should succeed");
        assert!(conversion.secret_updates.is_empty());

        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
            name,
            description,
            cmd,
            args,
            envs,
            env_keys,
            timeout,
            bundled,
            available_tools,
            ..
        }) = conversion.config
        else {
            panic!("expected stdio config");
        };

        assert_eq!(name, "test-stdio");
        assert_eq!(description, "Test stdio");
        assert_eq!(cmd, "test-command");
        assert_eq!(args, vec!["--flag", "value"]);
        assert!(
            envs.get_env().is_empty(),
            "literal envs should not be persisted"
        );
        assert_eq!(env_keys, vec!["SECRET_TOKEN"]);
        assert_eq!(timeout, Some(42));
        assert_eq!(bundled, Some(true));
        assert_eq!(available_tools, vec!["run"]);
    }

    #[test]
    fn goose_mcp_stdio_extension_extracts_literal_envs_for_config_add() {
        let extension = GooseExtension::Mcp {
            server: Box::new(McpServer::Stdio(
                McpServerStdio::new("test-stdio", "test-command").env(vec![
                    agent_client_protocol::schema::v1::EnvVariable::new(
                        "SECRET_TOKEN",
                        "literal-secret",
                    ),
                    agent_client_protocol::schema::v1::EnvVariable::new(
                        "OTHER_TOKEN",
                        "other-secret",
                    ),
                ]),
            )),
            env_keys: vec!["SECRET_TOKEN".to_string()],
            description: Some("Test stdio".to_string()),
            timeout: Some(42),
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: Some(true),
            available_tools: None,
        };

        let conversion = goose_extension_to_config(extension).expect("conversion should succeed");

        assert_eq!(
            conversion.secret_updates,
            vec![
                (
                    "SECRET_TOKEN".to_string(),
                    serde_json::Value::String("literal-secret".to_string())
                ),
                (
                    "OTHER_TOKEN".to_string(),
                    serde_json::Value::String("other-secret".to_string())
                )
            ]
        );

        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
            envs,
            env_keys,
            ..
        }) = conversion.config
        else {
            panic!("expected stdio config");
        };

        assert!(
            envs.get_env().is_empty(),
            "literal envs should not be persisted"
        );
        assert_eq!(env_keys, vec!["SECRET_TOKEN", "OTHER_TOKEN"]);
    }

    #[test]
    fn goose_mcp_streamable_http_extension_converts_to_config_without_literal_envs() {
        let extension = GooseExtension::Mcp {
            server: Box::new(McpServer::Http(
                McpServerHttp::new("test-http", "https://example.com/mcp").headers(vec![
                    HttpHeader::new("Authorization", "Bearer ${API_TOKEN}"),
                ]),
            )),
            env_keys: vec!["API_TOKEN".to_string()],
            description: Some("Test HTTP".to_string()),
            timeout: Some(99),
            socket: Some("@egress.sock".to_string()),
            client_id: Some("registered-client".to_string()),
            client_secret_key: Some("OAUTH_CLIENT_SECRET".to_string()),
            scopes: vec!["scope.read".to_string()],
            bundled: Some(true),
            available_tools: Some(vec!["fetch".to_string()]),
        };

        let conversion = goose_extension_to_config(extension).expect("conversion should succeed");
        assert!(conversion.secret_updates.is_empty());

        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            name,
            description,
            uri,
            envs,
            env_keys,
            headers,
            timeout,
            socket,
            client_id,
            client_secret_key,
            scopes,
            bundled,
            available_tools,
        }) = conversion.config
        else {
            panic!("expected streamable http config");
        };

        assert_eq!(name, "test-http");
        assert_eq!(description, "Test HTTP");
        assert_eq!(uri, "https://example.com/mcp");
        assert!(
            envs.get_env().is_empty(),
            "literal envs should not be persisted"
        );
        assert_eq!(env_keys, vec!["API_TOKEN"]);
        assert_eq!(
            headers,
            HashMap::from([(
                "Authorization".to_string(),
                "Bearer ${API_TOKEN}".to_string()
            )])
        );
        assert_eq!(timeout, Some(99));
        assert_eq!(socket.as_deref(), Some("@egress.sock"));
        assert_eq!(client_id.as_deref(), Some("registered-client"));
        assert_eq!(client_secret_key.as_deref(), Some("OAUTH_CLIENT_SECRET"));
        assert_eq!(scopes, vec!["scope.read"]);
        assert_eq!(bundled, Some(true));
        assert_eq!(available_tools, vec!["fetch"]);
    }

    #[test]
    fn goose_builtin_extension_converts_to_config() {
        let builtin = GooseExtension::Builtin {
            name: "developer".to_string(),
            description: Some("Developer tools".to_string()),
            display_name: Some("Developer".to_string()),
            timeout: Some(30),
            bundled: Some(true),
            available_tools: Some(vec!["shell".to_string()]),
        };

        let conversion = goose_extension_to_config(builtin).expect("conversion should succeed");
        assert!(conversion.secret_updates.is_empty());

        let ExtensionConfig::Builtin {
            name,
            description,
            display_name,
            timeout,
            bundled,
            available_tools,
        } = conversion.config
        else {
            panic!("expected builtin config");
        };

        assert_eq!(name, "developer");
        assert_eq!(description, "Developer tools");
        assert_eq!(display_name.as_deref(), Some("Developer"));
        assert_eq!(timeout, Some(30));
        assert_eq!(bundled, Some(true));
        assert_eq!(available_tools, vec!["shell"]);
    }

    #[test]
    fn goose_platform_extension_converts_to_config() {
        let platform = GooseExtension::Platform {
            name: "todo".to_string(),
            description: Some("Todo tools".to_string()),
            display_name: Some("Todo".to_string()),
            bundled: Some(true),
            available_tools: Some(vec!["write_todos".to_string()]),
        };

        let conversion = goose_extension_to_config(platform).expect("conversion should succeed");
        assert!(conversion.secret_updates.is_empty());

        let ExtensionConfig::Platform {
            name,
            description,
            display_name,
            bundled,
            available_tools,
        } = conversion.config
        else {
            panic!("expected platform config");
        };

        assert_eq!(name, "todo");
        assert_eq!(description, "Todo tools");
        assert_eq!(display_name.as_deref(), Some("Todo"));
        assert_eq!(bundled, Some(true));
        assert_eq!(available_tools, vec!["write_todos"]);
    }

    #[test]
    fn goose_mcp_sse_extension_is_rejected_for_config_add() {
        let extension = GooseExtension::Mcp {
            server: Box::new(McpServer::Sse(McpServerSse::new(
                "legacy-sse",
                "https://example.com/sse",
            ))),
            env_keys: Vec::new(),
            description: None,
            timeout: None,
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: None,
            available_tools: None,
        };

        assert!(goose_extension_to_config(extension).is_err());
    }
}
