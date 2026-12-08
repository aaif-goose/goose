use std::path::Path;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use rmcp::model::{CallToolRequestParams, ErrorCode, ErrorData, MetaObject, Tool};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::agents::extension::{ExtensionConfig, ExtensionInfo};
use crate::agents::extension_manager::{get_tool_owner, recover_mangled_tool_name};
use crate::agents::extension_manager::{CallRequest, ExtensionLoadResult};
use crate::agents::platform_extensions::PlatformExtension;
#[cfg(test)]
use crate::agents::platform_extensions::PLATFORM_EXTENSIONS;
use crate::agents::tool_execution::{ToolCallContext, ToolCallNotificationEmitter, ToolCallResult};
use crate::agents::StateMachineServices;
use crate::config::extensions::name_to_key;

#[derive(Clone)]
pub(crate) struct PlatformEntry {
    pub(crate) key: String,
    pub(crate) config: ExtensionConfig,
    pub(crate) client: Arc<dyn PlatformExtension>,
    pub(crate) unprefixed: bool,
}

#[derive(Clone)]
pub(crate) struct PlatformTool {
    tool: Tool,
    server_name: String,
    entry: usize,
}

pub(crate) struct PlatformTools {
    pub(crate) entries: Vec<PlatformEntry>,
    pub(crate) catalog: OnceCell<Vec<PlatformTool>>,
    pub(crate) session_id: String,
    pub(crate) working_dir: Option<std::path::PathBuf>,
}

/// The platform instances and MCP lease advertised to an inference request.
#[derive(Clone)]
pub struct ToolSnapshot {
    pub mcp: crate::agents::extension_manager::McpLease,
    pub(crate) platform: Arc<PlatformTools>,
}

impl ToolSnapshot {
    pub(crate) async fn for_session(
        current: &Mutex<Option<Arc<Self>>>,
        services: &Arc<StateMachineServices>,
        session_id: &str,
    ) -> anyhow::Result<Arc<Self>> {
        let tools = current.lock().expect("tool snapshot unavailable").clone();
        if let Some(tools) = tools.filter(|tools| tools.scope_id() == session_id) {
            return Ok(tools);
        }
        let tools = Arc::new(services.current_tools(session_id).await?);
        *current.lock().expect("tool snapshot unavailable") = Some(Arc::clone(&tools));
        Ok(tools)
    }

    pub(crate) fn new(
        mcp: crate::agents::extension_manager::McpLease,
        platform: Arc<PlatformTools>,
    ) -> Self {
        Self { mcp, platform }
    }

    pub fn scope_id(&self) -> &str {
        self.mcp.scope_id()
    }

    pub fn working_dir(&self) -> Option<&Path> {
        self.mcp.working_dir()
    }

    async fn platform_catalog(&self) -> &Vec<PlatformTool> {
        self.platform
            .catalog
            .get_or_init(|| async {
                let has_resources = self
                    .mcp
                    .instructions()
                    .await
                    .iter()
                    .any(|info| info.has_resources)
                    || self.platform.entries.iter().any(|entry| {
                        entry
                            .client
                            .get_info()
                            .is_some_and(|info| info.capabilities.resources.is_some())
                    });
                self.platform.build_catalog(has_resources).await
            })
            .await
    }

    #[cfg(test)]
    pub(crate) fn with_platform_client(
        mut self,
        config: ExtensionConfig,
        client: Arc<dyn PlatformExtension>,
    ) -> Self {
        let key = config.key();
        let definition = PLATFORM_EXTENSIONS
            .get(key.as_str())
            .expect("registered platform extension");
        self.platform = Arc::new(PlatformTools {
            entries: vec![PlatformEntry {
                key,
                config,
                client,
                unprefixed: definition.unprefixed_tools,
            }],
            catalog: OnceCell::new(),
            session_id: self.scope_id().to_string(),
            working_dir: self.working_dir().map(Path::to_path_buf),
        });
        self
    }

    pub async fn platform_tools(&self) -> Vec<Tool> {
        self.platform_catalog()
            .await
            .iter()
            .map(|item| item.tool.clone())
            .collect()
    }

    pub async fn tools(&self) -> Vec<Tool> {
        let mut tools = self.platform_tools().await;
        let mut names: std::collections::HashSet<_> =
            tools.iter().map(|tool| tool.name.to_string()).collect();
        tools.extend(
            self.mcp
                .tools()
                .await
                .into_iter()
                .filter(|tool| names.insert(tool.name.to_string())),
        );
        tools
    }

