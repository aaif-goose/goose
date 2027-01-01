pub(crate) mod approved_write;
mod edit;
pub mod image;
pub mod shell;
mod shell_output_streaming;
mod shell_process;
pub mod tree;

use crate::agents::platform_extensions::PlatformExtension;
use crate::agents::{AttachmentError, ToolCallContext, READ_ATTACHMENT_TOOL_NAME};
use anyhow::Result;
use async_trait::async_trait;
use edit::{EditTools, FileEditParams, FileWriteParams};
use image::{ImageReadParams, ImageTool};
use indoc::indoc;
use oi_kit_agent::mcp::client::Error;
use rmcp::model::{
    Annotations, CallToolResult, ContentBlock, Implementation, InitializeResult, JsonObject,
    ServerCapabilities, TextContent, Tool, ToolAnnotations,
};
use schemars::{schema_for, JsonSchema};
use serde_json::Value;
use shell::{shell_display_name, ShellOutput, ShellParams, ShellTool};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tree::{TreeParams, TreeTool};

pub static EXTENSION_NAME: &str = "developer";

/// Space reserved for the paging or empty-file footer appended to a read_attachment response.
const ATTACHMENT_FOOTER_RESERVE: usize = 200;

fn visible_text(text: impl Into<String>) -> ContentBlock {
    ContentBlock::Text(
        TextContent::new(text).with_annotations(Annotations::default().with_priority(0.0)),
    )
}

pub struct DeveloperClient {
    info: InitializeResult,
    shell_tool: Arc<ShellTool>,
    edit_tools: Arc<EditTools>,
    tree_tool: Arc<TreeTool>,
    image_tool: Arc<ImageTool>,
}

