use crate::client::{AgentCommand, ConfigOption, Error, McpServer, Modes};
use agent_client_protocol::schema::v1::{
    Annotations as AcpAnnotations, AvailableCommand, AvailableCommandInput, ContentBlock,
    EnvVariable, HttpHeader, ImageContent, McpCapabilities, McpServer as AcpMcpServer,
    McpServerHttp, McpServerStdio, PermissionOption, PermissionOptionKind,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse, Role as AcpRole,
    SelectedPermissionOutcome, SessionConfigKind, SessionConfigOption, SessionConfigSelectOption,
    SessionConfigSelectOptions, SessionModeState, StopReason, TextContent, ToolCallContent,
};
use oi_kit_provider_types::conversation::message::{
    ActionRequired, ActionRequiredData, Message, MessageContent,
};
use oi_kit_provider_types::permission::Permission;
use oi_kit_provider_types::utils::sanitize_unicode_tags;
use rmcp::model::{ContentBlock as RmcpContent, Role};

pub(crate) fn error(error: agent_client_protocol::Error) -> Error {
    Error {
        code: error.code.into(),
        message: error.message,
        data: error.data,
    }
}

pub(crate) fn stop_reason(reason: StopReason) -> String {
    serde_json::json!(reason)
        .as_str()
        .expect("a stop reason is a string")
        .to_string()
}

pub(crate) fn mcp_servers(
    servers: &[McpServer],
    capabilities: &McpCapabilities,
) -> Vec<AcpMcpServer> {
    servers
        .iter()
        .filter_map(|server| match server {
            McpServer::Stdio {
                name,
                command,
                args,
                env,
            } => Some(AcpMcpServer::Stdio(
                McpServerStdio::new(name, command).args(args.clone()).env(
                    env.iter()
                        .map(|(key, value)| EnvVariable::new(key, value))
                        .collect(),
                ),
            )),
            McpServer::Http { name, .. } if !capabilities.http => {
                tracing::debug!(name, "skipping HTTP server, agent lacks capability");
                None
            }
            McpServer::Http { name, url, headers } => Some(AcpMcpServer::Http(
                McpServerHttp::new(name, url).headers(
                    headers
                        .iter()
                        .map(|(key, value)| HttpHeader::new(key, value))
                        .collect(),
                ),
            )),
        })
        .collect()
}

pub(crate) fn config_options(options: &[SessionConfigOption]) -> Vec<ConfigOption> {
    options
        .iter()
        .filter_map(|option| {
            let SessionConfigKind::Select(select) = &option.kind else {
                return None;
            };
            let value = |option: &SessionConfigSelectOption| {
                (option.value.0.to_string(), option.name.clone())
            };
            let values = match &select.options {
                SessionConfigSelectOptions::Ungrouped(options) => {
                    options.iter().map(value).collect()
                }
                SessionConfigSelectOptions::Grouped(groups) => groups
                    .iter()
                    .flat_map(|group| group.options.iter().map(value))
                    .collect(),
                _ => Vec::new(),
            };
            Some(ConfigOption {
                id: option.id.0.to_string(),
                name: option.name.clone(),
                category: serde_json::json!(option.category)
                    .as_str()
                    .map(str::to_string),
                current: select.current_value.0.to_string(),
                values,
            })
        })
        .collect()
}

pub(crate) fn modes(state: &SessionModeState) -> Modes {
    Modes {
        current: state.current_mode_id.0.to_string(),
        available: state
            .available_modes
            .iter()
            .map(|mode| (mode.id.0.to_string(), mode.name.clone()))
            .collect(),
    }
}

pub(crate) fn commands(commands: &[AvailableCommand]) -> Vec<AgentCommand> {
    commands
        .iter()
        .map(|command| AgentCommand {
            name: command.name.clone(),
            description: command.description.clone(),
            input_hint: match &command.input {
                Some(AvailableCommandInput::Unstructured(input)) => Some(input.hint.clone()),
                _ => None,
            },
        })
        .collect()
}

