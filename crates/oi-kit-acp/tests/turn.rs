mod common;

use agent_client_protocol::schema::v1::{
    ContentChunk, PermissionOptionKind, SessionUpdate, StopReason, ToolCall, ToolKind, Usage,
};
use agent_client_protocol::Error;
use anyhow::Result;
use async_trait::async_trait;
use common::{connect, finished, permission, permission_request, says, settle, withdrawn, within};
use futures::future::BoxFuture;
use futures::FutureExt;
use oi_kit_acp::client::testing::{MockAgent, MockHandle, Step, SESSION_ID};
use oi_kit_acp::client::{pending_input, AcpAgent, AcpTurn};
use oi_kit_agent::events::AgentEvent;
use oi_kit_agent::inference::InferenceEffect;
use oi_kit_agent::machine::{self, EffectHandler, MachineSession, SessionLoader, StateMachine};
use oi_kit_agent::operation::{
    ConversationEffect, Emitter, MachineEffect, COMPLETED, SUBMITTED, TURN,
};
use oi_kit_agent::steer::{SteerOperation, SteerQueue};
use oi_kit_provider_types::conversation::message::{
    ActionRequiredData, InferenceMetadata, Message, MessageContent, MessageErrorKind,
    MessageMetadata, TOOL_META_EXTERNAL_DISPATCH_KEY,
};
use oi_kit_provider_types::conversation::token_usage::{ProviderStats, ProviderUsage};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::permission::Permission;
use rmcp::model::{Annotations, Role, TextContent};
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const NOTICE: &str =
    "agent: The previous turn was interrupted before the agent finished. Its input was not sent again.";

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

enum Effect {
    Conversation(ConversationEffect),
    Usage(Box<ProviderUsage>),
}

impl From<Message> for Effect {
    fn from(message: Message) -> Self {
        Self::Conversation(message.into())
    }
}

impl From<ConversationEffect> for Effect {
    fn from(effect: ConversationEffect) -> Self {
        Self::Conversation(effect)
    }
}

impl MachineEffect for Effect {
    fn ensure_message_ids(&mut self) {
        if let Self::Conversation(effect) = self {
            effect.ensure_message_ids();
        }
    }
}

impl InferenceEffect for Effect {
    fn record_usage(usage: ProviderUsage) -> Self {
        Self::Usage(Box::new(usage))
    }
}

fn show(message: &Message) -> String {
    let who = match message.role {
        Role::User => "user",
        Role::Assistant => "agent",
    };
    let content: Vec<_> = message
        .content
        .iter()
        .map(|content| match content {
            MessageContent::Text(text) => format!("{who}: {}", text.text),
            MessageContent::Image(_) => format!("{who}: an image"),
            MessageContent::Thinking(thinking) => format!("{who} thinks {}", thinking.thinking),
            MessageContent::ToolRequest(request) => format!("{who} calls {}", request.id),
            MessageContent::ToolResponse(response) => {
                let result = response.tool_result.as_ref().unwrap();
                format!(
                    "{}: {}",
                    response.id,
                    result.content[0].as_text().unwrap().text
                )
            }
            MessageContent::ActionRequired(card) => match &card.data {
                ActionRequiredData::ToolConfirmation { id, .. } => format!("card for {id}"),
                other => panic!("unexpected card: {other:?}"),
            },
            MessageContent::Error(error) => format!("{:?} error", error.kind),
            other => panic!("unexpected content: {other:?}"),
        })
        .collect();
    content.join(" + ")
}

/// Saves effects one at a time, as goose does, and can die between two of them.
struct Runtime {
    session: Mutex<Session>,
    saved: Mutex<Vec<String>>,
    timing: Mutex<Option<ProviderStats>>,
    saves_left: Mutex<usize>,
}

impl Runtime {
    fn messages(&self) -> Vec<Message> {
        self.session.lock().unwrap().0.messages().clone()
    }

    fn shown(&self) -> Vec<String> {
        self.messages().iter().map(show).collect()
    }

