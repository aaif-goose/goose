# Tasks

Doc-only change: touch only `docs/threat-model.md`. Do not edit any code, config, `Cargo.*` or `ui/desktop`. Read the code to cite it; never describe goose from memory.

## 1. Research (read only)

- [x] 1.1 Read `crates/goose/src/agents/services.rs` (`create_tool_inspection_manager`), `crates/goose/src/tool_inspection.rs`, every inspector (`security/*.rs`, `permission/permission_inspector.rs`, `tool_monitor.rs`) and where tool results re-enter the conversation (search `agents/` for the tool-result path). Note `path::symbol` for each fact you will use.

## 2. Draft `docs/threat-model.md`

- [x] 2.1 Write sections 1–8 of design D-A, following the method chosen for Q1 and the email scope chosen for Q2 (see design.md "Decisions taken" once filled; default: Q1 (a), Q2 (a)).
- [x] 2.2 Apply D-B to every statement: `path::symbol`, external source, or "(inferred)".
- [x] 2.3 Open risks: reuse DT ids DT-01, DT-10..DT-13, DT-20 from `docs_pathv3/07-deuda-tecnica.md` where they fit; label others "proposed DT".

## 3. Verification

- [ ] 3.1 Self-check against every scenario in `specs/threat-model/spec.md`; `git diff --stat platform` shows only `docs/threat-model.md` and `openspec/changes/add-threat-model/`.
- [ ] 3.2 Evaluator (different model) checks ≥10 citations against the code and every spec scenario; result in `evaluation.md`.
- [ ] 3.3 Architect approves v1 (changelog entry).

## 4. Fix round 1 (orchestrator review)

Edit only `docs/threat-model.md`. Do not use web search; the facts you need are below.

- [x] 4.1 STRIDE letters are wrong in section 4 (e.g. "T (spoofing)", "I (tampering)", two "D"). Use exactly S=Spoofing, T=Tampering, R=Repudiation, I=Information disclosure, D=Denial of service, E=Elevation of privilege, one bullet per letter per boundary.
- [x] 4.2 Replace OWASP LLM-Top-10 names ("Prompt Injection", "Excessive Agency", ...) with OWASP Top 10 for Agentic Applications 2026 IDs and names: ASI01 Agent Goal Hijack; ASI02 Tool Misuse and Exploitation; ASI03 Identity and Privilege Abuse; ASI04 Agentic Supply Chain Vulnerabilities; ASI05 Unexpected Code Execution; ASI06 Memory and Context Poisoning; ASI07 Insecure Inter-Agent Communication; ASI08 Cascading Failures; ASI09 Human-Agent Trust Exploitation; ASI10 Rogue Agents. Source URL: https://genai.owasp.org/top-10-for-agentic-applications-2026/ . Remove the "(inferred)" note on numbering; keep "(inferred)" only on the mapping choice per threat.
- [x] 4.3 Section 7: the register `docs_pathv3/07-deuda-tecnica.md` lives outside the repo (architect's notes). Remove "not present in this checkout". Relevant ids: DT-01 unsalted SHA-256 of audit args; DT-10 hash depends on key order; DT-11 audit records request, not decision/result; DT-12 no rotation/retention/tamper protection, agent shell can edit it; DT-20 archived `@modelcontextprotocol/server-github` extension, and it fails to start. Keep the rest as "proposed DT".
- [x] 4.4 `cargo fmt` not needed; `git diff --stat platform` shows only `docs/threat-model.md` and `openspec/changes/add-threat-model/`.
