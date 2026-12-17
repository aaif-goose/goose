use anyhow::Result;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use oi_kit_providers::{
    browser_live_transport::BrowserLiveTransport,
    gemini_live::{
        ConnectedGeminiLiveSession, GeminiLiveClient, GeminiLiveCommand, GeminiLiveEvent,
        GeminiLiveProtocol, GeminiLiveSessionConfig,
    },
    live::{LiveProtocol, LiveSessionEvent},
};
use serde_json::json;
use std::sync::Arc;

#[test]
fn creates_or_reattaches_without_putting_keys_in_urls() -> Result<()> {
    let client = GeminiLiveClient::new("test-key");
    let request = client
        .websocket(GeminiLiveSessionConfig {
            instructions: "Greet first".into(),
            voice: Some("Fola".into()),
            input: vec![json!({"type":"text", "text":"Background"})],
            tools: vec![json!({"type":"google_search"})],
        })
        .request()?;
    assert_eq!(
        request.endpoint,
        "wss://generativelanguage.googleapis.com/v1beta/interactions/live"
    );
    assert_eq!(
        request.headers,
        vec![(String::from("x-goog-api-key"), String::from("test-key"))]
    );
    assert_eq!(
        request.initial_messages,
        vec![json!({
            "event_type":"interaction.create", "store":false, "model":"gemini-live-duplex-1",
            "system_instruction":"Greet first", "tools":[{"type":"google_search"}],
            "input_mode":"silent", "input":[{"type":"text", "text":"Background"}],
            "generation_config":{"audio_config":{"input_stream":"audio/pcm;rate=16000"}, "speech_config":[{"voice":"Fola"}]}
        })]
    );
    assert_eq!(
        client.existing_session("abc").request()?.initial_messages,
        vec![json!({"event_type":"interaction.connect", "id":"abc"})]
    );
    assert!(client.existing_session(" ").request().is_err());
    Ok(())
}