    fn saved(&self) -> Vec<String> {
        self.saved.lock().unwrap().clone()
    }

    fn note(&self, id: &str, key: &str) -> Option<serde_json::Value> {
        let messages = self.messages();
        let message = messages
            .iter()
            .find(|message| message.id.as_deref() == Some(id))
            .unwrap();
        message.metadata.operation_note(TURN, key).cloned()
    }

    fn add(&self, message: Message) {
        self.session.lock().unwrap().0.messages_mut().push(message);
    }

    fn die_after(&self, saves: usize) {
        *self.saves_left.lock().unwrap() = saves;
    }
}

#[async_trait]
impl SessionLoader<Session> for Runtime {
    async fn load(&self, _session_id: &str) -> Result<Session> {
        Ok(self.session.lock().unwrap().clone())
    }
}

#[async_trait]
impl EffectHandler<Session, Effect> for Runtime {
    async fn apply_effects(
        &self,
        _session: &Session,
        effects: &mut [Effect],
        _emit: &Emitter,
    ) -> Result<()> {
        for effect in effects {
            let mut saves_left = self.saves_left.lock().unwrap();
            anyhow::ensure!(*saves_left > 0, "the process died");
            *saves_left -= 1;

            let mut session = self.session.lock().unwrap();
            let saved = match effect {
                Effect::Conversation(ConversationEffect::AppendMessage(message)) => {
                    assert!(message.id.is_some());
                    session.0.messages_mut().push(message.clone());
                    show(message)
                }
                Effect::Conversation(ConversationEffect::SetMessageOperationNote {
                    message_id,
                    operation,
                    key,
                    value,
                }) => {
                    session
                        .0
                        .messages_mut()
                        .iter_mut()
                        .find(|message| message.id.as_ref() == Some(message_id))
                        .expect("a note on a message that was never saved")
                        .metadata
                        .set_operation_note(operation, key, value.clone());
                    format!("{message_id} {key}: {value}")
                }
                Effect::Usage(usage) => {
                    *self.timing.lock().unwrap() = usage.stats.clone();
                    format!(
                        "{} tokens of {}",
                        usage.usage.total_tokens.unwrap(),
                        usage.model
                    )
                }
                Effect::Conversation(_) => panic!("unexpected effect"),
            };
            self.saved.lock().unwrap().push(saved);
        }
        Ok(())
    }
}

struct Harness {
    agent: Arc<AcpAgent>,
    mock: MockHandle,
    runtime: Arc<Runtime>,
    steer: SteerQueue,
}

struct Run {
    cancel: CancellationToken,
    events: mpsc::UnboundedReceiver<AgentEvent>,
    done: JoinHandle<Result<()>>,
}

impl Harness {
    async fn new(agent: MockAgent, messages: impl IntoIterator<Item = Message>) -> Self {
        let (agent, mock) = connect(agent).await;
        agent.open_new(Path::new("/work"), &[]).await.unwrap();
        Self {
            agent: Arc::new(agent),
            mock,
            runtime: Arc::new(Runtime {
                session: Mutex::new(Session(Conversation::new_unvalidated(messages))),
                saved: Mutex::default(),
                timing: Mutex::default(),
                saves_left: Mutex::new(usize::MAX),
            }),
            steer: SteerQueue::default(),
        }
    }

    fn turn(
        &self,
        memo: Option<&str>,
        auto_approve: impl Fn() -> bool + Send + Sync + 'static,
        before_prompt: impl Fn() -> BoxFuture<'static, Result<()>> + Send + Sync + 'static,
    ) -> AcpTurn {
        AcpTurn::new(
            self.agent.clone(),
            "mock".to_string(),
            "model".to_string(),
            memo.map(str::to_string),
            auto_approve,
            before_prompt,
        )
    }

    fn plain_turn(&self) -> AcpTurn {
        self.turn(None, || false, ready)
    }