fn developer_instructions() -> &'static str {
    if cfg!(windows) {
        indoc! {"
            Use the developer extension to build software and operate a terminal.

            Make sure to use the tools *efficiently* - reading all the content you need in as few
            iterations as possible and then making the requested edits or running commands. You are
            responsible for managing your context window, and to minimize unnecessary turns which
            cost the user money.

            For editing software, prefer the flow of using tree to understand the codebase structure
            and file sizes. When you need to search, prefer findstr or Select-String (via shell).
            Then use type or Get-Content to gather the context you need, always reading before
            editing. Use write and edit to efficiently make changes. Test and verify as appropriate.

            When the user attaches files to a prompt, read them with read_attachment using the
            attachment_id shown in the prompt.
        "}
    } else {
        indoc! {"
            Use the developer extension to build software and operate a terminal.

            Make sure to use the tools *efficiently* - reading all the content you need in as few
            iterations as possible and then making the requested edits or running commands. You are
            responsible for managing your context window, and to minimize unnecessary turns which
            cost the user money.

            For editing software, prefer the flow of using tree to understand the codebase structure
            and file sizes. When you need to search, prefer rg which correctly respects gitignored
            content. Then use cat or sed to gather the context you need, always reading before editing.
            Use write and edit to efficiently make changes. Test and verify as appropriate.

            When the user attaches files to a prompt, read them with read_attachment using the
            attachment_id shown in the prompt.

            When running Python scripts or commands, always use `python3` instead of `python`.
        "}
    }
}

impl DeveloperClient {
    pub fn new() -> Result<Self> {
        let info = InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(EXTENSION_NAME, "1.0.0").with_title("Developer"))
            .with_instructions(developer_instructions());

        Ok(Self {
            info,
            shell_tool: Arc::new(ShellTool::new()),
            edit_tools: Arc::new(EditTools::new()),
            tree_tool: Arc::new(TreeTool::new()),
            image_tool: Arc::new(ImageTool::new()),
        })
    }

    fn schema<T: JsonSchema>() -> JsonObject {
        serde_json::to_value(schema_for!(T))
            .expect("schema serialization should succeed")
            .as_object()
            .expect("schema should serialize to an object")
            .clone()
    }

    fn parse_args<T: serde::de::DeserializeOwned>(
        arguments: Option<JsonObject>,
    ) -> Result<T, String> {
        let value = arguments
            .map(Value::Object)
            .ok_or_else(|| "Missing arguments".to_string())?;
        serde_json::from_value(value).map_err(|e| format!("Failed to parse arguments: {e}"))
    }

    pub(crate) fn get_tools() -> Vec<Tool> {
        vec![
            Tool::new(
                "write".to_string(),
                "Create a new file or overwrite an existing file. Creates parent directories if needed.".to_string(),
                Self::schema::<FileWriteParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Write".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(false),
            )),
            Tool::new(
                "edit".to_string(),
                "Edit a file by finding and replacing text. The before text must match exactly and uniquely. Use empty after text to delete.".to_string(),
                Self::schema::<FileEditParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Edit".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(false),
            )),
            {
                let shell = shell_display_name();
                let newline_note = if shell == "cmd" {
                    " Commands must be on a single line — cmd.exe silently truncates at the \
                     first newline. Use `&` to chain (e.g. `echo a & echo b`) or set \
                     GOOSE_SHELL=powershell for multi-line support."
                } else {
                    ""
                };
                let description = format!(
                    "Execute a shell command in the current dir. Commands run under `{shell}` \
                     (set GOOSE_SHELL to override) - write command strings in that shell's \
                     syntax.{newline_note} Returns an object with stdout and stderr as separate \
                     fields. The output of each stream is limited to up to 2000 lines, and \
                     longer outputs will be saved to a temporary file.",
                );
                Tool::new("shell".to_string(), description, Self::schema::<ShellParams>())
            }
            .with_output_schema::<ShellOutput>()
            .annotate(ToolAnnotations::from_raw(
                Some("Shell".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(true),
            )),
            Tool::new(
                "tree".to_string(),
                "List a directory tree with line counts. Traversal respects .gitignore rules. \
                 Cloud-storage placeholders that are not downloaded to this machine are listed \
                 by size instead of being read."
                    .to_string(),
                Self::schema::<TreeParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Tree".to_string()),
                Some(true),
                Some(false),
                Some(true),
                Some(false),
            )),
            Tool::new(
                "read_image".to_string(),
                "Read IMAGE FILES ONLY (png, jpeg, gif, and webp) from a local file path or http(s) URL and return image content for inspection. To read text files, use the shell tool (for example, cat or type).".to_string(),
                Self::schema::<ImageReadParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Read Image".to_string()),
                Some(false),
                Some(false),
                Some(true),
                Some(true),
            )),
            Tool::new(
                READ_ATTACHMENT_TOOL_NAME.to_string(),
                "Read a file the user explicitly attached to this session, using the attachment_id shown in the prompt. Only attachment IDs issued in the current session resolve; the read is refused if the file changed since it was attached. Returns UTF-8 text.".to_string(),
                Self::schema::<AttachmentReadParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Read Attachment".to_string()),
                Some(true),
                Some(false),
                Some(true),
                Some(false),
            )),
        ]
    }
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct AttachmentReadParams {
    /// Attachment ID shown in the prompt for a file the user attached in this session.
    attachment_id: String,
    /// Character offset to start reading from. Defaults to 0.
    #[serde(default)]
    offset: Option<usize>,
    /// Maximum number of characters to return. Defaults to the tool response limit.
    #[serde(default)]
    limit: Option<usize>,
}

