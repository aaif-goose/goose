use super::{streamable_http, ClientContext, ExtensionManager, ExtensionSpec};
use crate::extension::{ExtensionConfig, ExtensionError};
use base64::prelude::{Engine as _, BASE64_STANDARD};
use rmcp::model::ProtocolVersion;
use rmcp::service::ClientInitializeError;
use rmcp::transport::streamable_http_client::StreamableHttpError;
use std::borrow::Cow;
use std::future::Future;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum ConnectionTestError {
    #[error("Sign-in required")]
    SignInRequired,
    #[error("{0}")]
    Failed(String),
}

impl<C: ExtensionSpec> ExtensionManager<C> {
    /// Negotiate once outside any session. The transport belongs to this test.
    pub async fn test_connection(
        self: &Arc<Self>,
        config: &C,
        client: &ClientContext,
        use_stored_grant: bool,
    ) -> Result<ProtocolVersion, ConnectionTestError> {
        let manager = Arc::clone(self);
        let config = config.clone();
        let client = client.clone();
        tokio::task::spawn_blocking(move || {
            run_probe(manager.probe(&config, &client, use_stored_grant))
        })
        .await
        .map_err(|_| ConnectionTestError::Failed("The connection test was interrupted.".into()))?
    }

    async fn probe(
        &self,
        config: &C,
        client: &ClientContext,
        use_stored_grant: bool,
    ) -> Result<ProtocolVersion, ConnectionTestError> {
        let Some(transport) = config.transport() else {
            return Err(ConnectionTestError::Failed(
                "Only MCP transports can be tested.".into(),
            ));
        };
        let timeout = match transport {
            ExtensionConfig::Stdio { timeout, .. }
            | ExtensionConfig::StreamableHttp { timeout, .. } => self.timeout(*timeout),
        };
        let handshake = async {
            let mut resolved = self.resolve_transport(config).await.map_err(|_| {
                ConnectionTestError::Failed(
                    "Could not resolve the MCP configuration. Check its environment variable references.".into()
                )
            })?;
            if let Some(ExtensionConfig::StreamableHttp {
                uri,
                name,
                headers,
                envs,
                client_id,
                client_secret_key,
                scopes,
                ..
            }) = &mut resolved
            {
                if use_stored_grant {
                    let token = self.host.auth().and_then(|auth| {
                        let static_client = streamable_http::resolve_static_oauth_client(
                            client_id.as_deref(),
                            client_secret_key.as_deref(),
                            scopes,
                            &envs.get_env(),
                        )
                        .ok()?;
                        auth.stored_access_token(name, uri, static_client.as_ref())
                    });
                    if let Some(token) = token {
                        headers.insert("Authorization".into(), format!("Bearer {token}"));
                    }
                }
            }
            let sensitive = resolved.as_ref().map(sensitive_values).unwrap_or_default();
            self.start_resolved(config, resolved, None, None, client)
                .await
                .map_err(|error| connection_error(error, &sensitive))
        };
        let extension = tokio::time::timeout(timeout, handshake)
            .await
            .map_err(|_| {
                ConnectionTestError::Failed(format!(
                    "MCP initialization timed out after {} seconds.",
                    timeout.as_secs()
                ))
            })??;
        // Stateful HTTP servers need a DELETE before the test runtime exits.
        let _ = tokio::time::timeout(Duration::from_secs(2), extension.client.shutdown()).await;
        extension
            .server_info
            .map(|info| info.protocol_version)
            .ok_or_else(|| {
                ConnectionTestError::Failed(
                    "The MCP server did not report a protocol version.".into(),
                )
            })
    }
}

fn run_probe(
    probe: impl Future<Output = Result<ProtocolVersion, ConnectionTestError>>,
) -> Result<ProtocolVersion, ConnectionTestError> {
    // rmcp spawns HTTP workers which can outlive a timed-out bootstrap and
    // log raw transport errors. Scope their tasks and tracing to this probe.
    tracing::dispatcher::with_default(&tracing::Dispatch::none(), || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| {
                ConnectionTestError::Failed("Could not start the connection test.".into())
            })?;
        let result = runtime.block_on(probe);
        // A timed-out system DNS lookup can still be running on the blocking pool.
        runtime.shutdown_background();
        result
    })
}

