use crate::agents::platform_extensions::MANAGE_EXTENSIONS_TOOL_NAME_COMPLETE;
use crate::agents::provider_manager::ProviderManager;
use crate::agents::{SessionAttachments, ATTACHMENT_ID_PARAM, READ_ATTACHMENT_TOOL_NAME};
use crate::config::permission::PermissionLevel;
use crate::config::{GooseMode, PermissionManager};
use crate::conversation::message::{Message, ToolRequest};
use crate::permission::permission_judge::{detect_read_only_requests, PermissionCheckResult};
use crate::tool_inspection::{InspectionAction, InspectionResult, ToolInspector};
use anyhow::Result;
use async_trait::async_trait;
use rmcp::model::Tool;
use std::collections::HashSet;
use std::sync::{Arc, RwLock};

/// Permission Inspector that handles tool permission checking
pub struct PermissionInspector {
    pub permission_manager: Arc<PermissionManager>,
    providers: Arc<ProviderManager>,
    session_manager: Arc<crate::session::SessionManager>,
    attachments: Arc<SessionAttachments>,
    readonly_tools: RwLock<HashSet<String>>,
}

fn is_session_attachment_read(
    attachments: &SessionAttachments,
    session_id: &str,
    tool_call: &rmcp::model::CallToolRequestParams,
) -> bool {
    if tool_call.name.as_ref() != READ_ATTACHMENT_TOOL_NAME {
        return false;
    }
    let Some(attachment_id) = tool_call
        .arguments
        .as_ref()
        .and_then(|arguments| arguments.get(ATTACHMENT_ID_PARAM))
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    attachments.contains(session_id, attachment_id)
}

fn cache_non_readonly_decision(
    permission_manager: &PermissionManager,
    candidate: &ToolRequest,
    is_readonly: bool,
) {
    if is_readonly {
        return;
    }
    if let Ok(tool_call) = &candidate.tool_call {
        permission_manager
            .update_smart_approve_permission(&tool_call.name, PermissionLevel::AskBefore);
    }
}

impl PermissionInspector {
    pub fn new(
        permission_manager: Arc<PermissionManager>,
        providers: Arc<ProviderManager>,
        session_manager: Arc<crate::session::SessionManager>,
        attachments: Arc<SessionAttachments>,
    ) -> Self {
        Self {
            permission_manager,
            providers,
            session_manager,
            attachments,
            readonly_tools: RwLock::new(HashSet::new()),
        }
    }

    // readonly_tools is per-agent to avoid concurrent session clobbering; write-annotated
    // tools are cached globally via PermissionManager.
    pub fn apply_tool_annotations(&self, tools: &[Tool]) {
        let mut readonly_annotated = HashSet::new();
        for tool in tools {
            let Some(anns) = &tool.annotations else {
                continue;
            };
            if anns.read_only_hint == Some(true) {
                readonly_annotated.insert(tool.name.to_string());
            }
        }
        *self.readonly_tools.write().unwrap() = readonly_annotated;
        self.permission_manager.apply_tool_annotations(tools);
    }

    pub fn is_readonly_annotated_tool(&self, tool_name: &str) -> bool {
        self.readonly_tools.read().unwrap().contains(tool_name)
    }

    /// Process inspection results into permission decisions
    /// This method takes all inspection results and converts them into a PermissionCheckResult
    /// that can be used by the agent to determine which tools to approve, deny, or ask for approval
    pub fn process_inspection_results(
        &self,
        remaining_requests: &[ToolRequest],
        inspection_results: &[InspectionResult],
    ) -> PermissionCheckResult {
        use crate::tool_inspection::apply_inspection_results_to_permissions;

        // Start with permission inspector's decisions as the baseline
        let mut permission_check_result = PermissionCheckResult {
            approved: vec![],
            needs_approval: vec![],
            denied: vec![],
        };

        // Apply permission inspector results first (baseline behavior)
        let permission_results: Vec<_> = inspection_results
            .iter()
            .filter(|result| result.inspector_name == "permission")
            .collect();

        for request in remaining_requests {
            // Find the permission decision for this request
            if let Some(permission_result) = permission_results
                .iter()
                .find(|result| result.tool_request_id == request.id)
            {
                match permission_result.action {
                    InspectionAction::Allow => {
                        permission_check_result.approved.push(request.clone());
                    }
                    InspectionAction::Deny => {
                        permission_check_result.denied.push(request.clone());
                    }
                    InspectionAction::RequireApproval(_) => {
                        permission_check_result.needs_approval.push(request.clone());
                    }
                }
            } else {
                // If no permission result found, default to needs approval for safety
                permission_check_result.needs_approval.push(request.clone());
            }
        }

        // Apply security and other inspector results as overrides
        let non_permission_results: Vec<_> = inspection_results
            .iter()
            .filter(|result| result.inspector_name != "permission")
            .cloned()
            .collect();

        if !non_permission_results.is_empty() {
            permission_check_result = apply_inspection_results_to_permissions(
                permission_check_result,
                &non_permission_results,
            );
        }

        permission_check_result
    }
}

