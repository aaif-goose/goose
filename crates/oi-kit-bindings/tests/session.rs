use std::sync::Arc;

use async_trait::async_trait;
use oi_kit_bindings::{
    bindings::{OiKitError, ProviderModelConfig, ProviderTool},
    session::{scripted_provider, ScriptedReply, Session, SessionEvent, ToolHost},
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

fn session(replies: Vec<ScriptedReply>) -> Arc<Session> {
    let model = ProviderModelConfig {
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
    };
    Session::new(
        scripted_provider(replies),
        model,
        "You are a test.".to_string(),
        Some(Arc::new(Contacts)),
    )
    .unwrap()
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

fn text(message_id: &str, text: &str) -> SessionEvent {
    SessionEvent::Text {
        message_id: Some(message_id.to_string()),
        text: text.to_string(),
    }
}

#[tokio::test]
async fn host_tool_results_reach_the_next_inference() {
    let session = session(vec![
        ScriptedReply::ToolCall {
            name: "find_contacts".to_string(),
            arguments_json: r#"{"name":"Jasper"}"#.to_string(),
        },
        ScriptedReply::EchoToolResults,
        ScriptedReply::Text {
            text: "second turn".to_string(),
        },
    ]);

    session.submit("email Jasper".to_string()).unwrap();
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

    session.submit("thanks".to_string()).unwrap();
    assert_eq!(events(&session).await, [text("reply-1", "second turn")]);
}

#[tokio::test]
async fn cancelling_stops_a_running_tool_and_frees_the_session() {
    let session = session(vec![
        ScriptedReply::ToolCall {
            name: "wait_forever".to_string(),
            arguments_json: "{}".to_string(),
        },
        ScriptedReply::Text {
            text: "after cancel".to_string(),
        },
    ]);

    session.submit("wait".to_string()).unwrap();
    assert!(matches!(
        session.next_event().await.unwrap(),
        Some(SessionEvent::ToolCall { .. })
    ));
    assert!(session.submit("too early".to_string()).is_err());

    session.cancel();
    assert!(matches!(
        events(&session).await.as_slice(),
        [SessionEvent::ToolResult { is_error: true, .. }]
    ));

    session.submit("again".to_string()).unwrap();
    assert_eq!(events(&session).await, [text("reply-1", "after cancel")]);
}