fn read_attachment(ctx: &ToolCallContext, params: AttachmentReadParams) -> CallToolResult {
    let Some(attachments) = ctx.session_attachments() else {
        return CallToolResult::error(vec![visible_text(
            "Error: session attachments are unavailable for this tool call",
        )]);
    };
    let Some(grant) = attachments.get(&ctx.session_id, &params.attachment_id) else {
        return CallToolResult::error(vec![visible_text(
            "Error: unknown attachment_id for this session. Only files attached in this session can be read with read_attachment.",
        )]);
    };
    // Budget for the header and paging footer so the whole response stays under the
    // tool response limit and is not spilled to a temporary file by the large-response handler.
    let header = format!(
        "# Attachment {:?} ({})\nPath: {}\n\n",
        grant.name,
        grant.id,
        grant.path.display()
    );
    let budget = crate::agents::max_tool_response_size()
        .saturating_sub(header.chars().count() + ATTACHMENT_FOOTER_RESERVE)
        .max(1);
    let limit = params
        .limit
        .filter(|limit| *limit > 0)
        .map(|limit| limit.min(budget))
        .unwrap_or(budget);
    let offset = params.offset.unwrap_or(0);
    let read = match attachments.read(&ctx.session_id, &params.attachment_id, offset, limit) {
        Ok(read) => read,
        Err(AttachmentError::NotText) => {
            return CallToolResult::error(vec![visible_text(format!(
                "Attachment {:?} ({}) is not UTF-8 text and cannot be returned by read_attachment. Use the shell or another tool to read {}; those keep their existing approval behavior.",
                grant.name,
                grant.id,
                grant.path.display()
            ))]);
        }
        Err(error) => {
            return CallToolResult::error(vec![visible_text(format!(
                "Attachment {:?} ({}) could not be read: {error}",
                grant.name, grant.id
            ))]);
        }
    };

    let mut text = format!("{header}{}", read.text);
    if read.total_chars == 0 {
        text.push_str("\n\n[The attached file is empty.]");
    } else if read.text.is_empty() && read.offset >= read.total_chars {
        text.push_str(&format!(
            "\n\n[No characters at offset {}; the attachment has {} characters.]",
            read.offset, read.total_chars
        ));
    } else if read.truncated {
        let next = read.offset.saturating_add(read.text.chars().count());
        text.push_str(&format!(
            "\n\n[Truncated: showing characters {}–{} of {}. Call read_attachment with offset={} to continue.]",
            read.offset, next, read.total_chars, next
        ));
    }
    CallToolResult::success(vec![visible_text(text)])
}

#[async_trait]
impl PlatformExtension for DeveloperClient {
    async fn list_tools(&self, _session_id: &str) -> Result<Vec<Tool>, Error> {
        Ok(Self::get_tools())
    }

