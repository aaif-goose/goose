---
sidebar_position: 9
title: ACP Providers
sidebar_label: ACP Providers
description: Use ACP agents like Claude Code and Codex as goose providers with extension support
---

# ACP Providers

goose supports [Agent Client Protocol (ACP)](https://agentclientprotocol.com/) agents as providers. ACP is a standard protocol for communicating with coding agents, and there's a growing [registry](https://github.com/agentclientprotocol/registry) of agents that implement it.

ACP providers pass goose [extensions](/docs/getting-started/using-extensions) through to the agent as MCP servers, so the agent can call your extensions directly.

:::tip Use Your Existing Subscriptions
ACP providers let you use goose with your existing Claude Code or ChatGPT Plus/Pro subscriptions — no per-token API costs. They are the recommended replacement for the deprecated [CLI providers](/docs/guides/cli-providers).
:::

:::warning Limitations
- **Session history**: Resuming a remote session requires an agent that supports `session/load`, such as Cursor Agent. Session forking is not supported.
- **ACP session ID differs from goose session ID**: Telemetry fields may not correlate across the two.
- **MCP Apps don't render with Claude ACP**: Claude Code is the MCP client for your extensions and doesn't advertise MCP Apps support, so tools that ship an MCP App return text or an error instead of the app. This is verified for `claude-acp` only.
:::

## Available ACP Providers

### Amp ACP

Wraps [amp-acp](https://www.npmjs.com/package/amp-acp), an ACP adapter for [Amp](https://ampcode.com). Uses your existing Amp subscription.

**Requirements:**
- Node.js and npm
- Amp CLI installed (`curl -fsSL https://ampcode.com/install.sh | bash`)
- ACP adapter installed (`npm install -g amp-acp`)
- Authenticated with your Amp account (`amp` CLI working)

### Claude ACP

Wraps [claude-agent-acp](https://github.com/agentclientprotocol/claude-agent-acp), an ACP adapter for Anthropic's Claude Code. Uses the same Claude subscription as the deprecated `claude-code` CLI provider.

**Requirements:**
- Node.js and npm
- Active Claude Code subscription
- Authenticated with your Anthropic account (`claude` CLI working)

### Codex ACP

Use goose with ChatGPT Plus/Pro or OpenAI API credits via the [codex-acp](https://github.com/agentclientprotocol/codex-acp) adapter.

**Requirements:**
- Node.js and npm
- Active ChatGPT Plus/Pro subscription or OpenAI API credits
- Authenticated with your OpenAI account (`codex` CLI working)

### Cursor Agent

goose runs `cursor-agent acp` directly. You need a recent [Cursor CLI](https://cursor.com/cli) and a Cursor account. You don't need a separate adapter.

### Pi ACP

Wraps `pi-acp`, an ACP adapter for Pi. Uses your existing Pi installation.

**Requirements:**
- Pi CLI installed
- ACP adapter installed (`pi-acp` binary available)
- Authenticated with your Pi account (`pi` CLI working)

## Setup Instructions

### Amp ACP

1. **Install the Amp CLI**

   ```bash
   curl -fsSL https://ampcode.com/install.sh | bash
   ```

2. **Install the ACP adapter**

   ```bash
   npm install -g amp-acp
   ```

3. **Authenticate with Amp**

   Run `amp` and follow the authentication prompts.

4. **Configure goose**

   Set the provider environment variable:
   ```bash
   export GOOSE_PROVIDER=amp-acp
   ```

   Or configure through the goose CLI using `goose configure`.

### Claude ACP

1. **Install the ACP adapter**

   ```bash
   npm install -g @agentclientprotocol/claude-agent-acp
   ```

2. **Authenticate with Claude**

   Ensure your Claude CLI is authenticated and working

3. **Configure goose**

   Set the provider environment variable:
   ```bash
   export GOOSE_PROVIDER=claude-acp
   ```

   Or configure through the goose CLI using `goose configure`:

   ```bash
   ┌   goose-configure
   │
   ◇  What would you like to configure?
   │  Configure Providers
   │
   ◇  Which model provider should we use?
   │  Claude Code
   │
   ◇  Model fetch complete
   │
   ◇  Enter a model from that provider:
   │  default
   ```

### Codex ACP

1. **Check the installed package**

   ```bash
   codex-acp --version
   ```

   The output should start with `@agentclientprotocol/codex-acp`. If it does, continue to authentication.

2. **Install or replace only if needed**

   If `--version` is rejected, remove `@agentclientprotocol/codex-acp`:

   ```bash
   npm uninstall -g @agentclientprotocol/codex-acp
   ```

   If `codex-acp` is missing or was removed, install `@agentclientprotocol/codex-acp`:

   ```bash
   npm install -g @agentclientprotocol/codex-acp
   ```

3. **Authenticate with OpenAI**

   Run `codex` and follow the authentication prompts. A compatible existing Codex login can be reused.

4. **Configure goose**

   Set the provider and use `current` to let Codex choose its default model:
   ```bash
   export GOOSE_PROVIDER=codex-acp
   export GOOSE_MODEL=current
   ```

   Or configure through the goose CLI using `goose configure`:

   ```bash
   ┌   goose-configure
   │
   ◇  What would you like to configure?
   │  Configure Providers
   │
   ◇  Which model provider should we use?
   │  Codex CLI
   │
   ◇  Model fetch complete
   │
   ◇  Enter a model from that provider:
   │  current
   ```

Replacing the npm package does not change `~/.codex` or require recreating your goose configuration. goose does not replace the package automatically.

### Cursor Agent

Install the [Cursor CLI](https://cursor.com/cli) and run `cursor-agent login`. Choose a project you trust. When you start or resume a session, goose passes `--trust` for the session's working directory in all modes. Your goose approval mode still controls how goose answers Cursor's tool permission requests.

```bash
export GOOSE_PROVIDER=cursor-agent
export GOOSE_MODEL=current
goose session
```

If you used the previous CLI provider, keep the same provider ID and command. If Cursor rejects a saved model name, select a model from the list in `goose configure` or set `GOOSE_MODEL=current` to use Cursor's selection.

### Pi ACP

1. **Install the Pi CLI and ACP adapter**

   Install the `pi` CLI and the `pi-acp` ACP adapter following the project's installation instructions.

2. **Authenticate with Pi**

   Run `pi` and follow the authentication prompts.

3. **Configure goose**

   Set the provider environment variable:
   ```bash
   export GOOSE_PROVIDER=pi-acp
   ```

   Or configure through the goose CLI using `goose configure`.

### Any ACP Agent (config-defined)

Any CLI that speaks ACP over stdio can be added in `config.yaml` without a dedicated provider. Each entry under `acp_agents` becomes a provider named by its key. The agent runs its own loop; goose forwards your extensions as MCP servers and sends its context (`AGENTS.md`/`.goosehints` hints, skills with their `SKILL.md` paths, recipe instructions) at the start of the first prompt.

```yaml
acp_agents:
  agy:
    display_name: Antigravity CLI
    command: agy
    args: [acp, --stdio, --process-per-session]
  vibe:
    command: vibe-acp
    model_option: null        # agent has no "model" config option
    modes:
      auto: [auto-approve]    # agent mode ids, tried in order
```

| Key | Default | Meaning |
|-----|---------|---------|
| `command` | required | Binary name (searched on `PATH` and the npm global bin) or absolute path |
| `args`, `env_remove` | empty | Process arguments; environment variables to remove |
| `display_name`, `description`, `docs_url`, `setup_steps` | derived | Shown in provider pickers |
| `model_option` | `model` | Session config option that selects the model; the model picker and `GOOSE_MODEL` set it, and the agent's own model list is offered |
| `modes` | common ids | Agent mode ids for `auto`, `smart_approve` and `approve` |
| `goose_mcp` | `false` | Serve goose's session tools to the agent (see below) |

By default the agent gets the external extensions (stdio, streamable HTTP) that are enabled when its session starts. goose's in-process tools (extension manager, todo, summon) stay out of reach, and extensions enabled later are not seen until a new session.

With `goose_mcp: true`, goose instead runs one loopback MCP server, `goose`, for each session (127.0.0.1, random port, bearer token). It exposes the session's full goose tool set, built-in and external extensions included. When a tool call changes that set (for example `manage_extensions` enabling an extension), goose sends `tools/list_changed` so the agent picks up the new tools. When extensions are toggled outside the agent (desktop switch, `/extension`), goose re-attaches the agent's session (`session/close` + `session/resume`) before the next prompt, so the agent reconnects with the new tools and keeps its conversation. The agent must support HTTP MCP servers and session resume.

The default modes cover claude-agent-acp, codex-acp and agy. If an agent offers none of them, the error lists the modes it does offer; put those under `modes`. A key that matches a built-in provider is ignored.

```bash
GOOSE_PROVIDER=agy goose session
```

## Usage Examples

### Basic Usage

```bash
goose session
```

### Using with Extensions

Extensions configured via `--with-extension` or `--with-streamable-http-extension` are passed through to the ACP agent:

```bash
GOOSE_PROVIDER=claude-acp goose run \
  --with-extension 'npx -y @modelcontextprotocol/server-everything' \
  -t 'Use the echo tool to say hello'
```

```bash
GOOSE_PROVIDER=codex-acp goose run \
  --with-streamable-http-extension 'https://mcp.kiwi.com' \
  -t 'Search for flights from BKI to SYD tomorrow'
```

## Configuration Options

### Amp ACP Configuration

| Environment Variable | Description       | Default   |
|----------------------|-------------------|-----------|
| `GOOSE_PROVIDER`     | Set to `amp-acp`  | None      |
| `GOOSE_MODEL`        | Model to use      | `current` |
| `GOOSE_MODE`         | Permission mode   | `auto`    |

### Claude ACP Configuration

| Environment Variable | Description         | Default   |
|----------------------|---------------------|-----------|
| `GOOSE_PROVIDER`     | Set to `claude-acp` | None      |
| `GOOSE_MODEL`        | Model to use        | `default` |
| `GOOSE_MODE`         | Permission mode     | `auto`    |

**Known Models:**
- `default` (opus)
- `sonnet`
- `haiku`

**Permission Modes (`GOOSE_MODE`):**

| Mode            | Session Mode        | Behavior                                              |
|-----------------|---------------------|-------------------------------------------------------|
| `auto`          | `bypassPermissions` | Skips all permission checks                           |
| `smart-approve` | `acceptEdits`       | Auto-accepts file edits, prompts for risky operations |
| `approve`       | `default`           | Prompts for all permission-required operations        |

See [claude-agent-acp](https://github.com/agentclientprotocol/claude-agent-acp) for session mode details.

### Codex ACP Configuration

| Environment Variable | Description        | Default   |
|----------------------|--------------------|-----------|
| `GOOSE_PROVIDER`     | Set to `codex-acp` | None      |
| `GOOSE_MODEL`        | Model to use       | `current` |
| `GOOSE_MODE`         | Permission mode    | `auto`    |

Codex ACP reports its available models dynamically. Keep `current` to use Codex's default, or select a discovered model explicitly.

**Permission Modes (`GOOSE_MODE`):**

| goose mode      | Codex ACP mode      |
|-----------------|---------------------|
| `auto`          | `agent-full-access` |
| `smart-approve` | `agent`             |
| `approve`       | `read-only`         |

See [codex-acp](https://github.com/agentclientprotocol/codex-acp) for session mode details.

### Cursor Agent Configuration

| Environment Variable | Description | Default |
|----------------------|-------------|---------|
| `GOOSE_PROVIDER` | Set to `cursor-agent` | None |
| `GOOSE_MODEL` | Cursor's current selection or a model ID reported over ACP | `current` |
| `CURSOR_AGENT_COMMAND` | Path to the Cursor executable, without the `acp` argument | `cursor-agent` |

### Pi ACP Configuration

| Environment Variable | Description      | Default   |
|----------------------|------------------|-----------|
| `GOOSE_PROVIDER`     | Set to `pi-acp`  | None      |
| `GOOSE_MODEL`        | Model to use     | `current` |
| `GOOSE_MODE`         | Permission mode  | `auto`    |

## Error Handling

ACP providers depend on external binaries, so ensure:

- The ACP agent binary is installed and in your PATH (`amp-acp`, `claude-agent-acp`, `codex-acp`, `cursor-agent`, `pi-acp`, or `copilot`)
- The underlying CLI tool is authenticated and working
- Subscription limits are not exceeded
- Node.js and npm are installed (for npm-distributed adapters)

If goose can't find the binary, session startup will fail with an error. Run `which <binary>` to verify installation.