    pub async fn tools_for(&self, extension: &str) -> Vec<Tool> {
        let key = name_to_key(extension);
        self.tools()
            .await
            .into_iter()
            .filter(|tool| get_tool_owner(tool).as_deref() == Some(&key))
            .collect()
    }

    pub async fn tools_excluding(&self, extension: &str) -> Vec<Tool> {
        let key = name_to_key(extension);
        self.tools()
            .await
            .into_iter()
            .filter(|tool| get_tool_owner(tool).as_deref() != Some(&key))
            .collect()
    }

    pub fn configs(&self) -> Vec<ExtensionConfig> {
        self.platform
            .entries
            .iter()
            .map(|entry| entry.config.clone())
            .chain(self.mcp.configs())
            .collect()
    }

    pub fn is_enabled(&self, extension: &str) -> bool {
        let key = name_to_key(extension);
        self.platform.entries.iter().any(|entry| entry.key == key) || self.mcp.is_enabled(extension)
    }

    pub fn enabled_names(&self) -> Vec<String> {
        self.platform
            .entries
            .iter()
            .map(|entry| entry.key.clone())
            .chain(
                self.mcp
                    .configs()
                    .iter()
                    .map(|registration| registration.key()),
            )
            .collect()
    }

    pub async fn start(&self) -> Vec<ExtensionLoadResult> {
        let mut results = self.mcp.start().await;
        results.extend(
            self.platform
                .entries
                .iter()
                .map(|entry| ExtensionLoadResult {
                    name: entry.config.name(),
                    success: true,
                    error: None,
                }),
        );
        results
    }

    pub async fn instructions(&self) -> Vec<ExtensionInfo> {
        let mut infos = self.mcp.instructions().await;
        infos.extend(self.platform.instructions().await);
        infos
    }

    pub async fn moim(&self) -> Vec<String> {
        let mut parts = Vec::new();
        for entry in &self.platform.entries {
            if let Some(part) = entry.client.get_moim(self.scope_id()).await {
                parts.push(part);
            }
        }
        parts
    }

    pub async fn call(
        &self,
        tool_call: CallToolRequestParams,
        request: CallRequest,
        cancellation_token: CancellationToken,
        services: &Arc<StateMachineServices>,
    ) -> Result<ToolCallResult, ErrorData> {
        let catalog = self.platform_catalog().await;
        let item = catalog
            .iter()
            .find(|item| item.tool.name == tool_call.name)
            .or_else(|| {
                let owners: Vec<_> = catalog
                    .iter()
                    .map(|item| (item.tool.name.as_ref(), get_tool_owner(&item.tool)))
                    .collect();
                let name = recover_mangled_tool_name(
                    &tool_call.name,
                    owners.iter().map(|(name, owner)| (*name, owner.as_deref())),
                )?;
                catalog.iter().find(|item| item.tool.name.as_ref() == name)
            });
        let result = match item {
            Some(item) => self.platform.call(
                item,
                tool_call,
                request,
                cancellation_token,
                Arc::new(self.clone()),
                Arc::clone(services),
            ),
            None => {
                self.mcp
                    .call(tool_call, request, cancellation_token)
                    .await?
            }
        };
        Ok(services.applying_mutation(result, self.scope_id()))
    }

    pub async fn list_tools_from_extension(
        &self,
        extension: &str,
        cancellation: CancellationToken,
    ) -> Result<rmcp::model::ListToolsResult, ErrorData> {
        if let Some(entry) = self
            .platform
            .entries
            .iter()
            .find(|entry| entry.key == name_to_key(extension))
        {
            return entry
                .client
                .list_tools(self.scope_id())
                .await
                .map(rmcp::model::ListToolsResult::with_all_items)
                .map_err(|error| {
                    ErrorData::new(ErrorCode::INTERNAL_ERROR, error.to_string(), None)
                });
        }
        self.mcp
            .list_tools_from_extension(extension, cancellation)
            .await
    }

    pub async fn read_resource(
        &self,
        uri: &str,
        extension: &str,
        cancellation: CancellationToken,
    ) -> Result<rmcp::model::ReadResourceResult, ErrorData> {
        if let Some(entry) = self
            .platform
            .entries
            .iter()
            .find(|entry| entry.key == name_to_key(extension))
        {
            return entry
                .client
                .read_resource(self.scope_id(), uri, cancellation)
                .await
                .map_err(|error| {
                    ErrorData::new(ErrorCode::INTERNAL_ERROR, error.to_string(), None)
                });
        }
        self.mcp.read_resource(uri, extension, cancellation).await
    }

