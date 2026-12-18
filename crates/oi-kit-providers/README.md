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
- `local-inference` enables [built-in local inference](#built-in-local-inference).
- `local-inference-hf-hub` adds Hugging Face model discovery and downloads.
- `cuda` enables local inference on supported x86-64 Linux and Windows hosts.

## Built-in local inference

With `local-inference` enabled, use
`oi_kit_providers::local_inference::LocalInferenceProvider` to load a compatible
GGUF file or a SafeTensors checkpoint directory containing its configuration and
tokenizer. The provider runs `oi-kit-inference` in process using the MLX backend.

Apple silicon builds use Metal and require macOS 14 or newer and Xcode 26.2
or newer with the Metal compiler. On x86-64 Linux and Windows, enable `cuda`
and install the CUDA toolkit and cuDNN 9, including the headers required for
runtime kernel compilation.

When loading a chat or decision model, the runtime selects weight residency based on
model requirements, backend support, and available memory. It reuses that plan
while the model is loaded.

The runtime applies the checkpoint's chat template or a custom inline Jinja
template. It streams text, reasoning, and native tool calls, and supports image
input on compatible models. Chat models must support native tool calling with the selected
template, including when a request supplies no tools.

The provider also implements `DecisionProvider`. Pass a decision checkpoint such
as `LiquidAI/d1-2B` in the request's `model` field to evaluate binary, choice,
and ordinal score questions. The model can be a cached repository ID or a
local checkpoint path with its calibration and tokenizer files.

To continue using llama.cpp, run `llama-server -m /path/to/model.gguf` and
configure an OpenAI-compatible provider in Goose with the server's base URL
(typically `http://localhost:8080/v1`) and the model ID from `/v1/models`.

## Shared plumbing

`api_client` (HTTP with auth and retries), `http_status` (mapping responses to
`ProviderError`), and the re-exported `retry`, `cache_semantics`, `thinking`, and
`formats` modules are what the provider implementations are built from — start
there when adding a new one.
