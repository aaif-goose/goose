# ADR 0001 — PatBeam v1 Architecture (Zero-Login Open-Source Patent AI Agent)

- **Status:** Accepted (2026-12-15)
- **Repository:** `flowleap-ai/patbeam` (Apache-2.0 fork of `aaif-goose/goose`)
- **Companion product:** PatLeap (`flowleap-firm`, commercial IP management OS)

## Context

`flowleap-agent-v2` proved that an autonomous patent agent can reach attorney-grade quality on prior-art search, claim analysis, invalidity charts, FTO, and office-action work, but it carried two structural constraints:

1. It was embedded inside a heavy VS Code fork and coupled to FlowLeap Clerk sign-in + FlowLeap backend routes.
2. Its system prompt (`patentAIPrompt.tsx`) grew to ~10,168 words across 948 lines of TSX with duplicated decision trees and pasted API guides (documented in `flowleap-agent-v2` ADR 0018).

PatBeam is a standalone, **open-source, zero-login** Patent AI agent (CLI + Electron Desktop + ACP server) built on Goose for independent patent attorneys, inventors, and IP researchers.

## Decisions

1. **Zero FlowLeap login in the default app.**
   - PatBeam requires no FlowLeap account, no subscription, and no FlowLeap backend.
   - Users bring any LLM provider Goose supports (Anthropic, OpenAI, Google, OpenRouter, Ollama / local models) and optional free office developer keys (EPO OPS, USPTO ODP) stored exclusively in the OS keyring via Goose secrets.
   - Hosted FlowLeap Data (PATSTAT) and PatLeap Firm MCP are NOT shipped in the default bundled extension list; they remain opt-in user-added MCP URLs.

2. **Local zero-login patent data via `packages/patbeam-mcp/`.**
   - A bundled local `stdio` MCP server (`@patbeam/mcp`) lives inside this repo at `packages/patbeam-mcp/`, enabled by default in Desktop & CLI.
   - It wraps MIT `@flowleap/connectors` (direct-to-office EPO OPS, USPTO ODP, OpenAlex NPL, Semantic Scholar/arXiv, Mistral OCR, `examiner_baseline`, `get_patent_image` PDFium → PNG, `office-action-citations`, `evidence-anchor`) — single source of truth shared with PatLeap.
   - `flowleap-ai/flowleap-connectors` will be made public and published to npm so open-source PatBeam builds work cleanly without private-repo access.

3. **Soft, skippable first-run key onboarding.**
   - Immediately after LLM provider setup, Desktop onboarding presents a skippable "Patent Office Keys" step with direct signup links for free EPO OPS and USPTO ODP keys, saved straight to Goose's OS keyring.
   - Skipping works immediately on minute 1 using keyless tools (OpenAlex NPL, arXiv/Semantic Scholar, official patent-law pages, web fetch) and cleanly guides key setup when an office call needs a key.

4. **Modular prompt & cache-safe live key state (`PatentOperation`).**
   - `crates/goose/src/prompts/system.md` stays ultra-thin (~100 words: PatBeam identity + `<turn-context>` + extensions) so upstream `aaif-goose/goose` merges stay near-zero-conflict.
   - Core patent doctrine (~1,150 words) lives in a registered, user-editable template `crates/goose/src/prompts/patent_doctrine.md` (~88% leaner than `flowleap-agent-v2`).
   - `PatentOperation` (`crates/goose/src/agents/state_machine/ops_patent.rs`) injects:
     - `patent_doctrine.md` via `Operation::prompt_parts()` (stable across turns for LLM prompt caching).
     - Live office-key **presence booleans only** (never secret values) via `Operation::moim_parts()` into per-turn `<turn-context>`, so adding a key mid-conversation takes effect immediately without busting prompt cache.

5. **v1 Signature Patent Capabilities.**
   - **Interactive Patent & Claim-Chart UI via MCP Apps** served from `patbeam-mcp` (clickable Patent Reader, Claims/Figures Viewer, Element-by-Element Claim Chart Matrix — zero bloat in Goose core).
   - **Patent Workspace / Project Templates** (Prior-Art, Invalidity, FTO, Office Action, Drafting) with `notes.md` memory and structured Markdown + DOCX/PDF deliverable export.
   - **Home/Hub Starter Workflows & Goose Recipes** (one-click Prior-Art Search, Claim Analysis, Office Action Response, Invalidity Chart, FTO) backed by MIT patent method skills.

6. **Lean multi-model eval gate (`evals/patbeam/`).**
   - Recorded fixtures for deterministic CI + live-office pre-release gate measuring zero-fabrication grounding, publication kind-code preservation, missing-key honesty, claim-chart rigor, and tokens/task across 2+ BYOK model families.

## Execution Slices

1. **Slice 1** — Modular `PatentOperation` (`ops_patent.rs`), `patent_doctrine.md`, cache-safe MOIM key presence, ultra-thin `system.md`, and removal of FlowLeap-login extensions from defaults.
2. **Slice 2** — `packages/patbeam-mcp` over `@flowleap/connectors` + workspace templates + DOCX/PDF export, wired as default bundled extension; publish `@flowleap/connectors`.
3. **Slice 3** — MCP Apps UI (Patent Reader, Figures Viewer, Claim-Chart Matrix) served from `patbeam-mcp`.
4. **Slice 4** — Desktop onboarding ("Patent Office Keys" step), Hub starter workflows, and 5 core Goose Recipes.
5. **Slice 5** — `evals/patbeam/` CI fixture suite + multi-model live gate.