    pub async fn list_resources_result_from_extension(
        &self,
        extension: &str,
        cancellation: CancellationToken,
    ) -> Result<rmcp::model::ListResourcesResult, ErrorData> {
        if let Some(entry) = self
            .platform
            .entries
            .iter()
            .find(|entry| entry.key == name_to_key(extension))
        {
            return entry
                .client
                .list_resources(self.scope_id(), None, cancellation)
                .await
                .map_err(|error| {
                    ErrorData::new(ErrorCode::INTERNAL_ERROR, error.to_string(), None)
                });
        }
        self.mcp
            .list_resources_result_from_extension(extension, cancellation)
            .await
    }

    pub async fn read_resource_tool(
        &self,
        params: serde_json::Value,
        cancellation: CancellationToken,
    ) -> Result<Vec<rmcp::model::ContentBlock>, ErrorData> {
        let required = |name: &str| {
            params
                .get(name)
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    ErrorData::invalid_params(
                        format!("The parameter {name} must be a string"),
                        None,
                    )
                })
        };
        let uri = required("uri")?;
        let extension = required("extension_name")?;
        let result = self.read_resource(uri, extension, cancellation).await?;
        Ok(resource_contents_to_blocks(uri, result.contents))
    }

    pub async fn list_resources(
        &self,
        params: serde_json::Value,
        cancellation: CancellationToken,
    ) -> Result<Vec<rmcp::model::ContentBlock>, ErrorData> {
        let names = match params
            .get("extension_name")
            .and_then(serde_json::Value::as_str)
        {
            Some(name) => vec![name.to_string()],
            None => self
                .instructions()
                .await
                .into_iter()
                .filter(|info| info.has_resources)
                .map(|info| info.name)
                .collect(),
        };
        let mut content = Vec::new();
        for name in names {
            let result = self
                .list_resources_result_from_extension(&name, cancellation.clone())
                .await;
            match result {
                Ok(result) => content.push(rmcp::model::ContentBlock::text(
                    result
                        .resources
                        .into_iter()
                        .map(|resource| {
                            format!("{name} - {}, uri: ({})", resource.name, resource.uri)
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                )),
                Err(error) if params.get("extension_name").is_some() => return Err(error),
                Err(_) => {}
            }
        }
        Ok(content)
    }

    pub async fn ui_resources(&self) -> Vec<(String, rmcp::model::Resource)> {
        let mut resources = self.mcp.ui_resources().await;
        for entry in &self.platform.entries {
            if let Ok(result) = entry
                .client
                .list_resources(self.scope_id(), None, CancellationToken::new())
                .await
            {
                resources.extend(
                    result
                        .resources
                        .into_iter()
                        .filter(|resource| resource.uri.starts_with("ui://"))
                        .map(|resource| (entry.key.clone(), resource)),
                );
            }
        }
        resources
    }
}

impl PlatformTools {
    async fn build_catalog(&self, has_resources: bool) -> Vec<PlatformTool> {
        let mut catalog = Vec::new();
        let mut names = std::collections::HashSet::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let Ok(tools) = entry.client.list_tools(&self.session_id).await else {
                continue;
            };
            for mut tool in tools {
                let server_name = tool.name.to_string();
                let available = match &entry.config {
                    ExtensionConfig::Builtin {
                        available_tools, ..
                    }
                    | ExtensionConfig::Platform {
                        available_tools, ..
                    } => available_tools,
                    _ => unreachable!(),
                };
                if !available.is_empty() && !available.contains(&server_name) {
                    continue;
                }
                if entry.key == "extensionmanager"
                    && !has_resources
                    && matches!(server_name.as_str(), "list_resources" | "read_resource")
                {
                    continue;
                }
                if !entry.unprefixed {
                    tool.name = format!("{}__{}", entry.key, server_name).into();
                }
                let mut meta = tool.meta.take().map(|meta| meta.0).unwrap_or_default();
                meta.insert("goose_extension".to_string(), entry.key.clone().into());
                tool.meta = Some(MetaObject(meta));
                let mut schema = (*tool.input_schema).clone();
                if crate::agents::tool_schema_normalize::normalize_input_schema(&mut schema) {
                    tool.input_schema = Arc::new(schema);
                }
                if names.insert(tool.name.to_string()) {
                    catalog.push(PlatformTool {
                        tool,
                        server_name,
                        entry: index,
                    });
                }
            }
        }
        catalog
    }

    pub(crate) async fn instructions(&self) -> Vec<ExtensionInfo> {
        let mut infos = Vec::new();
        let directory = self.working_dir.as_deref().unwrap_or(Path::new(""));
        for entry in &self.entries {
            let instructions = entry
                .client
                .get_instructions(&self.session_id, directory)
                .await
                .unwrap_or_default();
            infos.push(ExtensionInfo::new(
                &entry.key,
                &instructions.replace("{{WORKING_DIR}}", &directory.to_string_lossy()),
                entry
                    .client
                    .get_info()
                    .is_some_and(|info| info.capabilities.resources.is_some()),
            ));
        }
        infos
    }

    fn call(
        &self,
        item: &PlatformTool,
        tool_call: CallToolRequestParams,
        request: CallRequest,
        cancellation_token: CancellationToken,
        snapshot: Arc<ToolSnapshot>,
        services: Arc<StateMachineServices>,
    ) -> ToolCallResult {
        let client = Arc::clone(&self.entries[item.entry].client);
        let (sender, receiver) = tokio::sync::mpsc::channel(32);
        let emitter = request
            .notification_emitter
            .unwrap_or_else(|| ToolCallNotificationEmitter::new(sender));
        let context = ToolCallContext::new(
            self.session_id.clone(),
            self.working_dir.clone(),
            request.tool_call_id,
        )
        .with_container(request.container)
        .with_tool_snapshot(snapshot)
        .with_services(services)
        .with_notification_emitter(emitter);
        let server_name = item.server_name.clone();
        ToolCallResult {
            result: Box::new(
                async move {
                    client
                        .call_tool(
                            &context,
                            &server_name,
                            tool_call.arguments,
                            cancellation_token,
                        )
                        .await
                        .map_err(|error| match error {
                            rmcp::ServiceError::McpError(error) => error,
                            error => {
                                ErrorData::new(ErrorCode::INTERNAL_ERROR, error.to_string(), None)
                            }
                        })
                }
                .boxed(),
            ),
            notification_stream: Some(Box::new(tokio_stream::wrappers::ReceiverStream::new(
                receiver,
            ))),
            action_required_stream: None,
        }
    }

    pub(crate) async fn prepare(
        &self,
        snapshot: &Arc<ToolSnapshot>,
        requests: Vec<crate::conversation::message::ToolRequest>,
        session: &crate::session::Session,
        cancellation: CancellationToken,
        services: &Arc<StateMachineServices>,
    ) -> Vec<(crate::conversation::message::ToolRequest, ToolCallResult)> {
        let catalog = snapshot.platform_catalog().await;
        requests
            .into_iter()
            .filter_map(|request| {
                let call = request.tool_call.as_ref().ok()?;
                let item = catalog.iter().find(|item| item.tool.name == call.name)?;
                let result = self.call(
                    item,
                    call.clone(),
                    CallRequest::new(request.id.clone()).with_container(session.container.clone()),
                    cancellation.clone(),
                    snapshot.clone(),
                    Arc::clone(services),
                );
                Some((request, services.applying_mutation(result, &session.id)))
            })
            .collect()
    }
}