    fn machine(
        &self,
        turn: AcpTurn,
        cancel: CancellationToken,
    ) -> StateMachine<'static, Session, Effect> {
        StateMachine::new(
            vec![
                machine::Step::Operation(Arc::new(turn)),
                machine::Step::Operation(Arc::new(SteerOperation::new(self.steer.clone()))),
            ],
            cancel,
        )
    }

    fn start(&self, turn: AcpTurn) -> Run {
        let cancel = CancellationToken::new();
        let (tx, events) = mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel.clone());
        let machine = self.machine(turn, cancel.clone());
        let runtime = self.runtime.clone();
        let done = tokio::spawn(async move {
            machine.run(&*runtime, "session", &emit).await?;
            Ok(())
        });
        Run {
            cancel,
            events,
            done,
        }
    }

    async fn run(&self, turn: AcpTurn) -> Result<Vec<String>> {
        self.start(turn).finish().await
    }

    fn prompts(&self) -> Vec<Vec<String>> {
        self.mock
            .received("session/prompt")
            .iter()
            .map(|params| {
                params["prompt"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|block| block.get("text").unwrap_or(&block["type"]))
                    .map(|text| text.as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    }
}

impl Run {
    async fn next_message(&mut self) -> Message {
        match within(self.events.recv()).await {
            Some(AgentEvent::Message(message)) => message,
            other => panic!("expected a message, got {other:?}"),
        }
    }

    async fn next(&mut self) -> String {
        show(&self.next_message().await)
    }

    /// The approval ID of the card for this tool call, which comes next.
    async fn next_card(&mut self, call: &str) -> String {
        let message = self.next_message().await;
        assert_eq!(show(&message), format!("card for {call}"));
        let [MessageContent::ActionRequired(card)] = &message.content[..] else {
            panic!("expected a card, got {message:?}");
        };
        let ActionRequiredData::ToolConfirmation { approval_id, .. } = &card.data else {
            panic!("unexpected card: {card:?}");
        };
        approval_id.clone().expect("the card has an approval ID")
    }

    /// What was emitted from here on, once the run is over.
    async fn finish(mut self) -> Result<Vec<String>> {
        within(self.done).await.unwrap()?;
        let mut emitted = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            let AgentEvent::Message(message) = event else {
                panic!("expected a message, got {event:?}");
            };
            emitted.push(show(&message));
        }
        Ok(emitted)
    }
}

fn ready() -> BoxFuture<'static, Result<()>> {
    async { Ok(()) }.boxed()
}

fn user(id: &str, text: &str) -> Message {
    Message::user().with_text(text).with_id(id)
}

fn turn_context(id: &str, text: &str) -> Message {
    user(id, text).with_metadata(MessageMetadata::agent_only().with_turn_context())
}

fn call(id: &'static str) -> Step {
    Step::Update(SessionUpdate::ToolCall(
        ToolCall::new(id, id).kind(ToolKind::Read),
    ))
}

fn selected(option: &str) -> serde_json::Value {
    json!({ "outcome": { "outcome": "selected", "optionId": option } })
}

