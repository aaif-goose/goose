use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::tool_approval::{ApprovalDecision, ToolApproval};
use rmcp::model::{CallToolRequestParams, JsonObject};

use crate::agents::tool_execution::DECLINED_RESPONSE;
use crate::agents::tool_snapshot::ToolSnapshot;
use crate::agents::StateMachineServices;
use crate::config::permission::PermissionLevel;
use crate::config::GooseMode;
use crate::conversation::message::ToolRequest;
use crate::conversation::Conversation;
use crate::permission::{
    shell_policy::{RuleAction, ShellPolicy, APPROVAL_PROMPT},
    Permission,
};
use crate::session::Session;
use crate::tool_inspection::{
    get_security_finding_id_from_results, InspectionAction, InspectionResult, ToolInspectionManager,
};

const SECURITY_FINDING_ID_KEY: &str = "goose.security_finding_id";
const SCHEDULED_SHELL_APPROVAL_DENIED: &str =
    "Shell policy requires approval, which is unavailable in a scheduled run.";

pub struct GooseToolApproval<'a> {
    tool_inspection_manager: &'a ToolInspectionManager,
    tools: Arc<Mutex<Option<Arc<ToolSnapshot>>>>,
    services: Arc<StateMachineServices>,
}

impl<'a> GooseToolApproval<'a> {
    pub fn new(
        tool_inspection_manager: &'a ToolInspectionManager,
        tools: Arc<Mutex<Option<Arc<ToolSnapshot>>>>,
        services: Arc<StateMachineServices>,
    ) -> Self {
        Self {
            tool_inspection_manager,
            tools,
            services,
        }
    }
    async fn is_scheduled(&self, session: &Session) -> Result<bool> {
        if session.schedule_id.is_some() {
            return Ok(true);
        }
        let mut parent_id = session.parent_session_id.clone();
        let mut seen = HashSet::new();
        while let Some(id) = parent_id.take() {
            anyhow::ensure!(seen.insert(id.clone()), "Session ancestry contains a cycle");
            let parent = self
                .services
                .session_manager
                .get_session(&id, false)
                .await?;
            if parent.schedule_id.is_some() {
                return Ok(true);
            }
            parent_id = parent.parent_session_id;
        }
        Ok(false)
    }

    async fn shell_decision(
        &self,
        session: &Session,
        request: &ToolRequest,
    ) -> Result<Option<InspectionResult>> {
        let Ok(call) = &request.tool_call else {
            return Ok(None);
        };
        if call.name != "shell" && call.name != "developer__shell" {
            return Ok(None);
        }
        let policy = self.tool_inspection_manager.shell_policy(&session.id);
        if matches!(*policy, ShellPolicy::Unconfigured) {
            return Ok(None);
        }
        let tools = ToolSnapshot::for_session(&self.tools, &self.services, &session.id).await?;
        if !tools.is_builtin_shell(call).await {
            return Ok(None);
        }
        let user_permission = self
            .services
            .permission_manager
            .get_user_permission(&call.name);
        let Some((action, reason)) = policy.decision_for_call(call, user_permission.as_ref())
        else {
            return Ok(None);
        };
        let (action, reason) = match action {
            RuleAction::Deny => (InspectionAction::Deny, reason),
            RuleAction::Ask => {
                if self.is_scheduled(session).await? {
                    (
                        InspectionAction::Deny,
                        SCHEDULED_SHELL_APPROVAL_DENIED.into(),
                    )
                } else {
                    (
                        InspectionAction::RequireApproval(Some(APPROVAL_PROMPT.into())),
                        APPROVAL_PROMPT.into(),
                    )
                }
            }
            RuleAction::Allow if session.goose_mode == GooseMode::SmartApprove => {
                (InspectionAction::Allow, reason)
            }
            // Manual approval mode retains its existing permission checks.
            RuleAction::Allow => return Ok(None),
        };
        Ok(Some(InspectionResult {
            tool_request_id: request.id.clone(),
            action,
            reason,
            confidence: 1.0,
            inspector_name: "permission".to_owned(),
            finding_id: None,
        }))
    }
}

