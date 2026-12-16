---
title: "Don't Break the Cache to Compact"
description: "Most coding agents throw away their prompt cache right when the context window is fullest. Keeping tools and thinking turned on during compaction makes it nearly 5x cheaper and cuts prefill wait time."
image: /img/blog/compaction-prefix-cache.png
authors:
  - filip
tags: [oi-kit]
---

import {
  PrefixWireDiagram,
  StatStrip,
  HarnessTable,
  OiKitCallout,
} from './CompactionVisuals';

Compaction runs when a session is at its largest.
The standard way to build it is a separate summarizer call: a fresh system prompt, no tools, and the conversation flattened into one user message.
Because prompt caches match strictly from token zero - tools, system prompt, then messages in order - changing any of them misses the cache and forces a full-price cold prefill on the biggest turn of the session.

The fix is to change nothing.
Keep the tools, system prompt, thinking config, and exact message history, and append one user message asking for a summary.
You send *more* tokens, and when the prefix is warm you reuse 95-99% of it from cache and pay a fifth as much.

<PrefixWireDiagram />

<!-- truncate -->

## Real sessions: 4.6x cheaper, faster to start

We switched goose to same-prefix compaction in [#13575](https://github.com/aaif-goose/goose/issues/13575).
Across 23 real compaction calls from my own sessions on `gemini-4-neon` (8 before, 15 after), sending 52k *more* input tokens cut median cost from $0.60 to $0.13 and dropped median time to first token by 28%.

<StatStrip />

## What do other harnesses do

We checked ten other open-source coding agents alongside goose; eight of the ten break the prompt cache by default.

<HarnessTable />

<OiKitCallout />
