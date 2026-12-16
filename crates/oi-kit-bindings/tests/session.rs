use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use async_trait::async_trait;
use oi_kit_bindings::{
    bindings::{
        MessageContent, MessageRole, OiKitError, Provider, ProviderModelConfig, ProviderTool,
    },
    conversation::{Conversation, ConversationEffect, ConversationMessage, SessionStore},
    session::{scripted_provider, PendingToolApproval, ScriptedReply, Session, SessionEvent},
    step::{
        default_steps, Step, ToolApprovalDecision, ToolApprovalHost, ToolApprovalRequest, ToolHost,
        ToolPermission,
    },
};

struct Contacts;

#[async_trait]
impl ToolHost for Contacts {
    fn tools(&self) -> Vec<ProviderTool> {
        ["find_contacts", "wait_forever"]
            .into_iter()
            .map(|name| ProviderTool {
                name: name.to_string(),
                description: String::new(),
                input_schema_json: r#"{"type": "object"}"#.to_string(),
                annotations_json: None,
            })
            .collect()
    }

    async fn call_tool(&self, name: String, arguments_json: String) -> Result<String, OiKitError> {
        match name.as_str() {
            "find_contacts" => Ok(format!("matches for {arguments_json}")),
            "wait_forever" => std::future::pending().await,
            _ => unreachable!(),
        }
    }
}

struct MemoryStore(Arc<Conversation>);

#[async_trait]
impl SessionStore for MemoryStore {
    async fn load(&self) -> Result<Arc<Conversation>, OiKitError> {
        Ok(self.0.clone())
    }

    async fn apply(&self, effects: Vec<ConversationEffect>) -> Result<(), OiKitError> {
        effects
            .into_iter()
            .try_for_each(|effect| self.0.apply(effect))
    }
}

fn model() -> ProviderModelConfig {
    ProviderModelConfig {
        model_name: "test".to_string(),
        context_limit: None,
        temperature: None,
        max_tokens: None,
        toolshim: false,
        toolshim_model: None,
        request_params_json: None,
        provider_params_json: None,
        reasoning: None,
        timeout_ms: None,
        request_headers: None,
    }
}

fn steps(provider: Arc<Provider>) -> Vec<Arc<Step>> {
    default_steps(
        provider,
        model(),
        "You are a test.".to_string(),
        Some(Arc::new(Contacts)),
    )
    .unwrap()
}

fn session(replies: Vec<ScriptedReply>) -> (Arc<Session>, Arc<Conversation>) {
    let conversation = Conversation::new(Vec::new());
    let session = Session::new(
        Arc::new(MemoryStore(conversation.clone())),
        steps(scripted_provider(replies)),
    );
    (session, conversation)
}

fn texts(messages: impl IntoIterator<Item = Arc<ConversationMessage>>) -> Vec<String> {
    messages
        .into_iter()
        .map(|message| {
            message
                .content()
                .into_iter()
                .filter_map(|content| match content {
                    MessageContent::Text { text } => Some(text),
                    _ => None,
                })
                .collect()
        })
        .collect()
}

async fn events(session: &Session) -> Vec<SessionEvent> {
    let mut events = Vec::new();
    while let Some(event) = session.next_event().await.unwrap() {
        match (events.last_mut(), event) {
            (
                Some(SessionEvent::Text { message_id, text }),
                SessionEvent::Text {
                    message_id: piece_id,
                    text: piece,
                },
            ) if *message_id == piece_id => text.push_str(&piece),
            (_, event) => events.push(event),
        }
    }
    events
}

fn prompt(text: &str) -> Vec<MessageContent> {
    vec![MessageContent::Text {
        text: text.to_string(),
    }]
}

fn text(message_id: &str, text: &str) -> SessionEvent {
    SessionEvent::Text {
        message_id: Some(message_id.to_string()),
        text: text.to_string(),
    }
}

