---
title: "Don't Break the Cache to Compact"
description: "Most coding agents throw away their prompt cache right when the context window is fullest. Keeping tools and thinking turned on during compaction makes it nearly 5x cheaper and cuts prefill wait time."
image: /img/blog/compaction-harness-cost.png
authors:
  - filip
tags: [oi-kit]
---

Compaction runs when a session is at its largest.
The standard way to build it is a separate summarizer call: a fresh system prompt, no tools, and the conversation flattened into one user message.

That misses the prompt cache at token zero.
Caches match strictly from the start of the request: tools, system prompt, then messages in order.
Change any of them and you pay full price for a cold prefill on the biggest turn of the session.

The fix is to change nothing.
Keep the tools, system prompt, thinking config, and exact message history, and append one user message asking for a summary.
You send *more* tokens, hit 97-99% cache, and pay a fifth as much.

![Diagram comparing Turn N (224k tokens, 98% cached), fresh-prompt compaction (misses at token 0, 178k tokens, 0% cached, $0.60), and same-prefix compaction (reuses tools, system, and history for a 97% cache hit, 230k tokens, $0.13).](/img/blog/compaction-prefix-wire.png)

<!-- truncate -->

## Real sessions: 4.6x cheaper, faster to start

We switched goose to same-prefix compaction in [#13575](https://github.com/aaif-goose/goose/issues/13575).
Across 23 real compaction calls from my own sessions on `gemini-4-neon`, sending 52k *more* input tokens cut median cost from $0.60 to $0.13 and dropped median time to first token by 28%.

| Mode | Input (median) | Cache hit | TTFT (median) | Cost (median) |
| --- | --- | --- | --- | --- |
| Fresh-prompt (n=8) | 178k | 0.0% | 5.53s | $0.60 ($0.54 - $0.70) |
| **Same-prefix (n=15)** | **230k** | **97.2%** | **3.98s** | **$0.13 ($0.11 - $0.22)** |

Skipping cold prefill helps latency most at the tail.
Across 2,800+ large-context requests in our gateway logs, hitting the cache cuts p90 time to first token by 2.3x-3.0x - eliminating the 13s-25s stalls that make an agent feel frozen.

![Horizontal bar chart comparing median and p90 time to first token for uncached versus cached large-context requests: compaction turns on gemini-4-neon drop from 5.53s to 3.98s median; Claude Opus 5.5 (n=771) drops from 5.08s median / 13.5s p90 to 2.85s / 4.6s; Gemini 4 Neon (n=2,087) drops from 6.39s median / 24.8s p90 to 4.46s / 10.6s.](/img/blog/compaction-ttft-latency.png)

## What do other harnesses do

We checked ten other open-source coding agents alongside goose, nine of the ten break the prompt cache on compaction.

| Pattern | Agents | Reuses cache? |
| --- | --- | --- |
| Flattened fresh prompt (swaps system, drops tools) | pi, Hermes Agent, Cline, Roo Code, OpenHands, FreeHand, Aider | No |
| Structured, broken prefix (swaps system or drops tools) | Gemini CLI, Codex CLI (local path) | No |
| **Same-prefix turn (keeps system, tools, history)** | **OpenCode, goose (oi-kit)** | **Yes** |

We also ran a controlled test comparing goose and pi on the same ~210k-token Rust coding session on `gemini-4-neon` (`medium` thinking, list pricing), triggering compaction right after a warm turn.

![Horizontal stacked bar chart of controlled compaction cost on gemini-4-neon for the same ~210k-token Rust coding session: goose $0.123 ($0.04 input, 98.8% hit, 100% of context) versus pi $0.516 ($0.49 input, 0% hit, 79% of context).](/img/blog/compaction-harness-cost.png)

`pi` pays 12x more on compaction input ($0.49 vs $0.04) and 4.2x more overall ($0.516 vs $0.123), even though it leaves the last 43k tokens uncompacted.
Because Gemini uses implicit caching without sticky routing, the chart shows warm-replica runs (goose averaged $0.123 across two runs at 98.6% and 99.0% hit).

## How it works in `oi-kit`

In `oi-kit`, `CompactionOperation` (`crates/oi-kit-agent/src/compaction/mod.rs`) sits ahead of tool execution in the unrolled agent loop.
When the context threshold hits, it appends a hidden summary message (`user_visible: false`) and lets the normal inference step send it - so changing tools, system prompts, or thinking settings can never cause compaction's prefix to drift.
On the next tick, `harvest()` intercepts the reply before tool execution sees it, swaps in the summary, catches any stray tool call, and falls back to a standalone call only on failure or `ContextLengthExceeded`.

:::tip Build with oi-kit
Same-prefix compaction is the kind of detail that's easy to miss when rolling an agent loop from scratch.
Build on [oi-kit](/docs/oi-kit/) - the same Rust runtime powering goose - and you get it out of the box alongside providers, tools, and the unrolled agent loop.

- [Get started with oi-kit](/docs/oi-kit/hello-world)
- [Browse `oi-kit-agent` on GitHub](https://github.com/aaif-goose/goose/tree/main/crates/oi-kit-agent)
:::
