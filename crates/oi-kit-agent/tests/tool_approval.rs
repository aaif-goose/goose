use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::{
    events::AgentEvent,
    machine::{EffectHandler, MachineSession, SessionLoader, StateMachine, Step},
    operation::{
        applied, messages_since_kickoff, not_applicable, yielded, ConversationEffect, Emitter,
        Operation, OperationResult, RunStatus,
    },
    tool_approval::{
        confirmation_response_message, ApprovalDecision, ToolApproval, ToolApprovalOperation,
        DEFAULT_DECLINED_MESSAGE,
    },
    tool_call_state::{pending_tool_requests, EXECUTABLE_KEY},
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
impl<S: Sync> ToolApproval<S> for FakeApproval {
    async fn check(
        &self,
        _session: &S,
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

    async fn on_confirmation(
        &self,
        _session: &S,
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

#[derive(Clone)]
struct Session(Conversation);

impl MachineSession for Session {
    fn id(&self) -> &str {
        "session"
    }

    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.0)
    }
}

/// A host's saved conversation and the events it has been sent.
struct Host {
    saved: Mutex<Vec<Message>>,
    tx: mpsc::UnboundedSender<AgentEvent>,
    rx: Mutex<mpsc::UnboundedReceiver<AgentEvent>>,
    /// Sent before the effects of the same step were saved.
    sent_before_a_save: Mutex<Vec<Message>>,
}

impl Host {
    fn new(messages: Vec<Message>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            saved: Mutex::new(messages),
            tx,
            rx: Mutex::new(rx),
            sent_before_a_save: Mutex::default(),
        }
    }

    fn save(&self, message: Message) {
        self.saved.lock().unwrap().push(message);
    }

    fn sent(&self) -> Vec<Message> {
        let mut rx = self.rx.lock().unwrap();
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|event| match event {
                AgentEvent::Message(message) => Some(message),
                _ => None,
            })
            .collect()
    }

    /// What a host reopening the session finds still waiting for an answer.
    fn unanswered(&self) -> Vec<String> {
        let saved = self.saved.lock().unwrap();
        let answered: Vec<_> = saved
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|content| match content {
                MessageContent::ActionRequired(action) => match &action.data {
                    ActionRequiredData::ToolConfirmationResponse { id, .. } => Some(id.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        saved
            .iter()
            .filter_map(confirmation_request_of)
            .map(|(id, _, _)| id)
            .filter(|id| !answered.contains(id))
            .collect()
    }

    fn responded(&self) -> Vec<String> {
        let saved = self.saved.lock().unwrap();
        saved
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|content| match content {
                MessageContent::ToolResponse(response) => Some(response.id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Runs a newly built machine, as a host does after it reopens the session.
    async fn run_steps(&self, steps: Vec<Step<'_, Session>>) -> Result<()> {
        let cancel = CancellationToken::new();
        StateMachine::new(steps, cancel.clone())
            .run(self, "session", &Emitter::new(self.tx.clone(), cancel))
            .await?;
        Ok(())
    }

    /// The IDs of the confirmation requests the run sent, each already saved.
    async fn run(&self, approval: Arc<FakeApproval>) -> Result<Vec<String>> {
        self.run_steps(vec![
            Step::Operation(Arc::new(ToolApprovalOperation::new(approval))),
            Step::Operation(Arc::new(InertTools)),
        ])
        .await?;
        let sent_before_a_save = std::mem::take(&mut *self.sent_before_a_save.lock().unwrap());
        assert!(sent_before_a_save
            .iter()
            .all(|message| confirmation_request_of(message).is_none()));
        let sent = self.sent();
        let saved = self.saved.lock().unwrap();
        assert!(sent.iter().all(|message| saved.contains(message)));
        Ok(sent
            .iter()
            .map(|message| confirmation_request_of(message).expect("only requests are sent"))
            .map(|(id, _, _)| id)
            .collect())
    }
}

#[async_trait]
impl SessionLoader<Session> for Host {
    async fn load(&self, _session_id: &str) -> Result<Session> {
        let saved = self.saved.lock().unwrap().clone();
        Ok(Session(Conversation::new_unvalidated(saved)))
    }
}

#[async_trait]
impl EffectHandler<Session, ConversationEffect> for Host {
    async fn apply_effects(
        &self,
        _session: &Session,
        effects: &mut [ConversationEffect],
        _emit: &Emitter,
    ) -> Result<()> {
        self.sent_before_a_save.lock().unwrap().extend(self.sent());
        for effect in effects {
            let ConversationEffect::AppendMessage(message) = effect else {
                panic!("unexpected effect");
            };
            self.save(message.clone());
        }
        Ok(())
    }
}

struct InertTools;

#[async_trait]
impl Operation<Session> for InertTools {
    fn name(&self) -> &'static str {
        "inert_tools"
    }

    async fn run(
        &self,
        _session: &Session,
        conversation: &Conversation,
        _emit: &Emitter,
    ) -> Result<OperationResult> {
        let mut responses = Message::user();
        for request in pending_tool_requests(messages_since_kickoff(conversation)?) {
            responses = responses.with_tool_response(
                request.id.clone(),
                Ok(CallToolResult::success(vec![ContentBlock::text("ran")])),
            );
        }
        if responses.content.is_empty() {
            return not_applicable();
        }
        applied([responses.into()])
    }
}

async fn answers_two_requests_across_reloads(first: &str, second: &str) -> Result<()> {
    let approval = FakeApproval::new(&[("a", Reply::Ask(None)), ("b", Reply::Ask(None))]);
    let host = Host::new(vec![kickoff(), calls(&["a", "b"])]);

    assert_eq!(host.run(approval.clone()).await?, ["a", "b"]);

    assert!(host.run(approval.clone()).await?.is_empty());
    assert_eq!(host.unanswered(), ["a", "b"]);

    host.save(click(first, Permission::AllowOnce));
    assert!(host.run(approval.clone()).await?.is_empty());
    assert_eq!(host.unanswered(), [second]);
    assert!(host.responded().is_empty());

    assert!(host.run(approval.clone()).await?.is_empty());
    assert_eq!(host.unanswered(), [second]);

    host.save(click(second, Permission::AllowOnce));
    assert!(host.run(approval.clone()).await?.is_empty());
    assert!(host.unanswered().is_empty());
    assert_eq!(host.responded(), ["a", "b"]);
    assert_eq!(approval.checked(), vec![vec!["a", "b"]]);
    Ok(())
}

#[tokio::test]
async fn run_sends_each_confirmation_request_once_across_reloads() -> Result<()> {
    answers_two_requests_across_reloads("a", "b").await?;
    answers_two_requests_across_reloads("b", "a").await
}

#[tokio::test]
async fn run_sends_no_confirmation_request_for_allowed_calls() -> Result<()> {
    let host = Host::new(vec![kickoff(), calls(&["a", "b"])]);

    assert!(host.run(FakeApproval::new(&[])).await?.is_empty());

    assert_eq!(host.responded(), ["a", "b"]);
    Ok(())
}

/// Stands in for inference streaming a provider's own permission card.
struct ProviderCard;

#[async_trait]
impl Operation<Session> for ProviderCard {
    fn name(&self) -> &'static str {
        "provider_card"
    }

    async fn run(
        &self,
        _session: &Session,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult> {
        if conversation
            .iter()
            .any(|message| confirmation_request_of(message).is_some())
        {
            return yielded();
        }
        applied([emit.message(confirmation_request("card")).into()])
    }
}

#[tokio::test]
async fn run_does_not_resend_a_confirmation_request_another_step_sent() -> Result<()> {
    let host = Host::new(vec![kickoff()]);

    host.run_steps(vec![Step::Operation(Arc::new(ProviderCard))])
        .await?;

    assert_eq!(host.sent_before_a_save.lock().unwrap().len(), 1);
    assert!(host.sent().is_empty());
    Ok(())
}

#[tokio::test]
async fn run_sends_a_request_whose_id_an_earlier_turn_used() -> Result<()> {
    let approval = FakeApproval::new(&[("a", Reply::Ask(None))]);
    let host = Host::new(vec![kickoff(), calls(&["a"])]);
    assert_eq!(host.run(approval.clone()).await?, ["a"]);
    host.save(click("a", Permission::AllowOnce));
    assert!(host.run(approval.clone()).await?.is_empty());

    host.save(kickoff());
    host.save(calls(&["a"]));

    assert_eq!(host.run(approval).await?, ["a"]);
    Ok(())
}
