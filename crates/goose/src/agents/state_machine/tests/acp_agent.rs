use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::v1::{
    AgentCapabilities, ContentChunk, CurrentModeUpdate, PermissionOption, PermissionOptionKind,
    RequestPermissionRequest, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigSelectOption, SessionMode, SessionModeId, SessionModeState, SessionUpdate,
    StopReason, ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
    UsageUpdate,
};
use anyhow::Result;
use futures::stream::BoxStream;
use futures::StreamExt;
use oi_kit_acp::client::testing::{MockAgent, MockHandle, Step, SESSION_ID};
use oi_kit_acp::client::AcpAgent;
use oi_kit_providers::model::ModelConfig;
use rmcp::model::{CallToolRequestParams, Role};
use serde_json::json;
use test_case::test_case;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::hooks_lifecycle::{HookTestEnv, LOG_AND_BLOCK_SCRIPT, RECORD_AND_ALLOW_SCRIPT};
use crate::acp::{AgentConfig, AgentSession, ACP_CURRENT_MODEL};
use crate::agents::provider_manager::Backend;
use crate::agents::{
    AgentEvent, GoosePlatform, SessionConfig, StateMachineServices, StateMachineServicesConfig,
    TurnSettings,
};
use crate::config::permission::PermissionManager;
use crate::config::GooseMode;
use crate::conversation::message::{
    ActionRequiredData, InferenceMetadata, Message, MessageContent,
};
use crate::hooks::HookManager;
use crate::permission::Permission;
use crate::recipe::{Recipe, Response};
use crate::session::{SessionManager, SessionType};
use crate::token_counter::create_token_counter;

const AGENT: &str = "acp-test";
const UNNAMED: &str = "unnamed";

#[derive(Default)]
struct Setup {
    mock: MockAgent,
    hooks: HookManager,
    turn_settings: Option<TurnSettings>,
    mode: GooseMode,
    mode_mapping: HashMap<GooseMode, Vec<String>>,
    model_option: bool,
    history: Vec<Message>,
    saved_session_id: Option<&'static str>,
}

/// A session whose backend is a mock agent, with session naming on as it is for users.
struct Harness {
    services: Arc<StateMachineServices>,
    session_id: String,
    mock: MockHandle,
    /// Approval ID of the last card shown for each tool call.
    approvals: Mutex<HashMap<String, String>>,
    _data_dir: tempfile::TempDir,
}

type Turn<'a> = BoxStream<'a, Result<AgentEvent>>;

impl Harness {
    async fn open(setup: Setup) -> Result<Self> {
        let data_dir = tempfile::tempdir()?;
        let mut config = StateMachineServicesConfig::new(
            Arc::new(SessionManager::new(data_dir.path().to_path_buf())),
            Arc::new(PermissionManager::new(data_dir.path().to_path_buf())),
            None,
            false,
            GoosePlatform::GooseCli,
        );
        config.hooks = Some(setup.hooks);
        config.turn_settings = setup.turn_settings;
        let services = StateMachineServices::with_config(config);
        let session = services
            .session_manager
            .create_session(
                data_dir.path().to_path_buf(),
                UNNAMED.to_string(),
                SessionType::User,
                setup.mode,
            )
            .await?;
        for message in &setup.history {
            services
                .session_manager
                .add_message(&session.id, message)
                .await?;
        }

        let (mock, outgoing, incoming) = setup.mock.start();
        let agent = AgentSession::open(
            AGENT.to_string(),
            setup.mode,
            AgentConfig {
                command: PathBuf::from("mock-agent"),
                args: vec!["--acp".to_string()],
                env_remove: vec![],
                work_dir: data_dir.path().to_path_buf(),
                mcp_servers: vec![],
                session_config_options: vec![],
                model_config_option_id: setup.model_option.then(|| "model".to_string()),
                mode_mapping: setup.mode_mapping,
            },
            AcpAgent::connect_with_streams(outgoing, incoming).await?,
            setup.saved_session_id,
        )
        .await?;
        services
            .providers
            .set_backend(&session.id, Backend::Agent(Arc::new(agent)))
            .await;
        services
            .switch_provider(&session.id, AGENT, ModelConfig::new(ACP_CURRENT_MODEL))
            .await?;

        Ok(Self {
            services,
            session_id: session.id,
            mock,
            approvals: Mutex::default(),
            _data_dir: data_dir,
        })
    }

