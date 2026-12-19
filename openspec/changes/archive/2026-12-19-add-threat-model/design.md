# Design

## Context

goose runs tool calls through a chain of inspectors registered in `StateMachineServices::create_tool_inspection_manager` (`crates/goose/src/agents/services.rs`): audit, security, egress, adversary, permission, repetition. Inspectors see tool *requests*; tool *results* (where most untrusted content arrives) flow back into the conversation. The architect's goose config today enables the `developer` shell, `github` (archived package, DT-20), `oreilly`, `summon`, `skills`, `apps`, `extensionmanager`, `todo`, `analyze` and `tom`; there is no email extension yet.

## Goals / Non-Goals

Goals: a v1 threat model a reviewer can verify claim by claim against the code; a clear table of "who sees what"; risks ranked and linked to the debt register.

Non-Goals: fixing any risk; red-team testing (F6/F10); modelling `ui/desktop` internals beyond its trust boundary with `goosed`; hangar or multi-user concerns (`06`).

## Decisions

### D-A Document structure (fixed)
1. Scope and version (date, `platform` commit).
2. System overview and data-flow diagram (Mermaid) with trust boundaries.
3. Untrusted input sources table: source, entry point (file::symbol), inspectors that see it, action they can take (Allow/Deny/RequireApproval/log only/none).
4. Threats per boundary using the method from Q1.
5. Lethal trifecta check for the default session config.
6. Email flow (scope from Q2).
7. Open risks, each with severity, existing DT-xx link or "new, proposed DT".
8. Update policy: re-approved by the architect at the end of every phase; changelog at the bottom.

### D-B Evidence rule
Any statement about goose behavior cites `path::symbol` on `platform`. Statements that come from sources (OWASP, papers, books) cite the source. Statements that are the author's inference are marked "(inferred)".

## Open questions (architect decides)

- **Q1 Method.** (a) STRIDE per trust boundary, mapped to OWASP Agentic Top 10 IDs, plus the lethal-trifecta check *(recommended: STRIDE is the classic per-boundary method, OWASP Agentic is the risk list the fork is tested against in F0/F10)*; (b) OWASP Agentic Top 10 only; (c) CSA MAESTRO (layered, agent-specific; more work, less familiar).
- **Q2 Email flow scope.** goose has no email extension today. (a) Model the planned flow as "planned" (read-only email via an MCP server, F3/F5), separated from the current config *(recommended)*; (b) only the current config, add email when the extension exists.

## Decisions taken

- Q1: (a) STRIDE per trust boundary + OWASP Agentic Top 10 mapping + lethal-trifecta check. Architect, 2026-12-18.
- Q2: (a) Planned email flow modelled separately from the current config. Architect, 2026-12-18.

## Risks / Trade-offs

- A drafting model may describe goose from memory instead of the code. Mitigation: D-B plus the evaluator checks a sample of at least 10 citations against the code.
- The model goes stale as upstream changes. Mitigation: header with commit hash and per-phase re-approval.