// Redact values from the resolved configuration, including keyring references
// and credentials embedded in arguments, headers or the endpoint.
fn sensitive_values(transport: &ExtensionConfig) -> Vec<String> {
    let mut values = Vec::new();
    let envs = match transport {
        ExtensionConfig::Stdio { args, envs, .. } => {
            for arg in args {
                collect_value(&mut values, arg.clone());
                if let Some((_, value)) = arg.split_once('=') {
                    collect_value(&mut values, value.to_owned());
                }
            }
            // A stdio child also inherits Goose's process environment.
            static CREDENTIAL_ENV: LazyLock<regex::Regex> = LazyLock::new(|| {
                regex::Regex::new(
                    r"(?i)token|secret|password|passphrase|passwd|credential|api[_-]?key|authorization|cookie|[_-](?:pass|pwd)$",
                )
                .unwrap()
            });
            for (name, value) in std::env::vars_os() {
                if let Ok(value) = value.into_string() {
                    if value.len() >= 4 || CREDENTIAL_ENV.is_match(&name.to_string_lossy()) {
                        collect_value(&mut values, value);
                    }
                }
            }
            envs
        }
        ExtensionConfig::StreamableHttp {
            uri, envs, headers, ..
        } => {
            values.push(uri.clone());
            if let Ok(url) = url::Url::parse(uri) {
                collect_url_values(&mut values, &url);
            }
            for (name, value) in headers {
                collect_header_value(&mut values, name, value);
            }
            envs
        }
    };
    for value in envs.get_env().into_values() {
        collect_value(&mut values, value);
    }
    let mut values: Vec<_> = values
        .into_iter()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && value.len() <= 4096)
        .collect();
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    values.dedup();
    values
}

fn collect_value(values: &mut Vec<String>, value: String) {
    if value.contains("://") {
        if let Ok(url) = url::Url::parse(&value) {
            collect_url_values(values, &url);
        }
    }
    let trimmed = value.trim_start();
    if let Some((name, header_value)) = trimmed.split_once(':') {
        let name = name.trim_end();
        if ["authorization", "proxy-authorization", "cookie"]
            .iter()
            .any(|header| name.eq_ignore_ascii_case(header))
        {
            collect_header_value(values, name, header_value);
        }
    }
    if let Some((scheme, credential)) = trimmed.split_once(' ') {
        if scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("basic") {
            collect_credential(values, scheme, credential);
        }
    }
    values.push(value);
}

fn collect_url_values(values: &mut Vec<String>, url: &url::Url) {
    for credential in std::iter::once(url.username()).chain(url.password()) {
        values.push(credential.to_owned());
        if let Ok(Cow::Owned(decoded)) = urlencoding::decode(credential) {
            values.push(decoded);
        }
    }
    values.extend(url.query_pairs().map(|(_, value)| value.into_owned()));
    // Diagnostics can echo query values before form decoding.
    if let Some(query) = url.query() {
        values.extend(query.split('&').filter_map(|pair| {
            let (_, value) = pair.split_once('=')?;
            value.contains(['%', '+']).then(|| value.to_owned())
        }));
    }
}

fn collect_header_value(values: &mut Vec<String>, name: &str, value: &str) {
    values.push(value.to_owned());
    if name.eq_ignore_ascii_case("cookie") {
        values.extend(value.split(';').filter_map(|pair| {
            let (_, cookie) = pair.split_once('=')?;
            Some(cookie.trim().trim_matches('"').to_owned())
        }));
        return;
    }
    if let Some((scheme, credential)) = value.trim_start().split_once(' ') {
        collect_credential(values, scheme, credential);
    }
}

fn collect_credential(values: &mut Vec<String>, scheme: &str, credential: &str) {
    let credential = credential.trim();
    values.push(credential.to_owned());
    if let Ok(url) = url::Url::parse(credential) {
        collect_url_values(values, &url);
    }
    if !scheme.eq_ignore_ascii_case("basic") {
        return;
    }
    let Ok(decoded) = BASE64_STANDARD.decode(credential) else {
        return;
    };
    let decoded = String::from_utf8_lossy(&decoded);
    if let Some((username, password)) = decoded.split_once(':') {
        values.extend([username.to_owned(), password.to_owned()]);
    }
}