#[tokio::test]
async fn host_tool_results_reach_the_next_inference() {
    let (session, conversation) = session(vec![
        ScriptedReply::ToolCall {
            name: "find_contacts".to_string(),
            arguments_json: r#"{"name":"Jasper"}"#.to_string(),
        },
        ScriptedReply::EchoToolResults,
        ScriptedReply::Text {
            text: "second turn".to_string(),
        },
    ]);

    session.submit(prompt("email Jasper")).unwrap();
    let matches = r#"matches for {"name":"Jasper"}"#;
    assert_eq!(
        events(&session).await,
        [
            SessionEvent::ToolCall {
                id: "call-3".to_string(),
                name: "find_contacts".to_string(),
                arguments_json: r#"{"name":"Jasper"}"#.to_string(),
            },
            SessionEvent::ToolResult {
                id: "call-3".to_string(),
                text: matches.to_string(),
                is_error: false,
            },
            text("reply-2", matches),
        ]
    );

    session.submit(prompt("thanks")).unwrap();
    assert_eq!(events(&session).await, [text("reply-1", "second turn")]);

    let roles: Vec<MessageRole> = conversation
        .messages()
        .iter()
        .map(|message| message.role())
        .collect();
    assert_eq!(
        roles,
        [
            MessageRole::User,
            MessageRole::Assistant,
            MessageRole::Tool,
            MessageRole::Assistant,
            MessageRole::User,
            MessageRole::Assistant,
        ]
    );
}

#[tokio::test]
async fn a_saved_conversation_is_restored_and_compacted() {
    let (first, saved) = session(vec![ScriptedReply::Text {
        text: "ducks quack".to_string(),
    }]);
    let mut with_photo = prompt("what do ducks say");
    with_photo.push(MessageContent::Image {
        mime_type: "image/png".to_string(),
        data: vec![1, 2, 3],
    });
    first.submit(with_photo).unwrap();
    events(&first).await;
    let saved: Vec<String> = saved
        .messages()
        .iter()
        .map(|message| message.to_json().unwrap())
        .collect();

    let restored = Conversation::new(
        saved
            .into_iter()
            .map(|json| ConversationMessage::from_json(json).unwrap())
            .collect(),
    );
    assert!(matches!(
        &restored.messages()[0].content()[..],
        [MessageContent::Text { .. }, MessageContent::Image { mime_type, data }]
            if mime_type == "image/png" && data == &[1, 2, 3]
    ));
    let provider = scripted_provider(vec![
        ScriptedReply::Text {
            text: "they asked about ducks".to_string(),
        },
        ScriptedReply::Text {
            text: "geese honk".to_string(),
        },
    ]);
    let mut with_compaction = vec![Step::compaction(provider.clone(), model(), 10, 0.5).unwrap()];
    with_compaction.extend(steps(provider));
    let second = Session::new(Arc::new(MemoryStore(restored.clone())), with_compaction);

    second.submit(prompt("and geese")).unwrap();
    let events = events(&second).await;
    assert!(events[..events.len() - 1]
        .iter()
        .all(|event| matches!(event, SessionEvent::Notice { .. })));
    assert_eq!(events.last(), Some(&text("reply-1", "geese honk")));

    let visible = |user: bool| {
        texts(restored.messages().into_iter().filter(|message| {
            if user {
                message.is_user_visible()
            } else {
                message.is_agent_visible()
            }
        }))
    };
    assert_eq!(
        visible(true),
        [
            "what do ducks say",
            "ducks quack",
            "and geese",
            "geese honk"
        ]
    );
    let seen_by_model = visible(false);
    assert_eq!(seen_by_model[0], "they asked about ducks");
    assert_eq!(seen_by_model[2..], ["and geese", "geese honk"]);
}