#[test]
fn decodes_interleaved_transcripts_and_pcm() -> Result<()> {
    for (id, source) in [("a", "user"), ("b", "model")] {
        assert_eq!(
            GeminiLiveProtocol.decode(
                json!({"event_type":"output.transcript.start", "transcript_id":id, "source":source})
            )?,
            GeminiLiveEvent::TranscriptStart {
                transcript_id: id.into(),
                source: source.into()
            }
        );
    }
    assert_eq!(GeminiLiveProtocol.decode(json!({"event_type":"output.transcript.delta", "transcript_id":"a", "text":"Hi", "transcription_type":"interim"}))?,
        GeminiLiveEvent::TranscriptDelta { transcript_id:"a".into(), text:"Hi".into(), transcription_type:Some("interim".into()) });
    assert_eq!(
        GeminiLiveProtocol.decode(json!({"event_type":"output.audio.append", "data":"AQI="}))?,
        GeminiLiveEvent::Audio {
            stream_id: None,
            data: vec![1, 2]
        }
    );
    assert!(GeminiLiveProtocol
        .decode(json!({"event_type":"output.audio.append", "data":"%%%"}))
        .is_err());
    assert_eq!(
        GeminiLiveProtocol.decode(json!({"event_type":"step.delta"}))?,
        GeminiLiveEvent::Other
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn keeps_audio_running_during_tools_and_drains_on_close() -> Result<()> {
    let transport = Arc::new(BrowserLiveTransport::new());
    let mut outbound = transport.take_outbound().await?;
    transport
        .push_incoming(json!({"event_type":"interaction.created", "interaction_id":"abc"}))
        .await?;
    let mut live = ConnectedGeminiLiveSession::start(transport.clone(), None).await?;
    assert_eq!(live.interaction_id, "abc");
    let silence = json!({"event_type":"input.audio.append", "data": BASE64.encode([0;3200])});
    assert_eq!(outbound.recv().await.unwrap(), silence);
    live.sender
        .send(GeminiLiveCommand::AppendAudio(vec![1; 3200]))
        .await?;
    assert_eq!(
        outbound.recv().await.unwrap()["data"],
        BASE64.encode([1; 3200])
    );
    transport
        .push_incoming(
            json!({"event_type":"function_call", "call_id":"c", "name":"weather", "arguments":{}}),
        )
        .await?;
    assert!(
        matches!(live.events.recv().await?, LiveSessionEvent::Message(GeminiLiveEvent::FunctionCall { call_id, .. }) if call_id == "c")
    );
    assert_eq!(outbound.recv().await.unwrap(), silence);
    live.sender
        .send(GeminiLiveCommand::FunctionResult {
            call_id: "c".into(),
            name: "weather".into(),
            result: json!({"temp":70}),
            is_error: false,
        })
        .await?;
    assert_eq!(
        outbound.recv().await.unwrap(),
        json!({"event_type":"function_result","call_id":"c","name":"weather","result":{"temp":70},"is_error":false})
    );
    let (closed, ()) = tokio::join!(live.sender.close(), async {
        assert_eq!(
            outbound.recv().await.unwrap(),
            json!({"event_type":"interaction.complete"})
        );
        transport
            .push_incoming(json!({"event_type":"interaction.completed", "usage":{"seconds":1}}))
            .await
            .unwrap();
    });
    closed?;
    assert!(outbound.recv().await.is_none());
    assert!(matches!(
        live.events.recv().await?,
        LiveSessionEvent::Message(GeminiLiveEvent::Completed { usage: Some(_) })
    ));
    Ok(())
}

#[tokio::test]
async fn rejects_startup_errors_before_streaming() -> Result<()> {
    let transport = Arc::new(BrowserLiveTransport::new());
    transport
        .push_incoming(json!({"event_type":"error", "error":{"message":"invalid voice"}}))
        .await?;
    let result = ConnectedGeminiLiveSession::start(transport, None).await;
    assert!(result.err().unwrap().to_string().contains("invalid voice"));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn close_drains_accepted_frames_once_and_rejects_new_audio() -> Result<()> {
    let transport = Arc::new(BrowserLiveTransport::new());
    let mut outbound = transport.take_outbound().await?;
    transport
        .push_incoming(json!({"event_type":"interaction.created","interaction_id":"abc"}))
        .await?;
    let live = ConnectedGeminiLiveSession::start(transport.clone(), None).await?;
    // Consume the immediate silence tick, then fill the queue without advancing time.
    assert_eq!(
        outbound.recv().await.unwrap()["data"],
        BASE64.encode([0; 3200])
    );
    for byte in [1, 2] {
        live.send(GeminiLiveCommand::AppendAudio(vec![byte; 3200]))
            .await?;
    }
    let another = live.sender.clone();
    let (first, second, ()) = tokio::join!(biased;
        live.close(), another.send(GeminiLiveCommand::Complete), async {
            assert!(another.send(GeminiLiveCommand::AppendAudio(vec![3;3200])).await.is_err());
            for byte in [1, 2] {
                assert_eq!(outbound.recv().await.unwrap(), json!({"event_type":"input.audio.append", "data":BASE64.encode([byte;3200])}));
            }
            assert_eq!(outbound.recv().await.unwrap(), json!({"event_type":"interaction.complete"}));
            transport.push_incoming(json!({"event_type":"interaction.completed"})).await.unwrap();
        }
    );
    first?;
    second?;
    assert!(outbound.recv().await.is_none());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn reattach_replays_early_events_and_stops_on_terminal_failure() -> Result<()> {
    let transport = Arc::new(BrowserLiveTransport::new());
    let mut outbound = transport.take_outbound().await?;
    transport
        .push_incoming(json!({"event_type":"interaction.status_update","status":"in_progress"}))
        .await?;
    transport
        .push_incoming(json!({"event_type":"output.audio.append","data":"AQI="}))
        .await?;
    transport
        .push_incoming(json!({"event_type":"interaction.connected"}))
        .await?;
    let mut live = ConnectedGeminiLiveSession::start(transport.clone(), Some("abc".into())).await?;
    assert_eq!(live.interaction_id, "abc");
    assert!(
        matches!(live.recv().await?, LiveSessionEvent::Message(GeminiLiveEvent::Status {status,..}) if status == "in_progress")
    );
    assert!(
        matches!(live.recv().await?, LiveSessionEvent::Message(GeminiLiveEvent::Audio {data,..}) if data == [1,2])
    );
    transport
        .push_incoming(json!({"event_type":"interaction.status_update","status":"failed"}))
        .await?;
    assert!(
        matches!(live.recv().await?, LiveSessionEvent::Message(GeminiLiveEvent::Status {status,..}) if status == "failed")
    );
    assert!(matches!(
        live.recv().await?,
        LiveSessionEvent::Ended {
            reason: oi_kit_providers::live::LiveSessionEndReason::ProtocolFailed,
            ..
        }
    ));
    assert!(live.close().await.is_err());
    assert!(outbound.recv().await.is_none());
    Ok(())
}
