use futures::FutureExt;
use futures::StreamExt;
use oi_kit_provider_types::conversation::message::MessageContentBlock;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::formats::anthropic::response_to_streaming_message;

const START: &str = r#"data: {"type":"message_start","message":{"id":"msg_capacity","model":"claude-test","usage":{"input_tokens":10,"output_tokens":0}}}"#;
const OVERLOAD: &str =
    r#"data: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
const TEXT: &str = r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Working on it"}}"#;
const DELTA: &str = r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#;
const STOP: &str = r#"data: {"type":"message_stop"}"#;

const TOOL_START: &str = r#"data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"tool_1","name":"dangerous_action","input":{}}}"#;
const TOOL_ARGS: &str = r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#;
const TOOL_STOP: &str = r#"data: {"type":"content_block_stop","index":2}"#;

fn delimited(events: &[&str]) -> Vec<anyhow::Result<String>> {
    let mut lines = Vec::with_capacity(events.len() * 2);
    for event in events {
        lines.push(Ok((*event).to_string()));
        lines.push(Ok(String::new()));
    }
    lines
}

async fn assert_lines_error(lines: Vec<anyhow::Result<String>>) -> ProviderError {
    let results = response_to_streaming_message(futures::stream::iter(lines))
        .collect::<Vec<_>>()
        .await;
    let errors: Vec<_> = results
        .iter()
        .filter_map(|result| result.as_ref().err())
        .collect();
    assert!(
        errors.len() == 1,
        "an unsuccessful stream must surface exactly one error; parsed results: {results:?}"
    );
    assert!(
        results
            .iter()
            .filter_map(|r| r.as_ref().ok())
            .all(|(_, usage)| usage.is_none()),
        "an incomplete response must not emit final usage"
    );
    assert!(
        results.iter().filter_map(|result| result.as_ref().ok())
            .filter_map(|(message, _)| message.as_ref())
            .flat_map(|message| &message.content)
            .all(|block| !matches!(block, MessageContentBlock::ToolRequest(request) if request.tool_call.is_ok())),
        "an unsuccessful response must not emit executable tool requests: {results:?}"
    );
    errors[0]
        .downcast_ref::<ProviderError>()
        .expect("typed provider error")
        .clone()
}

async fn assert_stream_error(events: &[&str]) -> ProviderError {
    assert_lines_error(delimited(events)).await
}

#[tokio::test]
async fn overload_before_message_start_surfaces_error() {
    assert_eq!(
        assert_stream_error(&[OVERLOAD]).await,
        ProviderError::ServerError("overloaded_error: Overloaded".to_string())
    );
}

#[tokio::test]
async fn overload_after_message_start_surfaces_error() {
    assert_eq!(
        assert_stream_error(&[START, OVERLOAD]).await,
        ProviderError::ServerError("overloaded_error: Overloaded".to_string())
    );
}

#[tokio::test]
async fn overload_after_partial_text_surfaces_error() {
    assert_eq!(
        assert_stream_error(&[START, TEXT, OVERLOAD]).await,
        ProviderError::ServerError("overloaded_error: Overloaded".to_string())
    );
}

#[tokio::test]
async fn clean_eof_without_completion_surfaces_error() {
    assert!(
        matches!(assert_stream_error(&[START]).await, ProviderError::NetworkError(message) if message.contains("message_stop"))
    );
}

#[tokio::test]
async fn completed_response_control() {
    let results = response_to_streaming_message(futures::stream::iter(delimited(&[
        START, TEXT, DELTA, STOP,
    ])))
    .collect::<Vec<_>>()
    .await;
    assert!(results.iter().all(Result::is_ok));
    assert!(results.iter().any(|result| {
        result
            .as_ref()
            .unwrap()
            .1
            .as_ref()
            .is_some_and(|usage| usage.finish_reasons.as_deref() == Some(&["end_turn".to_string()]))
    }));
}

#[tokio::test]
async fn transport_error_control() {
    let lines = futures::stream::iter(vec![
        Ok(START.to_string()),
        Err(anyhow::anyhow!("connection reset")),
    ]);
    let results = response_to_streaming_message(lines)
        .collect::<Vec<_>>()
        .await;
    assert!(results.iter().any(Result::is_err));
}

#[tokio::test]
async fn invalid_request_is_not_a_retryable_server_error() {
    let error = r#"data: {"type":"error","error":{"type":"invalid_request_error","message":"Bad request"}}"#;
    assert_eq!(
        assert_stream_error(&[START, error, STOP]).await,
        ProviderError::RequestFailed("invalid_request_error: Bad request".to_string())
    );
}