pub(crate) fn prompt_content(input: &Message) -> Vec<ContentBlock> {
    input
        .content
        .iter()
        .filter_map(|content| match content {
            MessageContent::Text(text) => {
                Some(ContentBlock::Text(TextContent::new(text.text.clone())))
            }
            MessageContent::Image(image) => Some(ContentBlock::Image(ImageContent::new(
                &image.data,
                &image.mime_type,
            ))),
            _ => None,
        })
        .collect()
}

fn rmcp_audience(annotations: Option<&AcpAnnotations>) -> Option<Vec<Role>> {
    let audience = annotations?.audience.as_ref()?;
    let audience = audience
        .iter()
        .filter_map(|role| match role {
            AcpRole::Assistant => Some(Role::Assistant),
            AcpRole::User => Some(Role::User),
            _ => None,
        })
        .collect::<Vec<_>>();

    if audience.is_empty() {
        None
    } else {
        Some(audience)
    }
}

fn rmcp_annotations(annotations: Option<&AcpAnnotations>) -> rmcp::model::Annotations {
    let converted = rmcp::model::Annotations::default().with_priority(0.0);
    match rmcp_audience(annotations) {
        Some(audience) => converted.with_audience(audience),
        None => converted,
    }
}

fn rmcp_text(text: TextContent) -> RmcpContent {
    RmcpContent::Text(
        rmcp::model::TextContent::new(sanitize_unicode_tags(&text.text))
            .with_annotations(rmcp_annotations(text.annotations.as_ref())),
    )
}

fn rmcp_image(image: ImageContent) -> RmcpContent {
    RmcpContent::Image(
        rmcp::model::ImageContent::new(image.data, image.mime_type)
            .with_annotations(rmcp_annotations(image.annotations.as_ref())),
    )
}

fn visible_rmcp_text(text: impl Into<String>, annotations: Option<&AcpAnnotations>) -> RmcpContent {
    RmcpContent::Text(
        rmcp::model::TextContent::new(text).with_annotations(rmcp_annotations(annotations)),
    )
}

fn content_annotations(content: &ContentBlock) -> Option<&AcpAnnotations> {
    match content {
        ContentBlock::Text(content) => content.annotations.as_ref(),
        ContentBlock::Image(content) => content.annotations.as_ref(),
        ContentBlock::Audio(content) => content.annotations.as_ref(),
        ContentBlock::ResourceLink(content) => content.annotations.as_ref(),
        ContentBlock::Resource(content) => content.annotations.as_ref(),
        _ => None,
    }
}

pub(crate) fn text_message(text: TextContent, id: String, created: i64) -> Message {
    Message::new(Role::Assistant, created, vec![])
        .with_content(rmcp_text(text).into())
        .with_id(id)
}

pub(crate) fn tool_call_content(
    content: Option<Vec<ToolCallContent>>,
    raw_output: Option<serde_json::Value>,
) -> Vec<RmcpContent> {
    let mut out = Vec::new();
    for block in content.into_iter().flatten() {
        match block {
            ToolCallContent::Content(val) => match val.content {
                ContentBlock::Text(text) => out.push(rmcp_text(text)),
                ContentBlock::Image(image) => out.push(rmcp_image(image)),
                other => {
                    if let Ok(json) = serde_json::to_string(&other) {
                        out.push(visible_rmcp_text(json, content_annotations(&other)));
                    }
                }
            },
            ToolCallContent::Diff(diff) => {
                let path = diff.path.display();
                let body = match diff.old_text.as_deref() {
                    Some(old) => format!("--- {path}\n{old}\n+++ {path}\n{}", diff.new_text),
                    None => format!("+++ {path}\n{}", diff.new_text),
                };
                out.push(visible_rmcp_text(body, None));
            }
            _ => {}
        }
    }
    // The renderer needs something to show for a call that only reported raw output.
    if out.is_empty() {
        if let Some(raw) = raw_output {
            let text = match raw {
                serde_json::Value::String(s) => s,
                other => other.to_string(),
            };
            out.push(visible_rmcp_text(text, None));
        }
    }
    out
}