#[tokio::test]
async fn the_compact_command_summarizes_without_asking_the_model_for_a_reply() {
    let provider = scripted_provider(vec![
        ScriptedReply::Text {
            text: "ducks quack".to_string(),
        },
        ScriptedReply::Text {
            text: "they asked about ducks".to_string(),
        },
    ]);
    let conversation = Conversation::new(Vec::new());
    let mut with_command = vec![Step::compact_command(provider.clone(), model(), 100_000).unwrap()];
    with_command.extend(steps(provider));
    let session = Session::new(Arc::new(MemoryStore(conversation.clone())), with_command);

    session.submit(prompt("what do ducks say")).unwrap();
    events(&session).await;
    session.submit(prompt("/compact")).unwrap();
    events(&session).await;

    let seen_by_model = texts(
        conversation
            .messages()
            .into_iter()
            .filter(|message| message.is_agent_visible()),
    );
    assert_eq!(seen_by_model[0], "they asked about ducks");
    assert!(!seen_by_model.contains(&"ducks quack".to_string()));
    let shown = texts(
        conversation
            .messages()
            .into_iter()
            .filter(|message| message.is_user_visible()),
    );
    assert_eq!(shown[..2], ["what do ducks say", "ducks quack"]);
    assert!(session.context_tokens().await.unwrap() > 0);
}

#[tokio::test]
async fn cancelling_stops_a_running_tool_and_frees_the_session() {
    let (session, _) = session(vec![
        ScriptedReply::ToolCall {
            name: "wait_forever".to_string(),
            arguments_json: "{}".to_string(),
        },
        ScriptedReply::Text {
            text: "after cancel".to_string(),
        },
    ]);

    session.submit(prompt("wait")).unwrap();
    assert!(matches!(
        session.next_event().await.unwrap(),
        Some(SessionEvent::ToolCall { .. })
    ));
    assert!(session.submit(prompt("too early")).is_err());

    session.cancel();
    assert!(matches!(
        events(&session).await.as_slice(),
        [SessionEvent::ToolResult { is_error: true, .. }]
    ));

    session.submit(prompt("again")).unwrap();
    assert_eq!(events(&session).await, [text("reply-1", "after cancel")]);
}

#[tokio::test]
async fn constructed_messages_preserve_visibility_and_operation_notes() {
    let context = ConversationMessage::new(
        MessageRole::User,
        vec![
            MessageContent::Text {
                text: "from the photo trigger".to_string(),
            },
            MessageContent::Image {
                mime_type: "image/jpeg".to_string(),
                data: vec![4, 5, 6],
            },
        ],
        false,
        true,
    )
    .unwrap();
    let reply = ConversationMessage::new(
        MessageRole::Assistant,
        vec![MessageContent::Text {
            text: "Looks like a business card.".to_string(),
        }],
        true,
        true,
    )
    .unwrap()
    .with_operation_note(
        "trigger".to_string(),
        "source".to_string(),
        "photo".to_string(),
    );

    let conversation = Conversation::new(Vec::new());
    conversation
        .apply(ConversationEffect::AppendMessage { message: context })
        .unwrap();
    conversation
        .apply(ConversationEffect::AppendMessage { message: reply })
        .unwrap();

    let restored: Vec<Arc<ConversationMessage>> = conversation
        .messages()
        .into_iter()
        .map(|message| ConversationMessage::from_json(message.to_json().unwrap()).unwrap())
        .collect();
    assert_eq!(restored.len(), 2);
    assert!(!restored[0].is_user_visible());
    assert!(restored[0].is_agent_visible());
    assert!(restored[0].id().is_some());
    assert!(restored[1].is_user_visible());
    assert!(restored[1].is_agent_visible());
    assert_eq!(
        restored[1].operation_note("trigger".to_string(), "source".to_string()),
        Some("photo".to_string())
    );
    assert_eq!(
        restored[1].operation_note("trigger".to_string(), "missing".to_string()),
        None
    );
}

#[tokio::test]
async fn submit_message_rejects_hidden_and_non_user_messages() {
    let (session, conversation) = session(vec![ScriptedReply::Text {
        text: "unused".to_string(),
    }]);

    let hidden_from_user =
        ConversationMessage::new(MessageRole::User, prompt("hidden"), false, true).unwrap();
    let hidden_from_agent =
        ConversationMessage::new(MessageRole::User, prompt("hidden"), true, false).unwrap();
    let assistant =
        ConversationMessage::new(MessageRole::Assistant, prompt("reply"), true, true).unwrap();

    assert!(session.submit_message(hidden_from_user).is_err());
    assert!(session.submit_message(hidden_from_agent).is_err());
    assert!(session.submit_message(assistant).is_err());
    assert!(conversation.messages().is_empty());
}

