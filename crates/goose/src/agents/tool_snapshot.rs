use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, ErrorData, MetaObject, Tool,
};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::agents::extension::{ExtensionConfig, ExtensionInfo};
use crate::agents::extension_manager::{get_tool_owner, recover_mangled_tool_name};
use crate::agents::extension_manager::{CallRequest, ExtensionLoadResult};
use crate::agents::platform_extensions::developer;
use crate::agents::platform_extensions::developer::approved_write::{
    ApprovedWrite, EXPIRED_WRITE_APPROVAL,
};
use crate::agents::platform_extensions::PlatformExtension;
#[cfg(test)]
use crate::agents::platform_extensions::PLATFORM_EXTENSIONS;
use crate::agents::tool_execution::{ToolCallContext, ToolCallNotificationEmitter, ToolCallResult};
use crate::agents::StateMachineServices;
use crate::config::extensions::name_to_key;
use crate::config::permission::{DeferredUserAllow, PermissionManager};
#[cfg(feature = "code-mode")]
use crate::config::{permission::PermissionLevel, GooseMode};
use crate::conversation::message::ToolRequest;
#[cfg(feature = "code-mode")]
use crate::permission::shell_policy::{RuleAction, ShellPolicy, APPROVAL_PROMPT};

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

enum DispatchOrigin {
    Direct,
    #[cfg(feature = "code-mode")]
    Nested,
}

struct WriteApproval {
    destination: ApprovedWrite,
    always_allow: Option<Arc<DeferredUserAllow>>,
}

/// The platform instances and MCP lease advertised to an inference request.
#[derive(Clone)]
pub struct ToolSnapshot {
    pub mcp: crate::agents::extension_manager::McpLease,
    pub(crate) platform: Arc<PlatformTools>,
    write_approvals: Arc<Mutex<HashMap<String, WriteApproval>>>,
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
        Self {
            mcp,
            platform,
            write_approvals: Arc::default(),
        }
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