const DEFAULT_BLOB_MIME_TYPE: &str = "application/octet-stream";
const SUPPORTED_IMAGE_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];
// Matches the 20 MiB image limit used by developer/image.rs and oi-kit-provider-types/src/images.rs.
const MAX_IMAGE_BLOB_BYTES: u64 = 20 * 1024 * 1024;

fn normalize_mime_type(mime_type: Option<&str>) -> String {
    mime_type
        .and_then(|mime| mime.split(';').next())
        .map(str::trim)
        .filter(|mime| !mime.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| DEFAULT_BLOB_MIME_TYPE.to_string())
}

fn decoded_base64_len(data: &str) -> std::io::Result<u64> {
    let mut decoder = base64::read::DecoderReader::new(
        data.as_bytes(),
        &base64::engine::general_purpose::STANDARD,
    );
    std::io::copy(&mut decoder, &mut std::io::sink())
}

fn resource_contents_to_blocks(
    requested_uri: &str,
    contents: Vec<rmcp::model::ResourceContents>,
) -> Vec<rmcp::model::ContentBlock> {
    resource_contents_to_blocks_with_limit(requested_uri, contents, MAX_IMAGE_BLOB_BYTES)
}

fn resource_contents_to_blocks_with_limit(
    requested_uri: &str,
    contents: Vec<rmcp::model::ResourceContents>,
    max_image_bytes: u64,
) -> Vec<rmcp::model::ContentBlock> {
    contents
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ResourceContents::TextResourceContents { text, .. } => Some(
                rmcp::model::ContentBlock::text(format!("{requested_uri}\n\n{text}")),
            ),
            rmcp::model::ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob,
                ..
            } => {
                let mime = normalize_mime_type(mime_type.as_deref());
                let Ok(decoded_len) = decoded_base64_len(&blob) else {
                    return Some(rmcp::model::ContentBlock::text(format!(
                        "[Binary resource could not be decoded (invalid base64): {uri} ({mime})]"
                    )));
                };
                if SUPPORTED_IMAGE_MIME_TYPES.contains(&mime.as_str()) {
                    if decoded_len <= max_image_bytes {
                        Some(rmcp::model::ContentBlock::image(blob, mime))
                    } else {
                        Some(rmcp::model::ContentBlock::text(format!(
                            "[Image resource omitted (too large): {uri} ({mime}, {decoded_len} bytes, limit {max_image_bytes} bytes)]"
                        )))
                    }
                } else {
                    Some(rmcp::model::ContentBlock::text(format!(
                        "[Binary resource: {uri} ({mime}, {decoded_len} bytes)]"
                    )))
                }
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use rmcp::model::ResourceContents;

    const SMALL_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

    #[test]
    fn png_blob_returns_image_content_block() {
        let blocks = resource_contents_to_blocks(
            "file:///requested.png",
            vec![ResourceContents::BlobResourceContents {
                uri: "file:///actual.png".to_string(),
                mime_type: Some("image/png".to_string()),
                blob: SMALL_PNG_B64.to_string(),
                meta: None,
            }],
        );

        assert_eq!(blocks.len(), 1);
        let image = blocks[0].as_image().expect("expected image block");
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(image.data, SMALL_PNG_B64);
    }

    #[test]
    fn supported_image_mime_types_normalize_case_and_parameters() {
        let payload = base64::engine::general_purpose::STANDARD.encode(b"img-bytes");
        let cases = [
            ("IMAGE/PNG", "image/png"),
            ("image/jpeg; charset=binary", "image/jpeg"),
            ("Image/Gif", "image/gif"),
            ("image/webp; foo=bar", "image/webp"),
        ];

        for (raw_mime, expected_mime) in cases {
            let blocks = resource_contents_to_blocks(
                "resource://img",
                vec![ResourceContents::BlobResourceContents {
                    uri: "resource://img".to_string(),
                    mime_type: Some(raw_mime.to_string()),
                    blob: payload.clone(),
                    meta: None,
                }],
            );
            assert_eq!(blocks.len(), 1);
            let image = blocks[0].as_image().expect("expected image block");
            assert_eq!(image.mime_type, expected_mime);
            assert_eq!(image.data, payload);
        }
    }

    #[test]
    fn non_image_blob_returns_placeholder_with_item_uri_mime_and_decoded_size() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"hello");
        let blocks = resource_contents_to_blocks(
            "file:///requested.bin",
            vec![ResourceContents::BlobResourceContents {
                uri: "file:///returned/report.pdf".to_string(),
                mime_type: Some("application/pdf".to_string()),
                blob: encoded.clone(),
                meta: None,
            }],
        );

        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].as_image().is_none());
        let text = &blocks[0].as_text().expect("expected text placeholder").text;
        assert!(text.contains("file:///returned/report.pdf"));
        assert!(!text.contains("file:///requested.bin"));
        assert!(text.contains("application/pdf"));
        assert!(text.contains("5 bytes"));
        assert!(!text.contains(&encoded));
    }

    #[test]
    fn blob_without_mime_type_uses_default_mime() {
        let encoded = base64::engine::general_purpose::STANDARD.encode([0u8, 1, 2]);
        for mime_type in [None, Some(String::new()), Some("   ".to_string())] {
            let blocks = resource_contents_to_blocks(
                "file:///req",
                vec![ResourceContents::BlobResourceContents {
                    uri: "file:///opaque.bin".to_string(),
                    mime_type,
                    blob: encoded.clone(),
                    meta: None,
                }],
            );

            assert_eq!(blocks.len(), 1);
            let text = &blocks[0].as_text().expect("expected text placeholder").text;
            assert!(text.contains("file:///opaque.bin"));
            assert!(text.contains(DEFAULT_BLOB_MIME_TYPE));
            assert!(text.contains("3 bytes"));
        }
    }

    #[test]
    fn mixed_text_and_blobs_preserve_text_format_and_order() {
        let pdf_b64 = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.7");
        let blocks = resource_contents_to_blocks(
            "bundle://root",
            vec![
                ResourceContents::TextResourceContents {
                    uri: "bundle://part-1.txt".to_string(),
                    mime_type: Some("text/plain".to_string()),
                    text: "first text".to_string(),
                    meta: None,
                },
                ResourceContents::BlobResourceContents {
                    uri: "bundle://part-2.png".to_string(),
                    mime_type: Some("image/png".to_string()),
                    blob: SMALL_PNG_B64.to_string(),
                    meta: None,
                },
                ResourceContents::BlobResourceContents {
                    uri: "bundle://part-3.pdf".to_string(),
                    mime_type: Some("application/pdf".to_string()),
                    blob: pdf_b64,
                    meta: None,
                },
                ResourceContents::TextResourceContents {
                    uri: "bundle://part-4.txt".to_string(),
                    mime_type: Some("text/plain".to_string()),
                    text: "last text".to_string(),
                    meta: None,
                },
            ],
        );

        assert_eq!(blocks.len(), 4);
        assert_eq!(
            blocks[0].as_text().expect("text 0").text,
            "bundle://root\n\nfirst text"
        );
        let image = blocks[1].as_image().expect("image 1");
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(image.data, SMALL_PNG_B64);
        let placeholder = &blocks[2].as_text().expect("placeholder 2").text;
        assert!(placeholder.contains("bundle://part-3.pdf"));
        assert!(placeholder.contains("application/pdf"));
        assert!(placeholder.contains("8 bytes"));
        assert_eq!(
            blocks[3].as_text().expect("text 3").text,
            "bundle://root\n\nlast text"
        );
    }

    #[test]
    fn malformed_base64_returns_placeholder_without_panicking() {
        let cases = [
            ("not valid base64!!!", Some("image/png"), "image/png"),
            ("Zg", Some("application/pdf"), "application/pdf"),
            ("====", None, DEFAULT_BLOB_MIME_TYPE),
        ];

        for (bad_blob, mime_type, expected_mime) in cases {
            let blocks = resource_contents_to_blocks(
                "file:///req",
                vec![ResourceContents::BlobResourceContents {
                    uri: "file:///corrupt.bin".to_string(),
                    mime_type: mime_type.map(str::to_string),
                    blob: bad_blob.to_string(),
                    meta: None,
                }],
            );

            assert_eq!(blocks.len(), 1);
            assert!(blocks[0].as_image().is_none());
            let text = &blocks[0].as_text().expect("expected text placeholder").text;
            assert!(text.contains("file:///corrupt.bin"));
            assert!(text.contains(expected_mime));
            assert!(text.contains("could not be decoded"));
            assert!(!text.contains(bad_blob));
        }
    }

    #[test]
    fn oversized_image_blob_returns_placeholder_instead_of_image() {
        let at_limit = base64::engine::general_purpose::STANDARD.encode(b"12345678");
        let over_limit = base64::engine::general_purpose::STANDARD.encode(b"123456789");

        let accepted = resource_contents_to_blocks_with_limit(
            "file:///req",
            vec![ResourceContents::BlobResourceContents {
                uri: "file:///ok.png".to_string(),
                mime_type: Some("image/png".to_string()),
                blob: at_limit.clone(),
                meta: None,
            }],
            8,
        );
        assert_eq!(accepted.len(), 1);
        let image = accepted[0].as_image().expect("image at limit");
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(image.data, at_limit);

        let rejected = resource_contents_to_blocks_with_limit(
            "file:///req",
            vec![ResourceContents::BlobResourceContents {
                uri: "file:///huge.png".to_string(),
                mime_type: Some("image/png".to_string()),
                blob: over_limit.clone(),
                meta: None,
            }],
            8,
        );
        assert_eq!(rejected.len(), 1);
        assert!(rejected[0].as_image().is_none());
        let text = &rejected[0]
            .as_text()
            .expect("expected text placeholder")
            .text;
        assert!(text.contains("file:///huge.png"));
        assert!(text.contains("image/png"));
        assert!(text.contains("9 bytes"));
        assert!(text.contains("8 bytes"));
        assert!(!text.contains(&over_limit));
    }
}
