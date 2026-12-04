---
title: Providers
description: Choose a model backend, use declarative definitions, or implement the provider contract yourself.
displayed_sidebar: oiKitSidebar
---

import ProvidersDiagram from "@site/static/img/oi-kit/providers.svg";

# Providers

A provider connects your application to a model backend. It translates oi-kit
messages and tool definitions into the backend's request format, and translates
the response back into shared message and usage types. The rest of your agent
does not need to speak each service's wire protocol.

The provider and model are separate choices. A provider knows how to reach a
service; `ModelConfig` selects a model and request settings. You can use a
provider directly for a completion, or pass it to an `InferenceRunner` in a
[state machine](/docs/oi-kit/concepts/state-machine).

<ProvidersDiagram />

## The provider contract

The `Provider` trait lives in `oi-kit-provider-types`. Its central method is
`stream`: given a model configuration, system prompt, conversation messages,
and tool schemas, it returns a `MessageStream`. Text can arrive in small chunks;
tool calls are emitted once their arguments have been assembled. The stream can
also carry usage information and errors.

The default `complete` method collects the stream into one message and usage
record. Providers can also report model inventories, context limits, reasoning
capabilities, and whether they manage their own context. A common interface
does not mean every model supports the same content or tools: choose a model
that supports the capabilities your application needs.

For example, inside an async Rust function returning `anyhow::Result`, a direct
completion can look like this. Enable a TLS feature on `oi-kit-providers` for
the HTTPS connection:

```rust
use oi_kit_provider_types::{
    base::Provider,
    conversation::message::Message,
    model::ModelConfig,
};
use oi_kit_providers::{
    api_client::{ApiClient, AuthMethod},
    openai::OpenAiProvider,
};

let client = ApiClient::new_with_tls(
    "https://api.openai.com".into(),
    AuthMethod::BearerToken(std::env::var("OPENAI_API_KEY")?),
    None,
)?;
let provider = OpenAiProvider::new(client);
let model = ModelConfig::new(std::env::var("OPENAI_MODEL")?);
let messages = [Message::user().with_text("Say hello in one sentence.")];

let (reply, usage) = provider
    .complete(&model, "Answer concisely.", &messages, &[])
    .await?;
```

This is a model call, not an agent run. Supplying tool schemas lets a model
request tools; it does not execute them. Tool execution belongs to your
application or an [operation](/docs/oi-kit/concepts/operations).

## Implementations that ship with oi-kit {#implementations-that-ship-with-gdk}

`oi-kit-providers` includes implementations for OpenAI, Anthropic, Google Gemini,
Azure AI Foundry, Databricks, Snowflake, OpenRouter, Ollama, and OpenAI-compatible
endpoints. It re-exports the shared provider types, so applications using these
implementations can import their common types from the same crate.

Many additional services use bundled declarative definitions, including Groq,
Mistral, Together, Cerebras, DeepSeek, and LM Studio. The crate also has separate
interfaces for live sessions and voice, and for typed decision requests. Those
serve different interaction patterns; they are not all interchangeable calls
to the text-completion `Provider` trait.