#[async_trait]
impl ToolInspector for PermissionInspector {
    fn name(&self) -> &'static str {
        "permission"
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    async fn inspect(
        &self,
        session_id: &str,
        tool_requests: &[ToolRequest],
        _messages: &[Message],
        goose_mode: GooseMode,
    ) -> Result<Vec<InspectionResult>> {
        let mut results = Vec::new();
        let permission_manager = &self.permission_manager;
        let mut llm_detect_candidates: Vec<&ToolRequest> = Vec::new();

        for request in tool_requests {
            if let Ok(tool_call) = &request.tool_call {
                let tool_name = &tool_call.name;
                let attachment_read =
                    is_session_attachment_read(&self.attachments, session_id, tool_call);

                let action = match goose_mode {
                    GooseMode::Auto => InspectionAction::Allow,
                    GooseMode::Approve | GooseMode::SmartApprove => {
                        // 1. Check user-defined permission first
                        if let Some(level) = permission_manager.get_user_permission(tool_name) {
                            match level {
                                PermissionLevel::AlwaysAllow => InspectionAction::Allow,
                                PermissionLevel::NeverAllow => InspectionAction::Deny,
                                PermissionLevel::AskBefore => {
                                    InspectionAction::RequireApproval(None)
                                }
                            }
                        // 2. Reading a file the user attached in this session needs no second consent;
                        // read-only annotated tools are allowed in SmartApprove mode.
                        } else if attachment_read
                            || (goose_mode == GooseMode::SmartApprove
                                && self.is_readonly_annotated_tool(tool_name))
                        {
                            InspectionAction::Allow
                        // 3. Special case for extension management
                        } else if tool_name == MANAGE_EXTENSIONS_TOOL_NAME_COMPLETE {
                            InspectionAction::RequireApproval(Some(
                                "Extension management requires approval for security".to_string(),
                            ))
                        // 4. Defer to LLM detection (SmartApprove, uncached or legacy cached allow)
                        } else if goose_mode == GooseMode::SmartApprove
                            && matches!(
                                permission_manager.get_smart_approve_permission(tool_name),
                                None | Some(PermissionLevel::AlwaysAllow)
                            )
                        {
                            llm_detect_candidates.push(request);
                            continue;
                        // 5. Default: require approval for unknown tools
                        } else {
                            InspectionAction::RequireApproval(None)
                        }
                    }
                };

                let reason = match &action {
                    InspectionAction::Allow => {
                        if goose_mode == GooseMode::Auto {
                            "Auto mode - all tools approved".to_string()
                        } else if attachment_read {
                            "User attached this file in this session".to_string()
                        } else if self.is_readonly_annotated_tool(tool_name) {
                            "Tool annotated as read-only".to_string()
                        } else {
                            "User permission allows this tool".to_string()
                        }
                    }
                    InspectionAction::Deny => "User permission denies this tool".to_string(),
                    InspectionAction::RequireApproval(_) => {
                        if tool_name == MANAGE_EXTENSIONS_TOOL_NAME_COMPLETE {
                            "Extension management requires user approval".to_string()
                        } else {
                            "Tool requires user approval".to_string()
                        }
                    }
                };

                results.push(InspectionResult {
                    tool_request_id: request.id.clone(),
                    action,
                    reason,
                    confidence: 1.0, // Permission decisions are definitive
                    inspector_name: self.name().to_string(),
                    finding_id: None,
                });
            }
        }

        // LLM-based read-only detection for deferred SmartApprove candidates
        if !llm_detect_candidates.is_empty() {
            let provider = match self.session_manager.get_session(session_id, false).await {
                Ok(session) => self.providers.provider_for(&session).await.ok(),
                Err(_) => None,
            };
            let detected_request_ids: HashSet<String> = match provider {
                Some(provider) => detect_read_only_requests(
                    provider,
                    &self.session_manager,
                    session_id,
                    llm_detect_candidates.to_vec(),
                )
                .await
                .into_iter()
                .collect(),
                None => Default::default(),
            };

            for candidate in &llm_detect_candidates {
                let is_readonly = detected_request_ids.contains(&candidate.id);

                cache_non_readonly_decision(permission_manager, candidate, is_readonly);

                results.push(InspectionResult {
                    tool_request_id: candidate.id.clone(),
                    action: if is_readonly {
                        InspectionAction::Allow
                    } else {
                        InspectionAction::RequireApproval(None)
                    },
                    reason: if is_readonly {
                        "LLM detected as read-only".to_string()
                    } else {
                        "Tool requires user approval".to_string()
                    },
                    confidence: 1.0, // Permission decisions are definitive
                    inspector_name: self.name().to_string(),
                    finding_id: None,
                });
            }
        }

        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::CallToolRequestParams;
    use rmcp::object;
    use std::sync::Arc;
    use test_case::test_case;

    async fn inspect_tool(
        mode: GooseMode,
        smart_approved: bool,
        user_permission: Option<PermissionLevel>,
        smart_approve_cache: Option<PermissionLevel>,
    ) -> (InspectionAction, Option<PermissionLevel>) {
        let pm = Arc::new(PermissionManager::new(tempfile::tempdir().unwrap().keep()));
        if let Some(level) = user_permission {
            pm.update_user_permission("tool", level);
        }
        if let Some(level) = smart_approve_cache {
            pm.update_smart_approve_permission("tool", level);
        }
        let session_manager = Arc::new(crate::session::SessionManager::new(
            tempfile::tempdir().unwrap().keep(),
        ));
        let inspector = PermissionInspector::new(
            Arc::clone(&pm),
            Default::default(),
            session_manager,
            Arc::new(SessionAttachments::new()),
        );
        if smart_approved {
            *inspector.readonly_tools.write().unwrap() = ["tool".to_string()].into_iter().collect();
        }
        let req = ToolRequest {
            id: "req".into(),
            tool_call: Ok(CallToolRequestParams::new("tool").with_arguments(object!({}))),
            metadata: None,
            tool_meta: None,
        };
        let mut results = inspector
            .inspect(goose_test_support::TEST_SESSION_ID, &[req], &[], mode)
            .await
            .unwrap();

        (
            results.remove(0).action,
            pm.get_smart_approve_permission("tool"),
        )
    }

    #[test_case(GooseMode::Auto, false, None, InspectionAction::Allow; "auto_allows")]
    #[test_case(GooseMode::SmartApprove, true, None, InspectionAction::Allow; "smart_approve_annotation_allows")]
    #[test_case(GooseMode::SmartApprove, false, Some(PermissionLevel::AlwaysAllow), InspectionAction::RequireApproval(None); "smart_approve_ignores_legacy_cached_allow")]
    #[test_case(GooseMode::SmartApprove, false, Some(PermissionLevel::AskBefore), InspectionAction::RequireApproval(None); "smart_approve_cached_ask")]
    #[test_case(GooseMode::SmartApprove, false, None, InspectionAction::RequireApproval(None); "smart_approve_unknown_defers")]
    #[test_case(GooseMode::Approve, false, None, InspectionAction::RequireApproval(None); "approve_requires_approval")]
    #[test_case(GooseMode::Approve, false, Some(PermissionLevel::AlwaysAllow), InspectionAction::RequireApproval(None); "approve_ignores_cache")]
    #[test_case(GooseMode::Approve, true, None, InspectionAction::RequireApproval(None); "approve_ignores_annotation")]
    #[tokio::test]
    async fn test_inspect_action(
        mode: GooseMode,
        smart_approved: bool,
        cache: Option<PermissionLevel>,
        expected: InspectionAction,
    ) {
        let (action, _) = inspect_tool(mode, smart_approved, None, cache).await;
        assert_eq!(action, expected);
    }

    #[test_case(PermissionLevel::AlwaysAllow, InspectionAction::Allow; "explicit_allow")]
    #[test_case(PermissionLevel::AskBefore, InspectionAction::RequireApproval(None); "explicit_ask")]
    #[test_case(PermissionLevel::NeverAllow, InspectionAction::Deny; "explicit_deny")]
    #[tokio::test]
    async fn smart_approve_preserves_user_permission_over_legacy_cache(
        user_permission: PermissionLevel,
        expected: InspectionAction,
    ) {
        let (action, cache) = inspect_tool(
            GooseMode::SmartApprove,
            false,
            Some(user_permission),
            Some(PermissionLevel::AlwaysAllow),
        )
        .await;

        assert_eq!(action, expected);
        assert_eq!(cache, Some(PermissionLevel::AlwaysAllow));
    }

    #[tokio::test]
    async fn smart_approve_rejudges_legacy_cached_allow() {
        let (action, cache) = inspect_tool(
            GooseMode::SmartApprove,
            false,
            None,
            Some(PermissionLevel::AlwaysAllow),
        )
        .await;

        assert_eq!(action, InspectionAction::RequireApproval(None));
        assert_eq!(cache, Some(PermissionLevel::AskBefore));
    }

    #[test]
    fn smart_approve_only_caches_negative_name_wide_decisions() {
        let pm = PermissionManager::new(tempfile::tempdir().unwrap().keep());
        let req = ToolRequest {
            id: "read-request".into(),
            tool_call: Ok(
                CallToolRequestParams::new("multipurpose").with_arguments(object!({
                    "command": "view status",
                })),
            ),
            metadata: None,
            tool_meta: None,
        };

        cache_non_readonly_decision(&pm, &req, true);
        assert_eq!(pm.get_smart_approve_permission("multipurpose"), None);

        cache_non_readonly_decision(&pm, &req, false);
        assert_eq!(
            pm.get_smart_approve_permission("multipurpose"),
            Some(PermissionLevel::AskBefore)
        );
    }

    fn attach_file(
        attachments: &SessionAttachments,
        session_id: &str,
        content: &str,
    ) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("attached.txt");
        std::fs::write(&path, content).unwrap();
        let grant = attachments
            .attach(session_id, "attached.txt", &path)
            .unwrap();
        (dir, grant.id.clone())
    }

