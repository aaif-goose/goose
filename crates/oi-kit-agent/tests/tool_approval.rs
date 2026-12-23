use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::{
    events::AgentEvent,
    operation::{ConversationEffect, Emitter, Operation, OperationResult, RunStatus},
    tool_approval::{
        confirmation_response_message, ApprovalDecision, ApprovalGate, ToolApproval,
        ToolApprovalOperation, DEFAULT_DECLINED_MESSAGE,
    },
    tool_call_state::EXECUTABLE_KEY,
};
use oi_kit_provider_types::conversation::{
    message::{
        ActionRequiredData, Message, MessageContent, ToolRequest, TOOL_META_EXTERNAL_DISPATCH_KEY,
    },
    Conversation,
};
use oi_kit_provider_types::permission::Permission;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ErrorData};
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy)]
enum Reply {
    Allow,
    Deny(&'static str),
    Ask(Option<&'static str>),
    Fail,
}

#[derive(Default)]
struct FakeApproval {
    replies: Vec<(&'static str, Reply)>,
    checked: Mutex<Vec<Vec<String>>>,
    told: Mutex<Vec<(String, Permission)>>,
    prepared: Mutex<Vec<String>>,
    unpreparable: Vec<&'static str>,
}

impl FakeApproval {
    fn new(replies: &[(&'static str, Reply)]) -> Arc<Self> {
        Arc::new(Self {
            replies: replies.to_vec(),
            ..Default::default()
        })
    }

    fn checked(&self) -> Vec<Vec<String>> {
        self.checked.lock().unwrap().clone()
    }

    fn told(&self) -> Vec<(String, Permission)> {
        self.told.lock().unwrap().clone()
    }
}

#[async_trait]
impl ToolApproval<()> for FakeApproval {
    async fn check(
        &self,
        _session: &(),
        _conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<ApprovalDecision>> {
        self.checked
            .lock()
            .unwrap()
            .push(requests.iter().map(|request| request.id.clone()).collect());
        requests
            .iter()
            .map(|request| {
                let reply = self
                    .replies
                    .iter()
                    .find(|(id, _)| *id == request.id)
                    .map_or(Reply::Allow, |(_, reply)| *reply);
                match reply {
                    Reply::Allow => Ok(ApprovalDecision::Allow),
                    Reply::Deny(reason) => Ok(ApprovalDecision::Deny {
                        reason: reason.to_string(),
                    }),
                    Reply::Ask(prompt) => Ok(ApprovalDecision::Ask {
                        prompt: prompt.map(str::to_string),
                        metadata: None,
                    }),
                    Reply::Fail => anyhow::bail!("approval crashed"),
                }
            })
            .collect()
    }

    async fn prepare_confirmation(
        &self,
        _session: &(),
        request: &ToolRequest,
    ) -> Result<Option<String>> {
        self.prepared.lock().unwrap().push(request.id.clone());
        Ok(self
            .unpreparable
            .contains(&request.id.as_str())
            .then(|| "cannot prepare".to_string()))
    }

    async fn on_confirmation(
        &self,
        _session: &(),
        request: &ToolRequest,
        permission: &Permission,
        _metadata: Option<&serde_json::Value>,
    ) -> Result<()> {
        self.told
            .lock()
            .unwrap()
            .push((request.id.clone(), permission.clone()));
        Ok(())
    }
}

struct Outcome {
    status: Option<RunStatus>,
    appended: Vec<Message>,
    shown: Vec<Message>,
}

impl Outcome {
    fn responses(&self) -> Vec<(String, String)> {
        self.appended.iter().flat_map(tool_responses).collect()
    }

    fn shown_responses(&self) -> Vec<(String, String)> {
        self.shown.iter().flat_map(tool_responses).collect()
    }

    fn confirmation_requests(&self) -> Vec<&Message> {
        self.appended
            .iter()
            .filter(|message| confirmation_request_of(message).is_some())
            .collect()
    }
}

async fn run(operation: &ToolApprovalOperation<'_, ()>, messages: Vec<Message>) -> Result<Outcome> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let emit = Emitter::new(tx, CancellationToken::new());
    let conversation = Conversation::new_unvalidated(messages);
    let result =
        Operation::<(), ConversationEffect>::run(operation, &(), &conversation, &emit).await?;
    let shown = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|event| match event {
            AgentEvent::Message(message) => Some(message),
            _ => None,
        })
        .collect();
    let mut outcome = Outcome {
        status: None,
        appended: Vec::new(),
        shown,
    };
    if let OperationResult::Applied(result) = result {
        outcome.status = Some(result.status);
        for effect in result.effects {
            match effect {
                ConversationEffect::AppendMessage(message) => outcome.appended.push(message),
                _ => panic!("unexpected effect"),
            }
        }
    }
    Ok(outcome)
}

fn tool_responses(message: &Message) -> Vec<(String, String)> {
    message
        .content
        .iter()
        .filter_map(|content| match content {
            MessageContent::ToolResponse(response) => {
                let result = response.tool_result.as_ref().unwrap();
                assert_eq!(result.is_error, Some(true));
                let text = result.content[0].as_text().unwrap().text.clone();
                Some((response.id.clone(), text))
            }
            _ => None,
        })
        .collect()
}

fn confirmation_request_of(message: &Message) -> Option<(String, String, Option<String>)> {
    message.content.iter().find_map(|content| match content {
        MessageContent::ActionRequired(action) => match &action.data {
            ActionRequiredData::ToolConfirmation {
                id,
                tool_name,
                prompt,
                ..
            } => Some((id.clone(), tool_name.clone(), prompt.clone())),
            _ => None,
        },
        _ => None,
    })
}

fn kickoff() -> Message {
    Message::user().with_text("hi")
}

fn calls(ids: &[&str]) -> Message {
    ids.iter().fold(Message::assistant(), |message, id| {
        message.with_tool_request(*id, Ok(CallToolRequestParams::new(id.to_string())))
    })
}

fn marked_call(id: &str, executable: bool) -> Message {
    Message::assistant().with_tool_request_with_metadata(
        id,
        Ok(CallToolRequestParams::new(id.to_string())),
        None,
        Some(json!({ EXECUTABLE_KEY: executable })),
    )
}

fn confirmation_request(id: &str) -> Message {
    Message::assistant()
        .with_action_required(id, id.to_string(), Default::default(), None)
        .user_only()
}

fn click(id: &str, permission: Permission) -> Message {
    confirmation_response_message(id, permission)
}

fn tool_response(id: &str) -> Message {
    Message::user().with_tool_response(
        id,
        Ok(CallToolResult::success(vec![ContentBlock::text("done")])),
    )
}

#[tokio::test]
async fn allow_remembers_the_call_after_reload() -> Result<()> {
    let approval = FakeApproval::new(&[]);

    let mut messages = vec![kickoff(), calls(&["a"])];
    let outcome = run(
        &ToolApprovalOperation::new(approval.clone()),
        messages.clone(),
    )
    .await?;

    assert_eq!(outcome.status, Some(RunStatus::Continuing));
    assert_eq!(outcome.appended.len(), 1);
    assert!(!outcome.appended[0].is_agent_visible());
    assert!(!outcome.appended[0].is_user_visible());
    assert!(outcome.shown.is_empty());
    messages.extend(outcome.appended);
    let outcome = run(&ToolApprovalOperation::new(approval.clone()), messages).await?;
    assert!(outcome.status.is_none());
    assert_eq!(approval.checked(), vec![vec!["a"]]);
    Ok(())
}

#[tokio::test]
async fn deny_streams_an_error_response_with_the_reason_and_leaves_no_mark() -> Result<()> {
    let operation = ToolApprovalOperation::new(FakeApproval::new(&[("a", Reply::Deny("no"))]));

    let outcome = run(&operation, vec![kickoff(), calls(&["a"])]).await?;

    let expected = vec![("a".to_string(), "no".to_string())];
    assert_eq!(outcome.responses(), expected);
    assert_eq!(outcome.shown_responses(), expected);
    Ok(())
}

#[tokio::test]
async fn ask_saves_a_confirmation_request_without_streaming_it() -> Result<()> {
    let operation =
        ToolApprovalOperation::new(FakeApproval::new(&[("a", Reply::Ask(Some("careful")))]));

    let outcome = run(&operation, vec![kickoff(), calls(&["a"])]).await?;

    assert_eq!(outcome.appended.len(), 1);
    let confirmation_requests = outcome.confirmation_requests();
    assert_eq!(confirmation_requests.len(), 1);
    assert_eq!(
        confirmation_request_of(confirmation_requests[0]),
        Some((
            "a".to_string(),
            "a".to_string(),
            Some("careful".to_string())
        ))
    );
    assert!(confirmation_requests[0].is_user_visible());
    assert!(!confirmation_requests[0].is_agent_visible());
    assert!(confirmation_requests[0].id.is_some());
    assert!(outcome.responses().is_empty());
    assert!(outcome.shown.is_empty());
    Ok(())
}

#[tokio::test]
async fn checks_a_mixed_batch_in_one_call() -> Result<()> {
    let approval = FakeApproval::new(&[
        ("a", Reply::Allow),
        ("b", Reply::Deny("no")),
        ("c", Reply::Ask(None)),
    ]);

    let outcome = run(
        &ToolApprovalOperation::new(approval.clone()),
        vec![kickoff(), calls(&["a", "b", "c"])],
    )
    .await?;

    assert_eq!(outcome.status, Some(RunStatus::Continuing));
    assert_eq!(outcome.appended.len(), 3);
    assert_eq!(
        outcome.responses(),
        vec![("b".to_string(), "no".to_string())]
    );
    assert_eq!(outcome.confirmation_requests().len(), 1);
    assert_eq!(approval.checked(), vec![vec!["a", "b", "c"]]);
    Ok(())
}

#[tokio::test]
async fn pauses_for_a_persisted_confirmation_even_without_a_flag() -> Result<()> {
    let approval = FakeApproval::new(&[]);

    let outcome = run(
        &ToolApprovalOperation::new(approval.clone()),
        vec![
            kickoff(),
            calls(&["waiting"]),
            confirmation_request("waiting"),
        ],
    )
    .await?;

    assert_eq!(outcome.status, Some(RunStatus::Yielded));
    assert!(outcome.appended.is_empty());
    assert!(approval.checked().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_legacy_block_without_a_confirmation_is_denied() -> Result<()> {
    let approval = FakeApproval::new(&[]);
    let operation = ToolApprovalOperation::new(approval.clone());
    let outcome = run(&operation, vec![kickoff(), marked_call("blocked", false)]).await?;
    assert_eq!(
        outcome.responses(),
        vec![("blocked".to_string(), DEFAULT_DECLINED_MESSAGE.to_string())]
    );
    assert!(approval.checked().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_user_allow_tells_the_approval_once() -> Result<()> {
    let approval = FakeApproval::new(&[]);
    let operation = ToolApprovalOperation::new(approval.clone());
    let choice = click("c", Permission::AlwaysAllow);
    assert!(!choice.is_user_visible());
    assert!(!choice.is_agent_visible());
    assert!(choice.id.is_some());

    let mut messages = vec![kickoff(), calls(&["c"]), confirmation_request("c"), choice];
    let outcome = run(&operation, messages.clone()).await?;
    assert_eq!(outcome.appended.len(), 1);
    assert_eq!(
        approval.told(),
        vec![("c".to_string(), Permission::AlwaysAllow)]
    );
    assert!(approval.checked().is_empty());

    messages.extend(outcome.appended);
    let outcome = run(&operation, messages).await?;
    assert!(outcome.status.is_none());
    assert_eq!(approval.told().len(), 1);
    Ok(())
}

#[tokio::test]
async fn handles_one_user_answer_per_pass() -> Result<()> {
    let approval = FakeApproval::new(&[]);
    let operation = ToolApprovalOperation::new(approval.clone());

    let mut messages = vec![
        kickoff(),
        calls(&["a", "b"]),
        confirmation_request("a"),
        confirmation_request("b"),
        click("a", Permission::AllowOnce),
        click("b", Permission::DenyOnce),
    ];
    let outcome = run(&operation, messages.clone()).await?;
    assert_eq!(outcome.appended.len(), 1);
    assert!(outcome.responses().is_empty());
    assert_eq!(
        approval.told(),
        vec![("a".to_string(), Permission::AllowOnce)]
    );

    messages.extend(outcome.appended);
    let outcome = run(&operation, messages).await?;
    assert_eq!(
        outcome.responses(),
        vec![("b".to_string(), DEFAULT_DECLINED_MESSAGE.to_string())]
    );
    assert_eq!(
        approval.told(),
        vec![
            ("a".to_string(), Permission::AllowOnce),
            ("b".to_string(), Permission::DenyOnce)
        ]
    );
    Ok(())
}

#[tokio::test]
async fn applies_a_user_answer_before_checking_new_calls() -> Result<()> {
    let approval = FakeApproval::new(&[]);

    let outcome = run(
        &ToolApprovalOperation::new(approval.clone()),
        vec![
            kickoff(),
            marked_call("answered", false),
            confirmation_request("answered"),
            click("answered", Permission::AllowOnce),
            calls(&["new"]),
        ],
    )
    .await?;

    assert_eq!(outcome.appended.len(), 1);
    assert!(approval.checked().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_user_deny_responds_with_the_declined_message() -> Result<()> {
    let conversation = || {
        vec![
            kickoff(),
            marked_call("c", false),
            confirmation_request("c"),
            click("c", Permission::DenyOnce),
        ]
    };

    let approval = FakeApproval::new(&[]);
    let outcome = run(
        &ToolApprovalOperation::new(approval.clone()),
        conversation(),
    )
    .await?;
    assert_eq!(
        outcome.responses(),
        vec![("c".to_string(), DEFAULT_DECLINED_MESSAGE.to_string())]
    );
    assert_eq!(
        approval.told(),
        vec![("c".to_string(), Permission::DenyOnce)]
    );

    let custom = ToolApprovalOperation::new(FakeApproval::new(&[])).with_declined_message("nope");
    let outcome = run(&custom, conversation()).await?;
    assert_eq!(
        outcome.responses(),
        vec![("c".to_string(), "nope".to_string())]
    );
    Ok(())
}

#[tokio::test]
async fn skips_unreadable_external_and_responded_calls() -> Result<()> {
    let approval = FakeApproval::new(&[]);

    let outcome = run(
        &ToolApprovalOperation::new(approval.clone()),
        vec![
            kickoff(),
            Message::assistant()
                .with_tool_request(
                    "bad",
                    Err(ErrorData::invalid_params("unreadable arguments", None)),
                )
                .with_tool_request_with_metadata(
                    "external",
                    Ok(CallToolRequestParams::new("external")),
                    None,
                    Some(json!({ TOOL_META_EXTERNAL_DISPATCH_KEY: true })),
                ),
            calls(&["done"]),
            tool_response("done"),
        ],
    )
    .await?;

    assert!(outcome.status.is_none());
    assert!(approval.checked().is_empty());
    Ok(())
}

#[tokio::test]
async fn an_approval_error_ends_the_run() {
    let operation = ToolApprovalOperation::new(FakeApproval::new(&[("a", Reply::Fail)]));

    let error = run(&operation, vec![kickoff(), calls(&["a"])])
        .await
        .err()
        .unwrap();

    assert_eq!(error.to_string(), "approval crashed");
}

struct TooFewDecisions;

#[async_trait]
impl ToolApproval<()> for TooFewDecisions {
    async fn check(
        &self,
        _session: &(),
        _conversation: &Conversation,
        _requests: &[&ToolRequest],
    ) -> Result<Vec<ApprovalDecision>> {
        Ok(vec![ApprovalDecision::Allow])
    }
}

#[tokio::test]
async fn a_decision_count_that_does_not_match_the_calls_ends_the_run() {
    let operation = ToolApprovalOperation::new(Arc::new(TooFewDecisions));

    let error = run(&operation, vec![kickoff(), calls(&["a", "b"])])
        .await
        .err()
        .unwrap();

    assert_eq!(
        error.to_string(),
        "tool approval returned 1 decisions for 2 tool calls"
    );
}

/// Gates the calls whose ids it was given, with a prompt naming the call.
struct FakeGate(&'static [&'static str]);

#[async_trait]
impl ApprovalGate<()> for FakeGate {
    async fn gate(
        &self,
        _session: &(),
        _conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<Option<String>>> {
        Ok(requests
            .iter()
            .map(|request| {
                self.0
                    .contains(&request.id.as_str())
                    .then(|| format!("gated {}", request.id))
            })
            .collect())
    }
}

#[tokio::test]
async fn a_gate_asks_for_calls_the_host_would_allow() -> Result<()> {
    let approval = FakeApproval::new(&[
        ("allowed", Reply::Allow),
        ("asked", Reply::Ask(Some("host prompt"))),
        ("denied", Reply::Deny("no")),
    ]);
    let operation = ToolApprovalOperation::new(approval.clone())
        .with_gate(Arc::new(FakeGate(&["allowed", "asked", "denied"])));

    let outcome = run(
        &operation,
        vec![kickoff(), calls(&["allowed", "asked", "denied", "free"])],
    )
    .await?;

    let prompts: Vec<_> = outcome
        .confirmation_requests()
        .into_iter()
        .filter_map(confirmation_request_of)
        .map(|(id, _, prompt)| (id, prompt.unwrap()))
        .collect();
    assert_eq!(
        prompts,
        vec![
            ("allowed".to_string(), "gated allowed".to_string()),
            (
                "asked".to_string(),
                "gated asked\n\nhost prompt".to_string()
            ),
        ]
    );
    assert_eq!(
        outcome.responses(),
        vec![("denied".to_string(), "no".to_string())]
    );
    assert_eq!(approval.checked().len(), 1);
    Ok(())
}

#[tokio::test]
async fn always_allowing_a_gated_call_allows_it_once_after_a_reload() -> Result<()> {
    let approval = FakeApproval::new(&[]);
    let gated = ToolApprovalOperation::new(approval.clone()).with_gate(Arc::new(FakeGate(&["c"])));
    let mut messages = vec![kickoff(), calls(&["c"])];
    let outcome = run(&gated, messages.clone()).await?;
    messages.extend(outcome.appended);
    messages.push(click("c", Permission::AlwaysAllow));

    let reloaded = ToolApprovalOperation::new(approval.clone());
    let outcome = run(&reloaded, messages).await?;

    assert_eq!(outcome.status, Some(RunStatus::Continuing));
    assert_eq!(
        approval.told(),
        vec![("c".to_string(), Permission::AllowOnce)]
    );
    Ok(())
}

#[tokio::test]
async fn always_allowing_an_ungated_confirmation_still_reaches_the_host() -> Result<()> {
    let approval = FakeApproval::new(&[("c", Reply::Ask(None))]);
    let operation =
        ToolApprovalOperation::new(approval.clone()).with_gate(Arc::new(FakeGate(&["other"])));
    let mut messages = vec![kickoff(), calls(&["c"])];
    let outcome = run(&operation, messages.clone()).await?;
    messages.extend(outcome.appended);
    messages.push(click("c", Permission::AlwaysAllow));

    run(&operation, messages).await?;

    assert_eq!(
        approval.told(),
        vec![("c".to_string(), Permission::AlwaysAllow)]
    );
    Ok(())
}

#[tokio::test]
async fn the_host_prepares_only_calls_a_gate_asks_about_after_it_allowed_them() -> Result<()> {
    let approval = Arc::new(FakeApproval {
        replies: vec![("asked", Reply::Ask(None))],
        unpreparable: vec!["broken"],
        ..Default::default()
    });
    let operation = ToolApprovalOperation::new(approval.clone())
        .with_gate(Arc::new(FakeGate(&["gated", "asked", "broken"])));

    let outcome = run(
        &operation,
        vec![kickoff(), calls(&["gated", "asked", "broken", "free"])],
    )
    .await?;

    assert_eq!(*approval.prepared.lock().unwrap(), ["gated", "broken"]);
    assert_eq!(outcome.confirmation_requests().len(), 2);
    assert_eq!(
        outcome.responses(),
        vec![("broken".to_string(), "cannot prepare".to_string())]
    );
    Ok(())
}