The [provider reference](https://docs.rs/oi-kit-providers/latest/oi_kit_providers/)
lists the available modules and feature flags. Credentials and HTTP authentication
are covered in [Authentication](/docs/oi-kit/concepts/authentication).

## Declarative providers

If a service already speaks a supported protocol, an endpoint definition may be
enough. A declarative provider selects an OpenAI, Anthropic, or Ollama engine,
then supplies the endpoint, configuration keys, model metadata, and optional
headers or behavior flags. This avoids writing a Rust implementation for each
service that shares the same protocol.

Definitions can be bundled with your application or loaded at runtime. For
example, this definition describes an application-controlled OpenAI-compatible
endpoint. Replace the example URL and model metadata with the real values:

```json
{
  "name": "my-service",
  "display_name": "My model service",
  "engine": "openai",
  "base_url": "https://models.example/v1/chat/completions",
  "api_key_env": "MY_SERVICE_API_KEY",
  "models": [
    {
      "name": "my-model",
      "context_limit": 32768
    }
  ],
  "dynamic_models": false
}
```

Create the provider with `declarative::from_json`, or inspect definitions with
`deserialize_provider_config`. `EnvKeyResolver` reads credentials from the
environment; your application can supply another `KeyResolver` for its own
credential store. `load_custom_providers` reads definitions from a directory.
Treat definitions as trusted configuration: they choose where requests and
credentials go, and can include a credential-fetching command.

## Local models and providers

There are two ways to use models running on the same machine:

| Approach                   | What your application connects to                                                                                                                                   |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Local model server         | An Ollama or OpenAI-compatible HTTP endpoint, such as one exposed by LM Studio. The server owns model loading and inference.                                        |
| In-process local inference | `LocalInferenceProvider` from `oi-kit-local-inference`, available through the `local-inference` feature on `oi-kit-providers`. Your process loads and runs the model. |

In-process inference uses the MLX backend of oi-kit-inference. Apple silicon
uses Metal, and supported x86-64 Linux and Windows builds can enable CUDA.
The provider accepts compatible GGUF files and SafeTensors checkpoints.
Optional Hugging Face support adds discovery, downloads, and a cached-model
inventory. To use llama.cpp, run `llama-server` and configure an
OpenAI-compatible provider with the server’s base URL.

Chat models used with built-in local inference must support native tool calling with the selected chat template.

With local inference enabled, the provider still implements the same contract:

```rust
use oi_kit_providers::local_inference::LocalInferenceProvider;

let provider = LocalInferenceProvider::from_env().await?;
let model = ModelConfig::new("/absolute/path/to/model.gguf");
```

You can call `stream` or `complete`, or use it for agent inference as above.
Local placement does not guarantee a model fits in memory or supports reliable
tool calling. The local-inference crate handles chat templates, parsing, model
residency, and eviction; your application still chooses the model and when to
use it. [lifewiki](/docs/oi-kit/demos/lifewiki) is an example with an offline path.

The same provider implements `oi_kit_provider_types::decision::DecisionProvider`.
Call `create_decision` with a decision checkpoint such as `LiquidAI/d1-2B` in
`DecisionRequest.model` and supply named binary (`Noul`), choice, or ordinal
score questions. Use a downloaded model directory or, with Hugging Face support,
a cached model ID. Keep the model's `calibration.json` alongside its weights.
The Python and Kotlin bindings expose this provider through
`local_decision_provider()` and `localDecisionProvider()`.

Built-in local inference retains one decision checkpoint per process across requests
and provider instances. Selecting another decision checkpoint replaces it. Rust
applications can release it explicitly with `oi_kit_local_inference::evict_model`.
Chat model residency is managed separately.

In goose, download the checkpoint with `goose local-models download LiquidAI/d1-2B`.
Set `GOOSE_LOCAL_DECISION_MODEL=LiquidAI/d1-2B` to use it for enabled decision features. This setting is independent of the
chat provider and model. Builds without local inference ignore this setting and use
Typesafe when `TYPESAFE_API_KEY` is configured. Enable auto-effort with `GOOSE_AUTO_EFFORT_ENABLED=true`
or context-relevance observations with `GOOSE_CONTEXT_RELEVANCE_SHADOW=true`.

See the [local-inference reference](/docs/oi-kit/reference#oi-kit-local-inference)
for the engine, features, and model-management APIs.

## Implementing your own provider

Write a provider when a backend's protocol or behavior cannot be represented
by an existing implementation or declarative definition. Implement `get_name`
and `stream`; `complete` and several discovery methods have defaults. Depend on
`oi-kit-provider-types` if you only need that contract, and use the request and
formatting helpers from `oi-kit-providers` where they fit.

Normalize the backend's output into oi-kit messages, assemble tool calls before
emitting them, preserve usage information, and map failures into `ProviderError`.
Report capabilities and context limits honestly rather than assuming that a
successful text response implies support for tools, images, or reasoning.
Provider-specific authentication can remain separate through `ApiClient` and
`AuthProvider`.

The full trait is in
[`oi-kit-provider-types::base`](https://docs.rs/oi-kit-provider-types/latest/oi_kit_provider_types/base/).
For an existing implementation to read, start with the
[provider source](https://github.com/aaif-goose/goose/tree/main/crates/oi-kit-providers/src).
