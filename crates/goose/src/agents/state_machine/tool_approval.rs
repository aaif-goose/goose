use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::tool_approval::{ApprovalCheck, ApprovalDecision, ToolApproval};
use rmcp::model::{CallToolRequestParams, JsonObject};

use crate::agents::tool_execution::DECLINED_RESPONSE;
use crate::agents::tool_snapshot::ToolSnapshot;
use crate::agents::StateMachineServices;
use crate::config::permission::PermissionLevel;
use crate::conversation::message::ToolRequest;
use crate::conversation::Conversation;
use crate::permission::Permission;
use crate::session::Session;
use crate::tool_inspection::{
    get_security_finding_id_from_results, InspectionAction, ToolInspectionManager,
};

const SECURITY_FINDING_ID_KEY: &str = "goose.security_finding_id";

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
}

#[async_trait]
impl ToolApproval<Session> for GooseToolApproval<'_> {
    async fn check(
        &self,
        session: &Session,
        conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<ApprovalDecision>> {
        Ok(self
            .check_with_metadata(session, conversation, requests)
            .await?
            .into_iter()
            .map(|check| check.decision)
            .collect())
    }

    async fn check_with_metadata(
        &self,
        session: &Session,
        conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<ApprovalCheck>> {
        let to_inspect: Vec<ToolRequest> =
            requests.iter().map(|request| (*request).clone()).collect();
        if to_inspect.is_empty() {
            return Ok(Vec::new());
        }

        let inspection_results = self
            .tool_inspection_manager
            .inspect_tools(
                &session.id,
                &to_inspect,
                conversation.messages(),
                session.goose_mode,
            )
            .await?;
        let Some(check) = self
            .tool_inspection_manager
            .process_inspection_results_with_permission_inspector(&to_inspect, &inspection_results)
        else {
            return Ok(requests
                .iter()
                .map(|_| ApprovalDecision::Allow.into())
                .collect());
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
                decisions.push(
                    ApprovalDecision::Deny {
                        reason: DECLINED_RESPONSE.to_string(),
                    }
                    .into(),
                );
                continue;
            }
            if !needs_approval.contains(request.id.as_str()) {
                decisions.push(ApprovalDecision::Allow.into());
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
                        decisions.push(
                            ApprovalDecision::Deny {
                                reason: format!(
                                    "Cannot verify the write destination for approval: {error}"
                                ),
                            }
                            .into(),
                        );
                        continue;
                    }
                }
            }
            let confirmation_metadata =
                get_security_finding_id_from_results(&request.id, &inspection_results).map(
                    |finding_id| {
                        tracing::info!(
                            security.event_type = "approval_request",
                            security.finding_id = %finding_id,
                            tool.request_id = %request.id,
                            "security finding: approval requested"
                        );
                        serde_json::json!({ SECURITY_FINDING_ID_KEY: finding_id })
                    },
                );
            decisions.push(ApprovalCheck {
                decision: ApprovalDecision::Ask { prompt },
                confirmation_metadata,
            });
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

    async fn on_confirmation_with_metadata(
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