    fn session_config(&self) -> SessionConfig {
        SessionConfig {
            id: self.session_id.clone(),
            schedule_id: None,
            max_turns: None,
        }
    }

    async fn start(&self, text: &str) -> Result<Turn<'_>> {
        self.start_with(text, None).await
    }

    async fn start_with(&self, text: &str, cancel: Option<CancellationToken>) -> Result<Turn<'_>> {
        let turn = self
            .services
            .reply(
                Message::user().with_text(text),
                self.session_config(),
                cancel,
            )
            .await?;
        Ok(turn.inspect(|event| self.note_cards(event)).boxed())
    }

    fn note_cards(&self, event: &Result<AgentEvent>) {
        let Ok(AgentEvent::Message(message)) = event else {
            return;
        };
        for content in &message.content {
            if let MessageContent::ActionRequired(card) = content {
                if let ActionRequiredData::ToolConfirmation {
                    id,
                    approval_id: Some(approval_id),
                    ..
                } = &card.data
                {
                    let mut approvals = self.approvals.lock().unwrap();
                    approvals.insert(id.clone(), approval_id.clone());
                }
            }
        }
    }

    fn approval(&self, call: &str) -> Option<String> {
        self.approvals.lock().unwrap().get(call).cloned()
    }

    async fn run(&self, text: &str) -> Result<Vec<String>> {
        Ok(rest(&mut self.start(text).await?).await)
    }

    async fn saved(&self) -> Result<Vec<String>> {
        let session = self
            .services
            .session_manager
            .get_session(&self.session_id, true)
            .await?;
        Ok(session.conversation.unwrap().iter().map(show).collect())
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
                    .map(|block| block["text"].as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    }

    fn options_set(&self) -> Vec<String> {
        self.mock
            .received("session/set_config_option")
            .iter()
            .map(|params| {
                format!(
                    "{}={}",
                    params["configId"].as_str().unwrap(),
                    params["value"].as_str().unwrap()
                )
            })
            .collect()
    }

    async fn answer(&self, call: &str, permission: Permission) -> Result<()> {
        self.answer_card(call, self.approval(call).as_deref(), permission)
            .await
    }

    async fn answer_card(
        &self,
        call: &str,
        approval_id: Option<&str>,
        permission: Permission,
    ) -> Result<()> {
        self.services
            .submit_tool_confirmation(&self.session_id, call, approval_id, permission)
            .await
    }
}

async fn within<T>(what: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), what)
        .await
        .expect("timed out")
}

async fn next(turn: &mut Turn<'_>) -> String {
    loop {
        let event = within(turn.next()).await.expect("the turn is over");
        if let AgentEvent::Message(message) = event.unwrap() {
            return show(&message);
        }
    }
}

async fn rest(turn: &mut Turn<'_>) -> Vec<String> {
    let mut shown = Vec::new();
    while let Some(event) = within(turn.next()).await {
        if let AgentEvent::Message(message) = event.unwrap() {
            shown.push(show(&message));
        }
    }
    shown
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
            MessageContent::SystemNotification(notice) => format!("notice: {}", notice.msg),
            MessageContent::Error(error) => format!("error: {}", error.message),
            other => panic!("unexpected content: {other:?}"),
        })
        .collect();
    content.join(" + ")
}

fn says(text: &str) -> Step {
    Step::Update(SessionUpdate::AgentMessageChunk(ContentChunk::new(
        text.into(),
    )))
}

fn call(id: &'static str) -> Step {
    Step::Update(SessionUpdate::ToolCall(
        ToolCall::new(id, id).kind(ToolKind::Read),
    ))
}

