# Tasks

Doc-only change: touch only `docs/threat-model.md`. Do not edit any code, config, `Cargo.*` or `ui/desktop`. Read the code to cite it; never describe goose from memory.

## 1. Research (read only)

- [ ] 1.1 Read `crates/goose/src/agents/services.rs` (`create_tool_inspection_manager`), `crates/goose/src/tool_inspection.rs`, every inspector (`security/*.rs`, `permission/permission_inspector.rs`, `tool_monitor.rs`) and where tool results re-enter the conversation (search `agents/` for the tool-result path). Note `path::symbol` for each fact you will use.

## 2. Draft `docs/threat-model.md`

- [ ] 2.1 Write sections 1–8 of design D-A, following the method chosen for Q1 and the email scope chosen for Q2 (see design.md "Decisions taken" once filled; default: Q1 (a), Q2 (a)).
- [ ] 2.2 Apply D-B to every statement: `path::symbol`, external source, or "(inferred)".
- [ ] 2.3 Open risks: reuse DT ids DT-01, DT-10..DT-13, DT-20 from `docs_pathv3/07-deuda-tecnica.md` where they fit; label others "proposed DT".

## 3. Verification

- [ ] 3.1 Self-check against every scenario in `specs/threat-model/spec.md`; `git diff --stat platform` shows only `docs/threat-model.md` and `openspec/changes/add-threat-model/`.
- [ ] 3.2 Evaluator (different model) checks ≥10 citations against the code and every spec scenario; result in `evaluation.md`.
- [ ] 3.3 Architect approves v1 (changelog entry).
