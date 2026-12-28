use goose_test_support::mcp::McpFixtureServer;
use rmcp::model::ProtocolVersion;
use rmcp::service::{QuitReason, ServerInitializeError};
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use rmcp::{transport::stdio, ServiceExt};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next().as_deref()) {
        (Some("stdio"), max_version) => {
            let max_version = match max_version {
                Some(version) => ProtocolVersion::KNOWN_VERSIONS
                    .iter()
                    .find(|known| known.as_str() == version)
                    .cloned()
                    .ok_or_else(|| format!("unknown protocol version {version}"))?,
                None => ProtocolVersion::V_2026_07_28,
            };
            let exit_marker = args.next();
            match McpFixtureServer::with_max_protocol_version(max_version)
                .serve(stdio())
                .await
            {
                Ok(service) => {
                    let reason = service.waiting().await?;
                    if exit_marker.is_some() && !matches!(reason, QuitReason::Closed) {
                        return Err(format!("expected stdin EOF, got {reason:?}").into());
                    }
                }
                // A client can close stdin after discovery without starting a session.
                Err(ServerInitializeError::ConnectionClosed(_)) if exit_marker.is_some() => {}
                Err(error) => return Err(error.into()),
            }
            if let Some(exit_marker) = exit_marker {
                std::fs::write(exit_marker, "closed")?;
            }
        }
        (Some("http") | None, None) => {
            let service = StreamableHttpService::new(
                || Ok(McpFixtureServer::new()),
                LocalSessionManager::default().into(),
                StreamableHttpServerConfig::default(),
            );
            let router = axum::Router::new().nest_service("/mcp", service);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            eprintln!(
                "MCP fixture server running at http://{}/mcp",
                listener.local_addr()?
            );
            axum::serve(listener, router).await?;
        }
        (transport, mode) => {
            return Err(format!(
                "unknown fixture mode {transport:?} {mode:?}; use stdio [<max protocol version> [<exit marker>]] or http"
            )
            .into())
        }
    }
    Ok(())
}
