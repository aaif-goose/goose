# PatBeam

**PatBeam** is an open-source (Apache-2.0), **zero-login** autonomous Patent AI Agent forked from [aaif-goose/goose](https://github.com/aaif-goose/goose), built as a standalone companion product alongside **PatLeap** (`flowleap-firm`).

See [ADR 0001 — PatBeam v1 Architecture](docs/adr/0001-patbeam-v1-architecture.md) for the full design and execution slices.

## Why a Flamingo?

PatBeam's mark is a flamingo. It stands for **balance**, **standing out** and **vibrancy**: that's PatBeam.

## Why Goose?

- **Zero login, provider-agnostic**: no FlowLeap account or backend required — bring any LLM provider Goose supports (Anthropic, OpenAI, Google, OpenRouter, Ollama / local models).
- **CLI + Desktop + ACP server**: ships a Rust CLI (`patbeam` / `goose`), an Electron desktop app (`PatBeam`), and an ACP server (`patbeam serve`) from one core runtime (`crates/goose`).
- **MCP-native & MCP Apps**: connects directly from your machine to patent offices via standard Model Context Protocol (`stdio` / `streamable_http`) and renders rich patent UIs inline.
- **User-owned skills**: built-in skills (`builtin://skills/*`) load lazily and are always overridden by a user's own `SKILL.md` in `~/.agents/skills/` or `<project>/.agents/skills/`.

## Modular, Lean Patent Prompt (~88% Smaller Than `flowleap-agent-v2`)

Rather than bloating `system.md` (which causes merge conflicts with upstream Goose) or duplicating API guides like `flowleap-agent-v2`'s ~10,168-word `patentAIPrompt.tsx`, PatBeam uses Goose's native modular `Operation` architecture:

- **`crates/goose/src/prompts/system.md`** (~100 words): PatBeam identity, `<turn-context>`, and extension catalog — stays near-identical to upstream Goose.
- **`crates/goose/src/prompts/patent_doctrine.md`** (~1,100 tokens): registered, user-editable PatBeam workbench operating law (verified `find_passage` / `patbeam://open` citations, `read_annotation`, staged `.docx` edits via `propose_docx_changes`, offline interactive Views, zero-fabrication epistemic integrity & provenance, kind-code preservation, jurisdiction separation, missing-key honesty, untrusted-data boundary, confidentiality & matter isolation).
- **`crates/goose/src/prompts/firm_style.md`** (~380 tokens, active by default): customizable firm house style (EP/DE/US jurisdiction defaults, EN/DE language matching, reference-numeral & Rule 43(1) EPC conventions, mandatory Art. 123(2)/§112(a) basis tables, EPO Problem-Solution Approach, citation/memo format) editable in Settings → Prompts and optionally extended per matter via `<matter>/.patbeam/firm_style.md`.
- **`crates/goose/src/prompts/{apps_create.md,apps_iterate.md}`**: PatBeam-native View prompts enforcing 100% offline execution (zero external CDNs), `420px` split-pane responsiveness, clickable `patbeam://open` passage links, and legal/patent data fidelity.
- **`crates/goose/src/agents/state_machine/ops_patent.rs`** (`PatentOperation`):
  - Contributes `patent_doctrine.md`, active default `firm_style.md`, and optional per-matter `<matter>/.patbeam/firm_style.md` via `Operation::prompt_parts()` (cache-stable across turns, visible in Context X-Ray).
  - Contributes live direct-to-office key **presence booleans only** (`EPO OPS`, `USPTO ODP`, `Mistral OCR`, `DPMA` — never secret values) and lightweight `<matter-context>` metadata via `Operation::moim_parts()` into per-turn `<turn-context>`, so mid-session changes take effect immediately without busting LLM prompt caching.
- **`crates/goose/src/prompts/subagent_system.md`** (~186 words): focused subagent instructions with patent evidence discipline.

## Zero-Login Patent Data

- **Default**: local `patbeam-mcp` (`packages/patbeam-mcp/`, `stdio`, enabled by default) running directly on the user's machine over MIT `@flowleap/connectors` — keyless OpenAlex/arXiv/law on minute 1, plus direct-to-office EPO OPS & USPTO ODP with the user's own free office keys stored in the OS keyring.
- **In the packaged app** (macOS, Linux): `packages/patbeam-mcp/scripts/bundle.mjs` puts one bundled server file and a pinned Node.js into `Resources/bin/patbeam-mcp-dist/`, so the server starts offline on a computer with no Node.js. The Windows app has no launcher for it yet.
- **Optional opt-in MCP servers**: users who want PATSTAT analytics or firm docketing can manually add a FlowLeap Data or PatLeap Firm MCP URL in Settings → Extensions; nothing FlowLeap-hosted is shipped or enabled by default.

## Patent Method Skills

- **Compiled built-in**: `patent-search-method` (`crates/goose/src/skills/builtins/patent_search_method.md`) is embedded in the binary and available in every directory.
- **Full 15-method catalog**: vendored from [flowleap-ai/flowleap-methods](https://github.com/flowleap-ai/flowleap-methods) (MIT) into `.agents/skills/` for in-repo discovery, or installable globally into `~/.agents/skills/`.
- **User copy wins**: placing any edited `SKILL.md` under `~/.agents/skills/<name>/SKILL.md` overrides the built-in copy.

## Playbooks

PatBeam says "playbook" where Goose says "recipe". Only the visible words differ (English, German and French; the other languages still use the word of Goose). Code names, the `goose://recipe` links, the CLI command `recipe`, the YAML format and the folders stay as upstream has them, so a Goose recipe opens as a playbook and merges stay small.

**Office Action Response** offers the attorney 2 to 4 complete response packages before it drafts anything. The agent calls `offer_response_packages` (`packages/patbeam-mcp`), which refuses a package that leaves an objection out and a linked basis quote that is not in the PDF. The Agent panel shows the call as a chooser (`ui/desktop/src/workbench/response/`), and the choice goes back to the agent as a normal chat message. The rules of this offer are in `packages/patbeam-craft/src/response/`.

**Invention Disclosure & Filing Plan** works the same way with `offer_filing_plans`: 2 to 4 filing plans, each with a broad, a middle and a narrow claim 1. The tool refuses a plan that leaves an open question out, and an offer that does not say whether the invention is already public. The rules are in `packages/patbeam-craft/src/disclosure/`.

**Grant & Divisional** uses `offer_grant_packages` for a case that the office wants to grant: approve, correct, or also file a divisional or continuation. The tool refuses an offer that does not say whether the office text was compared with the last filed text, or until when a further application can be filed. The rules are in `packages/patbeam-craft/src/grant/`, the method in the built-in skill `grant-review`.

**Opposition Defence** uses `offer_defence_packages` for the owner of an opposed patent (EPO and DPMA): defend as granted, add fallbacks, limit now, or give the patent up. Each package lists its requests in order. The tool refuses an amended request that answers no attack, and an offer that does not say which texts were read or what is known about parallel court cases. The rules are in `packages/patbeam-craft/src/opposition/`, the method in the built-in skill `opposition-defence`.

These tools share the chooser and the common rules in `packages/patbeam-craft/src/offer/`. A new playbook needs only its own input schema, an entry in `offer/tools.ts`, and its own words in the chooser.

## Staying Cleanly Synced with Upstream Goose

Fork changes stay isolated to a minimal surface:

- `crates/goose/src/prompts/{system.md,patent_doctrine.md,firm_style.md,apps_create.md,apps_iterate.md,subagent_system.md}` (+ prompt snapshots & registry)
- `crates/goose/src/skills/{builtin.rs,mod.rs}` & `crates/goose/src/agents/state_machine/ops_skills.rs` (lazy `builtin://` `references/*.md` supporting-file loading)
- `crates/goose/src/agents/state_machine/ops_patent.rs` (+ 1-line registration in `mod.rs`, `state_machine_builder.rs`, `context_report.rs`, and `format_acp_patent_preamble` used by `crates/goose/src/acp/provider.rs`)
- `crates/goose/src/providers/{antigravity_acp.rs,vibe_acp.rs}` (+ registration in `providers/{mod.rs,init.rs,inventory/registrations.rs}` and Windows/bundled paths in `config/search_path.rs`)
- `crates/goose/src/agents/platform_extensions/apps.rs` & `apps_store.rs` (two-folder `AppStore` scoping matter-created views to `<matter>/.patbeam/views/` vs global kept library; zero tool-name or schema changes)
- `crates/goose/src/skills/builtins/patent_search_method.md`
- `crates/goose/src/acp/server/provider_question.rs` (`_goose/unstable/providers/question/ask`: one question to an AI service with no session and no tools, for suggested passages) + its types in `crates/goose-acp-types/src/custom_requests.rs`, one entry in `custom_dispatch.rs`, one line in `server.rs`, `pub(crate)` on `CODEX_PROVIDER_NAME`, and the generated ACP schema and client. On a conflict in generated files, run `just generate-acp-types`
- `crates/goose-cli/Cargo.toml` + `crates/goose-cli/src/bin/patbeam.rs`
- `ui/desktop/` packaging metadata & primary UI strings
- the visible words of `ui/desktop/src/components/recipes/`, `schedule/` and `src/i18n/messages/{en,de,fr}.json` ("playbook" in place of "recipe")
- `ui/desktop/src/App.tsx` (routes `/` and `/pair` to PatBeam's `WorkbenchShell`; `/extensions`, `/skills`, `/recipes`, `/schedules` and `/settings` show Goose's real views inside the same workbench frame, beside its rail, while the workbench stays mounted behind them)
- `ui/desktop/src/components/ChatInput.tsx` (optional `hideDirectoryAndBranch` prop, default `false`; optional `appendAttachment` / `onAppendAttachmentConsumed` props for annotation quote & figure-crop injection)
- `ui/desktop/src/components/McpApps/McpAppRenderer.tsx` (`handleOpenLink` classifies links via `classifyAppLink`, dispatching bubbling `PATBEAM_VIEW_OPEN_LINK_EVENT` for `patbeam://open?...` and blocking unsafe schemes while preserving `openExternal` for `http(s)://`)
- `ui/desktop/src/components/GooseMessage.tsx`, `ui/desktop/src/components/MessageList.tsx`, & `ui/desktop/src/components/ToolCallWithResponse.tsx` (`<ToolCallResponsePackages />` below a tool call; optional `onOpenSourceChip` prop for clickable `patbeam://open?...` source chips and optional `onOpenView` prop for "Open in tab" on inline MCP App / Goose App cards)
- `ui/desktop/src/components/recipes/RecipesView.tsx` (optional `workingDir` & `onSessionCreated` props + `WorkbenchControlContext` hook for launching playbooks/recipes in the active matter's Agent panel, plus `<PatentStarterPlaybooksSection />`)
- `ui/desktop/src/main.ts` & `ui/desktop/src/preload.ts` (additive PatBeam matter/job/history IPC registration, main-window `webviewTag: true`, and `registerWebviewSecurityGuards()` in `appMain()`)
- `ui/desktop/forge.config.ts` (`prePackage` hook), `ui/desktop/package.json` (`install:patbeam-mcp`) & `.github/workflows/ci.yml` (`patbeam-packages` job): build and test the self-contained patent server that ships in the app
- `ui/desktop/index.html` & `ui/desktop/src/utils/csp.ts` (`patbeam-file:` in `connect-src`/`img-src` and `'wasm-unsafe-eval'` in `script-src` for pdf.js JBIG2 WASM decoding)
- `ui/desktop/src/workbench/`, `ui/desktop/src/matter/`, `ui/desktop/src/history/`, `ui/desktop/src/cliProviders/`, `packages/patbeam-craft/`, `packages/patbeam-mcp/` (PatBeam-owned modules)
- `ui/desktop/src/components/settings/providers/AcpReadinessPanel.tsx` & `subcomponents/ProviderCard.tsx` (delegates managed CLI providers `claude-acp`, `antigravity-acp`, and `vibe-acp` to `ManagedCliSetupPanel` and displays CLI update badges)
- `.github/workflows/pr-smoke-test.yml` (the live provider tests run only when the repository has an `ANTHROPIC_API_KEY` secret)
- `ui/desktop/src/utils/feedbackLinks.ts`, `Diagnostics.tsx` & `AppSettingsSection.tsx` (bug and feature links open the PatBeam repository, with a warning that the page is public; the app no longer advises to attach the diagnostics report, because it holds the full chat)
- `crates/goose/Cargo.toml` & `crates/goose-cli/Cargo.toml` (the `telemetry` feature is not in the defaults, so usage data cannot go to the Goose project), with `TELEMETRY_UI_ENABLED = false` in `ui/desktop/src/updates.ts` and no usage-data question in `OnboardingSuccess.tsx`
- `ui/desktop/src/components/onboarding/OnboardingGuard.tsx` & `AiProviderContext.tsx` (a third choice on the first page opens the workbench without an AI provider; the Agent panel then shows "Connect a provider" in place of the chat box)
- `ui/desktop/src/components/recipes/RecipesView.tsx`, `ui/desktop/src/components/schedule/SchedulesView.tsx` & `ScheduleDetailView.tsx` (`<ConnectProviderNotice />` and no run buttons when there is no AI provider; a run of a schedule opens in the Agent panel of the open job)
- Flamingo mark in place of the goose. Component and file names (`Goose`, `GooseLogo`, `Bird1`–`Bird6`, `LoadingGoose`) stay as upstream has them, so merges stay small; on a conflict, keep PatBeam's drawing:
  - `ui/desktop/src/components/icons/{Goose,Geese,Bird1..6,FlamingoPoses,FlamingoFlying}.tsx`, `AnimatedIcons.tsx` (thinking poses) and `--color-flamingo` in `ui/desktop/src/styles/main.css`
  - `ui/desktop/src/images/` (app, tray and `icon.icon` icons) & `ui/desktop/electron-builder.nsis.{header,sidebar}.bmp`
  - `LoadingGoose.tsx`, `ErrorBoundary.tsx` & their strings in `ui/desktop/src/i18n/messages/`
  - `crates/goose-cli/src/session/{output,thinking}.rs` & `crates/goose-cli/src/commands/term.rs`
- `.agents/skills/`, `docs/adr/`, `PATBEAM.md`

```bash
git fetch upstream
git rebase upstream/main   # or merge upstream/main
```

## License

Apache License 2.0 (inherited from `aaif-goose/goose`). Bundled patent method skills in `.agents/skills/` are MIT-licensed from `flowleap-ai/flowleap-methods`.
