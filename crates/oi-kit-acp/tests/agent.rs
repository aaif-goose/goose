mod common;

use agent_client_protocol::schema::v1::{
    AgentCapabilities, AvailableCommand, AvailableCommandInput, AvailableCommandsUpdate,
    ConfigOptionUpdate, CurrentModeUpdate, PermissionOptionKind, SessionCapabilities,
    SessionCloseCapabilities, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigSelectOption, SessionInfoUpdate, SessionMode, SessionModeState, SessionUpdate,
    StopReason, ToolCall, UnstructuredCommandInput, Usage, UsageUpdate,
};
use common::{connect, finished, permission, permission_request, says, settle, withdrawn, within};
use futures::future::BoxFuture;
use futures::StreamExt;
use oi_kit_acp::client::testing::{MockAgent, Step, SESSION_ID};
use oi_kit_acp::client::{
    AcpAgent, AgentCommand, ConfigOption, McpServer, Modes, Snapshot, TurnEvent,
};
use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::permission::Permission;
use std::path::Path;
use std::time::Duration;
use tokio::sync::oneshot;

async fn run_prompt(agent: &AcpAgent) -> Vec<TurnEvent> {
    agent
        .prompt(&Message::user().with_text("go"))
        .await
        .unwrap()
        .collect()
        .await
}

fn effort_select(current: &'static str) -> SessionConfigOption {
    SessionConfigOption::select(
        "effort",
        "Thinking",
        current,
        vec![
            SessionConfigSelectOption::new("low", "Low"),
            SessionConfigSelectOption::new("medium", "Medium"),
            SessionConfigSelectOption::new("high", "High"),
        ],
    )
    .category(SessionConfigOptionCategory::ThoughtLevel)
}

fn effort_option(current: &str) -> ConfigOption {
    ConfigOption {
        id: "effort".to_string(),
        name: "Thinking".to_string(),
        category: Some("thought_level".to_string()),
        current: current.to_string(),
        values: vec![
            ("low".to_string(), "Low".to_string()),
            ("medium".to_string(), "Medium".to_string()),
            ("high".to_string(), "High".to_string()),
        ],
    }
}

fn title(title: &str) -> SessionUpdate {
    SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new().title(title.to_string()))
}

#[tokio::test]
async fn a_saved_session_is_loaded_without_creating_one_first() {
    let (agent, mock) = connect(MockAgent {
        capabilities: AgentCapabilities::new().load_session(true),
        modes: Some(SessionModeState::new(
            "code",
            vec![
                SessionMode::new("ask", "Ask"),
                SessionMode::new("code", "Code"),
            ],
        )),
        config_options: vec![effort_select("high")],
        opening_updates: vec![title("Replayed")],
        ..Default::default()
    })
    .await;
    assert_eq!(mock.received("initialize").len(), 1);
    assert_eq!(agent.snapshot(), Snapshot::default());
    let changes = agent.subscribe();

    agent
        .open_load(
            "saved",
            Path::new("/work"),
            &[McpServer::Stdio {
                name: "files".to_string(),
                command: "/bin/files".to_string(),
                args: vec![],
                env: vec![],
            }],
        )
        .await
        .unwrap();

    assert!(mock.received("session/new").is_empty());
    let load = &mock.received("session/load")[0];
    assert_eq!(load["sessionId"], "saved");
    assert_eq!(load["cwd"], "/work");
    assert_eq!(load["mcpServers"][0]["name"], "files");
    assert_eq!(
        agent.snapshot(),
        Snapshot {
            session_id: Some("saved".to_string()),
            title: Some("Replayed".to_string()),
            modes: Some(Modes {
                current: "code".to_string(),
                available: vec![
                    ("ask".to_string(), "Ask".to_string()),
                    ("code".to_string(), "Code".to_string()),
                ],
            }),
            config_options: vec![effort_option("high")],
            ..Default::default()
        }
    );
    assert!(changes.has_changed().unwrap());
}