#[tokio::test]
async fn input_is_marked_before_it_is_sent_and_completed_after_the_output_is_saved() {
    let (answer, may_answer) = oneshot::channel();
    let for_the_user = TextContent::new("shown to the user")
        .with_annotations(Annotations::default().with_audience(vec![Role::User]));
    let harness = Harness::new(
        MockAgent {
            prompts: vec![vec![
                Step::Gate(may_answer),
                Step::Update(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
                    "hmm".into(),
                ))),
                says("Hel"),
                says("lo"),
                call("list"),
                finished("list", "three files"),
                says("done"),
                Step::End(StopReason::EndTurn, Some(Usage::new(30, 10, 20))),
            ]],
            ..Default::default()
        },
        [
            user("old", "never answered by the provider before"),
            Message::assistant()
                .with_error(MessageErrorKind::Other, "that provider failed")
                .with_id("error"),
            turn_context("before", "the time is noon"),
            user("input", "hello").with_content(MessageContent::Text(for_the_user)),
            turn_context("after", "the time is one"),
        ],
    )
    .await;
    assert_eq!(pending_input(&harness.runtime.messages()), 3);

    let run = harness.start(harness.plain_turn());
    harness.mock.wait_for("session/prompt", 1).await;
    assert_eq!(harness.runtime.saved(), ["input submitted: true"]);
    let thinking = Duration::from_millis(30);
    tokio::time::sleep(thinking).await;
    answer.send(()).unwrap();
    let emitted = run.finish().await.unwrap();

    assert_eq!(harness.prompts(), [["hello"]]);
    let timing = harness.runtime.timing.lock().unwrap().clone().unwrap();
    let first_token = timing.time_to_first_token_ms.unwrap();
    assert!(first_token >= thinking.as_millis() as u64, "{first_token}");
    assert!(timing.elapsed_ms.unwrap() >= first_token);
    assert_eq!(
        emitted,
        [
            "agent thinks hmm",
            "agent: Hel",
            "agent: lo",
            "agent calls list",
            "list: three files",
            "agent: done",
        ]
    );
    assert_eq!(
        harness.runtime.saved(),
        [
            "input submitted: true",
            "agent thinks hmm",
            "agent: Hello",
            "agent calls list",
            "list: three files",
            "agent: done",
            "30 tokens of model",
            "input completed: \"end_turn\"",
        ]
    );
    let messages = harness.runtime.messages();
    for message in &messages[5..] {
        let stamp = InferenceMetadata {
            provider: "mock".to_string(),
            requested_model: "model".to_string(),
            resolved_model: None,
            provider_session_id: Some(SESSION_ID.to_string()),
        };
        assert_eq!(
            message.metadata.inference,
            (message.role == Role::Assistant).then_some(stamp),
            "{}",
            show(message)
        );
    }
    assert_eq!(
        messages[7].content[0].as_tool_request().unwrap().tool_meta,
        Some(json!({ TOOL_META_EXTERNAL_DISPATCH_KEY: true, "goose.acp.kind": "read" }))
    );
}

#[tokio::test]
async fn input_is_sent_once_whatever_the_turn_leaves_behind() {
    for (script, left_behind) in [
        (vec![], vec![]),
        (
            vec![call("list"), finished("list", "three files")],
            vec!["agent calls list", "list: three files"],
        ),
        (
            vec![call("list")],
            vec![
                "agent calls list",
                "list: Tool call was interrupted before completing",
            ],
        ),
    ] {
        let harness = Harness::new(
            MockAgent {
                prompts: vec![script],
                ..Default::default()
            },
            [user("input", "go")],
        )
        .await;

        harness.run(harness.plain_turn()).await.unwrap();
        harness.run(harness.plain_turn()).await.unwrap();

        assert_eq!(harness.prompts(), [["go"]]);
        assert_eq!(harness.runtime.shown()[1..], left_behind);
        assert_eq!(
            harness.runtime.note("input", COMPLETED),
            Some(json!("end_turn"))
        );
    }
}

