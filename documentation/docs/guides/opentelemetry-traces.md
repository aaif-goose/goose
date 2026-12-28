---
title: What goose Sends to OpenTelemetry
sidebar_label: OpenTelemetry Traces
sidebar_position: 67
---

When you [turn on OpenTelemetry export](/docs/guides/environment-variables#observability), goose sends traces and logs to your collector or backend. This page shows what a trace from one `goose run` looks like, so you can find your way around it and build queries.

:::info Current behavior
This page was checked against goose 1.64.0. Span names and attributes can change between releases, and they are not a stable API. Check them against your own traces before you build alerts or dashboards on them.
:::

## Try it locally

You can print telemetry to your terminal instead of sending it to a backend:

```bash
export OTEL_TRACES_EXPORTER=console
export OTEL_METRICS_EXPORTER=none
export OTEL_LOGS_EXPORTER=none
export OTEL_SERVICE_NAME=goose

goose run --no-session -t "Read calc.py and say what it does."
```

To send to a backend instead, set `OTEL_EXPORTER_OTLP_ENDPOINT` as shown in [Observability Configuration](/docs/guides/environment-variables#observability-configuration).

## Span tree

One `goose run` that reads a file produces one trace like this:

```
reply                                   gen_ai.operation.name = invoke_agent
├── chat                                gen_ai.operation.name = chat
│   └── stream_response_from_provider
├── execute_tool                        gen_ai.operation.name = execute_tool
├── chat
│   └── stream_response_from_provider
└── ...
```

- `reply` is the root span. It covers the whole turn, from your message to the final answer.
- `chat` is one call to the model. goose makes one for each step, so a turn with tool calls has several.
- `stream_response_from_provider` is the streamed response inside a `chat` span. It carries the token counts for that call.
- `execute_tool` is one tool call. It is a child of `reply`, next to the `chat` span that asked for it.

The span names are short. The `gen_ai.operation.name` attribute holds the operation from the [OpenTelemetry GenAI semantic conventions](https://opentelemetry.io/docs/specs/semconv/gen-ai/). Some backends build a display name from it, such as `invoke_agent goose` or `chat <model>`, so the name you see may differ from the raw span name.

## Attributes

These are always exported, whether content capture is on or off.

| Span | Attribute | Example |
|---|---|---|
| all | `session.id`, `gen_ai.conversation.id` | `20261217_8` |
| `reply` | `gen_ai.operation.name` | `invoke_agent` |
| `reply` | `gen_ai.agent.name` | `goose`, or the recipe title |
| `chat`, `stream_response_from_provider` | `gen_ai.operation.name` | `chat` |
| `chat`, `stream_response_from_provider` | `gen_ai.provider.name` | `aws_bedrock` |
| `chat`, `stream_response_from_provider` | `gen_ai.request.model`, `gen_ai.response.model` | `us.anthropic.claude-haiku-4-5-20251001-v1:0` |
| `chat`, `stream_response_from_provider` | `gen_ai.request.max_tokens` | `64000` |
| `stream_response_from_provider` | `gen_ai.request.stream` | `true` |
| `chat`, `stream_response_from_provider` | `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens` | `6630`, `64` |
| `chat`, `stream_response_from_provider` | `gen_ai.response.finish_reasons` | `["tool_use"]` |
| `execute_tool` | `gen_ai.operation.name` | `execute_tool` |
| `execute_tool` | `gen_ai.tool.name` | `shell` |
| `execute_tool` | `gen_ai.tool.call.id` | `tooluse_dSt7M8ts9omoh0zNOc3Gr8` |
| `execute_tool` | `error.type` | `tool_error`, `tool_execution_error` (only on failure) |

Some attributes appear only when the provider returns them, for example `gen_ai.usage.cache_read.input_tokens`, `gen_ai.response.id` and `gen_ai.request.temperature`.

Tools from extensions have the extension name in front, for example `python__search_notes`.

The resource on every span and log record includes `service.name`, `service.version`, `host.name` and `user.name`.

## Message content

Prompts, replies and tool data are not exported by default. To include them, set:

```bash
export OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT=true
```

With capture on, these attributes are added:

| Span | Attribute | Holds |
|---|---|---|
| `reply`, `chat` | `gen_ai.input.messages` | The messages sent to the model |
| `reply`, `chat` | `gen_ai.output.messages` | The model's reply, including tool calls |
| `execute_tool` | `gen_ai.tool.call.arguments` | The tool's input |
| `execute_tool` | `gen_ai.tool.call.result` | The tool's output |
| `reply` | `user_message`, `trace_input` | Your prompt (legacy field) |
| `reply` | `trace_output` | The final reply (legacy field) |

:::warning Legacy fields
Exported traces can include user prompts (`user_message` and `trace_input`), assistant replies (`trace_output`), and tool arguments (`input`) in legacy fields even when `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT` is unset or set to `false`. Use a trusted backend whenever you export traces.

In goose 1.64.0, these legacy fields were not exported when content capture was off. Older versions may still export them, so check your own traces before you rely on this.
:::

Prompts can hold secrets, file contents and personal data. Send traces with content only to a backend you trust.

## See also

- [Observability Configuration](/docs/guides/environment-variables#observability)
- [Logging System](/docs/guides/logs)
- [OpenTelemetry GenAI semantic conventions](https://opentelemetry.io/docs/specs/semconv/gen-ai/)
