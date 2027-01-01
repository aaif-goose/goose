---
title: ClickHouse Loom Extension
description: Add ClickHouse Loom MCP Server as a goose Extension
---

import Tabs from '@theme/Tabs';
import TabItem from '@theme/TabItem';
import CLIExtensionInstructions from '@site/src/components/CLIExtensionInstructions';
import GooseDesktopInstaller from '@site/src/components/GooseDesktopInstaller';

This tutorial covers how to add the [ClickHouse Loom MCP Server](https://github.com/ClickHouse/loom) as a goose extension to give your coding sessions persistent, symbol-linked memory, a code index, document search, decision records, and run history on one self-hosted server. Lessons follow refactors and are flagged automatically when the referenced code changes.

:::tip Quick Install
<Tabs groupId="interface">
  <TabItem value="ui" label="goose Desktop" default>
  [Launch the installer](goose://extension?type=streamable_http&url=http%3A%2F%2Flocalhost%3A7777%2Fmcp&id=clickhouse-loom&name=ClickHouse%20Loom&description=Self-hosted%20context%20plane%20for%20coding%20agents%20with%20code-linked%20memory%2C%20code%20index%2C%20and%20document%20search.)
  </TabItem>
  <TabItem value="cli" label="goose CLI">
  Use `goose configure` to add a `Remote Extension (Streamable HTTP)` extension type with:

  **Endpoint URL**
  ```
  http://localhost:7777/mcp
  ```
  </TabItem>
</Tabs>
:::

## Prerequisites

Start a ClickHouse Loom server before connecting goose:

- **Solo, local (Docker)**: Run the [ClickHouse Loom quickstart](https://loom.clickhouse.com/docs/getting-started/quickstart) to boot a single-user local server at `http://localhost:7777/mcp` (no login or token required in single-user mode), or run locally without Docker via Loom Lite (embedded chDB and embedded Keeper).
- **Team server (Docker or Kubernetes)**: Deploy in multi-user mode using the [team deployment guide](https://loom.clickhouse.com/docs/operations/deployment) and pass an `Authorization: Bearer <token>` header.

## Configuration

<Tabs groupId="interface">
  <TabItem value="ui" label="goose Desktop" default>

    <GooseDesktopInstaller
      extensionId="clickhouse-loom"
      extensionName="ClickHouse Loom"
      description="Self-hosted context plane for coding agents with code-linked memory, code index, and document search."
      type="http"
      url="http://localhost:7777/mcp"
      envVars={[]}
    />

  </TabItem>
  <TabItem value="cli" label="goose CLI">

    <CLIExtensionInstructions
      name="ClickHouse Loom"
      description="Self-hosted context plane for coding agents with code-linked memory, code index, and document search."
      type="http"
      url="http://localhost:7777/mcp"
      timeout={300}
      envVars={[]}
    />

  </TabItem>
</Tabs>

## Example Usage

### Save a repository decision linked to code

#### goose Prompt

```
Remember in Loom that our billing retry worker in src/workers/retry.py must keep idempotency keys for 72 hours because of downstream webhook replays.
```

### Recall lessons before refactoring

#### goose Prompt

```
Search Loom memory and the code index for everything related to src/workers/retry.py before we refactor the retry loop.
```

Loom returns matching memories alongside current code locations, and flags any lesson whose linked symbol has moved or changed since it was recorded.

## Learn More

- [ClickHouse Loom on GitHub](https://github.com/ClickHouse/loom)
- [ClickHouse Loom Documentation](https://loom.clickhouse.com/docs)
- [MCP Client Integration Guide](https://loom.clickhouse.com/docs/features/integrations/mcp-clients)
