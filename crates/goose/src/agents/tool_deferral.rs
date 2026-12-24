use std::collections::HashSet;

use rmcp::model::Tool;

use crate::agents::reply_parts::is_tool_visible_to_model;
use crate::agents::tool_snapshot::ToolSnapshot;

/// How much of a tool's schema goose hands the model up front.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ToolDeferralStrategy {
    /// Send every schema.
    #[default]
    Off,
    /// List names; load schemas with `enable_tools`, call tools directly.
    Lookup,
    /// Fixed `enable_tools` and `call_tool` tools route every MCP tool.
    Wrapper,
}

impl ToolDeferralStrategy {
    pub(crate) fn from_setting(value: Option<&str>) -> Self {
        match value {
            Some("lookup") => Self::Lookup,
            Some("wrapper") => Self::Wrapper,
            _ => Self::Off,
        }
    }
}

pub(crate) async fn visible_mcp_tools(snapshot: &ToolSnapshot) -> Vec<Tool> {
    let platform_names: HashSet<_> = snapshot
        .platform_tools()
        .await
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    snapshot
        .mcp
        .tools()
        .await
        .into_iter()
        .filter(is_tool_visible_to_model)
        .filter(|tool| !platform_names.contains(tool.name.as_ref()))
        .collect()
}

pub(crate) async fn deferred_tool_names(
    snapshot: &ToolSnapshot,
    always_load_tools: &HashSet<String>,
) -> Vec<String> {
    visible_mcp_tools(snapshot)
        .await
        .into_iter()
        .filter(|tool| !always_load_tools.contains(tool.name.as_ref()))
        .map(|tool| tool.name.to_string())
        .collect()
}

pub(crate) async fn deferred_mcp_tools(
    snapshot: &ToolSnapshot,
    always_load_tools: &HashSet<String>,
) -> Vec<Tool> {
    visible_mcp_tools(snapshot)
        .await
        .into_iter()
        .filter(|tool| !always_load_tools.contains(tool.name.as_ref()))
        .collect()
}

pub(crate) async fn eager_mcp_tools(
    snapshot: &ToolSnapshot,
    always_load_tools: &HashSet<String>,
) -> Vec<Tool> {
    visible_mcp_tools(snapshot)
        .await
        .into_iter()
        .filter(|tool| always_load_tools.contains(tool.name.as_ref()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::ToolDeferralStrategy;

    #[test]
    fn lookup_and_wrapper_are_recognised() {
        assert_eq!(
            ToolDeferralStrategy::from_setting(Some("lookup")),
            ToolDeferralStrategy::Lookup
        );
        assert_eq!(
            ToolDeferralStrategy::from_setting(Some("wrapper")),
            ToolDeferralStrategy::Wrapper
        );
    }

    #[test]
    fn everything_else_is_off() {
        for value in [
            None,
            Some(""),
            Some("off"),
            Some("true"),
            Some("stub"),
            Some("index"),
            Some("provider"),
            Some("LOOKUP"),
            Some(" wrapper"),
        ] {
            assert_eq!(
                ToolDeferralStrategy::from_setting(value),
                ToolDeferralStrategy::Off,
                "{value:?} must not enable deferral"
            );
        }
    }
}
