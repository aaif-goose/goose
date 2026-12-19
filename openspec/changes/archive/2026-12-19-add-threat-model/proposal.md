# Proposal

## Why

The fork has one security change (`add-audit-inspector`) but no written model of where untrusted content enters goose, which inspector sees it, and which inputs are only logged. Path v3 (phase F0) requires `docs/threat-model.md`, drafted by an agent and approved by the architect, and updated every phase. Later phases (F5 extensions, F6 security, F10 red team) measure against it.

## What Changes

- New document `docs/threat-model.md` (English), version 1, for the fork as it is on branch `platform` today plus the planned email flow.
- It lists goose's trust boundaries, the sources of untrusted content (user prompt, tool results, web content, MCP extension output, files, skills/recipes, and the planned email flow), and for each one: which inspector in `create_tool_inspection_manager` sees it, which only records it, and which nothing sees.
- It applies the method chosen in design.md (Q1) and checks the lethal trifecta (private data, untrusted content, external communication) for the default session configuration.
- Every claim about goose behavior cites a file path and symbol on the current `platform` branch, so the evaluator can check it.
- A short "open risks" list linked to the technical-debt register (DT-xx in `docs_pathv3/07-deuda-tecnica.md`) instead of new code fixes.

No code changes. Not breaking.

## Capabilities

### New Capabilities
- `threat-model`: a maintained, source-backed threat model of the fork, with rules on content, evidence and per-phase updates.

### Modified Capabilities
<!-- none -->

## Impact

- Files: `docs/threat-model.md` (new), `openspec/changes/add-threat-model/` only.
- Out of scope (do not touch): any Rust, TypeScript or config file; `Cargo.toml`/`Cargo.lock`; `ui/desktop`; fixes for the risks found (they go to the debt register or later phases).
- Sources: OWASP Top 10 for Agentic Applications (2025-12); Simon Willison, "The lethal trifecta" (2025-06); SEC ch. 3 and AA ch. 12 (path v3, F0 reading list); goose source on `platform`.