struct TriggerAwareApproval {
    conversation: Arc<Conversation>,
    confirmations: Mutex<Vec<(String, ToolPermission)>>,
}

#[async_trait]
impl ToolApprovalHost for TriggerAwareApproval {
    async fn check(
        &self,
        requests: Vec<ToolApprovalRequest>,
    ) -> Result<Vec<ToolApprovalDecision>, OiKitError> {
        let from_trigger = self
            .conversation
            .messages()
            .into_iter()
            .rev()
            .find(|message| {
                message.is_agent_visible() && matches!(message.role(), MessageRole::User)
            })
            .and_then(|message| {
                message.operation_note("trigger".to_string(), "source".to_string())
            })
            == Some("photo".to_string());
        Ok(requests
            .into_iter()
            .map(|request| {
                if request.name == "wait_forever" {
                    ToolApprovalDecision::Deny {
                        reason: "blocked by policy".to_string(),
                    }
                } else if from_trigger {
                    ToolApprovalDecision::Ask {
                        prompt: Some("Allow photo trigger tool call?".to_string()),
                    }
                } else {
                    ToolApprovalDecision::Allow
                }
            })
            .collect())
    }

    async fn on_confirmation(
        &self,
        request: ToolApprovalRequest,
        permission: ToolPermission,
    ) -> Result<(), OiKitError> {
        self.confirmations
            .lock()
            .unwrap()
            .push((request.id, permission));
        Ok(())
    }
}