fn finished(call: &'static str, output: &str) -> Step {
    Step::Update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        call,
        ToolCallUpdateFields::new()
            .status(ToolCallStatus::Completed)
            .content(vec![output.to_string().into()]),
    )))
}

fn permission(call: &'static str) -> RequestPermissionRequest {
    RequestPermissionRequest::new(
        SESSION_ID,
        ToolCallUpdate::new(call, ToolCallUpdateFields::new().title(call.to_string())),
        vec![
            PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
            PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
        ],
    )
}

fn chose(option: &str) -> serde_json::Value {
    json!({ "outcome": { "outcome": "selected", "optionId": option } })
}

fn select(id: &'static str, current: &str, values: &[&str]) -> SessionConfigOption {
    SessionConfigOption::select(
        id,
        id,
        current.to_string(),
        values
            .iter()
            .map(|value| SessionConfigSelectOption::new(value.to_string(), *value))
            .collect::<Vec<_>>(),
    )
}

fn model_option(current: &str, values: &[&str]) -> SessionConfigOption {
    select("model", current, values).category(SessionConfigOptionCategory::Model)
}

#[tokio::test]
async fn the_stop_hook_is_asked_after_a_turn_that_ends_without_a_reply() -> Result<()> {
    let hook = HookTestEnv::new("Stop", RECORD_AND_ALLOW_SCRIPT);
    let harness = Harness::open(Setup {
        mock: MockAgent {
            prompts: vec![vec![], vec![call("list"), finished("list", "three files")]],
            ..Default::default()
        },
        hooks: hook.hook_manager(),
        ..Default::default()
    })
    .await?;

    harness.run("say nothing").await?;
    assert_eq!(hook.payloads().len(), 1);
    harness.run("list the files").await?;
    assert_eq!(hook.payloads().len(), 2);

    assert_eq!(harness.prompts(), [["say nothing"], ["list the files"]]);
    assert_eq!(
        harness.saved().await?,
        [
            "user: say nothing",
            "user: list the files",
            "agent calls list",
            "list: three files",
        ]
    );
    within(async {
        loop {
            let session = harness
                .services
                .session_manager
                .get_session(&harness.session_id, false)
                .await
                .unwrap();
            if session.name != UNNAMED {
                break assert_eq!(session.name, "say nothing");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    Ok(())
}

fn host_settings(stop_hook_block_cap: u32) -> TurnSettings {
    TurnSettings {
        max_turns: 1,
        retry_timeout: Duration::ZERO,
        on_failure_timeout: Duration::ZERO,
        stop_hook_block_cap,
        tool_pair_summarization: false,
        defer_tools: false,
        always_load_tools: Vec::new(),
        compaction_threshold: 1.0,
        compaction_token_limit: usize::MAX,
        standalone_compaction: false,
        tool_call_cutoff: None,
        auto_effort: None,
        context_relevance: None,
    }
}

#[test_case(None, Some("1") ; "as often as the config allows")]
#[test_case(Some(host_settings(1)), None ; "as often as the host allows")]
#[tokio::test]
async fn a_stop_hook_that_blocks_has_its_reason_sent_to_the_agent(
    turn_settings: Option<TurnSettings>,
    configured_cap: Option<&str>,
) -> Result<()> {
    let _cap = env_lock::lock_env([("GOOSE_STOP_HOOK_BLOCK_CAP", configured_cap)]);
    let hook = HookTestEnv::new("Stop", LOG_AND_BLOCK_SCRIPT);
    let harness = Harness::open(Setup {
        mock: MockAgent {
            prompts: vec![vec![says("done")], vec![says("really done")]],
            ..Default::default()
        },
        hooks: hook.hook_manager(),
        turn_settings,
        ..Default::default()
    })
    .await?;

    let shown = harness.run("go").await?;

    let denial = "Stop hook `test-plugin` blocked ending this turn:\n\nnot done yet\n\n\
                  Address this policy hook denial before trying to stop again.";
    assert_eq!(harness.prompts(), [["go"], [denial]]);
    assert_eq!(hook.invocations(), 2);
    assert_eq!(
        shown[..3],
        [
            "agent: done",
            "notice: Stop hook `test-plugin` blocked ending this turn.",
            "agent: really done",
        ]
    );
    assert!(
        shown[3].starts_with("notice: Stop hooks blocked the turn from ending more than 1 "),
        "{}",
        shown[3]
    );
    assert_eq!(
        harness.saved().await?[..4],
        [
            "user: go".to_string(),
            "agent: done".to_string(),
            format!("user: {denial}"),
            "agent: really done".to_string(),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_message_steered_into_a_turn_is_sent_before_the_stop_hook_is_asked() -> Result<()> {
    let hook = HookTestEnv::new("Stop", RECORD_AND_ALLOW_SCRIPT);
    let (finish_first, first_may_finish) = oneshot::channel();
    let harness = Harness::open(Setup {
        mock: MockAgent {
            prompts: vec![
                vec![says("first"), Step::Gate(first_may_finish)],
                vec![says("second")],
            ],
            ..Default::default()
        },
        hooks: hook.hook_manager(),
        ..Default::default()
    })
    .await?;

    let mut turn = harness.start("go").await?;
    tokio::join!(rest(&mut turn), async {
        harness.mock.wait_for("session/prompt", 1).await;
        harness
            .services
            .steer(&harness.session_id, Message::user().with_text("also this"))
            .await
            .unwrap();
        finish_first.send(()).unwrap();
    });

    assert_eq!(harness.prompts(), [["go"], ["also this"]]);
    let asked = hook.payloads();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["last_assistant_message"], "second");
    Ok(())
}

fn fails_the_prompt() -> MockAgent {
    MockAgent {
        prompts: vec![vec![Step::Fail(
            agent_client_protocol::Error::internal_error(),
        )]],
        ..Default::default()
    }
}

fn rejects_the_model() -> MockAgent {
    MockAgent {
        set_config_option_error: Some(agent_client_protocol::Error::invalid_params()),
        ..Default::default()
    }
}

#[test_case(fails_the_prompt(), 1, "Internal error" ; "the agent fails the prompt")]
#[test_case(
    rejects_the_model(), 0, "Failed to set ACP model option: Invalid params"
    ; "the agent rejects the model"
)]
#[tokio::test]
async fn a_failed_turn_ends_the_run_before_steering_and_the_stop_hook(
    mock: MockAgent,
    prompts: usize,
    error: &str,
) -> Result<()> {
    let hook = HookTestEnv::new("Stop", LOG_AND_BLOCK_SCRIPT);
    let harness = Harness::open(Setup {
        mock,
        hooks: hook.hook_manager(),
        model_option: true,
        ..Default::default()
    })
    .await?;
    let sessions = &harness.services.session_manager;
    sessions
        .update(&harness.session_id)
        .model_config(ModelConfig::new("configured-model"))
        .apply()
        .await?;
    harness
        .services
        .steer(&harness.session_id, Message::user().with_text("and then"))
        .await?;

    harness.run("go").await?;

    assert_eq!(harness.prompts().len(), prompts);
    assert_eq!(hook.invocations(), 0);
    let queued = harness.services.runtime.steer_queue(&harness.session_id);
    assert_eq!(queued.lock().await.len(), 1);
    let saved = harness.saved().await?;
    assert_eq!(saved.len(), 2);
    assert!(
        saved[1].starts_with("error: ") && saved[1].contains(error),
        "{}",
        saved[1]
    );
    Ok(())
}

#[tokio::test]
async fn cards_are_shown_once_and_answered_while_the_turn_runs() -> Result<()> {
    let hook = HookTestEnv::new("Stop", RECORD_AND_ALLOW_SCRIPT);
    let harness = Harness::open(Setup {
        mock: MockAgent {
            prompts: vec![vec![
                call("read"),
                call("write"),
                Step::Permissions(vec![permission("read"), permission("write")]),
                finished("read", "three files"),
                finished("write", "wrote one"),
                says("done"),
            ]],
            ..Default::default()
        },
        hooks: hook.hook_manager(),
        mode: GooseMode::Approve,
        ..Default::default()
    })
    .await?;

    let mut turn = harness.start("go").await?;
    let mut shown = Vec::new();
    while shown.len() < 4 {
        shown.push(next(&mut turn).await);
    }
    harness.answer("read", Permission::AllowOnce).await?;
    harness.answer("write", Permission::DenyOnce).await?;
    shown.extend(rest(&mut turn).await);

    assert_eq!(
        shown,
        [
            "agent calls read",
            "agent calls write",
            "card for read",
            "card for write",
            "read: three files",
            "write: Tool call was denied.",
            "agent: done",
        ]
    );
    assert_eq!(
        harness.mock.received("session/request_permission"),
        [chose("allow"), chose("reject")]
    );
    assert!(harness.answer("read", Permission::AllowOnce).await.is_err());
    assert_eq!(
        harness.saved().await?,
        [
            "user: go",
            "agent calls read",
            "agent calls write",
            "read: three files",
            "write: Tool call was denied.",
            "agent: done",
        ]
    );
    assert_eq!(harness.prompts().len(), 1);
    assert_eq!(hook.payloads().len(), 1);
    Ok(())
}

#[tokio::test]
async fn cancelling_a_turn_stops_the_agent_and_withdraws_its_card() -> Result<()> {
    let hook = HookTestEnv::new("Stop", RECORD_AND_ALLOW_SCRIPT);
    let (finish_first, first_may_finish) = oneshot::channel();
    let harness = Harness::open(Setup {
        mock: MockAgent {
            prompts: vec![
                vec![
                    says("working"),
                    call("build"),
                    Step::Permission(permission("build")),
                    Step::Gate(first_may_finish),
                    says("late"),
                    Step::End(StopReason::Cancelled, None),
                ],
                vec![says("second answer")],
            ],
            ..Default::default()
        },
        hooks: hook.hook_manager(),
        mode: GooseMode::Approve,
        ..Default::default()
    })
    .await?;

    let cancel = CancellationToken::new();
    let mut turn = harness
        .services
        .reply(
            Message::user().with_text("build it"),
            harness.session_config(),
            Some(cancel.clone()),
        )
        .await?;
    let mut shown = Vec::new();
    while shown.len() < 3 {
        shown.push(next(&mut turn).await);
    }
    assert_eq!(
        shown,
        ["agent: working", "agent calls build", "card for build"]
    );

    cancel.cancel();
    rest(&mut turn).await;
    drop(turn);

    harness.mock.wait_for("session/request_permission", 1).await;
    assert_eq!(
        harness.mock.received("session/cancel"),
        [json!({ "sessionId": SESSION_ID })]
    );
    assert_eq!(
        harness.mock.received("session/request_permission"),
        [json!({ "outcome": { "outcome": "cancelled" } })]
    );
    assert!(hook.payloads().is_empty());
    let cancelled = [
        "user: build it",
        "agent: working",
        "agent calls build",
        "build: Tool call was interrupted before completing",
    ];
    assert_eq!(harness.saved().await?, cancelled);

    finish_first.send(()).unwrap();
    assert_eq!(harness.run("again").await?, ["agent: second answer"]);
    assert_eq!(harness.prompts(), [["build it"], ["again"]]);
    assert_eq!(
        harness.saved().await?[cancelled.len()..],
        ["user: again", "agent: second answer"]
    );
    Ok(())
}

#[tokio::test]
async fn a_late_answer_is_not_applied_to_a_later_card_for_the_same_call_id() -> Result<()> {
    let harness = Harness::open(Setup {
        mock: MockAgent {
            prompts: vec![
                vec![
                    Step::Permission(permission("build")),
                    Step::End(StopReason::Cancelled, None),
                ],
                vec![Step::Permission(permission("build")), says("done")],
            ],
            ..Default::default()
        },
        mode: GooseMode::Approve,
        ..Default::default()
    })
    .await?;

    let cancel = CancellationToken::new();
    let mut first = harness.start_with("one", Some(cancel.clone())).await?;
    assert_eq!(next(&mut first).await, "card for build");
    let late = harness.approval("build");
    assert!(late.is_some());
    cancel.cancel();
    rest(&mut first).await;
    drop(first);
    harness.mock.wait_for("session/request_permission", 1).await;

    let mut second = harness.start("two").await?;
    assert_eq!(next(&mut second).await, "card for build");
    assert_ne!(harness.approval("build"), late);
    for stale in [late.as_deref(), None] {
        assert!(harness
            .answer_card("build", stale, Permission::AllowOnce)
            .await
            .is_err());
    }
    harness.answer("build", Permission::DenyOnce).await?;
    rest(&mut second).await;

    assert_eq!(
        harness.mock.received("session/request_permission"),
        [
            json!({ "outcome": { "outcome": "cancelled" } }),
            chose("reject")
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_card_is_shown_unless_the_agent_is_in_the_mode_that_stands_for_auto() -> Result<()> {
    let modes = ["default", "yolo"].map(|id| SessionMode::new(SessionModeId::new(id), id));
    let harness = Harness::open(Setup {
        mock: MockAgent {
            modes: Some(SessionModeState::new(
                SessionModeId::new("default"),
                modes.to_vec(),
            )),
            prompts: vec![
                vec![
                    Step::Permission(permission("one")),
                    Step::Update(SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(
                        "yolo",
                    ))),
                    Step::Permission(permission("two")),
                ],
                vec![Step::Permission(permission("three"))],
            ],
            ..Default::default()
        },
        mode: GooseMode::SmartApprove,
        mode_mapping: HashMap::from([
            (GooseMode::Auto, vec!["yolo".to_string()]),
            (GooseMode::Approve, vec!["default".to_string()]),
            (GooseMode::SmartApprove, vec!["default".to_string()]),
        ]),
        ..Default::default()
    })
    .await?;

    let mut turn = harness.start("go").await?;
    assert_eq!(next(&mut turn).await, "card for one");
    harness.answer("one", Permission::AllowOnce).await?;
    assert!(rest(&mut turn).await.is_empty());
    assert_eq!(
        harness.mock.received("session/request_permission"),
        [chose("allow"), chose("allow")]
    );

    harness
        .services
        .update_goose_mode(GooseMode::Approve, &harness.session_id)
        .await?;
    assert_eq!(
        harness.mock.received("session/set_mode"),
        [json!({ "sessionId": SESSION_ID, "modeId": "default" })]
    );
    let mut turn = harness.start("go on").await?;
    assert_eq!(next(&mut turn).await, "card for three");
    harness.answer("three", Permission::DenyOnce).await?;
    rest(&mut turn).await;

    assert_eq!(
        harness.mock.received("session/request_permission")[2],
        chose("reject")
    );
    Ok(())
}

#[tokio::test]
async fn a_card_saved_when_agents_were_providers_is_not_waited_for() -> Result<()> {
    let harness = Harness::open(Setup {
        history: vec![
            Message::user().with_text("go"),
            Message::assistant().with_tool_request("read", Ok(CallToolRequestParams::new("read"))),
            Message::assistant().with_action_required(
                "read",
                "read".to_string(),
                Default::default(),
                None,
            ),
        ],
        ..Default::default()
    })
    .await?;

    let resumed = harness
        .services
        .resume_turn(harness.session_config(), CancellationToken::new())
        .await?;

    assert!(resumed.is_none());
    Ok(())
}

#[tokio::test]
async fn goose_answers_its_own_commands_and_the_agent_gets_the_rest() -> Result<()> {
    let harness = Harness::open(Setup {
        mock: MockAgent {
            modes: Some(SessionModeState::new(
                "ask",
                vec![
                    SessionMode::new("ask", "Ask"),
                    SessionMode::new("code", "Code"),
                ],
            )),
            config_options: vec![
                select("mode", "ask", &["ask", "code"]).category(SessionConfigOptionCategory::Mode),
                model_option("sonnet", &["sonnet", "opus"]),
            ],
            prompts: vec![vec![says("reviewing")], vec![says("cleared")]],
            ..Default::default()
        },
        ..Default::default()
    })
    .await?;

    let status = harness.run("/status").await?;
    assert_eq!(status[0], "user: /status");
    assert!(status[1].contains("- Provider: acp-test"), "{}", status[1]);
    assert_eq!(
        harness.run("/doctor").await?,
        [
            "user: /doctor",
            "agent: **Agent `acp-test` is connected**\n\n\
             - Command: `mock-agent --acp`\n\
             - Agent session: `mock-session`\n\
             - goose mode: auto\n\
             - Agent mode: ask (offers ask, code)\n\
             - model: sonnet (offers sonnet, opus)",
        ]
    );
    assert!(harness.prompts().is_empty());

    assert_eq!(harness.run("/review the diff").await?, ["agent: reviewing"]);
    harness.run("/clear").await?;
    assert_eq!(harness.prompts(), [["/review the diff"], ["/clear"]]);
    Ok(())
}

#[test_case(Some(("openai", None)), None, vec![says("12")], [true, false]
    ; "what a provider answered is handed over once")]
#[test_case(Some(("openai", None)), None, vec![], [true, true]
    ; "and again when the agent left no reply to mark it by")]
#[test_case(None, None, vec![says("12")], [false, false]
    ; "the agent is not told what it said itself")]