#[tokio::test]
async fn the_snapshot_follows_what_the_agent_reports() {
    let (agent, _mock) = connect(MockAgent {
        modes: Some(SessionModeState::new(
            "ask",
            vec![SessionMode::new("ask", "Ask")],
        )),
        config_options: vec![effort_select("low")],
        prompts: vec![vec![
            Step::Update(title("Fix the build")),
            Step::Update(SessionUpdate::AvailableCommandsUpdate(
                AvailableCommandsUpdate::new(vec![
                    AvailableCommand::new("review", "Review a branch").input(
                        AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
                            "branch",
                        )),
                    ),
                    AvailableCommand::new("compact", "Summarize the session"),
                ]),
            )),
            Step::Update(SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(
                "code",
            ))),
            Step::Update(SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(
                vec![effort_select("high")],
            ))),
            Step::Update(SessionUpdate::UsageUpdate(UsageUpdate::new(1_200, 200_000))),
        ]],
        ..Default::default()
    })
    .await;

    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let opened = Snapshot {
        session_id: Some(SESSION_ID.to_string()),
        modes: Some(Modes {
            current: "ask".to_string(),
            available: vec![("ask".to_string(), "Ask".to_string())],
        }),
        config_options: vec![effort_option("low")],
        ..Default::default()
    };
    assert_eq!(agent.snapshot(), opened);

    let changes = agent.subscribe();
    run_prompt(&agent).await;
    let reported = Snapshot {
        title: Some("Fix the build".to_string()),
        commands: vec![
            AgentCommand {
                name: "review".to_string(),
                description: "Review a branch".to_string(),
                input_hint: Some("branch".to_string()),
            },
            AgentCommand {
                name: "compact".to_string(),
                description: "Summarize the session".to_string(),
                input_hint: None,
            },
        ],
        modes: Some(Modes {
            current: "code".to_string(),
            ..opened.modes.clone().unwrap()
        }),
        config_options: vec![effort_option("high")],
        context_used: 1_200,
        context_size: 200_000,
        ..opened
    };
    assert_eq!(agent.snapshot(), reported);
    assert!(changes.has_changed().unwrap());

    agent.set_config_option("effort", "medium").await.unwrap();
    agent.set_mode("ask").await.unwrap();
    assert_eq!(
        agent.snapshot(),
        Snapshot {
            modes: opened.modes,
            config_options: vec![effort_option("medium")],
            ..reported
        }
    );
}

