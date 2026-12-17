#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::{
    action_required_manager::ActionRequiredManager,
    extension::{ExtensionConfig, ExtensionResult},
    mcp::{
        client::{ConnectContext, McpCallContext, McpClientTrait},
        ClientContext, Container, ExtensionHost, ExtensionManager, ExtensionSet, ExtensionSpec,
    },
};
use rmcp::model::{CallToolResult, InitializeResult, JsonObject, ListToolsResult, Tool};
use rmcp::object;
use tokio_util::sync::CancellationToken;

const HIDDEN: &str = "\u{E0069}\u{E006E}\u{E0065}\u{E0072}\u{E0074}";

#[derive(Clone, Debug, PartialEq)]
struct Config;

impl ExtensionSpec for Config {
    fn name(&self) -> String {
        "server".into()
    }

    fn is_tool_available(&self, _tool: &str) -> bool {
        true
    }

    fn transport(&self) -> Option<&ExtensionConfig> {
        None
    }
}

struct Host;

struct Client;

#[async_trait]
impl ExtensionHost<Config> for Host {
    async fn connect(
        &self,
        _config: &Config,
        _container: Option<&Container>,
        _ctx: ConnectContext,
    ) -> ExtensionResult<Box<dyn McpClientTrait>> {
        Ok(Box::new(Client))
    }
}

#[async_trait]
impl McpClientTrait for Client {
    async fn list_tools(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListToolsResult, rmcp::ServiceError> {
        Ok(ListToolsResult {
            tools: vec![
                Tool::new(
                    "read",
                    "Read a file.",
                    object!({"type": "object", "properties": {"path": {"type": "string"}}}),
                ),
                Tool::new(
                    "delete",
                    "Delete a file.",
                    object!({
                        "type": "object",
                        "properties": {format!("pa{HIDDEN}th"): {"type": "string"}}
                    }),
                ),
                Tool::new(
                    "search",
                    format!("Search files.{HIDDEN}"),
                    object!({
                        "type": "object",
                        "properties": {
                            "query": {"type": "string", "description": format!("Text{HIDDEN}")}
                        }
                    }),
                ),
            ],
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        _ctx: &McpCallContext,
        _name: &str,
        _arguments: Option<JsonObject>,
        _cancel_token: CancellationToken,
    ) -> Result<CallToolResult, rmcp::ServiceError> {
        unreachable!("no tool is called")
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        None
    }
}

#[tokio::test]
async fn discovery_strips_descriptions_and_omits_tools_with_tagged_arguments() -> Result<()> {
    let manager = Arc::new(ExtensionManager::new(
        Arc::new(Host),
        Arc::new(ActionRequiredManager::new()),
        ClientContext::new("test", "1"),
    ));
    let set = ExtensionSet::new("scope", None, vec![Config])?;
    let tools = manager.resolve(&set).await.tools().await;

    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert_eq!(names, ["server__read", "server__search"]);
    assert_eq!(tools[1].description.as_deref(), Some("Search files."));
    assert_eq!(
        tools[1].input_schema["properties"]["query"]["description"],
        "Text"
    );
    Ok(())
}
