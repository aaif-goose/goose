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
        let command = call
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("command"))
            .and_then(serde_json::Value::as_str);
        // An explicitly selected shell is treated as unknown; the built-in
        // defaults are sh/bash on Unix and cmd on Windows.
        let recognized_shell = std::env::var_os("GOOSE_SHELL").is_none();
        let Some((action, reason)) = policy.decision(command, recognized_shell) else {
            return Ok(None);
        };
        let user_permission = self
            .services
            .permission_manager
            .get_user_permission(&call.name);
        let (action, reason) = match (action, user_permission) {
            (RuleAction::Deny, _) => (InspectionAction::Deny, reason),
            (_, Some(PermissionLevel::NeverAllow)) => (
                InspectionAction::Deny,
                "User permission denies this tool.".into(),
            ),
            (RuleAction::Ask, _) | (_, Some(PermissionLevel::AskBefore)) => {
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
            (RuleAction::Allow, _) if session.goose_mode == GooseMode::SmartApprove => {
                (InspectionAction::Allow, reason)
            }
            // Manual approval mode retains its existing permission checks.
            (RuleAction::Allow, _) => return Ok(None),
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
            let prompt = inspection_results
                .iter()
                .find(|result| result.tool_request_id == request.id)
                .and_then(|result| match &result.action {
                    InspectionAction::RequireApproval(Some(message)) => Some(message.clone()),
                    _ => None,
                });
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