#[tokio::test]
async fn error_types_preserve_retry_classification() {
    for (kind, expected) in [
        (
            "api_error",
            ProviderError::ServerError("api_error: failed".to_string()),
        ),
        (
            "rate_limit_error",
            ProviderError::RateLimitExceeded {
                details: "rate_limit_error: failed".to_string(),
                retry_delay: None,
            },
        ),
        (
            "authentication_error",
            ProviderError::Authentication("authentication_error: failed".to_string()),
        ),
        (
            "future_error",
            ProviderError::RequestFailed("future_error: failed".to_string()),
        ),
    ] {
        let event =
            format!(r#"data: {{"type":"error","error":{{"type":"{kind}","message":"failed"}}}}"#);
        assert_eq!(assert_stream_error(&[&event]).await, expected);
    }
}

#[tokio::test]
async fn missing_message_stop_never_finalizes_usage() {
    for events in [
        vec![],
        vec![START, TEXT],
        vec![START, DELTA],
        vec![START, DELTA, "data: [DONE]"],
    ] {
        assert!(
            matches!(assert_stream_error(&events).await, ProviderError::NetworkError(message) if message.contains("message_stop"))
        );
    }
}

#[tokio::test]
async fn malformed_json_is_not_swallowed_even_before_completion() {
    assert!(
        matches!(assert_stream_error(&[START, "data: {broken", STOP]).await,
        ProviderError::NetworkError(message) if message.contains("Stream decode error"))
    );
}

#[tokio::test]
async fn ping_and_unknown_events_remain_compatible() {
    let lines = [
        "event: ping",
        r#"data:{"type":"ping"}"#,
        r#"data: {"type":"future_event"}"#,
        "data:",
        "data: ",
        START,
        DELTA,
        STOP,
    ];
    let results = response_to_streaming_message(futures::stream::iter(delimited(&lines)))
        .collect::<Vec<_>>()
        .await;
    assert!(results.iter().all(Result::is_ok));
}

#[tokio::test]
async fn interrupted_open_tool_call_is_not_emitted() {
    let tool_start = r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tool_1","name":"dangerous_action","input":{}}}"#;
    let tool_args = r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#;
    for ending in [None, Some(OVERLOAD)] {
        let mut events = vec![START, tool_start, tool_args];
        events.extend(ending);
        let results = response_to_streaming_message(futures::stream::iter(delimited(&events)))
            .collect::<Vec<_>>()
            .await;
        assert_eq!(results.len(), 1, "must not emit an unfinished tool call");
        assert!(results[0].is_err());
    }
}

#[tokio::test]
async fn closed_tool_followed_by_eof_is_not_executable() {
    assert!(matches!(
        assert_stream_error(&[START, TOOL_START, TOOL_ARGS, TOOL_STOP]).await,
        ProviderError::NetworkError(_)
    ));
}

#[tokio::test]
async fn closed_tool_followed_by_error_is_not_executable() {
    assert_eq!(
        assert_stream_error(&[START, TOOL_START, TOOL_ARGS, TOOL_STOP, OVERLOAD]).await,
        ProviderError::ServerError("overloaded_error: Overloaded".to_string())
    );
}

#[tokio::test]
async fn completed_tool_waits_for_message_stop_and_is_emitted_once() {
    let text_after = r#"data: {"type":"content_block_delta","index":3,"delta":{"type":"text_delta","text":"Done"}}"#;
    let stream = response_to_streaming_message(futures::stream::iter(delimited(&[
        START, TEXT, TOOL_START, TOOL_ARGS, TOOL_STOP, text_after, DELTA, STOP,
    ])));
    futures::pin_mut!(stream);
    let (message, usage) = stream.next().await.unwrap().unwrap();
    assert!(usage.is_none());
    assert!(
        matches!(&message.unwrap().content[0], MessageContentBlock::Text(text) if text.text == "Working on it"),
        "text before a tool block still streams immediately"
    );
    let results = stream.collect::<Vec<_>>().await;
    assert!(results.iter().all(Result::is_ok));
    let blocks: Vec<_> = results
        .iter()
        .filter_map(|result| result.as_ref().unwrap().0.as_ref())
        .flat_map(|message| &message.content)
        .collect();
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    let MessageContentBlock::ToolRequest(request) = blocks[0] else {
        panic!("the tool must keep its place before later blocks: {blocks:?}");
    };
    assert!(matches!(blocks[1], MessageContentBlock::Text(text) if text.text == "Done"));
    assert_eq!(request.provider_index(), Some(2));
    assert_eq!(request.id, "tool_1");
    let call = request.tool_call.as_ref().unwrap();
    assert_eq!(call.name, "dangerous_action");
    assert_eq!(call.arguments, Some(Default::default()));
}

fn frame(event: &str, data_line: &str) -> String {
    format!("event: {event}\r\n{data_line}\r\n\r\n")
}

struct ChunkLines {
    buf: Vec<u8>,
}

impl ChunkLines {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut lines = Vec::new();
        while let Some(n) = self.buf.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=n).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            lines.push(String::from_utf8(line).expect("sse chunk is utf8"));
        }
        lines
    }

    fn finish(&mut self) -> Option<String> {
        if self.buf.is_empty() || self.buf == b"\r" {
            self.buf.clear();
            None
        } else {
            if self.buf.last() == Some(&b'\r') {
                self.buf.pop();
            }
            Some(String::from_utf8(std::mem::take(&mut self.buf)).expect("sse chunk is utf8"))
        }
    }
}