    pub(crate) async fn prepare_write_approval(
        &self,
        request_id: &str,
        call: &CallToolRequestParams,
    ) -> anyhow::Result<()> {
        if !self.is_builtin_write(call).await {
            return Ok(());
        }
        let path = call
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("path"))
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Write requires a file path"))?;
        let destination = ApprovedWrite::capture(path, self.platform.working_dir.as_deref())?;
        self.write_approvals
            .lock()
            .expect("write approvals unavailable")
            .insert(
                request_id.to_string(),
                WriteApproval {
                    destination,
                    always_allow: None,
                },
            );
        Ok(())
    }

    pub(crate) fn approved_write_path(&self, request_id: &str) -> Option<String> {
        let approvals = self
            .write_approvals
            .lock()
            .expect("write approvals unavailable");
        let path = approvals.get(request_id)?.destination.path();
        Some(
            path.to_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{:?}", path.as_os_str())),
        )
    }

    pub(crate) async fn is_builtin_shell(&self, call: &CallToolRequestParams) -> bool {
        self.platform_catalog()
            .await
            .iter()
            .any(|item| item.tool.name == call.name && self.platform.is_builtin_shell(item))
    }

    pub(crate) async fn is_builtin_write(&self, call: &CallToolRequestParams) -> bool {
        self.platform_catalog()
            .await
            .iter()
            .any(|item| item.tool.name == call.name && self.platform.is_builtin_write(item))
    }

    pub(crate) fn always_allow_approved_write(
        &self,
        request_id: &str,
        permission_manager: &PermissionManager,
    ) {
        if !self.has_write_approval(request_id) {
            return;
        }
        // Cancellation can discard the destination while the permission store lock is held.
        let allow = permission_manager.defer_user_allow("write");
        if let Some(approval) = self
            .write_approvals
            .lock()
            .expect("write approvals unavailable")
            .get_mut(request_id)
        {
            approval.always_allow = Some(allow);
        }
    }

    fn take_write_approval(&self, request_id: &str) -> Option<WriteApproval> {
        self.write_approvals
            .lock()
            .expect("write approvals unavailable")
            .remove(request_id)
    }

    pub(super) fn discard_write_approval(&self, request_id: &str) {
        drop(self.take_write_approval(request_id));
    }

    pub(super) fn clear_write_approvals(&self) {
        self.write_approvals
            .lock()
            .expect("write approvals unavailable")
            .clear();
    }

    pub(super) fn has_write_approval(&self, request_id: &str) -> bool {
        self.write_approvals
            .lock()
            .expect("write approvals unavailable")
            .contains_key(request_id)
    }

    fn call_approved_write(
        &self,
        request_id: &str,
        call: &CallToolRequestParams,
        services: &Arc<StateMachineServices>,
    ) -> ToolCallResult {
        let Some(approval) = self.take_write_approval(request_id) else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                EXPIRED_WRITE_APPROVAL,
            )]))
            .into();
        };
        let arguments = call.arguments.clone();
        let directory = self.platform.working_dir.clone();
        let services = Arc::clone(services);
        ToolCallResult {
            result: Box::new(
                async move {
                    let result = approval.destination.call(arguments, directory.as_deref());
                    if result.is_error != Some(true) {
                        if let Some(allow) = approval.always_allow {
                            services
                                .permission_manager
                                .commit_user_allow("write", allow);
                        }
                    }
                    Ok(result)
                }
                .boxed(),
            ),
            notification_stream: None,
            action_required_stream: None,
        }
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
        self.dispatch(
            tool_call,
            request,
            cancellation_token,
            services,
            DispatchOrigin::Direct,
        )
        .await
    }

    #[cfg(feature = "code-mode")]
    pub(crate) async fn call_nested(
        &self,
        tool_call: CallToolRequestParams,
        request: CallRequest,
        cancellation_token: CancellationToken,
        services: &Arc<StateMachineServices>,
    ) -> Result<ToolCallResult, ErrorData> {
        self.dispatch(
            tool_call,
            request,
            cancellation_token,
            services,
            DispatchOrigin::Nested,
        )
        .await
    }

    async fn dispatch(
        &self,
        tool_call: CallToolRequestParams,
        request: CallRequest,
        cancellation_token: CancellationToken,
        services: &Arc<StateMachineServices>,
        origin: DispatchOrigin,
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
            Some(item) => {
                match origin {
                    DispatchOrigin::Direct => {}
                    #[cfg(feature = "code-mode")]
                    DispatchOrigin::Nested => {
                        if self.platform.is_builtin_shell(item) {
                            self.check_nested_shell_policy(&tool_call, &item.tool.name, services)
                                .await?;
                        }
                    }
                }
                self.platform.call(
                    item,
                    tool_call,
                    request,
                    cancellation_token,
                    Arc::new(self.clone()),
                    Arc::clone(services),
                )
            }
            None => {
                self.mcp
                    .call(tool_call, request, cancellation_token)
                    .await?
            }
        };
        Ok(services.applying_mutation(result, self.scope_id()))
    }

    #[cfg(feature = "code-mode")]
    async fn check_nested_shell_policy(
        &self,
        tool_call: &CallToolRequestParams,
        tool_name: &str,
        services: &Arc<StateMachineServices>,
    ) -> Result<(), ErrorData> {
        let policy = services
            .tool_inspection_manager
            .shell_policy(self.scope_id());
        if matches!(*policy, ShellPolicy::Unconfigured) {
            return Ok(());
        }
        let user_permission = services.permission_manager.get_user_permission(tool_name);
        // Preserve explicit restrictive user permissions even if no rule matches.
        let Some((action, reason)) = policy
            .decision_for_call(tool_call, user_permission.as_ref())
            .or_else(|| match user_permission.as_ref() {
                Some(PermissionLevel::NeverAllow) => {
                    Some((RuleAction::Deny, "User permission denies this tool.".into()))
                }
                Some(PermissionLevel::AskBefore) => Some((RuleAction::Ask, APPROVAL_PROMPT.into())),
                _ => None,
            })
        else {
            return Ok(());
        };
        let approval_error = || {
            ErrorData::new(
                ErrorCode::INVALID_REQUEST,
                format!("{APPROVAL_PROMPT} Call the shell tool directly to request confirmation."),
                None,
            )
        };
        match action {
            RuleAction::Deny => Err(ErrorData::new(ErrorCode::INVALID_REQUEST, reason, None)),
            RuleAction::Ask => Err(approval_error()),
            RuleAction::Allow => {
                // Code Mode has no per-call confirmation UI. A policy allow
                // does not replace manual approval for an individual command.
                let session = services
                    .session_manager
                    .get_session(self.scope_id(), false)
                    .await
                    .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
                if session.goose_mode == GooseMode::Approve
                    && user_permission != Some(PermissionLevel::AlwaysAllow)
                {
                    Err(approval_error())
                } else {
                    Ok(())
                }
            }
        }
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
        Ok(self
            .read_resource(uri, extension, cancellation)
            .await?
            .contents
            .into_iter()
            .filter_map(|content| match content {
                rmcp::model::ResourceContents::TextResourceContents { text, .. } => {
                    Some(rmcp::model::ContentBlock::text(format!("{uri}\n\n{text}")))
                }
                _ => None,
            })
            .collect())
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
    fn is_builtin_shell(&self, item: &PlatformTool) -> bool {
        self.entries[item.entry].key == developer::EXTENSION_NAME && item.server_name == "shell"
    }

    fn is_builtin_write(&self, item: &PlatformTool) -> bool {
        self.entries[item.entry].key == developer::EXTENSION_NAME && item.server_name == "write"
    }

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
        requests: Vec<(ToolRequest, bool)>,
        session: &crate::session::Session,
        cancellation: CancellationToken,
        services: &Arc<StateMachineServices>,
    ) -> Vec<(ToolRequest, ToolCallResult)> {
        let catalog = snapshot.platform_catalog().await;
        requests
            .into_iter()
            .filter_map(|(request, was_prompted)| {
                let call = request.tool_call.as_ref().ok()?;
                let item = catalog.iter().find(|item| item.tool.name == call.name)?;
                let result = if was_prompted && self.is_builtin_write(item) {
                    snapshot.call_approved_write(&request.id, call, services)
                } else {
                    self.call(
                        item,
                        call.clone(),
                        CallRequest::new(request.id.clone())
                            .with_container(session.container.clone()),
                        cancellation.clone(),
                        snapshot.clone(),
                        Arc::clone(services),
                    )
                };
                Some((request, services.applying_mutation(result, &session.id)))
            })
            .collect()
    }
}