fn with_detail(summary: String, detail: &str, sensitive: &[String]) -> String {
    static CREDENTIAL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?im)(\b(?:bearer|basic)\s+|[\w-]*(?:token|secret|password|api[_-]?key|authorization|cookie)[\w-]*["']?\s*[:=]\s*)[^\r\n]+"#).unwrap()
    });
    let detail = detail.trim();
    // Never truncate an unredacted value in the middle of a secret.
    if detail.is_empty() || detail.len() > 4096 || detail.contains("PRIVATE KEY-----") {
        return summary;
    }
    let mut detail = CREDENTIAL.replace_all(detail, "${1}\0").into_owned();
    for secret in sensitive {
        // A sentinel keeps subsequent short values from matching the replacement text.
        detail = detail.replace(secret, "\0");
    }
    detail.retain(|c| matches!(c, '\n' | '\0') || !c.is_control());
    let detail = detail.replace('\0', "[REDACTED]");
    format!("{summary}\n{detail}")
}

fn connection_error(error: ExtensionError, sensitive: &[String]) -> ConnectionTestError {
    let message = match error {
        ExtensionError::InitializeError(error) => return initialization_error(&error, sensitive),
        ExtensionError::ProcessExit(error) => {
            let cause = initialization_error(&error.source, sensitive);
            with_detail(
                format!("MCP process exited during initialization. {cause}"),
                &error.stderr,
                sensitive,
            )
        }
        ExtensionError::IoError(error) => {
            let cause = error
                .raw_os_error()
                .map(std::io::Error::from_raw_os_error)
                .unwrap_or_else(|| error.kind().into());
            format!("Could not start the MCP transport: {cause}.")
        }
        ExtensionError::ConfigError(detail) => {
            with_detail("Invalid MCP configuration.".into(), &detail, sensitive)
        }
        _ => "Could not start the MCP transport. Check the command or endpoint.".into(),
    };
    ConnectionTestError::Failed(message)
}