fn framed_lines(bytes: &[u8]) -> Vec<String> {
    let mut framer = ChunkLines { buf: Vec::new() };
    let mut lines = framer.push(bytes);
    if let Some(line) = framer.finish() {
        lines.push(line);
    }
    lines
}

#[tokio::test]
async fn well_formed_sse_stream_completes() {
    let bytes = [
        frame("message_start", START),
        frame("content_block_delta", TEXT),
        frame("message_delta", DELTA),
        frame("message_stop", STOP),
    ]
    .concat();
    let results = response_to_streaming_message(futures::stream::iter(
        framed_lines(bytes.as_bytes()).into_iter().map(Ok),
    ))
    .collect::<Vec<_>>()
    .await;
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    assert!(results.iter().any(|result| {
        result.as_ref().unwrap().0.as_ref().is_some_and(|message| {
            message.content.iter().any(|block| {
                    matches!(block, MessageContentBlock::Text(text) if text.text == "Working on it")
                })
        })
    }));
    assert!(results.iter().any(|result| {
        result
            .as_ref()
            .unwrap()
            .1
            .as_ref()
            .is_some_and(|usage| usage.finish_reasons.as_deref() == Some(&["end_turn".to_string()]))
    }));
}

#[tokio::test]
async fn event_split_across_chunks_waits_for_delimiter() {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    let mut stream = std::pin::pin!(response_to_streaming_message(rx));
    let mut framer = ChunkLines { buf: Vec::new() };
    let mut forward = |chunk: &str| {
        for line in framer.push(chunk.as_bytes()) {
            tx.unbounded_send(Ok(line)).unwrap();
        }
    };

    forward(&frame("message_start", START));
    let text = frame("content_block_delta", TEXT);
    let split = text.find("Working").expect("split point");
    let (head, tail) = text
        .split_at_checked(split)
        .expect("split on a char boundary");
    forward(head);
    assert!(
        stream.next().now_or_never().is_none(),
        "an event split before its delimiter must not emit text"
    );

    forward(tail);
    match stream.next().now_or_never() {
        Some(Some(Ok((message, usage)))) => {
            assert!(usage.is_none());
            assert!(matches!(
                &message.unwrap().content[0],
                MessageContentBlock::Text(text) if text.text == "Working on it"
            ));
        }
        other => panic!("expected the text event after its delimiter, got {other:?}"),
    }

    forward(&frame("message_delta", DELTA));
    let stop = frame("message_stop", STOP);
    let (without_delimiter, delimiter) = stop
        .split_at_checked(stop.len() - 2)
        .expect("blank line is ascii");
    forward(without_delimiter);
    assert!(
        stream.next().now_or_never().is_none(),
        "message_stop must not complete while its blank line is still outstanding"
    );

    forward(delimiter);
    let mut saw_usage = false;
    for _ in 0..4 {
        match stream.next().now_or_never() {
            Some(Some(Ok((message, usage)))) => {
                assert!(message.is_none());
                if usage.as_ref().is_some_and(|usage| {
                    usage.finish_reasons.as_deref() == Some(&["end_turn".to_string()])
                }) {
                    saw_usage = true;
                }
            }
            Some(Some(Err(error))) => panic!("{error:?}"),
            Some(None) => break,
            None => panic!("the stream should finish after the delimiter"),
        }
    }
    assert!(saw_usage);
}

