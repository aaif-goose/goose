use std::sync::Arc;

use async_trait::async_trait;
use oi_kit_bindings::{
    bindings::{
        MessageContent, MessageRole, OiKitError, Provider, ProviderModelConfig, ProviderTool,
    },
    conversation::{Conversation, ConversationEffect, ConversationMessage, SessionStore},
    session::{scripted_provider, ScriptedReply, Session, SessionEvent},
    step::{default_steps, Step, ToolHost},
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
