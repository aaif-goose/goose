---
title: Terminology
sidebar_position: 2
description: What oi-kit, GDK, the Goose agent, Goose interfaces, SDK, API, and "headless" mean in goose documentation.
---

# Terminology

goose is assembled from reusable oi-kit components, runs as a Goose agent, and is
reached through one of several interfaces. The same words are often used for
different layers, so this page fixes what each one means in goose documentation.

## oi-kit components (GDK)

**oi-kit** is the set of reusable agent-runtime crates published from this
repository: `oi-kit-agent`, `oi-kit-providers`, `oi-kit-provider-types`,
`oi-kit-context-management`, `oi-kit-local-inference`, `oi-kit-download-manager`,
and the language bindings in `oi-kit-bindings`. **GDK** is the shorthand used for
these crates in changelogs and issue discussions.

An oi-kit component is a capability an application composes, not an application
itself: the state machine and its operations, model providers, context
management and compaction, MCP and ACP types, authentication, and the tool
interfaces.

The **agent loop** is the central oi-kit component: the execution machinery in
`oi-kit-agent` (`oi_kit_agent::machine`) that runs a state machine of
operations, performs inference through a provider, and applies the resulting
effects to a session. It is generic over the application's session and effect
types, so it belongs to oi-kit, not to goose.

### GDK, SDK, and API

- **GDK / oi-kit**: the umbrella name for the reusable components.
- **SDK**: a concrete distribution of those components for a language or
  platform, such as the published Rust crates or the Python and Kotlin bindings
  generated from `oi-kit-bindings`.
- **API**: one specific interface exposed by a component or application, such
  as the ACP API or the Rust API of the `goose` crate.

## Goose agent

The **Goose agent** is the assembled agent that the `goose` crate runs: the
oi-kit agent loop combined with goose's own operations and integrations -
extensions and MCP servers, providers, hooks, permissions, context management,
and session persistence. `goose session`, `goose run`, and the ACP server
(`goose acp`, `goose serve`) all start this assembly in-process.

"The agent" in goose documentation means this assembly. An application that
embeds it is not itself the Goose agent, and an application that assembles a
different agent from oi-kit components is not running the Goose agent.

## Goose interfaces

**Goose interfaces** are the ways a person or program reaches a Goose agent:

| Interface | What it is |
| --- | --- |
| **Goose desktop app** (`ui/desktop`) | The Electron interface. It starts the goose backend (`goose serve --platform desktop`) and talks to it over ACP. |
| **Goose CLI** (`goose-cli`) | The `goose` command: `goose session` for interactive sessions, `goose run` for non-interactive execution, `goose acp` and `goose serve` for ACP servers, `goose term` for a terminal-integrated session, and `goose configure`, `goose mcp`, and the other subcommands for setup and bundled servers. |
| **ACP API** | The [Agent Client Protocol](https://agentclientprotocol.com/) surface, with goose's shared wire types in `goose-acp-types`. Editors such as Zed and JetBrains, the desktop app, and other ACP clients use it. |
| **Rust API** | The public modules of the `goose` crate, for embedding the agent in another Rust program. |

## "Headless" and other overloaded terms

Avoid "headless Goose" on its own; name the thing that is meant:

- **Non-interactive CLI execution**: `goose run`, which executes a prompt or
  instruction file and exits.
- **Goose ACP server**: `goose acp` (stdio) or `goose serve` (HTTP and
  WebSocket), which keeps an agent available to clients.
- **In-process Goose agent**: an application embedding the agent through the
  Rust API.

"Interface" means the user-facing front ends above; "API" means a programmatic
contract. An application can use one without the other.