#[tokio::test]
async fn the_mode_and_the_mode_option_change_together() {
    let mode_select = |current: &'static str| {
        SessionConfigOption::select(
            "mode",
            "Mode",
            current,
            vec![
                SessionConfigSelectOption::new("ask", "Ask"),
                SessionConfigSelectOption::new("code", "Code"),
            ],
        )
        .category(SessionConfigOptionCategory::Mode)
    };
    let (agent, _mock) = connect(MockAgent {
        modes: Some(SessionModeState::new(
            "ask",
            vec![
                SessionMode::new("ask", "Ask"),
                SessionMode::new("code", "Code"),
            ],
        )),
        config_options: vec![mode_select("ask")],
        prompts: vec![
            vec![Step::Update(SessionUpdate::CurrentModeUpdate(
                CurrentModeUpdate::new("code"),
            ))],
            vec![Step::Update(SessionUpdate::ConfigOptionUpdate(
                ConfigOptionUpdate::new(vec![mode_select("ask")]),
            ))],
        ],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let modes = || {
        let snapshot = agent.snapshot();
        (
            snapshot.modes.unwrap().current,
            snapshot.config_options[0].current.clone(),
        )
    };
    let both = |mode: &str| (mode.to_string(), mode.to_string());

    agent.set_mode("code").await.unwrap();
    assert_eq!(modes(), both("code"));

    agent.set_config_option("mode", "ask").await.unwrap();
    assert_eq!(modes(), both("ask"));

    run_prompt(&agent).await;
    assert_eq!(modes(), both("code"));

    run_prompt(&agent).await;
    assert_eq!(modes(), both("ask"));
}

#[tokio::test]
async fn loading_a_session_leaves_nothing_of_the_one_it_replaces() {
    let (agent, mock) = connect(MockAgent {
        capabilities: AgentCapabilities::new().load_session(true),
        config_options: vec![effort_select("low")],
        opening_updates: vec![title("Replayed")],
        prompts: vec![
            vec![
                Step::Update(title("First session")),
                Step::Update(SessionUpdate::UsageUpdate(UsageUpdate::new(1_200, 200_000))),
            ],
            vec![Step::UpdateFor(SESSION_ID, title("First session, renamed"))],
        ],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    run_prompt(&agent).await;
    agent.set_config_option("effort", "high").await.unwrap();
    assert_eq!(agent.snapshot().context_size, 200_000);
    let changes = agent.subscribe();

    agent
        .open_load("saved", Path::new("/work"), &[])
        .await
        .unwrap();

    let loaded = Snapshot {
        session_id: Some("saved".to_string()),
        title: Some("Replayed".to_string()),
        config_options: vec![effort_option("low")],
        ..Default::default()
    };
    assert_eq!(agent.snapshot(), loaded);
    assert!(changes.has_changed().unwrap());

    run_prompt(&agent).await;
    assert_eq!(mock.received("session/prompt")[1]["sessionId"], "saved");
    assert_eq!(agent.snapshot(), loaded);
}

#[tokio::test]
async fn opening_another_session_leaves_nothing_of_the_one_it_replaces() {
    let (agent, _mock) = connect(MockAgent {
        opening_updates: vec![title("Just opened")],
        prompts: vec![vec![
            Step::Update(title("First session")),
            Step::Update(SessionUpdate::UsageUpdate(UsageUpdate::new(1_200, 200_000))),
        ]],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let opened = agent.snapshot();
    assert_eq!(opened.title.as_deref(), Some("Just opened"));
    run_prompt(&agent).await;
    assert_eq!(agent.snapshot().context_size, 200_000);

    agent.open_new(Path::new("/work"), &[]).await.unwrap();

    assert_eq!(agent.snapshot(), opened);
}

#[tokio::test]
async fn a_failed_load_keeps_the_open_session() {
    let (agent, mock) = connect(MockAgent {
        capabilities: AgentCapabilities::new().load_session(true),
        config_options: vec![effort_select("low")],
        opening_updates: vec![title("Replayed")],
        load_session_error: Some(
            agent_client_protocol::Error::invalid_params().data("no such session"),
        ),
        prompts: vec![vec![Step::Update(title("Renamed"))], vec![]],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    assert_eq!(agent.snapshot().title.as_deref(), Some("Replayed"));
    run_prompt(&agent).await;
    let open = Snapshot {
        session_id: Some(SESSION_ID.to_string()),
        title: Some("Renamed".to_string()),
        config_options: vec![effort_option("low")],
        ..Default::default()
    };
    assert_eq!(agent.snapshot(), open);

    let error = agent
        .open_load("missing", Path::new("/work"), &[])
        .await
        .unwrap_err();

    assert!(error
        .downcast_ref::<oi_kit_acp::client::Error>()
        .unwrap()
        .is_invalid_params());
    assert_eq!(agent.snapshot(), open);
    run_prompt(&agent).await;
    assert_eq!(mock.received("session/prompt")[1]["sessionId"], SESSION_ID);
}

#[tokio::test]
async fn a_permission_is_answered_with_the_closest_option_the_agent_offers() {
    use PermissionOptionKind::{AllowAlways, AllowOnce, RejectAlways, RejectOnce};
    let (agent, mock) = connect(MockAgent {
        prompts: vec![vec![
            Step::Update(SessionUpdate::ToolCall(ToolCall::new("wanted", "List"))),
            permission_request("wanted", &[RejectOnce, AllowOnce]),
            finished("wanted", "three files"),
            Step::Update(SessionUpdate::ToolCall(ToolCall::new("unwanted", "Delete"))),
            permission_request("unwanted", &[AllowAlways, RejectAlways]),
            finished("unwanted", "deleted anyway"),
            permission_request("no-way-to-allow-once", &[AllowAlways, RejectOnce]),
        ]],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let mut events = agent
        .prompt(&Message::user().with_text("clean up"))
        .await
        .unwrap();

    let mut tool_results = Vec::new();
    while let Some(event) = events.next().await {
        match event {
            TurnEvent::Permission { id, card } => {
                assert!(matches!(
                    card.content[..],
                    [MessageContent::ActionRequired(_)]
                ));
                let permission = match id.as_str() {
                    "wanted" => Permission::AlwaysAllow,
                    "unwanted" => Permission::DenyOnce,
                    _ => Permission::AllowOnce,
                };
                assert!(agent.answer_permission(&id, permission.clone()).await);
                assert!(
                    !agent.answer_permission(&id, permission).await,
                    "a request can be answered once"
                );
            }
            TurnEvent::Message(message) => {
                if let [MessageContent::ToolResponse(response)] = &message.content[..] {
                    let result = response.tool_result.clone().unwrap();
                    tool_results.push((
                        response.id.clone(),
                        result.is_error,
                        result.content[0].as_text().unwrap().text.clone(),
                    ));
                }
            }
            TurnEvent::End { .. } => {}
            TurnEvent::Failed(error) => panic!("the turn failed: {error}"),
        }
    }

    assert_eq!(
        mock.received("session/request_permission"),
        [
            serde_json::json!({ "outcome": { "outcome": "selected", "optionId": "AllowOnce" } }),
            serde_json::json!({ "outcome": { "outcome": "selected", "optionId": "RejectAlways" } }),
            serde_json::json!({ "outcome": { "outcome": "cancelled" } }),
        ]
    );
    assert_eq!(
        tool_results,
        [
            ("wanted".to_string(), Some(false), "three files".to_string()),
            (
                "unwanted".to_string(),
                Some(true),
                "Tool call was denied.".to_string()
            ),
        ]
    );
}

#[tokio::test]
async fn giving_up_on_a_turn_withdraws_its_open_permission_request() {
    let (agent, mock) = connect(MockAgent {
        prompts: vec![vec![permission_request(
            "call",
            &[PermissionOptionKind::AllowOnce],
        )]],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let mut events = agent
        .prompt(&Message::user().with_text("clean up"))
        .await
        .unwrap();
    assert!(matches!(
        events.next().await,
        Some(TurnEvent::Permission { .. })
    ));

    drop(events);

    assert!(!agent.answer_permission("call", Permission::AllowOnce).await);
    mock.wait_for("session/request_permission", 1).await;
    assert_eq!(
        mock.received("session/request_permission"),
        [serde_json::json!({ "outcome": { "outcome": "cancelled" } })]
    );
}

#[tokio::test]
async fn a_turn_nobody_listened_to_does_not_leave_the_agent_waiting() {
    let (agent, mock) = connect(MockAgent {
        prompts: vec![
            vec![permission_request(
                "call",
                &[PermissionOptionKind::AllowOnce],
            )],
            vec![says("second")],
        ],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let unpolled = agent
        .prompt(&Message::user().with_text("one"))
        .await
        .unwrap();
    // The agent has the prompt after the first, and the client its request after the second.
    settle(&agent).await;
    settle(&agent).await;

    drop(unpolled);

    let events = within(async {
        let events = agent.prompt(&Message::user().with_text("two")).await;
        events.unwrap().collect::<Vec<_>>().await
    })
    .await;
    assert_eq!(mock.received("session/request_permission"), [withdrawn()]);
    assert!(
        matches!(&events[..], [TurnEvent::Message(_), TurnEvent::End { .. }]),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_stream_dropped_after_its_turn_leaves_the_next_turns_request_alone() {
    let (agent, mock) = connect(MockAgent {
        prompts: vec![
            vec![says("first")],
            vec![permission_request(
                "call",
                &[PermissionOptionKind::AllowOnce],
            )],
        ],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let first = agent
        .prompt(&Message::user().with_text("one"))
        .await
        .unwrap();
    // The second prompt is not sent before the agent has answered the first.
    let mut second = within(agent.prompt(&Message::user().with_text("two")))
        .await
        .unwrap();
    assert!(matches!(
        within(second.next()).await,
        Some(TurnEvent::Permission { .. })
    ));

    drop(first);

    assert!(agent.answer_permission("call", Permission::AllowOnce).await);
    mock.wait_for("session/request_permission", 1).await;
    assert_eq!(
        mock.received("session/request_permission"),
        [serde_json::json!({ "outcome": { "outcome": "selected", "optionId": "AllowOnce" } })]
    );
}

#[tokio::test]
async fn cancelling_a_turn_tells_the_agent_and_withdraws_its_open_requests() {
    use PermissionOptionKind::AllowOnce;
    let (agent, mock) = connect(MockAgent {
        prompts: vec![vec![
            Step::Permissions(vec![
                permission("first", &[AllowOnce]),
                permission("second", &[AllowOnce]),
            ]),
            Step::End(StopReason::Cancelled, None),
        ]],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();

    agent.cancel().await;
    settle(&agent).await;
    assert!(
        mock.received("session/cancel").is_empty(),
        "there was no turn to cancel"
    );

    let mut events = agent
        .prompt(&Message::user().with_text("clean up"))
        .await
        .unwrap();
    let mut open = Vec::new();
    for _ in 0..2 {
        match within(events.next()).await {
            Some(TurnEvent::Permission { id, .. }) => open.push(id),
            other => panic!("expected a permission request, got {other:?}"),
        }
    }
    assert_eq!(open, ["first", "second"]);

    agent.cancel().await;

    mock.wait_for("session/request_permission", 2).await;
    assert_eq!(
        mock.received("session/cancel"),
        [serde_json::json!({ "sessionId": SESSION_ID })]
    );
    assert_eq!(
        mock.received("session/request_permission"),
        [withdrawn(), withdrawn()]
    );
    assert!(
        !agent
            .answer_permission("first", Permission::AllowOnce)
            .await
    );
    let rest: Vec<_> = within(events.collect()).await;
    assert!(
        matches!(&rest[..], [TurnEvent::End { stop_reason, .. }] if stop_reason == "cancelled"),
        "{rest:?}"
    );
}

#[tokio::test]
async fn a_cancel_does_not_wait_for_a_request_the_agent_sits_on() {
    for ignored in ["session/set_mode", "session/set_config_option"] {
        let (_finish_turn, turn_finished) = oneshot::channel();
        let (agent, mock) = connect(MockAgent {
            ignores: Some(ignored),
            prompts: vec![vec![Step::Gate(turn_finished)]],
            ..Default::default()
        })
        .await;
        agent.open_new(Path::new("/work"), &[]).await.unwrap();
        let reached = {
            let mut unanswered: BoxFuture<_> = if ignored == "session/set_mode" {
                Box::pin(agent.set_mode("code"))
            } else {
                Box::pin(agent.set_config_option("effort", "high"))
            };
            assert!(
                tokio::time::timeout(Duration::from_millis(50), &mut unanswered)
                    .await
                    .is_err()
            );
            let _events = agent
                .prompt(&Message::user().with_text("go"))
                .await
                .unwrap();
            agent.cancel().await;
            tokio::time::timeout(Duration::from_secs(5), mock.wait_for("session/cancel", 1))
                .await
                .is_ok()
        };

        // Not dropped, because a client that is stuck behind the request never stops.
        agent.abandon();
        assert!(reached, "the cancel is stuck behind {ignored}");
        assert_eq!(
            mock.methods()[3..],
            ["session/prompt", "session/cancel"],
            "after initialize, session/new and {ignored}"
        );
    }
}

#[tokio::test]
async fn a_turn_that_was_given_up_is_finished_before_the_next_one_starts() {
    let (finish_first, first_finished) = oneshot::channel();
    let (agent, mock) = connect(MockAgent {
        prompts: vec![
            vec![
                says("first"),
                Step::Gate(first_finished),
                says("late"),
                permission_request("late", &[PermissionOptionKind::AllowOnce]),
                Step::End(StopReason::Cancelled, None),
            ],
            vec![says("second")],
        ],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let mut events = agent
        .prompt(&Message::user().with_text("one"))
        .await
        .unwrap();
    assert!(matches!(
        within(events.next()).await,
        Some(TurnEvent::Message(_))
    ));
    drop(events);

    let two = Message::user().with_text("two");
    let mut second = std::pin::pin!(agent.prompt(&two));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut second)
            .await
            .is_err(),
        "the first turn is still running"
    );
    settle(&agent).await;
    assert_eq!(mock.received("session/prompt").len(), 1);

    finish_first.send(()).unwrap();
    let events: Vec<_> = within(async { second.await.unwrap().collect().await }).await;

    assert_eq!(
        mock.received("session/request_permission"),
        [withdrawn()],
        "nobody is left to answer a request of the first turn"
    );
    let [TurnEvent::Message(message), TurnEvent::End { stop_reason, .. }] = &events[..] else {
        panic!("expected one message and the end of the turn, got {events:?}");
    };
    assert_eq!(message.as_concat_text(), "second");
    assert_eq!(stop_reason, "end_turn");
}

#[tokio::test]
async fn a_second_request_for_a_tool_call_does_not_take_the_answer_to_the_first() {
    use PermissionOptionKind::{AllowAlways, AllowOnce};
    let (agent, mock) = connect(MockAgent {
        prompts: vec![vec![Step::Permissions(vec![
            permission("call", &[AllowOnce]),
            permission("call", &[AllowAlways]),
        ])]],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let mut events = agent
        .prompt(&Message::user().with_text("go"))
        .await
        .unwrap();
    assert!(matches!(
        within(events.next()).await,
        Some(TurnEvent::Permission { id, .. }) if id == "call"
    ));
    // The second request is on its way. One that arrives after the first was answered
    // is a request of its own and is shown.
    settle(&agent).await;

    assert!(
        agent
            .answer_permission("call", Permission::AlwaysAllow)
            .await
    );

    assert!(
        matches!(within(events.next()).await, Some(TurnEvent::End { .. })),
        "the second request is not shown"
    );
    assert_eq!(
        mock.received("session/request_permission"),
        [
            serde_json::json!({ "outcome": { "outcome": "selected", "optionId": "AllowOnce" } }),
            withdrawn(),
        ],
        "the answer goes to the request that was shown, which offered less"
    );
}

#[tokio::test]
async fn a_permission_request_after_the_turn_is_withdrawn() {
    let (ask, asked) = oneshot::channel();
    let (agent, mock) = connect(MockAgent {
        prompts: vec![vec![
            Step::End(StopReason::EndTurn, None),
            Step::Gate(asked),
            permission_request("after the turn", &[PermissionOptionKind::AllowOnce]),
        ]],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let mut events = agent
        .prompt(&Message::user().with_text("go"))
        .await
        .unwrap();
    assert!(matches!(
        within(events.next()).await,
        Some(TurnEvent::End { .. })
    ));
    settle(&agent).await;

    ask.send(()).unwrap();

    mock.wait_for("session/request_permission", 1).await;
    assert_eq!(mock.received("session/request_permission"), [withdrawn()]);
    assert!(
        !agent
            .answer_permission("after the turn", Permission::AllowOnce)
            .await
    );
}

#[tokio::test]
async fn dropping_an_agent_closes_its_session_without_waiting_for_a_turn() {
    let (finish_turn, turn_finished) = oneshot::channel();
    let (agent, mock) = connect(MockAgent {
        capabilities: AgentCapabilities::new().session_capabilities(
            SessionCapabilities::new().close(SessionCloseCapabilities::new()),
        ),
        prompts: vec![vec![Step::Gate(turn_finished)]],
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    drop(
        agent
            .prompt(&Message::user().with_text("go"))
            .await
            .unwrap(),
    );
    mock.wait_for("session/prompt", 1).await;

    let dropped = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || drop(agent)),
    )
    .await;

    // Lets a client that waited for its turn stop, so the test fails and does not hang.
    drop(finish_turn);
    assert!(dropped.is_ok(), "the turn was never going to end");
    assert_eq!(
        mock.received("session/close"),
        [serde_json::json!({ "sessionId": SESSION_ID })]
    );
}

#[tokio::test]
async fn a_turn_ends_when_the_connection_breaks_under_it() {
    let (agent, _mock) = connect(MockAgent {
        crashes_on: Some("session/prompt"),
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    let events = agent
        .prompt(&Message::user().with_text("go"))
        .await
        .unwrap();

    let events = tokio::time::timeout(Duration::from_secs(10), events.collect::<Vec<_>>())
        .await
        .expect("a turn whose connection is gone should end");

    assert!(events.is_empty(), "nothing was reported: {events:?}");
}

#[tokio::test]
async fn is_closed_becomes_true_when_the_connection_breaks() {
    let (agent, _mock) = connect(MockAgent {
        crashes_on: Some("session/prompt"),
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();
    assert!(!agent.is_closed());

    let events = agent
        .prompt(&Message::user().with_text("go"))
        .await
        .unwrap();
    let events = tokio::time::timeout(Duration::from_secs(10), events.collect::<Vec<_>>())
        .await
        .expect("a turn whose connection is gone should end");
    assert!(events.is_empty(), "nothing was reported: {events:?}");

    tokio::time::timeout(Duration::from_secs(5), async {
        while !agent.is_closed() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("agent should report closed after connection breaks");
}

#[tokio::test]
async fn stop_reasons_and_option_categories_keep_their_protocol_names() {
    let categories = [
        (Some(SessionConfigOptionCategory::Mode), Some("mode")),
        (Some(SessionConfigOptionCategory::Model), Some("model")),
        (
            Some(SessionConfigOptionCategory::ThoughtLevel),
            Some("thought_level"),
        ),
        (
            Some(SessionConfigOptionCategory::Other("_custom".to_string())),
            Some("_custom"),
        ),
        (None, None),
    ];
    let stop_reasons = [
        (StopReason::EndTurn, "end_turn"),
        (StopReason::MaxTokens, "max_tokens"),
        (StopReason::MaxTurnRequests, "max_turn_requests"),
        (StopReason::Refusal, "refusal"),
        (StopReason::Cancelled, "cancelled"),
    ];
    let (agent, _mock) = connect(MockAgent {
        config_options: categories
            .iter()
            .map(|(category, _)| {
                SessionConfigOption::select(
                    "id",
                    "Name",
                    "a",
                    vec![SessionConfigSelectOption::new("a", "A")],
                )
                .category(category.clone())
            })
            .collect(),
        prompts: stop_reasons
            .iter()
            .map(|(reason, _)| vec![Step::End(*reason, Some(Usage::new(30, 10, 20)))])
            .collect(),
        ..Default::default()
    })
    .await;
    agent.open_new(Path::new("/work"), &[]).await.unwrap();

    let reported: Vec<_> = agent
        .snapshot()
        .config_options
        .into_iter()
        .map(|option| option.category)
        .collect();
    assert_eq!(
        reported,
        categories.map(|(_, name)| name.map(str::to_string))
    );
    for (_, name) in stop_reasons {
        let events = run_prompt(&agent).await;
        let [TurnEvent::End { stop_reason, usage }] = &events[..] else {
            panic!("expected the turn to end and nothing else");
        };
        assert_eq!(stop_reason, name);
        let usage = usage.unwrap();
        assert_eq!(
            (usage.input_tokens, usage.output_tokens, usage.total_tokens),
            (Some(10), Some(20), Some(30))
        );
    }
}