#[tokio::test]
async fn tool_approval_pauses_trigger_turns_and_resumes_after_confirmation() {
    let conversation = Conversation::new(Vec::new());
    let approval = Arc::new(TriggerAwareApproval {
        conversation: conversation.clone(),
        confirmations: Mutex::new(Vec::new()),
    });
    let store = Arc::new(MemoryStore(conversation.clone()));
    let provider = scripted_provider(vec![
        ScriptedReply::ToolCall {
            name: "find_contacts".to_string(),
            arguments_json: r#"{"name":"Jasper"}"#.to_string(),
        },
        ScriptedReply::EchoToolResults,
        ScriptedReply::ToolCall {
            name: "find_contacts".to_string(),
            arguments_json: r#"{"name":"Ada"}"#.to_string(),
        },
        ScriptedReply::EchoToolResults,
        ScriptedReply::ToolCall {
            name: "find_contacts".to_string(),
            arguments_json: r#"{"name":"Grace"}"#.to_string(),
        },
        ScriptedReply::EchoToolResults,
        ScriptedReply::ToolCall {
            name: "wait_forever".to_string(),
            arguments_json: "{}".to_string(),
        },
        ScriptedReply::EchoToolResults,
    ]);
    let build_steps = |provider: Arc<Provider>| {
        let mut s = vec![Step::tool_approval(approval.clone())];
        s.extend(steps(provider));
        s
    };

    let trigger_prompt = |body: &str| {
        ConversationMessage::new(MessageRole::User, prompt(body), true, true)
            .unwrap()
            .with_operation_note(
                "trigger".to_string(),
                "source".to_string(),
                "photo".to_string(),
            )
    };

    let first_session = Session::new(store.clone(), build_steps(provider.clone()));
    first_session
        .submit_message(trigger_prompt("add Jasper from the card"))
        .unwrap();

    let paused = events(&first_session).await;
    assert_eq!(
        paused,
        [
            SessionEvent::ToolCall {
                id: "call-8".to_string(),
                name: "find_contacts".to_string(),
                arguments_json: r#"{"name":"Jasper"}"#.to_string(),
            },
            SessionEvent::ToolApprovalRequired {
                id: "call-8".to_string(),
                name: "find_contacts".to_string(),
                arguments_json: r#"{"name":"Jasper"}"#.to_string(),
                prompt: Some("Allow photo trigger tool call?".to_string()),
            },
        ]
    );

    let persisted_json: Vec<String> = conversation
        .messages()
        .into_iter()
        .map(|message| message.to_json().unwrap())
        .collect();
    let reloaded = Conversation::new(
        persisted_json
            .into_iter()
            .map(|json| ConversationMessage::from_json(json).unwrap())
            .collect(),
    );
    let reloaded_approval = Arc::new(TriggerAwareApproval {
        conversation: reloaded.clone(),
        confirmations: Mutex::new(Vec::new()),
    });
    let mut reloaded_steps = vec![Step::tool_approval(reloaded_approval.clone())];
    reloaded_steps.extend(steps(provider.clone()));
    let resumed_session = Session::new(Arc::new(MemoryStore(reloaded.clone())), reloaded_steps);

    let pending = resumed_session.pending_tool_approvals().await.unwrap();
    assert_eq!(
        pending,
        [PendingToolApproval {
            id: "call-8".to_string(),
            name: "find_contacts".to_string(),
            arguments_json: r#"{"name":"Jasper"}"#.to_string(),
            prompt: Some("Allow photo trigger tool call?".to_string()),
        }]
    );

    let before_invalid = reloaded.messages().len();
    assert!(resumed_session
        .confirm_tool("not-a-pending-id".to_string(), ToolPermission::AllowOnce)
        .await
        .is_err());
    assert_eq!(reloaded.messages().len(), before_invalid);

    resumed_session
        .confirm_tool(pending[0].id.clone(), ToolPermission::AllowOnce)
        .await
        .unwrap();
    let expected = r#"matches for {"name":"Jasper"}"#;
    assert_eq!(
        events(&resumed_session).await,
        [
            SessionEvent::ToolResult {
                id: "call-8".to_string(),
                text: expected.to_string(),
                is_error: false,
            },
            text("reply-7", expected),
        ]
    );
    assert!(resumed_session
        .pending_tool_approvals()
        .await
        .unwrap()
        .is_empty());

    resumed_session
        .submit_message(trigger_prompt("find Ada from the card"))
        .unwrap();
    let paused_again = events(&resumed_session).await;
    assert!(matches!(
        paused_again.last(),
        Some(SessionEvent::ToolApprovalRequired { id, .. }) if id == "call-6"
    ));

    resumed_session
        .confirm_tool("call-6".to_string(), ToolPermission::DenyOnce)
        .await
        .unwrap();
    assert_eq!(
        events(&resumed_session).await,
        [
            SessionEvent::ToolResult {
                id: "call-6".to_string(),
                text: "The user declined to run this tool.".to_string(),
                is_error: true,
            },
            text("reply-5", "The user declined to run this tool."),
        ]
    );

    resumed_session.submit(prompt("find Grace")).unwrap();
    let grace = r#"matches for {"name":"Grace"}"#;
    assert_eq!(
        events(&resumed_session).await,
        [
            SessionEvent::ToolCall {
                id: "call-4".to_string(),
                name: "find_contacts".to_string(),
                arguments_json: r#"{"name":"Grace"}"#.to_string(),
            },
            SessionEvent::ToolResult {
                id: "call-4".to_string(),
                text: grace.to_string(),
                is_error: false,
            },
            text("reply-3", grace),
        ]
    );

    resumed_session.submit(prompt("hang")).unwrap();
    assert_eq!(
        events(&resumed_session).await,
        [
            SessionEvent::ToolCall {
                id: "call-2".to_string(),
                name: "wait_forever".to_string(),
                arguments_json: "{}".to_string(),
            },
            SessionEvent::ToolResult {
                id: "call-2".to_string(),
                text: "blocked by policy".to_string(),
                is_error: true,
            },
            text("reply-1", "blocked by policy"),
        ]
    );

    assert_eq!(
        *reloaded_approval.confirmations.lock().unwrap(),
        vec![
            ("call-8".to_string(), ToolPermission::AllowOnce),
            ("call-6".to_string(), ToolPermission::DenyOnce),
        ]
    );
}