    async fn call_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        let working_dir = ctx.working_dir.as_deref();
        match name {
            "shell" => match Self::parse_args::<ShellParams>(arguments) {
                Ok(params) => Ok(self
                    .shell_tool
                    .shell_with_cwd_and_emitter(
                        params,
                        working_dir,
                        Some(&ctx.session_id),
                        ctx.notification_emitter().cloned(),
                        cancel_token,
                    )
                    .await),
                Err(error) => Ok(ShellTool::error_result(&format!("Error: {error}"), None)),
            },
            "write" => match Self::parse_args::<FileWriteParams>(arguments) {
                Ok(params) => Ok(self.edit_tools.file_write_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "edit" => match Self::parse_args::<FileEditParams>(arguments) {
                Ok(params) => Ok(self.edit_tools.file_edit_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "tree" => match Self::parse_args::<TreeParams>(arguments) {
                Ok(params) => Ok(self.tree_tool.tree_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "read_image" => match Self::parse_args::<ImageReadParams>(arguments) {
                Ok(params) => Ok(self
                    .image_tool
                    .image_read_with_cwd(params, working_dir)
                    .await),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            READ_ATTACHMENT_TOOL_NAME => {
                match Self::parse_args::<AttachmentReadParams>(arguments) {
                    Ok(params) => Ok(read_attachment(ctx, params)),
                    Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                        "Error: {error}"
                    ))])),
                }
            }
            _ => Ok(CallToolResult::error(vec![visible_text(format!(
                "Error: Unknown tool: {name}"
            ))])),
        }
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::ATTACHMENT_ID_PARAM;
    use rmcp::model::ContentBlock;
    use rmcp::object;
    use std::fs;

    #[test]
    fn developer_tools_are_flat() {
        let names: Vec<String> = DeveloperClient::get_tools()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();

        assert_eq!(
            names,
            vec![
                "write",
                "edit",
                "shell",
                "tree",
                "read_image",
                "read_attachment"
            ]
        );
    }

    #[test]
    fn read_attachment_annotations_mark_it_read_only() {
        let tool = DeveloperClient::get_tools()
            .into_iter()
            .find(|tool| tool.name == "read_attachment")
            .unwrap();
        let annotations = tool.annotations.unwrap();

        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.open_world_hint, Some(false));
    }

    #[tokio::test]
    async fn read_attachment_returns_attached_text_for_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        fs::write(&path, "attached notes").unwrap();
        let services = crate::agents::StateMachineServices::for_tool_tests(
            tempfile::tempdir().unwrap().keep(),
        );
        let grant = services
            .attachments
            .attach("session-attached", "notes.txt", &path)
            .unwrap();
        let client = DeveloperClient::new().unwrap();
        let ctx =
            ToolCallContext::new("session-attached".to_owned(), None, None).with_services(services);

        let result = client
            .call_tool(
                &ctx,
                READ_ATTACHMENT_TOOL_NAME,
                Some(attachment_arguments(&grant.id)),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(result.is_error, Some(false));
        assert!(first_text(&result).contains("attached notes"));
        assert!(first_text(&result).contains(&grant.id));
    }

    #[tokio::test]
    async fn read_attachment_refuses_an_id_from_another_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        fs::write(&path, "session a notes").unwrap();
        let services = crate::agents::StateMachineServices::for_tool_tests(
            tempfile::tempdir().unwrap().keep(),
        );
        let grant = services
            .attachments
            .attach("session-a", "notes.txt", &path)
            .unwrap();
        let client = DeveloperClient::new().unwrap();
        let ctx = ToolCallContext::new("session-b".to_owned(), None, None).with_services(services);

        let result = client
            .call_tool(
                &ctx,
                READ_ATTACHMENT_TOOL_NAME,
                Some(attachment_arguments(&grant.id)),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(result.is_error, Some(true));
        assert!(first_text(&result).contains("unknown attachment_id"));
        assert!(!first_text(&result).contains("session a notes"));
    }

    #[tokio::test]
    async fn read_attachment_refuses_a_file_replaced_after_attach() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        fs::write(&path, "original").unwrap();
        let services = crate::agents::StateMachineServices::for_tool_tests(
            tempfile::tempdir().unwrap().keep(),
        );
        let grant = services
            .attachments
            .attach("session-a", "notes.txt", &path)
            .unwrap();
        fs::write(&path, "replaced secret").unwrap();
        let client = DeveloperClient::new().unwrap();
        let ctx = ToolCallContext::new("session-a".to_owned(), None, None).with_services(services);

        let result = client
            .call_tool(
                &ctx,
                READ_ATTACHMENT_TOOL_NAME,
                Some(attachment_arguments(&grant.id)),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(result.is_error, Some(true));
        assert!(first_text(&result).contains("changed since it was attached"));
        assert!(!first_text(&result).contains("replaced secret"));
    }

    #[tokio::test]
    async fn read_attachment_default_page_fits_the_tool_response_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        let limit = crate::agents::max_tool_response_size();
        fs::write(&path, "a".repeat(limit + 1_000)).unwrap();
        let services = crate::agents::StateMachineServices::for_tool_tests(
            tempfile::tempdir().unwrap().keep(),
        );
        let grant = services
            .attachments
            .attach("session-a", "notes.txt", &path)
            .unwrap();
        let client = DeveloperClient::new().unwrap();
        let ctx = ToolCallContext::new("session-a".to_owned(), None, None).with_services(services);

        let result = client
            .call_tool(
                &ctx,
                READ_ATTACHMENT_TOOL_NAME,
                Some(attachment_arguments(&grant.id)),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let text = first_text(&result);
        assert_eq!(result.is_error, Some(false));
        assert!(text.chars().count() <= limit);
        assert!(text.contains("Call read_attachment with offset="));
    }

    #[test]
    fn read_image_annotations_reflect_network_access() {
        let read_image = DeveloperClient::get_tools()
            .into_iter()
            .find(|tool| tool.name == "read_image")
            .unwrap();
        let annotations = read_image.annotations.unwrap();

        assert_eq!(annotations.read_only_hint, Some(false));
        assert_eq!(annotations.open_world_hint, Some(true));
    }

    #[test]
    fn read_image_description_identifies_its_image_only_purpose() {
        let read_image = DeveloperClient::get_tools()
            .into_iter()
            .find(|tool| tool.name == "read_image")
            .unwrap();

        assert_eq!(
            read_image.description.as_deref(),
            Some("Read IMAGE FILES ONLY (png, jpeg, gif, and webp) from a local file path or http(s) URL and return image content for inspection. To read text files, use the shell tool (for example, cat or type).")
        );
    }

    fn first_text(result: &CallToolResult) -> &str {
        match &result.content[0] {
            ContentBlock::Text(text) => &text.text,
            _ => panic!("expected text content"),
        }
    }

    fn attachment_arguments(attachment_id: &str) -> JsonObject {
        let mut arguments = JsonObject::new();
        arguments.insert(ATTACHMENT_ID_PARAM.to_string(), attachment_id.into());
        arguments
    }

    #[tokio::test]
    async fn developer_client_uses_working_dir_for_file_tools() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new().unwrap();
        let cwd = temp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();

        let ctx = ToolCallContext::new("session".to_owned(), Some(cwd.clone()), None);
        let write = client
            .call_tool(
                &ctx,
                "write",
                Some(object!({
                    "path": "notes.txt",
                    "content": "first line"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(write.is_error, Some(false));
        assert_eq!(
            fs::read_to_string(cwd.join("notes.txt")).unwrap(),
            "first line"
        );

        let edit = client
            .call_tool(
                &ctx,
                "edit",
                Some(object!({
                    "path": "notes.txt",
                    "before": "first",
                    "after": "updated"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(edit.is_error, Some(false));
        assert_eq!(
            fs::read_to_string(cwd.join("notes.txt")).unwrap(),
            "updated line"
        );
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn developer_client_passes_session_id_to_shell_tool() {
        let client = DeveloperClient::new().unwrap();
        let ctx = ToolCallContext::new("session-789".to_owned(), None, None);

        let result = client
            .call_tool(
                &ctx,
                "shell",
                Some(object!({
                    "command": "printenv AGENT_SESSION_ID"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(result.is_error, Some(false));
        assert_eq!(first_text(&result), "session-789");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn developer_client_sets_agent_environment_for_shell_tool() {
        let client = DeveloperClient::new().unwrap();
        let ctx = ToolCallContext::new("session".to_owned(), None, None);

        let result = client
            .call_tool(
                &ctx,
                "shell",
                Some(object!({
                    "command": "printf '%s %s' \"$AGENT\" \"$GOOSE_TERMINAL\""
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(result.is_error, Some(false));
        assert_eq!(first_text(&result), "goose 1");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn developer_client_uses_working_dir_for_shell_tool() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new().unwrap();
        let cwd = temp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();

        let ctx = ToolCallContext::new("session".to_owned(), Some(cwd.clone()), None);
        let result = client
            .call_tool(
                &ctx,
                "shell",
                Some(object!({
                    "command": "pwd"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let observed = std::fs::canonicalize(first_text(&result)).unwrap();
        let expected = std::fs::canonicalize(&cwd).unwrap();
        assert_eq!(observed, expected);
    }
}