    async fn inspect_request(
        mode: GooseMode,
        session_id: &str,
        attachments: Arc<SessionAttachments>,
        tool_name: &str,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> InspectionResult {
        let pm = Arc::new(PermissionManager::new(tempfile::tempdir().unwrap().keep()));
        let session_manager = Arc::new(crate::session::SessionManager::new(
            tempfile::tempdir().unwrap().keep(),
        ));
        let inspector =
            PermissionInspector::new(pm, Default::default(), session_manager, attachments);
        let req = ToolRequest {
            id: "req".into(),
            tool_call: Ok(
                CallToolRequestParams::new(tool_name.to_string()).with_arguments(arguments)
            ),
            metadata: None,
            tool_meta: None,
        };
        let mut results = inspector
            .inspect(session_id, &[req], &[], mode)
            .await
            .unwrap();
        results.remove(0)
    }

    fn read_attachment_arguments(
        attachment_id: &str,
    ) -> serde_json::Map<String, serde_json::Value> {
        let mut arguments = serde_json::Map::new();
        arguments.insert(
            ATTACHMENT_ID_PARAM.to_string(),
            serde_json::Value::String(attachment_id.to_string()),
        );
        arguments
    }

    #[tokio::test]
    async fn approve_mode_allows_reading_an_attached_file_in_its_session() {
        let attachments = Arc::new(SessionAttachments::new());
        let (_dir, id) = attach_file(&attachments, "session-a", "attached contents");

        let result = inspect_request(
            GooseMode::Approve,
            "session-a",
            Arc::clone(&attachments),
            READ_ATTACHMENT_TOOL_NAME,
            read_attachment_arguments(&id),
        )
        .await;

        assert_eq!(result.action, InspectionAction::Allow);
        assert_eq!(result.reason, "User attached this file in this session");
    }

    #[tokio::test]
    async fn smart_approve_allows_reading_an_attached_file_without_approval() {
        let attachments = Arc::new(SessionAttachments::new());
        let (_dir, id) = attach_file(&attachments, "session-a", "attached contents");

        let result = inspect_request(
            GooseMode::SmartApprove,
            "session-a",
            Arc::clone(&attachments),
            READ_ATTACHMENT_TOOL_NAME,
            read_attachment_arguments(&id),
        )
        .await;

        assert_eq!(result.action, InspectionAction::Allow);
        assert_eq!(result.reason, "User attached this file in this session");
    }

    #[tokio::test]
    async fn approve_mode_requires_approval_for_an_unknown_attachment_id() {
        let attachments = Arc::new(SessionAttachments::new());

        let result = inspect_request(
            GooseMode::Approve,
            "session-a",
            Arc::clone(&attachments),
            READ_ATTACHMENT_TOOL_NAME,
            read_attachment_arguments("att_unknown"),
        )
        .await;

        assert_eq!(result.action, InspectionAction::RequireApproval(None));
    }

    #[tokio::test]
    async fn approve_mode_requires_approval_for_a_missing_attachment_id() {
        let attachments = Arc::new(SessionAttachments::new());

        let result = inspect_request(
            GooseMode::Approve,
            "session-a",
            Arc::clone(&attachments),
            READ_ATTACHMENT_TOOL_NAME,
            object!({}),
        )
        .await;

        assert_eq!(result.action, InspectionAction::RequireApproval(None));
    }

    #[tokio::test]
    async fn attachment_id_from_another_session_is_not_allowed() {
        let attachments = Arc::new(SessionAttachments::new());
        let (_dir, id) = attach_file(&attachments, "session-a", "session a contents");

        let result = inspect_request(
            GooseMode::Approve,
            "session-b",
            Arc::clone(&attachments),
            READ_ATTACHMENT_TOOL_NAME,
            read_attachment_arguments(&id),
        )
        .await;

        assert_eq!(result.action, InspectionAction::RequireApproval(None));
    }

    #[tokio::test]
    async fn cleared_session_attachment_requires_approval_again() {
        let attachments = Arc::new(SessionAttachments::new());
        let (_dir, id) = attach_file(&attachments, "session-a", "attached contents");
        attachments.clear_session("session-a");

        let result = inspect_request(
            GooseMode::Approve,
            "session-a",
            Arc::clone(&attachments),
            READ_ATTACHMENT_TOOL_NAME,
            read_attachment_arguments(&id),
        )
        .await;

        assert_eq!(result.action, InspectionAction::RequireApproval(None));
    }

    #[tokio::test]
    async fn attachment_grant_does_not_widen_to_shell_or_write() {
        let attachments = Arc::new(SessionAttachments::new());
        let (dir, _id) = attach_file(&attachments, "session-a", "attached contents");
        let path = dir.path().join("attached.txt");

        let shell = inspect_request(
            GooseMode::Approve,
            "session-a",
            Arc::clone(&attachments),
            "shell",
            serde_json::json!({ "command": format!("cat {}", path.display()) })
                .as_object()
                .unwrap()
                .clone(),
        )
        .await;
        let write = inspect_request(
            GooseMode::Approve,
            "session-a",
            Arc::clone(&attachments),
            "write",
            serde_json::json!({ "path": path.display().to_string(), "content": "changed" })
                .as_object()
                .unwrap()
                .clone(),
        )
        .await;
        let mut path_arguments = serde_json::Map::new();
        path_arguments.insert(
            ATTACHMENT_ID_PARAM.to_string(),
            serde_json::Value::String(path.display().to_string()),
        );
        let reader_with_path = inspect_request(
            GooseMode::Approve,
            "session-a",
            Arc::clone(&attachments),
            READ_ATTACHMENT_TOOL_NAME,
            path_arguments,
        )
        .await;

        assert_eq!(shell.action, InspectionAction::RequireApproval(None));
        assert_eq!(write.action, InspectionAction::RequireApproval(None));
        assert_eq!(
            reader_with_path.action,
            InspectionAction::RequireApproval(None)
        );
    }

    #[tokio::test]
    async fn user_permission_still_overrides_attachment_allow() {
        let attachments = Arc::new(SessionAttachments::new());
        let (_dir, id) = attach_file(&attachments, "session-a", "attached contents");
        let pm = Arc::new(PermissionManager::new(tempfile::tempdir().unwrap().keep()));
        pm.update_user_permission(READ_ATTACHMENT_TOOL_NAME, PermissionLevel::NeverAllow);
        let session_manager = Arc::new(crate::session::SessionManager::new(
            tempfile::tempdir().unwrap().keep(),
        ));
        let inspector =
            PermissionInspector::new(pm, Default::default(), session_manager, attachments);
        let req = ToolRequest {
            id: "req".into(),
            tool_call: Ok(CallToolRequestParams::new(READ_ATTACHMENT_TOOL_NAME)
                .with_arguments(read_attachment_arguments(&id))),
            metadata: None,
            tool_meta: None,
        };

        let mut results = inspector
            .inspect("session-a", &[req], &[], GooseMode::Approve)
            .await
            .unwrap();

        assert_eq!(results.remove(0).action, InspectionAction::Deny);
    }
}