#[tokio::test]
async fn a_run_that_died_is_not_repeated_and_the_user_is_told() {
    let output = ["agent: partial", "agent calls list", "list: three files"];
    let harness = || {
        Harness::new(
            MockAgent {
                prompts: vec![
                    vec![
                        says("partial"),
                        call("list"),
                        finished("list", "three files"),
                        Step::End(StopReason::EndTurn, Some(Usage::new(30, 10, 20))),
                    ],
                    vec![says("second answer")],
                ],
                ..Default::default()
            },
            [user("first", "first")],
        )
    };
    let whole = {
        let harness = harness().await;
        harness.run(harness.plain_turn()).await.unwrap();
        harness.runtime.saved().len()
    };

    for died_after in 0..=whole {
        let harness = harness().await;
        harness.runtime.die_after(died_after);
        let died = harness.run(harness.plain_turn()).await.is_err();
        assert_eq!(died, died_after < whole);
        harness.runtime.die_after(usize::MAX);

        harness.runtime.add(user("second", "second"));
        harness.run(harness.plain_turn()).await.unwrap();

        let (prompts, completed, shown) = if died_after == 0 {
            (
                vec![vec!["first", "second"]],
                "end_turn",
                [&["user: first", "user: second"], &output[..]].concat(),
            )
        } else if died {
            let output_saved = (died_after - 1).min(output.len());
            (
                vec![vec!["first"], vec!["second"]],
                "interrupted",
                [
                    &["user: first"],
                    &output[..output_saved],
                    &["user: second", NOTICE, "agent: second answer"],
                ]
                .concat(),
            )
        } else {
            (
                vec![vec!["first"], vec!["second"]],
                "end_turn",
                [
                    &["user: first"],
                    &output[..],
                    &["user: second", "agent: second answer"],
                ]
                .concat(),
            )
        };
        let context = format!("the first run died after {died_after} of {whole} saves");
        assert_eq!(harness.prompts(), prompts, "{context}");
        assert_eq!(harness.runtime.shown(), shown, "{context}");
        assert_eq!(
            harness.runtime.note("first", COMPLETED),
            Some(json!(completed)),
            "{context}"
        );
    }
}

#[tokio::test]
async fn new_input_stays_marked_when_the_run_that_reports_a_dead_one_dies_too() {
    for died_after in 1..=2 {
        let mut cut_off = user("first", "first");
        cut_off
            .metadata
            .set_operation_note(TURN, SUBMITTED, json!(true));
        let harness = Harness::new(MockAgent::default(), [cut_off, user("second", "second")]).await;
        harness
            .steer
            .lock()
            .await
            .push_back(Message::user().with_text("queued"));

        harness.runtime.die_after(died_after);
        assert!(harness.run(harness.plain_turn()).await.is_err());
        harness.runtime.die_after(usize::MAX);
        harness.run(harness.plain_turn()).await.unwrap();

        let context = format!("the run that found it died after {died_after} saves");
        settle(&harness.agent).await;
        assert!(harness.prompts().is_empty(), "{context}");
        assert_eq!(harness.runtime.shown().last().unwrap(), NOTICE, "{context}");
        for input in ["first", "second"] {
            assert_eq!(
                harness.runtime.note(input, COMPLETED),
                Some(json!("interrupted")),
                "{input}, {context}"
            );
        }
        assert_eq!(harness.steer.lock().await.len(), 1, "{context}");
    }
}

#[tokio::test]
async fn input_that_was_cut_off_ends_the_run_when_nothing_new_came_with_it() {
    let mut cut_off = user("input", "go");
    cut_off
        .metadata
        .set_operation_note(TURN, SUBMITTED, json!(true));
    let harness = Harness::new(
        MockAgent::default(),
        [
            cut_off,
            Message::assistant().with_text("partial").with_id("partial"),
        ],
    )
    .await;
    harness
        .steer
        .lock()
        .await
        .push_back(Message::user().with_text("queued"));

    let stopped_at_once = harness.start(harness.plain_turn());
    stopped_at_once.cancel.cancel();
    stopped_at_once.finish().await.unwrap();
    assert!(harness.runtime.saved().is_empty());

    harness.runtime.die_after(1);
    assert!(harness.run(harness.plain_turn()).await.is_err());
    harness.runtime.die_after(usize::MAX);
    harness.run(harness.plain_turn()).await.unwrap();

    settle(&harness.agent).await;
    assert!(harness.prompts().is_empty());
    assert_eq!(harness.runtime.shown().last().unwrap(), NOTICE);
    assert_eq!(
        harness.runtime.note("input", COMPLETED),
        Some(json!("interrupted"))
    );
    assert_eq!(
        harness.steer.lock().await.len(),
        1,
        "the run ended on the notice"
    );
}