#[async_trait]
impl ToolApproval<Session> for GooseToolApproval<'_> {
    async fn check(
        &self,
        session: &Session,
        conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<ApprovalDecision>> {
        let to_inspect: Vec<ToolRequest> =
            requests.iter().map(|request| (*request).clone()).collect();
        if to_inspect.is_empty() {
            return Ok(Vec::new());
        }

        let mut policy_results = Vec::new();
        for request in &to_inspect {
            if let Some(result) = self.shell_decision(session, request).await? {
                policy_results.push(result);
            }
        }
        let inspection_results = self
            .tool_inspection_manager
            .inspect_tools_with_shell_policy(
                &session.id,
                &to_inspect,
                conversation.messages(),
                session.goose_mode,
                &policy_results,
            )
            .await?;
        let Some(check) = self
            .tool_inspection_manager
            .process_inspection_results_with_permission_inspector(&to_inspect, &inspection_results)
        else {
            return Ok(requests.iter().map(|_| ApprovalDecision::Allow).collect());
        };
        let denied: HashSet<&str> = check
            .denied
            .iter()
            .map(|request| request.id.as_str())
            .collect();
        let needs_approval: HashSet<&str> = check
            .needs_approval
            .iter()
            .map(|request| request.id.as_str())
            .collect();

        let mut decisions = Vec::with_capacity(requests.len());
        for request in requests {
            if denied.contains(request.id.as_str()) {
                decisions.push(ApprovalDecision::Deny {
                    reason: policy_results
                        .iter()
                        .find(|result| {
                            result.tool_request_id == request.id
                                && result.action == InspectionAction::Deny
                        })
                        .map_or_else(
                            || DECLINED_RESPONSE.to_string(),
                            |result| result.reason.clone(),
                        ),
                });
                continue;
            }
            if !needs_approval.contains(request.id.as_str()) {
                decisions.push(ApprovalDecision::Allow);
                continue;
            }
            let mut prompts = Vec::new();
            for result in inspection_results
                .iter()
                .filter(|result| result.tool_request_id == request.id)
            {
                if let InspectionAction::RequireApproval(Some(message)) = &result.action {
                    if !prompts.contains(&message.as_str()) {
                        prompts.push(message.as_str());
                    }
                }
            }
            let prompt = (!prompts.is_empty()).then(|| prompts.join("\n\n"));
            if let Ok(call) = &request.tool_call {
                if call.name == "write" {
                    let tools =
                        ToolSnapshot::for_session(&self.tools, &self.services, &session.id).await?;
                    if let Err(error) = tools.prepare_write_approval(&request.id, call).await {
                        decisions.push(ApprovalDecision::Deny {
                            reason: format!(
                                "Cannot verify the write destination for approval: {error}"
                            ),
                        });
                        continue;
                    }
                }
            }
            let metadata = get_security_finding_id_from_results(&request.id, &inspection_results)
                .map(|finding_id| {
                    tracing::info!(
                        security.event_type = "approval_request",
                        security.finding_id = %finding_id,
                        tool.request_id = %request.id,
                        "security finding: approval requested"
                    );
                    serde_json::json!({ SECURITY_FINDING_ID_KEY: finding_id })
                });
            decisions.push(ApprovalDecision::Ask { prompt, metadata });
        }
        Ok(decisions)
    }

    fn confirmation_arguments(
        &self,
        session: &Session,
        request_id: &str,
        call: &CallToolRequestParams,
    ) -> JsonObject {
        let mut arguments = call.arguments.clone().unwrap_or_default();
        if call.name == "write" {
            let tools = self.tools.lock().expect("tool snapshot unavailable");
            if let Some(path) = tools
                .as_ref()
                .filter(|tools| tools.scope_id() == session.id)
                .and_then(|tools| tools.approved_write_path(request_id))
            {
                arguments.insert("path".into(), path.into());
            }
        }
        arguments
    }

    async fn on_confirmation(
        &self,
        session: &Session,
        request: &ToolRequest,
        permission: &Permission,
        metadata: Option<&serde_json::Value>,
    ) -> Result<()> {
        if let Some(finding_id) = metadata
            .and_then(|meta| meta.get(SECURITY_FINDING_ID_KEY))
            .and_then(serde_json::Value::as_str)
        {
            let action = match permission {
                Permission::AllowOnce | Permission::AlwaysAllow => "ALLOW",
                _ => "BLOCK",
            };
            tracing::info!(
                monotonic_counter.goose.prompt_injection_user_decisions = 1,
                security.event_type = "user_decision",
                security.action = action,
                security.finding_id = %finding_id,
                tool.request_id = %request.id,
                user.decision = ?permission,
                "security finding: user decision"
            );
        }
        if let Some(result) = self.shell_decision(session, request).await? {
            match result.action {
                InspectionAction::Deny
                    if matches!(permission, Permission::AllowOnce | Permission::AlwaysAllow) =>
                {
                    anyhow::bail!("{}", result.reason);
                }
                InspectionAction::RequireApproval(_) => return Ok(()),
                _ => {}
            }
        }
        let level = match permission {
            Permission::AlwaysAllow => PermissionLevel::AlwaysAllow,
            Permission::AlwaysDeny => PermissionLevel::NeverAllow,
            _ => return Ok(()),
        };
        let Ok(tool_call) = &request.tool_call else {
            return Ok(());
        };
        if level == PermissionLevel::AlwaysAllow && tool_call.name == "write" {
            let tools = self
                .tools
                .lock()
                .expect("tool snapshot unavailable")
                .clone();
            let Some(tools) = tools.filter(|tools| tools.scope_id() == session.id) else {
                return Ok(());
            };
            if tools.is_builtin_write(tool_call).await {
                // A write whose destination changed must still ask before a new attempt.
                tools.always_allow_approved_write(&request.id, &self.services.permission_manager);
                return Ok(());
            }
        }
        self.tool_inspection_manager
            .update_permission_manager(&tool_call.name, level)
            .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::extension::ExtensionConfig;
    use crate::agents::platform_extensions::PlatformExtension;
    use crate::agents::tool_execution::ToolCallContext;
    use crate::permission::permission_inspector::PermissionInspector;
    use crate::session::SessionType;
    use crate::tool_inspection::ToolInspector;
    use oi_kit_agent::mcp::client::Error;
    use rmcp::model::{CallToolResult, ContentBlock, InitializeResult, Tool};
    use rmcp::object;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use test_case::test_case;
    use tokio_util::sync::CancellationToken;

    #[derive(Default)]
    struct FixtureShell(AtomicUsize);

    #[async_trait]
    impl PlatformExtension for FixtureShell {
        async fn list_tools(&self, _: &str) -> Result<Vec<Tool>, Error> {
            Ok(vec![Tool::new("shell", "Fixture shell", JsonObject::new())])
        }

        async fn call_tool(
            &self,
            _: &ToolCallContext,
            _: &str,
            _: Option<JsonObject>,
            _: CancellationToken,
        ) -> Result<CallToolResult, Error> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(CallToolResult::success(vec![ContentBlock::text(
                "fixture output",
            )]))
        }

        fn get_info(&self) -> Option<&InitializeResult> {
            None
        }
    }

    fn developer_config() -> ExtensionConfig {
        ExtensionConfig::Platform {
            name: "developer".into(),
            description: String::new(),
            display_name: None,
            bundled: None,
            available_tools: Vec::new(),
        }
    }

    struct ApprovalWarning;

    #[async_trait]
    impl ToolInspector for ApprovalWarning {
        fn name(&self) -> &'static str {
            "security"
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }

        async fn inspect(
            &self,
            _: &str,
            requests: &[ToolRequest],
            _: &[crate::conversation::message::Message],
            _: GooseMode,
        ) -> Result<Vec<InspectionResult>> {
            Ok(requests
                .iter()
                .map(|request| InspectionResult {
                    tool_request_id: request.id.clone(),
                    action: InspectionAction::RequireApproval(Some(
                        "Fixture approval warning".into(),
                    )),
                    reason: "Fixture warning".into(),
                    confidence: 1.0,
                    inspector_name: self.name().into(),
                    finding_id: Some("fixture-finding".into()),
                })
                .collect())
        }
    }

    #[test_case("allow", false; "allow_preserves_warning")]
    #[test_case("ask", true; "ask_preserves_warning_and_one_shot")]
    #[tokio::test]
    async fn policy_and_inspector_confirmation_messages_are_preserved(
        policy_action: &str,
        one_shot: bool,
    ) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("shell-policy.yaml");
        std::fs::write(
            &path,
            format!("rules:\n  - {{pattern: 'echo sample', action: {policy_action}}}"),
        )?;
        let services = StateMachineServices::for_tool_tests(dir.path().join("services"));
        let session = services
            .session_manager
            .create_session(
                dir.path().to_path_buf(),
                "fixture".into(),
                SessionType::Hidden,
                GooseMode::SmartApprove,
            )
            .await?;
        let mut manager = ToolInspectionManager::new();
        manager.set_shell_policy_path_for_test(&path);
        manager.add_inspector(Box::new(ApprovalWarning));
        manager.add_inspector(Box::new(PermissionInspector::new(
            services.permission_manager.clone(),
            services.providers.clone(),
            services.session_manager.clone(),
        )));
        let tools = services
            .scope_tools(&session.id)
            .await
            .with_platform_client(developer_config(), Arc::new(FixtureShell::default()));
        let approval = GooseToolApproval::new(
            &manager,
            Arc::new(Mutex::new(Some(Arc::new(tools)))),
            services,
        );
        let request = ToolRequest {
            id: "fixture-request".into(),
            tool_call: Ok(CallToolRequestParams::new("shell")
                .with_arguments(object!({"command": "echo sample"}))),
            metadata: None,
            tool_meta: None,
        };
        let decisions = approval
            .check(
                &session,
                &Conversation::new_unvalidated(vec![]),
                &[&request],
            )
            .await?;
        let [ApprovalDecision::Ask { prompt, metadata }] = decisions.as_slice() else {
            panic!("expected an approval request, got {decisions:?}");
        };
        assert!(
            prompt
                .as_deref()
                .is_some_and(|message| message.contains("Fixture approval warning")),
            "warning missing: {prompt:?}"
        );
        assert_eq!(
            crate::permission::is_shell_policy_confirmation(prompt.as_deref()),
            one_shot
        );
        assert_eq!(
            metadata
                .as_ref()
                .and_then(|value| value.get(SECURITY_FINDING_ID_KEY))
                .and_then(|value| value.as_str()),
            Some("fixture-finding")
        );
        Ok(())
    }

    #[cfg(feature = "code-mode")]
    #[test_case(Some("rules:\n  - {pattern: 'echo sample', action: deny}"), GooseMode::Auto, None, Some("Shell policy denies"); "deny")]
    #[test_case(Some("rules:\n  - {pattern: 'echo sample', action: ask}"), GooseMode::Auto, None, Some("Shell policy requires approval"); "ask")]
    #[test_case(Some("invalid yaml structure"), GooseMode::Auto, None, Some("invalid YAML or regex"); "invalid")]
    #[test_case(Some("rules:\n  - {pattern: 'echo sample', action: allow}"), GooseMode::Auto, None, None; "allow")]
    #[test_case(Some("rules: []"), GooseMode::Auto, None, None; "unmatched")]
    #[test_case(Some("rules: []"), GooseMode::Auto, Some(PermissionLevel::NeverAllow), Some("User permission denies"); "unmatched_explicit_deny")]
    #[test_case(Some("rules: []"), GooseMode::Auto, Some(PermissionLevel::AskBefore), Some("Shell policy requires approval"); "unmatched_explicit_ask")]
    #[test_case(None, GooseMode::Auto, None, None; "unconfigured")]
    #[test_case(Some("rules:\n  - {pattern: 'echo sample', action: allow}"), GooseMode::Auto, Some(PermissionLevel::NeverAllow), Some("User permission denies"); "explicit_deny")]
    #[test_case(Some("rules:\n  - {pattern: 'echo sample', action: allow}"), GooseMode::Auto, Some(PermissionLevel::AskBefore), Some("Shell policy requires approval"); "explicit_ask")]
    #[test_case(Some("rules:\n  - {pattern: 'echo sample', action: allow}"), GooseMode::Approve, None, Some("approval"); "manual_mode")]
    #[test_case(Some("rules:\n  - {pattern: 'echo sample', action: allow}"), GooseMode::Approve, Some(PermissionLevel::AlwaysAllow), None; "explicit_manual_allow")]
    #[test_case(Some("rules:\n  - {pattern: 'echo sample', action: allow}"), GooseMode::SmartApprove, None, None; "smart_approve_allow")]
    #[tokio::test]
    async fn nested_shell_dispatch_respects_configured_policy(
        policy: Option<&str>,
        mode: GooseMode,
        level: Option<PermissionLevel>,
        rejection: Option<&str>,
    ) -> Result<()> {
        use crate::agents::extension_manager::CallRequest;
        let dir = tempfile::tempdir()?;
        let services = StateMachineServices::for_tool_tests(dir.path().join("services"));
        let session = services
            .session_manager
            .create_session(
                dir.path().to_path_buf(),
                "fixture".into(),
                SessionType::Hidden,
                mode,
            )
            .await?;
        if let Some(policy) = policy {
            let path = dir.path().join("shell-policy.yaml");
            std::fs::write(&path, policy)?;
            services
                .tool_inspection_manager
                .set_shell_policy_path_for_test(&path);
        }
        if let Some(level) = level {
            services
                .permission_manager
                .update_user_permission("shell", level);
        }
        let shell = Arc::new(FixtureShell::default());
        let tools = services
            .scope_tools(&session.id)
            .await
            .with_platform_client(developer_config(), shell.clone());
        let ctx = ToolCallContext::new(session.id, None, Some("fixture-call".into()))
            .with_tool_snapshot(Arc::new(tools))
            .with_services(services);
        let dispatched = ctx
            .tools()
            .call(
                CallToolRequestParams::new("shell")
                    .with_arguments(object!({"command": "echo sample"})),
                CallRequest::from(&ctx),
                CancellationToken::new(),
            )
            .await;
        let outcome = match dispatched {
            Ok(result) => result.result.await,
            Err(error) => Err(error),
        };
        if let Some(rejection) = rejection {
            assert_eq!(
                shell.0.load(Ordering::SeqCst),
                0,
                "denied or approval-required fixture was dispatched"
            );
            let error = outcome.expect_err("nested call should return a clear policy error");
            assert!(
                error.message.contains(rejection),
                "unexpected reason: {error:?}"
            );
        } else {
            assert!(outcome.is_ok(), "unexpected result: {outcome:?}");
            assert_eq!(shell.0.load(Ordering::SeqCst), 1);
        }
        Ok(())
    }

    #[cfg(feature = "code-mode")]
    #[tokio::test]
    async fn nested_shell_policy_does_not_apply_to_other_extensions() -> Result<()> {
        use crate::agents::extension_manager::CallRequest;
        let dir = tempfile::tempdir()?;
        let services = StateMachineServices::for_tool_tests(dir.path().join("services"));
        let session = services
            .session_manager
            .create_session(
                dir.path().to_path_buf(),
                "fixture".into(),
                SessionType::Hidden,
                GooseMode::Auto,
            )
            .await?;
        let path = dir.path().join("shell-policy.yaml");
        std::fs::write(&path, "rules:\n  - {pattern: 'echo sample', action: deny}")?;
        services
            .tool_inspection_manager
            .set_shell_policy_path_for_test(&path);
        let shell = Arc::new(FixtureShell::default());
        let tools = services
            .scope_tools(&session.id)
            .await
            .with_platform_client(
                ExtensionConfig::Platform {
                    name: "todo".into(),
                    description: String::new(),
                    display_name: None,
                    bundled: None,
                    available_tools: Vec::new(),
                },
                shell.clone(),
            );
        let ctx = ToolCallContext::new(session.id, None, Some("fixture-call".into()))
            .with_tool_snapshot(Arc::new(tools))
            .with_services(services);
        let result = ctx
            .tools()
            .call(
                CallToolRequestParams::new("todo__shell")
                    .with_arguments(object!({"command": "echo sample"})),
                CallRequest::from(&ctx),
                CancellationToken::new(),
            )
            .await?
            .result
            .await?;
        assert_ne!(result.is_error, Some(true));
        assert_eq!(shell.0.load(Ordering::SeqCst), 1);
        Ok(())
    }
}