struct FailLoadAfterApply {
    conversation: Arc<Conversation>,
    applied: AtomicBool,
}

#[async_trait]
impl SessionStore for FailLoadAfterApply {
    async fn load(&self) -> Result<Arc<Conversation>, OiKitError> {
        if self.applied.load(Ordering::SeqCst) {
            return Err(OiKitError::Generic {
                details: "simulated crash after saving answer".to_string(),
            });
        }
        Ok(self.conversation.clone())
    }

    async fn apply(&self, effects: Vec<ConversationEffect>) -> Result<(), OiKitError> {
        effects
            .into_iter()
            .try_for_each(|effect| self.conversation.apply(effect))?;
        self.applied.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn resume_finishes_a_saved_confirmation_answer_and_is_a_noop_when_idle() {
    let empty_conversation = Conversation::new(Vec::new());
    let empty_session = Session::new(
        Arc::new(MemoryStore(empty_conversation)),
        steps(scripted_provider(Vec::new())),
    );
    empty_session.resume().await.unwrap();
    assert!(events(&empty_session).await.is_empty());

    let conversation = Conversation::new(Vec::new());
    let approval = Arc::new(TriggerAwareApproval {
        conversation: conversation.clone(),
        confirmations: Mutex::new(Vec::new()),
    });
    let provider = scripted_provider(vec![
        ScriptedReply::ToolCall {
            name: "find_contacts".to_string(),
            arguments_json: r#"{"name":"Jasper"}"#.to_string(),
        },
        ScriptedReply::EchoToolResults,
    ]);
    let mut session_steps = vec![Step::tool_approval(approval.clone())];
    session_steps.extend(steps(provider.clone()));

    let first_session = Session::new(Arc::new(MemoryStore(conversation.clone())), session_steps);
    let trigger_prompt =
        ConversationMessage::new(MessageRole::User, prompt("add Jasper"), true, true)
            .unwrap()
            .with_operation_note(
                "trigger".to_string(),
                "source".to_string(),
                "photo".to_string(),
            );
    first_session.submit_message(trigger_prompt).unwrap();
    assert!(matches!(
        events(&first_session).await.last(),
        Some(SessionEvent::ToolApprovalRequired { id, .. }) if id == "call-2"
    ));

    let crashing_store = Arc::new(FailLoadAfterApply {
        conversation: conversation.clone(),
        applied: AtomicBool::new(false),
    });
    let mut crashing_steps = vec![Step::tool_approval(approval.clone())];
    crashing_steps.extend(steps(provider.clone()));
    let crashing_session = Session::new(crashing_store, crashing_steps);
    crashing_session
        .confirm_tool("call-2".to_string(), ToolPermission::AllowOnce)
        .await
        .unwrap();
    assert!(crashing_session.next_event().await.is_err());

    let mut recovered_steps = vec![Step::tool_approval(approval.clone())];
    recovered_steps.extend(steps(provider));
    let recovered_session =
        Session::new(Arc::new(MemoryStore(conversation.clone())), recovered_steps);
    assert!(recovered_session
        .pending_tool_approvals()
        .await
        .unwrap()
        .is_empty());
    assert!(recovered_session
        .confirm_tool("call-2".to_string(), ToolPermission::AllowOnce)
        .await
        .is_err());

    recovered_session.resume().await.unwrap();
    let expected = r#"matches for {"name":"Jasper"}"#;
    assert_eq!(
        events(&recovered_session).await,
        [
            SessionEvent::ToolResult {
                id: "call-2".to_string(),
                text: expected.to_string(),
                is_error: false,
            },
            text("reply-1", expected),
        ]
    );
    assert_eq!(
        *approval.confirmations.lock().unwrap(),
        vec![("call-2".to_string(), ToolPermission::AllowOnce)]
    );

    recovered_session.resume().await.unwrap();
    assert!(events(&recovered_session).await.is_empty());
}
