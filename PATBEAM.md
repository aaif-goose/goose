# PatBeam

**PatBeam** is an open-source (Apache-2.0) autonomous Patent AI Agent forked from [aaif-goose/goose](https://github.com/aaif-goose/goose), built as a standalone companion product alongside **PatLeap** (FlowLeap's IP management system).

## Why Goose?

- **Provider-agnostic**: works with any LLM provider Goose supports (Anthropic, OpenAI, Google, OpenRouter, Ollama / local models).
- **CLI + Desktop + ACP server**: ships a Rust CLI (`patbeam` / `goose`), an Electron desktop app (`PatBeam`), and an ACP server (`patbeam serve`) from one core runtime (`crates/goose`).
- **MCP-native**: connects to any patent data source through standard Model Context Protocol (`streamable_http` or `stdio`) extensions.
- **User-owned skills**: built-in skills (`builtin://skills/*`) load lazily and are always overridden by a user's own `SKILL.md` in `~/.agents/skills/` or `<project>/.agents/skills/`.

## Leaner, Better System Prompt

Compared with `flowleap-agent-v2` (whose VS Code/Copilot-coupled `patentAIPrompt.tsx` grew to ~10,168 words across 948 lines of TSX with duplicated tool decision trees and pasted API guides), PatBeam distills the hard-won patent doctrine into **`crates/goose/src/prompts/system.md` (~1,290 words — ~87% smaller)** and **`crates/goose/src/prompts/subagent_system.md` (~186 words)**, following FlowLeap ADR 0018:

- **Tools carry their own schemas and hints** — the prompt acts as a concise table of contents (Documents vs. Aggregates vs. Known-Patent Lookups vs. NPL vs. Patent Law), not a duplicate API manual.
- **Smart jurisdiction gate** — clarifies genuine single-office ambiguity without stalling prior-art, novelty, FTO, invalidity, or landscape work.
- **Persistence & key-gate honesty** — bounded escalation ladder (reformulate → alternate route → web fetch-and-verify), separating outages/rate limits from clean zeroes and from missing-key/auth stops (never silently bypassing a key-gated office with web scraping).
- **Zero-fabrication evidence discipline** — only cite numbers/dates/quotes returned in tool results, preserve publication kind codes (`A1`/`A2` vs `B1`/`B2`), verbatim completeness on full-text requests, exact table counts, and untrusted-data boundaries.
- **Claim & examination rigor** — independent vs. dependent claim scope, genus vs. species, antecedent basis, novelty (35 USC 102 / Art. 54 EPC) vs. obviousness/inventive step (35 USC 103 / Art. 56 EPC).

## Connecting Patent Data (MCP Extensions)

PatBeam avoids vendor lock-in and supports multiple patent data configurations:

1. **FlowLeap Patent Data MCP** *(bundled in Desktop Settings → Extensions)*
   - Type: `streamable_http`
   - URI: `https://api.flowleap.co/mcp` (OAuth 2.1, 51 read-only tools across EPO OPS, USPTO ODP, PATSTAT, OpenAlex/NPL, OCR)
2. **FlowLeap CLI MCP** *(bundled in Desktop Settings → Extensions)*
   - Type: `stdio`
   - Command: `flowleap mcp` (uses your local `flowleap-cli` auth/config)
3. **PatLeap Firm MCP** *(when running alongside PatLeap / `flowleap-firm`)*
   - Add your firm installation's MCP endpoint as a `streamable_http` extension to work directly on firm matters, letters, and dockets.
4. **Local Open-Source BYOK Patent MCP** *(roadmap)*
   - A local `stdio` MCP server over `@flowleap/connectors` (or native Rust in `crates/goose-mcp`) using your own free EPO OPS, USPTO ODP, and OpenAlex API keys with zero backend dependency.

## Patent Method Skills

- **Compiled built-in**: `patent-search-method` (`crates/goose/src/skills/builtins/patent_search_method.md`) is embedded in the binary and available in every directory.
- **Full 15-method catalog**: vendored from [flowleap-ai/flowleap-methods](https://github.com/flowleap-ai/flowleap-methods) (MIT) into `.agents/skills/` for in-repo discovery, or installable globally into `~/.agents/skills/`.
- **User copy wins**: placing any edited `SKILL.md` under `~/.agents/skills/<name>/SKILL.md` overrides the built-in copy.

## Staying Cleanly Synced with Upstream Goose

Fork changes are intentionally kept to a small, documented surface so merges/rebases from `upstream` (`aaif-goose/goose`) stay painless:

- `crates/goose/src/prompts/system.md` and `subagent_system.md` (+ prompt snapshots)
- `crates/goose/src/skills/builtins/patent_search_method.md`
- `crates/goose-cli/Cargo.toml` (`patbeam` CLI binary entry)
- `ui/desktop/` packaging metadata (`package.json`, `forge.config.ts`, `index.html`, desktop/NSIS/updater files, `bundled-extensions.json`) and primary UI strings
- `.agents/skills/` (patent method skills)
- `PATBEAM.md`

```bash
git fetch upstream
git rebase upstream/main   # or merge upstream/main
```

## License

Apache License 2.0 (inherited from `aaif-goose/goose`). Bundled patent method skills in `.agents/skills/` are MIT-licensed from `flowleap-ai/flowleap-methods`.
