use agent_client_protocol::schema::v1::{
    ContentChunk, PermissionOption, PermissionOptionKind, RequestPermissionRequest, SessionUpdate,
    ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
};
use oi_kit_acp::client::testing::{MockAgent, MockHandle, Step, SESSION_ID};
use oi_kit_acp::client::AcpAgent;
use std::future::Future;
use std::time::Duration;

pub async fn connect(agent: MockAgent) -> (AcpAgent, MockHandle) {
    let (mock, outgoing, incoming) = agent.start();
    let agent = AcpAgent::connect_with_streams(outgoing, incoming)
        .await
        .unwrap();
    (agent, mock)
}

pub fn permission(call: &'static str, kinds: &[PermissionOptionKind]) -> RequestPermissionRequest {
    RequestPermissionRequest::new(
        SESSION_ID,
        ToolCallUpdate::new(call, ToolCallUpdateFields::new().title(call.to_string())),
        kinds
            .iter()
            .map(|kind| PermissionOption::new(format!("{kind:?}"), "label", *kind))
            .collect(),
    )
}

pub fn permission_request(call: &'static str, kinds: &[PermissionOptionKind]) -> Step {
    Step::Permission(permission(call, kinds))
}

pub fn says(text: &str) -> Step {
    Step::Update(SessionUpdate::AgentMessageChunk(ContentChunk::new(
        text.into(),
    )))
}

pub fn finished(call: &'static str, output: &str) -> Step {
    Step::Update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        call,
        ToolCallUpdateFields::new()
            .status(ToolCallStatus::Completed)
            .content(vec![output.to_string().into()]),
    )))
}

pub fn withdrawn() -> serde_json::Value {
    serde_json::json!({ "outcome": { "outcome": "cancelled" } })
}

/// The agent handles what it receives in order, so once it has answered this request
/// it has logged everything the client sent before it.
pub async fn settle(agent: &AcpAgent) {
    within(agent.set_mode("settle")).await.unwrap();
}

pub async fn within<T>(what: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), what)
        .await
        .expect("timed out")
}