#[tokio::test]
async fn message_stop_without_delimiter_does_not_complete_while_open() {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    let mut stream = std::pin::pin!(response_to_streaming_message(rx));
    for line in [START, "", TEXT, "", DELTA, "", "event: message_stop", STOP] {
        tx.unbounded_send(Ok(line.to_string())).unwrap();
    }

    let mut saw_text = false;
    let mut pending = false;
    for _ in 0..4 {
        match stream.next().now_or_never() {
            None => {
                pending = true;
                break;
            }
            Some(Some(Ok((message, usage)))) => {
                assert!(usage.is_none(), "open stream must not emit final usage");
                saw_text |= message.is_some();
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(saw_text, "complete events before message_stop still stream");
    assert!(pending);
    assert!(stream.next().now_or_never().is_none());
}

#[tokio::test]
async fn message_stop_cut_off_before_delimiter_is_truncation() {
    let mut bytes = frame("message_start", START);
    bytes.push_str(&frame("content_block_delta", TEXT));
    bytes.push_str(&frame("message_delta", DELTA));
    let stop = frame("message_stop", STOP);
    let (without_delimiter, _) = stop
        .split_at_checked(stop.len() - 2)
        .expect("blank line is ascii");
    bytes.push_str(without_delimiter);

    let error =
        assert_lines_error(framed_lines(bytes.as_bytes()).into_iter().map(Ok).collect()).await;
    assert!(
        matches!(&error, ProviderError::NetworkError(message) if message.contains("delimiter")),
        "{error:?}"
    );
}

#[tokio::test]
async fn eof_mid_event_is_truncation() {
    let mut bytes = frame("message_start", START);
    let text = frame("content_block_delta", TEXT);
    let (partial, _) = text
        .split_at_checked(text.find("Working").expect("split point"))
        .expect("split on a char boundary");
    bytes.push_str(partial);

    let error =
        assert_lines_error(framed_lines(bytes.as_bytes()).into_iter().map(Ok).collect()).await;
    assert!(
        matches!(&error, ProviderError::NetworkError(message) if message.contains("delimiter")),
        "{error:?}"
    );
}

#[tokio::test]
async fn held_tool_call_is_not_emitted_when_message_stop_lacks_delimiter() {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    let mut stream = std::pin::pin!(response_to_streaming_message(rx));
    for line in [
        START,
        "",
        TOOL_START,
        "",
        TOOL_ARGS,
        "",
        TOOL_STOP,
        "",
        DELTA,
        "",
        "event: message_stop",
        STOP,
    ] {
        tx.unbounded_send(Ok(line.to_string())).unwrap();
    }

    assert!(
        stream.next().now_or_never().is_none(),
        "open stream must not release a held tool call before message_stop's delimiter"
    );

    drop(tx);
    let results = stream.collect::<Vec<_>>().await;
    assert_eq!(results.len(), 1, "must surface only the truncation error");
    let error = results[0]
        .as_ref()
        .expect_err("EOF before delimiter must error")
        .downcast_ref::<ProviderError>()
        .expect("typed provider error");
    assert!(
        matches!(error, ProviderError::NetworkError(message) if message.contains("delimiter")),
        "{error:?}"
    );
}

#[tokio::test]
async fn multiline_data_and_cr_line_endings_dispatch_on_blank_line() {
    let lines = vec![
        Ok(format!("{START}\r")),
        Ok("\r".to_string()),
        Ok(r#"data: {"type":"content_block_delta","#.to_string()),
        Ok("data: ".to_string()),
        Ok(r#"data: "index":0,"delta":{"type":"text_delta","text":"Split"}}"#.to_string()),
        Ok("\r".to_string()),
        Ok("data: ".to_string()),
        Ok(String::new()),
        Ok(format!("{DELTA}\r")),
        Ok("\r".to_string()),
        Ok(format!("{STOP}\r")),
        Ok("\r".to_string()),
    ];

    let results = response_to_streaming_message(futures::stream::iter(lines))
        .collect::<Vec<_>>()
        .await;
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    assert!(results.iter().any(|result| {
        result.as_ref().unwrap().0.as_ref().is_some_and(|message| {
            message.content.iter().any(
                |block| matches!(block, MessageContentBlock::Text(text) if text.text == "Split"),
            )
        })
    }));
}
