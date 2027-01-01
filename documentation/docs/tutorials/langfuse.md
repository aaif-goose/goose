---
description: Integrate goose with Langfuse to observe performance
---

# Observability with Langfuse

This tutorial covers how to integrate goose with Langfuse to monitor your goose requests and understand how the agent is performing.

## What is Langfuse

[Langfuse](https://langfuse.com/) is an [open-source](https://github.com/langfuse/langfuse) LLM engineering platform that enables teams to collaboratively monitor, evaluate, and debug their LLM applications.


## Set up Langfuse

[Sign up for Langfuse Cloud](https://cloud.langfuse.com) or self-host Langfuse [Docker Compose](https://langfuse.com/self-hosting/local) to get your Langfuse API keys.

## Configure goose to Connect to Langfuse

goose exports traces to Langfuse over OTLP/HTTP. Set the endpoint and the auth header:

```bash
AUTH=$(echo -n "pk-lf-...:sk-lf-..." | base64 | tr -d '\n')
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Basic%20${AUTH},x-langfuse-ingestion-version=4"
export OTEL_EXPORTER_OTLP_ENDPOINT=https://cloud.langfuse.com/api/public/otel # EU data region 🇪🇺

# https://us.cloud.langfuse.com/api/public/otel if you're using the US region 🇺🇸
# https://jp.cloud.langfuse.com/api/public/otel if you're using the Japan region 🇯🇵
# http://localhost:3000/api/public/otel if you're self-hosting (v3.22.0 or later)
```

Export only traces (disable metrics and logs export):

```bash
export OTEL_TRACES_EXPORTER=otlp
export OTEL_METRICS_EXPORTER=none
export OTEL_LOGS_EXPORTER=none
```

If you previously set `LANGFUSE_*` variables for goose, unset them.

By default, traces exclude model messages and tool arguments and results. To include that content, explicitly enable content capture:

```bash
export OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT=true
```

Only enable content capture when your telemetry storage is appropriate for potentially sensitive content.

## Run goose with Langfuse Integration

Now, you can run goose and monitor your AI requests and actions through Langfuse.

With goose running and the environment variables set, Langfuse will start capturing traces of your goose activities.

:::tip
To use goose Desktop, start it from the same terminal so that it can read the environment variables.
:::

_[Example trace (public) in Langfuse](https://cloud.langfuse.com/project/cloramnkj0002jz088vzn1ja4/traces/cea4ed38-0c44-4b0a-8c20-4b0b6b9e8d73?timestamp=2025-01-31T15%3A52%3A30.362Z&observation=7c8e5807-3c29-4c28-9c6f-7d7427be401f)_

![goose trace in Langfuse](https://langfuse.com//images/docs/goose-integration/goose-example-trace.png)