#[tokio::test]
async fn a_cancelled_turn_is_closed_and_cannot_reach_into_the_next_one() {
    let (send_late, late) = oneshot::channel();
    let (finish_first, first_finished) = oneshot::channel();
    let harness = Harness::new(
        MockAgent {
            prompts: vec![
                vec![
                    says("working"),
                    call("build"),
                    Step::Gate(late),
                    says("late"),
                    finished("build", "built"),
                    Step::Gate(first_finished),
                    Step::End(StopReason::Cancelled, None),
                ],
                vec![says("second answer")],
            ],
            ..Default::default()
        },
        [user("first", "build it")],
    )
    .await;

    let mut run = harness.start(harness.plain_turn());
    assert_eq!(run.next().await, "agent: working");
    assert_eq!(run.next().await, "agent calls build");
    run.cancel.cancel();
    let closing = run.finish().await.unwrap();

    harness.mock.wait_for("session/cancel", 1).await;
    assert_eq!(
        closing,
        ["build: Tool call was interrupted before completing"]
    );
    assert_eq!(
        harness.runtime.saved(),
        [
            "first submitted: true",
            "agent: working",
            "agent calls build",
            "build: Tool call was interrupted before completing",
            "first completed: \"cancelled\"",
        ]
    );

    harness.runtime.add(user("second", "and now?"));
    let run = harness.start(harness.plain_turn());
    within(async {
        while harness.runtime.note("second", SUBMITTED).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    send_late.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    settle(&harness.agent).await;
    assert_eq!(
        harness.prompts(),
        [["build it"]],
        "the agent has not answered the first prompt yet"
    );

    finish_first.send(()).unwrap();
    let emitted = run.finish().await.unwrap();

    assert_eq!(emitted, ["agent: second answer"]);
    assert_eq!(harness.prompts(), [["build it"], ["and now?"]]);
    assert_eq!(
        harness.runtime.shown()[4..],
        ["user: and now?", "agent: second answer"]
    );
    assert_eq!(harness.mock.received("session/cancel").len(), 1);
}

#[tokio::test]
async fn a_run_cancelled_before_its_prompt_went_out_sends_nothing() {
    let harness = Harness::new(MockAgent::default(), [user("input", "go")]).await;
    let cancel = CancellationToken::new();
    let (tx, _events) = mpsc::unbounded_channel();
    let emit = Emitter::new(tx, cancel.clone());
    let machine = harness.machine(harness.plain_turn(), cancel.clone());

    let session = harness.runtime.load("session").await.unwrap();
    let mut marked = machine.step(&session, &emit).await.unwrap();
    machine
        .apply(&*harness.runtime, &session, &mut marked.effects, &emit)
        .await
        .unwrap();
    cancel.cancel();
    machine
        .run(&*harness.runtime, "session", &emit)
        .await
        .unwrap();
    harness.run(harness.plain_turn()).await.unwrap();

    settle(&harness.agent).await;
    assert!(harness.prompts().is_empty());
    assert!(harness.mock.received("session/cancel").is_empty());
    assert_eq!(
        harness.runtime.saved(),
        ["input submitted: true", "input completed: \"cancelled\""]
    );
}

#[tokio::test]
async fn permission_requests_are_shown_once_and_answered_through_the_agent() {
    use PermissionOptionKind::{AllowOnce, RejectOnce};
    let (_finish_second, second_finished) = oneshot::channel();
    let harness = Harness::new(
        MockAgent {
            prompts: vec![
                vec![
                    call("list"),
                    call("delete"),
                    Step::Permissions(vec![
                        permission("list", &[AllowOnce, RejectOnce]),
                        permission("delete", &[AllowOnce, RejectOnce]),
                    ]),
                    finished("list", "three files"),
                    finished("delete", "deleted anyway"),
                    call("build"),
                    permission_request("build", &[RejectOnce, AllowOnce]),
                    finished("build", "built"),
                ],
                vec![
                    permission_request("never answered", &[AllowOnce]),
                    Step::Gate(second_finished),
                    Step::End(StopReason::Cancelled, None),
                ],
            ],
            ..Default::default()
        },
        [user("first", "clean up")],
    )
    .await;
    let approves = Arc::new(AtomicBool::new(false));
    let turn = || {
        let approves = approves.clone();
        harness.turn(None, move || approves.load(Ordering::SeqCst), ready)
    };

    let mut run = harness.start(turn());
    let mut opened = Vec::new();
    for _ in 0..2 {
        opened.push(run.next().await);
    }
    assert_eq!(opened, ["agent calls list", "agent calls delete"]);
    let list = run.next_card("list").await;
    let delete = run.next_card("delete").await;
    approves.store(true, Ordering::SeqCst);
    let agent = &harness.agent;
    assert!(
        agent
            .answer_permission("list", &list, Permission::AllowOnce)
            .await
    );
    assert!(
        agent
            .answer_permission("delete", &delete, Permission::DenyOnce)
            .await
    );
    let emitted = run.finish().await.unwrap();

    assert_eq!(
        emitted,
        [
            "list: three files",
            "delete: Tool call was denied.",
            "agent calls build",
            "build: built",
        ]
    );
    assert_eq!(
        harness.mock.received("session/request_permission"),
        [
            selected("AllowOnce"),
            selected("RejectOnce"),
            selected("AllowOnce")
        ]
    );
    assert_eq!(
        harness.runtime.shown()[1..],
        [
            "agent calls list",
            "agent calls delete",
            "list: three files",
            "delete: Tool call was denied.",
            "agent calls build",
            "build: built",
        ],
        "a card is not part of the conversation"
    );

    approves.store(false, Ordering::SeqCst);
    harness.runtime.add(user("second", "and again"));
    let mut run = harness.start(turn());
    assert_eq!(run.next().await, "card for never answered");
    run.cancel.cancel();
    run.finish().await.unwrap();

    harness.mock.wait_for("session/cancel", 1).await;
    harness.mock.wait_for("session/request_permission", 4).await;
    assert_eq!(
        harness.mock.received("session/request_permission")[3],
        withdrawn()
    );
    assert_eq!(harness.mock.received("session/cancel").len(), 1);
    assert_eq!(
        harness.runtime.note("second", COMPLETED),
        Some(json!("cancelled"))
    );
}

#[tokio::test]
async fn a_turn_that_fails_is_saved_as_an_error_after_what_the_agent_got_done() {
    let script = |steps| MockAgent {
        prompts: vec![steps],
        ..Default::default()
    };
    for (agent, model_is_rejected, sent, saved, reason) in [
        (
            script(vec![
                says("partial"),
                call("build"),
                Step::Fail(Error::internal_error().data("out of memory")),
            ]),
            false,
            1,
            vec![
                "agent: partial",
                "agent calls build",
                "build: Tool call was interrupted before completing",
                "Other error",
            ],
            "out of memory",
        ),
        (
            script(vec![Step::Fail(Error::auth_required())]),
            false,
            1,
            vec!["Authentication error"],
            "Authentication required",
        ),
        (
            MockAgent {
                crashes_on: Some("session/prompt"),
                ..Default::default()
            },
            false,
            1,
            vec!["Other error"],
            "The agent closed the connection",
        ),
        (
            MockAgent::default(),
            true,
            0,
            vec!["Other error"],
            "Failed to set ACP model option",
        ),
    ] {
        let harness = Harness::new(agent, [user("input", "go")]).await;
        let turn = harness.turn(
            None,
            || false,
            move || {
                async move {
                    anyhow::ensure!(!model_is_rejected, "Failed to set ACP model option");
                    Ok(())
                }
                .boxed()
            },
        );

        harness.run(turn).await.unwrap();
        harness.run(harness.plain_turn()).await.unwrap();

        assert_eq!(harness.prompts().len(), sent, "{reason}");
        let expected = [
            &["input submitted: true"],
            &saved[..],
            &["input completed: \"error\""],
        ]
        .concat();
        assert_eq!(harness.runtime.saved(), expected, "{reason}");
        let messages = harness.runtime.messages();
        let error = messages.last().unwrap().error().unwrap();
        assert!(error.message.contains(reason), "{}", error.message);
    }
}

#[tokio::test]
async fn the_memo_goes_out_once_ahead_of_the_first_prompt_the_agent_can_see() {
    const MEMO: &str = "what was said before: cafe\u{301} \u{e0041}";
    let (answer, may_answer) = oneshot::channel();
    let for_the_user = TextContent::new("shown to the user")
        .with_annotations(Annotations::default().with_audience(vec![Role::User]));
    let harness = Harness::new(
        MockAgent {
            prompts: vec![vec![Step::Gate(may_answer)], vec![]],
            ..Default::default()
        },
        [
            Message::assistant()
                .with_text("an earlier answer")
                .with_id("earlier"),
            Message::user()
                .with_content(MessageContent::Text(for_the_user))
                .with_id("unseen"),
        ],
    )
    .await;
    harness.steer.lock().await.push_back(
        Message::user()
            .with_image("aGk=", "image/png")
            .with_text("look"),
    );

    let run = harness.start(harness.turn(Some(MEMO), || false, ready));
    harness.mock.wait_for("session/prompt", 1).await;
    harness
        .steer
        .lock()
        .await
        .push_back(Message::user().with_text("and more"));
    answer.send(()).unwrap();
    run.finish().await.unwrap();

    assert_eq!(
        harness.runtime.note("unseen", COMPLETED),
        Some(json!("empty"))
    );
    assert_eq!(
        harness.prompts(),
        [vec![MEMO, "image", "look"], vec!["and more"]]
    );
}

#[tokio::test]
async fn a_prompt_the_agent_turns_down_is_tried_once_more_without_the_memo() {
    let refuse = || Step::Fail(Error::invalid_params().data("prompt too long"));
    for (scripts, attempts, ends_on) in [
        (vec![vec![refuse()], vec![says("fine")]], 2, "agent: fine"),
        (vec![vec![refuse()], vec![refuse()]], 2, "Other error"),
        (
            vec![vec![Step::Fail(Error::auth_required())]],
            1,
            "Authentication error",
        ),
        (vec![vec![says("partial"), refuse()]], 1, "Other error"),
    ] {
        let harness = Harness::new(
            MockAgent {
                prompts: scripts,
                ..Default::default()
            },
            [user("input", "go")],
        )
        .await;

        harness
            .run(harness.turn(Some("memo"), || false, ready))
            .await
            .unwrap();

        assert_eq!(
            harness.prompts(),
            [vec!["memo", "go"], vec!["go"]][..attempts],
            "{ends_on}"
        );
        assert_eq!(harness.runtime.shown().last().unwrap(), ends_on);
    }
}

#[tokio::test]
async fn messages_queued_during_a_turn_are_sent_together_after_it() {
    for first_answer in [vec![says("first answer")], vec![]] {
        let (answer, may_answer) = oneshot::channel();
        let mut first_turn = first_answer;
        first_turn.push(Step::Gate(may_answer));
        let harness = Harness::new(
            MockAgent {
                prompts: vec![first_turn, vec![says("second answer")]],
                ..Default::default()
            },
            [user("input", "go")],
        )
        .await;

        let run = harness.start(harness.plain_turn());
        harness.mock.wait_for("session/prompt", 1).await;
        harness.steer.lock().await.extend([
            Message::user().with_text("one"),
            Message::user().with_text("two"),
        ]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        settle(&harness.agent).await;
        assert_eq!(harness.prompts(), [["go"]]);
        assert_eq!(harness.steer.lock().await.len(), 2);
        answer.send(()).unwrap();
        run.finish().await.unwrap();

        assert_eq!(harness.prompts(), [vec!["go"], vec!["one", "two"]]);
        let shown = harness.runtime.shown();
        assert_eq!(
            shown[shown.len() - 3..],
            ["user: one", "user: two", "agent: second answer"]
        );
        for message in harness.runtime.messages() {
            if message.role == Role::User {
                assert_eq!(
                    message.metadata.operation_note(TURN, COMPLETED),
                    Some(&json!("end_turn")),
                    "{}",
                    show(&message)
                );
            }
        }
    }
}
