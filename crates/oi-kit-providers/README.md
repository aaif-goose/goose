# oi-kit-providers

Provider implementations for goose. The trait they implement and the conversation
types they exchange live in [`oi-kit-provider-types`](../oi-kit-provider-types),
which this crate re-exports — depend on this crate when you want working
providers, and on the types crate when you only need the contract.

## Native providers

| Module | Provider |
| --- | --- |
| `anthropic` | Anthropic |
| `openai` | OpenAI |
| `openai_compatible` | Any OpenAI-compatible endpoint |
| `google` | Google Gemini |
| `databricks`, `databricks_v2`, `databricks_auth` | Databricks, including OAuth |
| `azure_foundry` | Azure AI Foundry |
| `snowflake` | Snowflake Cortex |
| `ollama` | Ollama |
| `local_inference` | On-device models (requires `local-inference`) |

## Gemini Live Duplex 1

Enable `live-websocket` and either `rustls-tls` or `native-tls`. Set
`GEMINI_API_KEY` or `GOOGLE_API_KEY` on the server.

```rust,ignore
use oi_kit_providers::gemini_live::{GeminiLiveClient, GeminiLiveSessionConfig};

let client = GeminiLiveClient::from_env()?;
let mut live = client.websocket(GeminiLiveSessionConfig {
    instructions: "Greet the user briefly, then listen.".into(),
    voice: Some("Fola".into()),
    ..Default::default()
}).connect().await?;
```

Clone `live.sender` for microphone input and tool results while reading
`live.recv().await`. Send `GeminiLiveCommand::AppendAudio` with 100 ms
of 16 kHz mono PCM16LE (3200 bytes) at a time. Missing frames become silence,
**which is billed as active time**. Play `GeminiLiveEvent::Audio` as 24 kHz
mono PCM16LE with a shallow buffer (~250 ms). Track overlapping transcripts
by `transcript_id`; interim text is provisional. On `RequiresReconnection`,
wait for the transport to end and use `client.existing_session(live.interaction_id).connect().await?`.
Call `live.close().await?` to stop silence, drain queued microphone frames and
wait for server completion. All sender clones observe the same shutdown.
`GEMINI_LIVE_INPUT`, `GEMINI_LIVE_OUTPUT`, `GEMINI_FRAME_MS` and
`GEMINI_FRAME_BYTES` describe the PCM formats and microphone frame size.
For custom certificate authorities, use `GeminiLiveClient::with_tls_config`.

## Declarative providers

Most OpenAI-compatible services don't need Rust code — they're a JSON file in
`src/declarative/definitions/` (Groq, Mistral, Together, Cerebras, DeepSeek,
Perplexity, LM Studio, Vercel AI Gateway, and ~30 more). Each definition declares
its engine, base URL, env vars, and models.

`declarative` exposes the same shape at runtime:

- `deserialize_provider_config` / `from_json` — build a `DeclarativeProviderConfig`
  from JSON.
- `load_custom_providers(dir)` — load user-supplied definitions from disk.
- `fixed_provider_configs` — the bundled set.

```bash
cargo run -p oi-kit-providers --example declarative
cargo run -p oi-kit-providers --example streaming
```

## Features

Default is `[]`.

- **TLS (pick one):** `rustls-tls` or `native-tls`.
- `local-inference` — pulls in [`oi-kit-local-inference`](../oi-kit-local-inference);
  `cuda`, `vulkan`, `mlx` select an accelerator and imply it.

## Shared plumbing

`api_client` (HTTP with auth and retries), `http_status` (mapping responses to
`ProviderError`), and the re-exported `retry`, `cache_semantics`, `thinking`, and
`formats` modules are what the provider implementations are built from — start
there when adding a new one.