pub(crate) fn permission_card(request: &RequestPermissionRequest, approval_id: String) -> Message {
    let fields = &request.tool_call.fields;
    let prompt = fields.content.as_ref().and_then(|content| {
        content.iter().find_map(|c| match c {
            ToolCallContent::Content(val) => match &val.content {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            },
            _ => None,
        })
    });

    Message::assistant()
        .with_content(MessageContent::ActionRequired(ActionRequired {
            data: ActionRequiredData::ToolConfirmation {
                id: request.tool_call.tool_call_id.0.to_string(),
                approval_id: Some(approval_id),
                tool_name: fields.title.clone().unwrap_or_else(|| "Tool".to_string()),
                arguments: fields
                    .raw_input
                    .as_ref()
                    .and_then(|input| input.as_object().cloned())
                    .unwrap_or_default(),
                prompt,
            },
        }))
        .user_only()
}

pub(crate) fn permission_response(
    options: &[PermissionOption],
    permission: Permission,
) -> RequestPermissionResponse {
    // A fallback never grants more than was asked for, so AllowOnce has none.
    let kinds: &[PermissionOptionKind] = match permission {
        Permission::AlwaysAllow => &[
            PermissionOptionKind::AllowAlways,
            PermissionOptionKind::AllowOnce,
        ],
        Permission::AllowOnce => &[PermissionOptionKind::AllowOnce],
        Permission::AlwaysDeny => &[
            PermissionOptionKind::RejectAlways,
            PermissionOptionKind::RejectOnce,
        ],
        Permission::DenyOnce => &[
            PermissionOptionKind::RejectOnce,
            PermissionOptionKind::RejectAlways,
        ],
        Permission::Cancel => &[],
    };
    let outcome = kinds
        .iter()
        .find_map(|kind| options.iter().find(|option| option.kind == *kind))
        .map_or(RequestPermissionOutcome::Cancelled, |option| {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                option.option_id.clone(),
            ))
        });
    RequestPermissionResponse::new(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::schema::v1::{
        AudioContent, Content, Diff, EmbeddedResource, EmbeddedResourceResource, ResourceLink,
        SessionConfigSelectGroup, Terminal, TerminalId, TextResourceContents,
    };

    #[test]
    fn error_keeps_the_code_and_data() {
        let converted = error(agent_client_protocol::Error::auth_required().data("sign in"));

        assert!(converted.is_auth_required());
        assert_eq!(converted.data, Some(serde_json::json!("sign in")));
        assert_eq!(
            converted.to_string(),
            "Authentication required: \"sign in\""
        );
    }

    #[test]
    fn config_options_flatten_groups_and_drop_what_is_not_a_select() {
        let options = [
            SessionConfigOption::select(
                "effort",
                "Thinking",
                "medium",
                vec![
                    SessionConfigSelectGroup::new(
                        "standard",
                        "Standard",
                        vec![
                            SessionConfigSelectOption::new("low", "Low"),
                            SessionConfigSelectOption::new("medium", "Medium"),
                        ],
                    ),
                    SessionConfigSelectGroup::new(
                        "extended",
                        "Extended",
                        vec![SessionConfigSelectOption::new("max", "Maximum")],
                    ),
                ],
            ),
            SessionConfigOption::boolean("fast", "Fast mode", false),
        ];

        assert_eq!(
            config_options(&options),
            [ConfigOption {
                id: "effort".to_string(),
                name: "Thinking".to_string(),
                category: None,
                current: "medium".to_string(),
                values: vec![
                    ("low".to_string(), "Low".to_string()),
                    ("medium".to_string(), "Medium".to_string()),
                    ("max".to_string(), "Maximum".to_string()),
                ],
            }]
        );
    }

    #[test]
    fn http_servers_are_dropped_without_the_capability() {
        let servers = [
            McpServer::Http {
                name: "github".to_string(),
                url: "https://api.githubcopilot.com/mcp/".to_string(),
                headers: vec![("Authorization".to_string(), "Bearer token".to_string())],
            },
            McpServer::Stdio {
                name: "local".to_string(),
                command: "/path/to/server".to_string(),
                args: vec!["stdio".to_string()],
                env: vec![("TOKEN".to_string(), "secret".to_string())],
            },
        ];

        let stdio = AcpMcpServer::Stdio(
            McpServerStdio::new("local", "/path/to/server")
                .args(vec!["stdio".to_string()])
                .env(vec![EnvVariable::new("TOKEN", "secret")]),
        );
        assert_eq!(
            mcp_servers(&servers, &McpCapabilities::default()),
            std::slice::from_ref(&stdio)
        );
        assert_eq!(
            mcp_servers(&servers, &McpCapabilities::new().http(true)),
            [
                AcpMcpServer::Http(
                    McpServerHttp::new("github", "https://api.githubcopilot.com/mcp/")
                        .headers(vec![HttpHeader::new("Authorization", "Bearer token")])
                ),
                stdio
            ]
        );
    }

    #[test]
    fn text_message_preserves_assistant_only_audience() {
        let text = TextContent::new("assistant-only")
            .annotations(AcpAnnotations::new().audience(vec![AcpRole::Assistant]));

        let message = text_message(text, "message-id".to_string(), 123);

        let MessageContent::Text(text) = &message.content[0] else {
            panic!("expected text content");
        };
        let audience = text
            .annotations
            .as_ref()
            .and_then(|a| a.audience.as_ref())
            .expect("audience annotation should survive");
        assert!(audience.contains(&Role::Assistant));
        assert!(!audience.contains(&Role::User));
    }

    #[test]
    fn tool_call_content_handles_text_diff_terminal_and_image() {
        let diff_block = ToolCallContent::Diff(
            Diff::new(std::path::PathBuf::from("/tmp/file.txt"), "new\n").old_text("old\n"),
        );
        let terminal_block = ToolCallContent::Terminal(Terminal::new(TerminalId::new("term-7")));
        let text_block =
            ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new("hello"))));
        let image_block = ToolCallContent::Content(Content::new(ContentBlock::Image(
            ImageContent::new("base64data", "image/png"),
        )));

        let out = tool_call_content(
            Some(vec![text_block, diff_block, terminal_block, image_block]),
            None,
        );

        assert_eq!(out.len(), 3, "terminal blocks produce no output");
        let serialized: Vec<String> = out
            .iter()
            .map(|c| serde_json::to_string(c).unwrap())
            .collect();
        assert!(
            serialized[0].contains("hello"),
            "text block lost: {serialized:?}"
        );
        assert!(
            serialized[1].contains("/tmp/file.txt"),
            "diff path lost: {serialized:?}"
        );
        assert!(
            serialized[1].contains("new"),
            "diff body lost: {serialized:?}"
        );
        assert!(
            serialized[2].contains("base64data"),
            "image data lost: {serialized:?}"
        );
    }

    #[test]
    fn tool_call_terminal_falls_back_to_raw_output() {
        let terminal_block = ToolCallContent::Terminal(Terminal::new(TerminalId::new("term-1")));
        let raw_output = serde_json::Value::String("hello from shell".to_string());

        let out = tool_call_content(Some(vec![terminal_block]), Some(raw_output));

        assert_eq!(out.len(), 1);
        let text = out[0].as_text().unwrap();
        assert_eq!(text.text, "hello from shell");
        assert_eq!(
            text.annotations
                .as_ref()
                .and_then(|annotations| annotations.priority),
            Some(0.0)
        );
    }

    #[test]
    fn tool_call_content_preserves_audience_annotations() {
        let text_block = ToolCallContent::Content(Content::new(ContentBlock::Text(
            TextContent::new("user-only")
                .annotations(AcpAnnotations::new().audience(vec![AcpRole::User])),
        )));
        let image_block = ToolCallContent::Content(Content::new(ContentBlock::Image(
            ImageContent::new("base64data", "image/png")
                .annotations(AcpAnnotations::new().audience(vec![AcpRole::Assistant])),
        )));

        let out = tool_call_content(Some(vec![text_block, image_block]), None);

        let text_audience = out[0]
            .as_text()
            .and_then(|t| t.annotations.as_ref())
            .and_then(|a| a.audience.as_ref())
            .expect("text audience annotation should survive");
        assert!(text_audience.contains(&Role::User));
        assert!(!text_audience.contains(&Role::Assistant));
        assert_eq!(
            out[0]
                .as_text()
                .and_then(|text| text.annotations.as_ref())
                .and_then(|annotations| annotations.priority),
            Some(0.0)
        );
        let image_audience = out[1]
            .as_image()
            .and_then(|i| i.annotations.as_ref())
            .and_then(|a| a.audience.as_ref())
            .expect("image audience annotation should survive");
        assert!(image_audience.contains(&Role::Assistant));
        assert!(!image_audience.contains(&Role::User));
        assert_eq!(
            out[1]
                .as_image()
                .and_then(|image| image.annotations.as_ref())
                .and_then(|annotations| annotations.priority),
            Some(0.0)
        );
    }

    #[test]
    fn tool_call_fallback_content_preserves_audience_annotations() {
        let blocks = [
            ContentBlock::Audio(
                AudioContent::new("audio-user", "audio/wav")
                    .annotations(AcpAnnotations::new().audience(vec![AcpRole::User])),
            ),
            ContentBlock::Audio(
                AudioContent::new("audio-assistant", "audio/wav")
                    .annotations(AcpAnnotations::new().audience(vec![AcpRole::Assistant])),
            ),
            ContentBlock::ResourceLink(
                ResourceLink::new("user resource", "file:///user")
                    .annotations(AcpAnnotations::new().audience(vec![AcpRole::User])),
            ),
            ContentBlock::ResourceLink(
                ResourceLink::new("assistant resource", "file:///assistant")
                    .annotations(AcpAnnotations::new().audience(vec![AcpRole::Assistant])),
            ),
            ContentBlock::Resource(
                EmbeddedResource::new(EmbeddedResourceResource::TextResourceContents(
                    TextResourceContents::new("user body", "file:///user-body"),
                ))
                .annotations(AcpAnnotations::new().audience(vec![AcpRole::User])),
            ),
            ContentBlock::Resource(
                EmbeddedResource::new(EmbeddedResourceResource::TextResourceContents(
                    TextResourceContents::new("assistant body", "file:///assistant-body"),
                ))
                .annotations(AcpAnnotations::new().audience(vec![AcpRole::Assistant])),
            ),
        ];
        let content = blocks
            .into_iter()
            .map(|block| ToolCallContent::Content(Content::new(block)))
            .collect();

        let out = tool_call_content(Some(content), None);

        assert_eq!(out.len(), 6);
        for (content, expected_role) in out.iter().zip([
            Role::User,
            Role::Assistant,
            Role::User,
            Role::Assistant,
            Role::User,
            Role::Assistant,
        ]) {
            let annotations = content
                .as_text()
                .and_then(|text| text.annotations.as_ref())
                .expect("fallback content should carry annotations");
            assert_eq!(annotations.audience.as_deref(), Some(&[expected_role][..]));
            assert_eq!(annotations.priority, Some(0.0));
        }
    }

    #[test]
    fn tool_call_content_falls_back_to_raw_output_when_blocks_empty() {
        let out = tool_call_content(Some(vec![]), Some(serde_json::json!({"key": "value"})));
        assert_eq!(out.len(), 1);
        let serialized = serde_json::to_string(&out[0]).unwrap();
        assert!(
            serialized.contains("key"),
            "fallback raw_output lost: {serialized}"
        );
    }
}
