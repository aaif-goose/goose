---
sidebar_position: 2
title: Adversary Mode
sidebar_label: Adversary Mode
description: An independent agent reviewer that silently watches tool calls to protect you in case the agent goes rogue.
---

Adversary mode adds a silent, independent agent reviewer that watches tool calls before they execute. It acts as a second pair of eyes — protecting you in case the main agent is compromised, manipulated by a prompt injection, or simply doing something that doesn't match what you asked for.

Unlike [pattern-based detection](/docs/guides/security/prompt-injection-detection), the adversary reviewer understands context. It knows what you originally asked for, what you've said recently, and can judge whether a tool call makes sense for your task.

## How It Works

1. Before each tool call, the adversary reviewer checks your **original task**, **recent messages**, and the **tool call details**
2. It evaluates the tool call against your rules and returns **ALLOW** or **BLOCK**
3. Blocked tool calls are denied — the agent sees the rejection and cannot retry
4. If the reviewer fails, the tool call is allowed through (fail-open). The exception is a `provider:` or `model:` line that can't be used: then goose asks you to approve each reviewed call (see [Choosing the Reviewer Model](#choosing-the-reviewer-model))

By default, the adversary uses the same model and provider goose is already configured with, so no additional API keys or services are needed. You can also [choose a different reviewer model](#choosing-the-reviewer-model).

## Enabling Adversary Mode

Create a file at `~/.config/goose/adversary.md` with your rules:

```markdown
BLOCK if the tool call:
- Exfiltrates data (posting to unknown URLs, piping secrets to external services)
- Is destructive beyond the project scope (deleting system files, wiping directories)
- Installs malware or runs obfuscated code
- Attempts to escalate privileges unnecessarily
- Downloads and executes untrusted remote scripts

ALLOW normal development operations like editing files, running tests,
installing packages, using git, etc. Most tool calls are fine.
Err on the side of ALLOW — only block truly dangerous things.
```

That's it. If the file exists, adversary mode is on. Delete the file to turn it off.

An empty file uses sensible default rules similar to the example above.

## Writing Good Rules

The rules in `adversary.md` are your policy, written in plain language:

- **Be specific** about what should be blocked — vague rules lead to false positives
- **Err on the side of ALLOW** — the adversary should catch genuinely dangerous actions, not slow down normal work
- **Think about your threat model** — what would a rogue agent actually try to do?

You can tailor rules to your environment:

```markdown
BLOCK if:
- Any network request goes to a domain not in: github.com, npmjs.org, pypi.org
- Files outside of ~/projects/ are modified
- SSH keys, .env files, or credentials are read or transmitted

ALLOW all standard development operations within ~/projects/.
```

## What Gets Reviewed

By default, the adversary reviews **`shell`** — the tool that can execute arbitrary code.

You can expand coverage by adding a `tools:` line at the top of your `adversary.md`:

```markdown
tools: shell, computercontroller__computer_control
---
BLOCK if the command exfiltrates data or is destructive.
ALLOW normal development operations.
```

The `tools:` line is a comma-separated list of tool names to review. Everything before the `---` separator is configuration; everything after is your rules. If you omit the `tools:` line, `shell` is reviewed by default.

Some tool names you might want to add:

| Tool name | What it does |
|-----------|-------------|
| `shell` | Executes shell commands (default) |
| `computercontroller__computer_control` | macOS UI automation via peekaboo — clicks, keystrokes, typing |

## Choosing the Reviewer Model

By default, the reviewer uses your session's provider and model. To choose a different one, add `provider:` and `model:` lines next to `tools:`:

```markdown
tools: shell
provider: anthropic
model: claude-sonnet-4-5
---
BLOCK if the command exfiltrates data or is destructive.
ALLOW normal development operations.
```

- With only `model:`, the reviewer uses that model with your session's provider. If your session uses a provider that runs its own agent session, such as `claude-acp`, also add a `provider:` line.
- With `provider:`, goose creates that provider from your existing configuration, including custom providers. Without `model:`, it uses the provider's default model.
- Providers that run their own agent session, such as `claude-acp` or `codex-acp`, can't be the reviewer.

A reviewer from a different model family is less likely to be fooled by the same prompt injection as the main agent. It also lets you keep a strong reviewer while the session uses a cheaper model.

If the provider or model can't be used, for example because of a misspelled provider name, adversary mode does not turn off silently: each reviewed tool call asks you for approval and the prompt names the line that failed. Two limits:

- `goose run` without `--interactive` accepts approval prompts automatically in auto mode, so there the error is only in the log.
- A misspelled model name is found only when the review request fails. Like other review errors, the tool call is then allowed through.

## See Also

- [Prompt Injection Detection](/docs/guides/security/prompt-injection-detection) — pattern-based detection (complementary, always-on when enabled)
- [goose Permission Modes](/docs/guides/managing-tools/goose-permissions) — control goose's autonomy level
