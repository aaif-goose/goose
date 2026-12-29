---
title: What goose Sends to OpenTelemetry
sidebar_label: OpenTelemetry Data
sidebar_position: 67
---

When you [turn on OpenTelemetry export](/docs/guides/environment-variables#observability), goose sends three kinds of data: traces, metrics, and logs. This page shows what each one contains, so you can find your way around it and build queries.

:::info Current behavior
This page was checked against goose 1.64.0. Span names, metric names, and attributes can change between releases, and they are not a stable API. For example, goose 1.49.0 named its root span `reply_stream` and its tool span `dispatch_tool_call`. Check names against your own data before you build alerts or dashboards on them.
:::

## Try it locally

You can print all three signals to your terminal instead of sending them to a backend:

```bash
export OTEL_TRACES_EXPORTER=console
export OTEL_METRICS_EXPORTER=console
export OTEL_LOGS_EXPORTER=console
export OTEL_SERVICE_NAME=goose

goose run --no-session -t "Read calc.py and say what it does."
```

To send them to a backend instead, set `OTEL_EXPORTER_OTLP_ENDPOINT` as shown in [Observability Configuration](/docs/guides/environment-variables#observability-configuration). If you ran the example above in the same shell, unset the console exporters first. Otherwise they take precedence over the endpoint and nothing reaches the backend:

```bash
unset OTEL_TRACES_EXPORTER OTEL_METRICS_EXPORTER OTEL_LOGS_EXPORTER
```

Every span, metric, and log record carries the same resource attributes, including `service.name`, `service.version`, `host.name`, and `user.name`.

## Traces

### Span tree

One `goose run` that calls three tools produces one trace like this:

```
reply                                   gen_ai.operation.name = invoke_agent
├── chat                                gen_ai.operation.name = chat
│   └── stream_response_from_provider   gen_ai.operation.name = chat
├── execute_tool                        gen_ai.operation.name = execute_tool
├── chat
│   └── stream_response_from_provider
├── execute_tool
├── ...
└── chat
    └── stream_response_from_provider
```

- `reply` is the root span. It covers the whole turn, from your message to the final answer.
- `chat` is one call to the model. goose makes one for each step, so a turn with tool calls has several.
- `stream_response_from_provider` is the streamed response inside a `chat` span. It carries the cache token counts and the session ID for that call.
- `execute_tool` is one tool call. It is a child of `reply`, next to the `chat` span that asked for it.

The span names are short. The `gen_ai.operation.name` attribute holds the operation name from the [OpenTelemetry GenAI semantic conventions](https://opentelemetry.io/docs/specs/semconv/gen-ai/). Some trace viewers build a display name from the GenAI attributes, such as `invoke_agent goose` or `chat <model>`, so the name you see may differ from the span name goose sends.

### Attributes

These attributes are exported whether content capture is on or off.

**`reply`**

| Attribute | Example |
|---|---|
| `gen_ai.operation.name` | `invoke_agent` |
| `gen_ai.agent.name` | `goose`, or the recipe title |
| `session.id` | `20261228_6` |
| `gen_ai.usage.input_tokens` | `27508` (whole turn) |
| `gen_ai.usage.output_tokens` | `287` (whole turn) |

**`chat` and `stream_response_from_provider`**

| Attribute | Example |
|---|---|
| `gen_ai.operation.name` | `chat` |
| `gen_ai.provider.name` | `aws_bedrock` |
| `gen_ai.request.model` | `us.anthropic.claude-haiku-4-5-20251001-v1:0` |
| `gen_ai.response.model` | `us.anthropic.claude-haiku-4-5-20251001-v1:0` |
| `gen_ai.request.max_tokens` | `64000` |
| `gen_ai.request.temperature` | `0.3`, only when a temperature is set (for example with `GOOSE_TEMPERATURE`) |
| `gen_ai.usage.input_tokens` | `6845` |
| `gen_ai.usage.output_tokens` | `45` |
| `gen_ai.response.finish_reasons` | `["tool_use"]`, `["end_turn"]` |

`stream_response_from_provider` also has these:

| Attribute | Example |
|---|---|
| `session.id`, `gen_ai.conversation.id` | `20261228_6` |
| `gen_ai.request.stream` | `true` |
| `gen_ai.usage.cache_read.input_tokens` | `6839`, when the provider reports cache use |
| `gen_ai.usage.cache_creation.input_tokens` | `0`, when the provider reports cache use |

The values of `gen_ai.response.finish_reasons` come from the provider, so they can differ between providers.

**`execute_tool`**

| Attribute | Example |
|---|---|
| `gen_ai.operation.name` | `execute_tool` |
| `gen_ai.tool.name` | `shell`, `notes__echo_note` |
| `gen_ai.tool.call.id` | `tooluse_7WLxROF8SUmfUtyrxKYuI1` |
| `session.id`, `gen_ai.conversation.id` | `20261228_6` |
| `error.type` | `tool_error`, only when the tool call fails |

Tools from extensions have the extension name in front, joined with two underscores. A tool called `echo_note` in an extension called `notes` shows up as `notes__echo_note`.

A failed tool call sets `error.type` but leaves the span status unset. To find failed tool calls, query on `error.type`.

### Trace context for MCP extensions

When goose calls a tool on an MCP extension, it adds a W3C `traceparent` to the request's `_meta` field. The parent in it is the `execute_tool` span for that call. If the MCP server reads `traceparent` and sends its own traces to the same backend, its spans show up under the `execute_tool` span in the same trace.

## Metrics

goose exports these counters:

| Metric | Attributes |
|---|---|
| `goose.cli_commands` | `command` |
| `goose.session_starts` | `session_type`, `interactive` |
| `goose.session_completions` | `session_type`, `exit_type`, `duration_ms`, `message_count`, `total_tokens` |
| `goose.session_duration_ms` | `session_type` |
| `goose.session_tokens` | `session_type` |
| `goose.tool_calls` | `tool_name` |
| `goose.tool_completions` | `tool_name`, `result` |

Each data point also has a `message` attribute with a short description, such as `Tool call started`.

With [prompt injection detection](/docs/guides/security/prompt-injection-detection) on (`SECURITY_PROMPT_ENABLED=true`), goose also exports counters such as `goose.prompt_injection_scanner_enabled`, `goose.prompt_injection_analysis_performed`, and `goose.prompt_injection_tool_call_passed`.

## Logs

goose exports `INFO` log records and above by default. Examples include `Using model: ...`, `Tool call started`, and `Session completed`.

Each metric above is also sent as a log record. These records carry the counter value in an attribute named after the metric, such as `monotonic_counter.goose.tool_calls`.

To export more detail, set `RUST_LOG=debug`. In one short run, this raised the number of exported log records from 13 to about 350.

## Message content

Prompts, replies, and tool data are not exported by default. To include them, set:

```bash
export OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT=true
```

With capture on, these attributes are added to spans. To see the full conversation, including history and tool calls, read the `stream_response_from_provider` spans, not `reply`.

| Span | Attribute | Holds |
|---|---|---|
| `stream_response_from_provider` | `gen_ai.input.messages` | All messages sent to the model in that call, including history and tool results |
| `stream_response_from_provider` | `gen_ai.output.messages` | The model's reply in that call, including tool calls |
| `reply` | `gen_ai.input.messages` | Only your message for this turn |
| `reply` | `gen_ai.output.messages` | Only the final reply text for this turn |
| `execute_tool` | `gen_ai.tool.call.arguments` | The tool's input |
| `execute_tool` | `gen_ai.tool.call.result` | The tool's output, when the call succeeds |
| `reply` | `user_message`, `trace_input` | Your prompt (legacy field) |
| `reply` | `trace_output` | The final reply (legacy field) |

Content capture changes span attributes only. In goose 1.64.0 with default settings, metrics and logs did not include prompts, replies, or tool data, even with capture on. With capture off and `RUST_LOG=debug`, logs did not include them either.

:::warning Prompt injection detection
With prompt injection detection on (`SECURITY_PROMPT_ENABLED=true`), goose sends the full tool call, including its arguments, in a `tool.call_json` attribute. This happens even when content capture is off. In goose 1.64.0, `tool.call_json` showed up in three places:

- an event on the `reply` span
- a log record
- the `goose.prompt_injection_tool_call_passed` metric

If you turn on prompt injection detection, treat your traces, metrics, and logs as if they hold tool data.
:::

:::warning Legacy fields
Exported traces can include user prompts (`user_message` and `trace_input`), assistant replies (`trace_output`), and tool arguments (`input`) in legacy fields even when `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT` is unset or set to `false`. Use a trusted backend whenever you export traces.

goose 1.49.0 exports these legacy fields even with capture off. goose 1.64.0 does not. The change came with [#11782](https://github.com/aaif-goose/goose/pull/11782), released in goose 1.50.0. If you run an older version, assume the legacy fields hold content.
:::

Prompts can hold secrets, file contents, and personal data. Send data with content capture on only to a backend you trust.

## See also

- [Observability Configuration](/docs/guides/environment-variables#observability)
- [Logging System](/docs/guides/logs)
- [OpenTelemetry GenAI semantic conventions](https://opentelemetry.io/docs/specs/semconv/gen-ai/)