fn initialization_error(
    error: &ClientInitializeError,
    sensitive: &[String],
) -> ConnectionTestError {
    use ClientInitializeError::*;
    if let LegacyFallbackFailed { fallback, .. } = error {
        return initialization_error(fallback, sensitive);
    }
    if let Some(challenge) = error.auth_challenge() {
        return if challenge
            .split_ascii_whitespace()
            .next()
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("bearer"))
        {
            ConnectionTestError::SignInRequired
        } else {
            let code = if error.is_authorization_required() {
                401
            } else {
                403
            };
            ConnectionTestError::Failed(format!(
                "The MCP endpoint rejected the configured credentials (HTTP {code})."
            ))
        };
    }
    if error.is_authorization_required() {
        return ConnectionTestError::SignInRequired;
    }
    let message = match error {
        JsonRpcError(data) => with_detail(
            format!(
                "MCP initialization returned JSON-RPC error {}.",
                data.code.0
            ),
            &data.message,
            sensitive,
        ),
        NoCompatibleProtocolVersion { .. } => {
            "The client and server have no compatible MCP protocol version.".into()
        }
        ConnectionClosed(_) => "The MCP server closed the connection during initialization.".into(),
        TransportError { error, .. } => match error
            .error
            .downcast_ref::<StreamableHttpError<reqwest::Error>>()
        {
            Some(StreamableHttpError::HttpStatus(status)) => {
                format!("The MCP endpoint returned HTTP {}.", status.status)
            }
            Some(StreamableHttpError::Client(error)) => match error.status() {
                Some(status) => format!("The MCP endpoint returned HTTP {status}."),
                None if error.is_timeout() => {
                    "The HTTP request to the MCP endpoint timed out.".into()
                }
                None if error.is_builder() => "The MCP endpoint URL is invalid.".into(),
                None => "Could not establish an HTTP connection to the MCP endpoint.".into(),
            },
            Some(StreamableHttpError::UnexpectedContentType(_)) => {
                "The MCP endpoint returned an unexpected content type.".into()
            }
            Some(StreamableHttpError::UnexpectedServerResponse(response)) => {
                let status = response
                    .strip_prefix("HTTP ")
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|code| code.parse::<u16>().ok())
                    .and_then(|code| reqwest::StatusCode::from_u16(code).ok());
                match status {
                    Some(status) => format!("The MCP endpoint returned HTTP {status}."),
                    None => "The MCP endpoint returned an invalid response.".into(),
                }
            }
            _ => "Could not connect to the MCP server. Check the endpoint and network connection."
                .into(),
        },
        _ => "The MCP server did not return a valid initialization result.".into(),
    };
    ConnectionTestError::Failed(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use test_case::test_case;

    #[test]
    fn probe_result_does_not_wait_for_blocking_work() {
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let (finished, result) = std::sync::mpsc::channel();
        let probe = std::thread::spawn(move || {
            let outcome = run_probe(async move {
                let (started, running) = tokio::sync::oneshot::channel();
                tokio::task::spawn_blocking(move || {
                    started.send(()).unwrap();
                    let _ = blocked.recv();
                });
                running.await.unwrap();
                Err(ConnectionTestError::Failed("timed out".into()))
            });
            finished.send(outcome).unwrap();
        });
        let result = result.recv_timeout(Duration::from_secs(3));
        drop(release);
        probe.join().unwrap();

        assert!(matches!(
            result.expect("probe waited for blocking work to finish"),
            Err(ConnectionTestError::Failed(message)) if message == "timed out"
        ));
    }

    #[test_case(json!({
        "type": "stdio",
        "name": "fixture",
        "cmd": "unused",
        "args": ["--auth=Bearer auth-fixture-value"],
        "envs": {"MCP_MESSAGE": "prefix ordinary-fixture-tail"},
    }); "stdio_argument")]
    #[test_case(json!({
        "type": "stdio",
        "name": "fixture",
        "cmd": "unused",
        "args": ["--header", "aUtHoRiZaTiOn: Bearer auth-fixture-value"],
    }); "stdio_authorization_header_argument")]
    #[test_case(json!({
        "type": "stdio",
        "name": "fixture",
        "cmd": "unused",
        "args": [format!("--header=Proxy-Authorization:Basic {}", BASE64_STANDARD.encode("proxy-user:auth-fixture-value"))],
    }); "stdio_proxy_authorization_header_argument")]
    #[test_case(json!({
        "type": "stdio",
        "name": "fixture",
        "cmd": "unused",
        "args": ["--header=Cookie: session=auth-fixture-value"],
    }); "stdio_cookie_header_argument")]
    #[test_case(json!({
        "type": "stdio",
        "name": "fixture",
        "cmd": "unused",
        "args": [],
        "envs": {
            "AUTH_HEADER": "bEaReR auth-fixture-value",
            "MCP_MESSAGE": "prefix ordinary-fixture-tail",
        },
    }); "stdio_environment")]
    #[test_case(json!({
        "type": "streamable_http",
        "name": "fixture",
        "uri": "https://localhost/mcp",
        "headers": {"Authorization": format!("Basic {}", BASE64_STANDARD.encode("auth-fixture-value:"))},
    }); "basic_username")]
    #[test_case(json!({
        "type": "streamable_http",
        "name": "fixture",
        "uri": "https://localhost/mcp",
        "headers": {"Authorization": "Bearer nostr+walletconnect://wallet?secret=auth-fixture-value"},
    }); "bearer_url_query_secret")]
    fn redacts_credentials_from_authorization_values(config: Value) {
        let transport: ExtensionConfig =
            serde_json::from_value(config).expect("valid test configuration");

        let diagnostic = with_detail(
            "MCP initialization failed.".into(),
            "Authentication rejected auth-fixture-value\nDetail contains ordinary-fixture-tail",
            &sensitive_values(&transport),
        );

        assert_eq!(
            diagnostic,
            "MCP initialization failed.\nAuthentication rejected [REDACTED]\nDetail contains ordinary-fixture-tail"
        );
    }

    #[test]
    fn redacts_passwords_from_stdio_argument_urls() {
        for arg in [
            "postgresql://fixture:arg-fixture-pass@localhost/db?sslmode=require",
            "--database-url=postgresql://fixture:arg-fixture-pass@localhost/db",
        ] {
            let transport: ExtensionConfig = serde_json::from_value(json!({
                "type": "stdio",
                "name": "fixture",
                "cmd": "unused",
                "args": [arg],
            }))
            .expect("valid stdio test configuration");

            let diagnostic = with_detail(
                "MCP initialization failed.".into(),
                "Authentication rejected arg-fixture-pass",
                &sensitive_values(&transport),
            );

            assert_eq!(
                diagnostic, "MCP initialization failed.\nAuthentication rejected [REDACTED]",
                "argument: {arg}"
            );
        }
    }

    #[test]
    fn redacts_passwords_from_resolved_environment_urls() {
        let transport: ExtensionConfig = serde_json::from_value(json!({
            "type": "stdio",
            "name": "fixture",
            "cmd": "unused",
            "args": [],
            "envs": {
                "DATABASE_URL": "postgresql://fixture:db-fixture-pass@localhost/db"
            }
        }))
        .expect("valid stdio test configuration");

        let diagnostic = with_detail(
            "MCP initialization failed.".into(),
            "Authentication rejected db-fixture-pass",
            &sensitive_values(&transport),
        );

        assert_eq!(
            diagnostic,
            "MCP initialization failed.\nAuthentication rejected [REDACTED]"
        );
    }

    #[test_case(json!({
        "type": "stdio",
        "name": "fixture",
        "cmd": "unused",
        "args": ["--endpoint=https://user%2Bfixture-token@localhost/mcp"],
    }); "stdio_argument")]
    #[test_case(json!({
        "type": "stdio",
        "name": "fixture",
        "cmd": "unused",
        "args": [],
        "envs": {"MCP_URL": "https://user%2Bfixture-token@localhost/mcp"},
    }); "resolved_environment")]
    #[test_case(json!({
        "type": "streamable_http",
        "name": "fixture",
        "uri": "https://user%2Bfixture-token@localhost/mcp",
    }); "http_endpoint")]
    fn redacts_username_credentials_without_url_passwords(config: Value) {
        let transport: ExtensionConfig =
            serde_json::from_value(config).expect("valid test configuration");

        let diagnostic = with_detail(
            "MCP initialization failed.".into(),
            "Authentication rejected user%2Bfixture-token\nAuthentication rejected user+fixture-token",
            &sensitive_values(&transport),
        );

        assert_eq!(
            diagnostic,
            "MCP initialization failed.\nAuthentication rejected [REDACTED]\nAuthentication rejected [REDACTED]"
        );
    }

    #[test_case(json!({
        "type": "stdio",
        "name": "fixture",
        "cmd": "unused",
        "args": ["--database-url=postgresql://fixture:encoded-fixture%40pass+word@localhost/db?api_key=query%2Bfixture-token"],
    }); "stdio_argument")]
    #[test_case(json!({
        "type": "stdio",
        "name": "fixture",
        "cmd": "unused",
        "args": [],
        "envs": {
            "DATABASE_URL": "postgresql://fixture:encoded-fixture%40pass+word@localhost/db?api_key=query%2Bfixture-token"
        },
    }); "resolved_environment")]
    #[test_case(json!({
        "type": "streamable_http",
        "name": "fixture",
        "uri": "https://fixture:encoded-fixture%40pass+word@localhost/mcp?api_key=query%2Bfixture-token",
    }); "http_endpoint")]
    fn redacts_url_passwords_and_query_values(config: Value) {
        let transport: ExtensionConfig =
            serde_json::from_value(config).expect("valid test configuration");

        let diagnostic = with_detail(
            "MCP initialization failed.".into(),
            concat!(
                "Authentication rejected encoded-fixture%40pass+word\n",
                "Authentication rejected encoded-fixture@pass+word\n",
                "Authentication rejected query%2Bfixture-token\n",
                "Authentication rejected query+fixture-token"
            ),
            &sensitive_values(&transport),
        );

        assert_eq!(
            diagnostic,
            concat!(
                "MCP initialization failed.\n",
                "Authentication rejected [REDACTED]\n",
                "Authentication rejected [REDACTED]\n",
                "Authentication rejected [REDACTED]\n",
                "Authentication rejected [REDACTED]"
            )
        );
    }
}
