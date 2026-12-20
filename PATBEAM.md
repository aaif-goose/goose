# PatBeam

**PatBeam** is an open-source (Apache-2.0), **zero-login** autonomous Patent AI Agent forked from [aaif-goose/goose](https://github.com/aaif-goose/goose), built as a standalone companion product alongside **PatLeap** (`flowleap-firm`).

See [ADR 0001 — PatBeam v1 Architecture](docs/adr/0001-patbeam-v1-architecture.md) for the full design and execution slices.

## Why Goose?

- **Zero login, provider-agnostic**: no FlowLeap account or backend required — bring any LLM provider Goose supports (Anthropic, OpenAI, Google, OpenRouter, Ollama / local models).
- **CLI + Desktop + ACP server**: ships a Rust CLI (`patbeam` / `goose`), an Electron desktop app (`PatBeam`), and an ACP server (`patbeam serve`) from one core runtime (`crates/goose`).
- **MCP-native & MCP Apps**: connects directly from your machine to patent offices via standard Model Context Protocol (`stdio` / `streamable_http`) and renders rich patent UIs inline.
- **User-owned skills**: built-in skills (`builtin://skills/*`) load lazily and are always overridden by a user's own `SKILL.md` in `~/.agents/skills/` or `<project>/.agents/skills/`.

## Modular, Lean Patent Prompt (~88% Smaller Than `flowleap-agent-v2`)

Rather than bloating `system.md` (which causes merge conflicts with upstream Goose) or duplicating API guides like `flowleap-agent-v2`'s ~10,168-word `patentAIPrompt.tsx`, PatBeam uses Goose's native modular `Operation` architecture:

- **`crates/goose/src/prompts/system.md`** (~100 words): PatBeam identity, `<turn-context>`, and extension catalog — stays near-identical to upstream Goose.
- **`crates/goose/src/prompts/patent_doctrine.md`** (~1,150 words): registered, user-editable patent doctrine (zero-fabrication grounding, publication kind-code preservation, smart non-stalling jurisdiction gate, bounded escalation ladder, missing-key honesty, claim/examination rigor, untrusted-data boundary, confidentiality, `notes.md` memory).
- **`crates/goose/src/agents/state_machine/ops_patent.rs`** (`PatentOperation`):
  - Contributes `patent_doctrine.md` via `Operation::prompt_parts()` (cache-stable across turns, visible as its own row in Context X-Ray).
  - Contributes live direct-to-office key **presence booleans only** (`EPO OPS`, `USPTO ODP`, `Mistral OCR`, `DPMA` — never secret values) via `Operation::moim_parts()` into per-turn `<turn-context>`, so adding a key mid-session takes effect immediately without busting LLM prompt caching.
- **`crates/goose/src/prompts/subagent_system.md`** (~186 words): focused subagent instructions with patent evidence discipline.

## Zero-Login Patent Data

- **Default (Slice 2 — in progress)**: local `patbeam-mcp` (`packages/patbeam-mcp/`, `stdio`, enabled by default) running directly on the user's machine over MIT `@flowleap/connectors` — keyless OpenAlex/arXiv/law on minute 1, plus direct-to-office EPO OPS & USPTO ODP with the user's own free office keys stored in the OS keyring.
- **Optional opt-in MCP servers**: users who want PATSTAT analytics or firm docketing can manually add a FlowLeap Data or PatLeap Firm MCP URL in Settings → Extensions; nothing FlowLeap-hosted is shipped or enabled by default.

## Patent Method Skills

- **Compiled built-in**: `patent-search-method` (`crates/goose/src/skills/builtins/patent_search_method.md`) is embedded in the binary and available in every directory.
- **Full 15-method catalog**: vendored from [flowleap-ai/flowleap-methods](https://github.com/flowleap-ai/flowleap-methods) (MIT) into `.agents/skills/` for in-repo discovery, or installable globally into `~/.agents/skills/`.
- **User copy wins**: placing any edited `SKILL.md` under `~/.agents/skills/<name>/SKILL.md` overrides the built-in copy.

## Staying Cleanly Synced with Upstream Goose

Fork changes stay isolated to a minimal surface:

- `crates/goose/src/prompts/{system.md,patent_doctrine.md,subagent_system.md}` (+ prompt snapshots & registry)
- `crates/goose/src/agents/state_machine/ops_patent.rs` (+ 1-line registration in `mod.rs`, `state_machine_builder.rs`, `context_report.rs`)
- `crates/goose/src/agents/platform_extensions/apps.rs` & `apps_store.rs` (two-folder `AppStore` scoping matter-created views to `<matter>/.patbeam/views/` vs global kept library; zero tool-name or schema changes)
- `crates/goose/src/skills/builtins/patent_search_method.md`
- `crates/goose-cli/Cargo.toml` + `crates/goose-cli/src/bin/patbeam.rs`
- `ui/desktop/` packaging metadata & primary UI strings
- `ui/desktop/src/App.tsx` (routes `/` and `/pair` to PatBeam's `WorkbenchShell`; `/extensions`, `/skills`, `/recipes` and `/settings` show Goose's real views inside the same workbench frame, beside its rail, while the workbench stays mounted behind them)
- `ui/desktop/src/components/ChatInput.tsx` (optional `hideDirectoryAndBranch` prop, default `false`; optional `appendAttachment` / `onAppendAttachmentConsumed` props for annotation quote & figure-crop injection)
- `ui/desktop/src/components/McpApps/McpAppRenderer.tsx` (`handleOpenLink` classifies links via `classifyAppLink`, dispatching bubbling `PATBEAM_VIEW_OPEN_LINK_EVENT` for `patbeam://open?...` and blocking unsafe schemes while preserving `openExternal` for `http(s)://`)
- `ui/desktop/src/components/GooseMessage.tsx`, `ui/desktop/src/components/MessageList.tsx`, & `ui/desktop/src/components/ToolCallWithResponse.tsx` (optional `onOpenSourceChip` prop for clickable `patbeam://open?...` source chips and optional `onOpenView` prop for "Open in tab" on inline MCP App / Goose App cards)
- `ui/desktop/src/main.ts` & `ui/desktop/src/preload.ts` (additive PatBeam matter/job/history IPC registration, main-window `webviewTag: true`, and `registerWebviewSecurityGuards()` in `appMain()`)
- `ui/desktop/index.html` & `ui/desktop/src/utils/csp.ts` (`patbeam-file:` in `connect-src`/`img-src` and `'wasm-unsafe-eval'` in `script-src` for pdf.js JBIG2 WASM decoding)
- `ui/desktop/src/workbench/`, `ui/desktop/src/matter/`, `ui/desktop/src/history/`, `packages/patbeam-craft/`, `packages/patbeam-mcp/` (PatBeam-owned modules)
- `.agents/skills/`, `docs/adr/`, `PATBEAM.md`

```bash
git fetch upstream
git rebase upstream/main   # or merge upstream/main
```

## License

Apache License 2.0 (inherited from `aaif-goose/goose`). Bundled patent method skills in `.agents/skills/` are MIT-licensed from `flowleap-ai/flowleap-methods`.