#[test_case(Some((AGENT, Some("saved-session"))), Some("saved-session"), vec![says("12")], [false, false]
    ; "nor what it said in the session it loaded")]
#[test_case(Some((AGENT, Some("lost-session"))), None, vec![says("12")], [true, false]
    ; "but it is told what it said in a session it no longer has")]
#[test_case(Some(("another-agent", Some(SESSION_ID))), None, vec![says("12")], [true, false]
    ; "and what another agent said in a session with the same id")]
#[tokio::test]
async fn the_agent_is_handed_the_conversation_it_has_not_seen(
    answered_by: Option<(&str, Option<&str>)>,
    saved_session_id: Option<&'static str>,
    first_turn: Vec<Step>,
    handed_over: [bool; 2],
) -> Result<()> {
    let history = answered_by
        .into_iter()
        .flat_map(|(provider, remote_session_id)| {
            [
                Message::user().with_text("what is 2 + 2"),
                Message::assistant()
                    .with_text("4")
                    .with_inference(InferenceMetadata {
                        provider: provider.to_string(),
                        requested_model: ACP_CURRENT_MODEL.to_string(),
                        resolved_model: None,
                        provider_session_id: remote_session_id.map(str::to_string),
                    }),
            ]
        })
        .collect();
    let harness = Harness::open(Setup {
        mock: MockAgent {
            capabilities: AgentCapabilities::new().load_session(true),
            prompts: vec![first_turn, vec![says("you are welcome")]],
            ..Default::default()
        },
        history,
        saved_session_id,
        ..Default::default()
    })
    .await?;

    harness.run("times three").await?;
    harness.run("thanks").await?;

    for ((prompt, input), handed_over) in harness
        .prompts()
        .iter()
        .zip(["times three", "thanks"])
        .zip(handed_over)
    {
        assert_eq!(prompt.last().unwrap(), input);
        assert_eq!(prompt.len(), 1 + usize::from(handed_over), "{prompt:?}");
        if handed_over {
            assert!(prompt[0].contains("what is 2 + 2"), "{}", prompt[0]);
            assert!(!prompt[0].contains(input), "{}", prompt[0]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn the_sessions_model_and_effort_are_set_on_the_agent() -> Result<()> {
    let _no_override = env_lock::lock_env([("GOOSE_CONTEXT_LIMIT", None::<&str>)]);
    let harness = Harness::open(Setup {
        mock: MockAgent {
            capabilities: AgentCapabilities::new().load_session(true),
            config_options: vec![
                model_option("left-on", &["left-on", "configured"]),
                select("effort", "low", &["low", "high", "ultra"]),
            ],
            prompts: vec![
                vec![
                    Step::UpdateFor(
                        "another-session",
                        SessionUpdate::AgentMessageChunk(ContentChunk::new("not ours".into())),
                    ),
                    Step::Update(SessionUpdate::UsageUpdate(UsageUpdate::new(1_000, 200_000))),
                    says("ok"),
                ],
                vec![says("still ok")],
            ],
            ..Default::default()
        },
        model_option: true,
        saved_session_id: Some("saved-session"),
        ..Default::default()
    })
    .await?;
    let services = &harness.services;
    let session_id = &harness.session_id;
    services
        .session_manager
        .update(session_id)
        .model_config(
            ModelConfig::new("configured").with_merged_request_params(HashMap::from([(
                "thinking_effort".to_string(),
                json!("high"),
            )])),
        )
        .apply()
        .await?;

    harness.run("go").await?;
    assert_eq!(harness.mock.received("session/load").len(), 1);
    assert!(harness.mock.received("session/new").is_empty());
    assert_eq!(harness.options_set(), ["model=configured", "effort=high"]);
    assert_eq!(harness.saved().await?, ["user: go", "agent: ok"]);

    services.update_thinking_effort(session_id, "ultra").await?;
    let chosen = services.model_config_for_session(session_id).await?;
    assert_eq!(
        chosen.request_params.as_ref().unwrap()["thinking_effort"],
        "ultra"
    );
    let left_on = ModelConfig {
        model_name: "left-on".to_string(),
        ..chosen
    };
    services.switch_provider(session_id, AGENT, left_on).await?;
    let changed = [
        "model=configured",
        "effort=high",
        "effort=ultra",
        "model=left-on",
    ];
    assert_eq!(harness.options_set(), changed);
    harness.run("again").await?;
    assert_eq!(harness.options_set(), changed);

    let report = services
        .build_context_report(session_id, &create_token_counter().await.unwrap())
        .await?;
    assert!(report.provider_manages_context);
    assert_eq!(report.model.context_limit, 200_000);
    Ok(())
}

#[tokio::test]
async fn a_recipe_that_needs_goose_to_run_tools_is_refused() -> Result<()> {
    let harness = Harness::open(Setup {
        mock: MockAgent {
            prompts: vec![vec![says("recipe done")]],
            ..Default::default()
        },
        ..Default::default()
    })
    .await?;
    let recipes = tempfile::tempdir()?;
    let mut mappings = Vec::new();
    for (command, needs) in [
        ("plain", ""),
        (
            "extended",
            "extensions:\n  - type: platform\n    name: todo\n",
        ),
        (
            "nested",
            "sub_recipes:\n  - name: child\n    path: plain.yaml\n",
        ),
        (
            "structured",
            "response:\n  json_schema:\n    type: object\n",
        ),
    ] {
        let recipe_path = recipes.path().join(format!("{command}.yaml"));
        std::fs::write(
            &recipe_path,
            format!(
                "version: 1.0.0\ntitle: {command}\ndescription: {command}\n\
                 prompt: Run the {command} recipe\n{needs}"
            ),
        )?;
        mappings.push(json!({ "command": command, "recipe_path": recipe_path }));
    }
    let mappings = json!(mappings).to_string();
    let _guard = env_lock::lock_env([("SLASH_COMMANDS", Some(mappings.as_str()))]);

    for command in ["/extended", "/nested", "/structured"] {
        let shown = harness.run(command).await?;
        assert!(
            shown[1].contains("needs goose to run its tools"),
            "{command}: {shown:?}"
        );
    }
    assert!(harness.prompts().is_empty());

    assert_eq!(harness.run("/plain").await?, ["agent: recipe done"]);
    assert_eq!(harness.prompts(), [["Run the plain recipe"]]);

    let structured = Recipe::builder()
        .title("Structured")
        .description("Wants structured output")
        .instructions("Compute the answer")
        .response(Response {
            json_schema: json!({ "type": "object" }),
        })
        .build()
        .expect("valid recipe");
    harness
        .services
        .session_manager
        .update(&harness.session_id)
        .recipe(Some(structured))
        .apply()
        .await?;
    let error = within(harness.start("compute").await?.next())
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("provider `acp-test` can't support it"),
        "{error}"
    );
    Ok(())
}
