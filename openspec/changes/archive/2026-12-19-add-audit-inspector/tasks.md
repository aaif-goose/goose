# Tasks

Environment for every cargo command (DT-03, DT-06, DT-07, DT-08):

```bash
export CARGO_HOME=$TMPDIR/cargo-home CARGO_PROFILE_DEV_DEBUG=line-tables-only \
  CARGO_PROFILE_TEST_DEBUG=line-tables-only CARGO_INCREMENTAL=0 \
  RUST_MIN_STACK=16777216 GOOSE_DISABLE_KEYRING=1
```

Run goose tests as `cargo test -p goose -p goose-cli ...` (DT-07: `-p goose` alone does not build on this Mac). Do not touch `ui/desktop`, other inspectors, `Cargo.toml`/`Cargo.lock`; add no dependency.

## 1. AuditInspector module

- [x] 1.1 Create `crates/goose/src/security/audit_inspector.rs` with `pub struct AuditInspector { path: PathBuf }`, `new()` (path = `Paths::in_state_dir("audit.jsonl")`), `pub(crate) fn with_path(PathBuf)`, `Default` → `new()`, and `impl ToolInspector` with `name() == "audit"`, `as_any`, `inspect` following design D-A..D-D; add `pub mod audit_inspector;` to `crates/goose/src/security/mod.rs`. Verify: `cargo build -p goose -p goose-cli` succeeds and `git diff --stat` shows only these two files plus `openspec/`.
- [x] 1.2 Implement line writing (D-A, spec "Audit line format", "Raw arguments are never written"): one JSON object per request with `ts` (chrono UTC RFC 3339), `session_id`, `tool_request_id`, `tool_name`, `args_sha256` (sha2 hex of `serde_json::to_vec` of arguments, `None` → `{}`); malformed requests get `null` name and hash. Verify with test 1.5(a) and 1.5(b).
- [x] 1.3 Implement fail-closed path (D-27): any error from `create_dir_all`/open/write → `tracing::error!` once and `Ok` with one `InspectionAction::Deny` result per request; the function must not return `Err` on that path. Verify with test 1.5(d).
- [x] 1.4 Implement `GOOSE_AUDIT_ASK` (D-C, D-D): per-call `Config::global().get_param::<String>`, comma split, trim, exact name match → `RequireApproval(Some(msg naming the tool))`; else no result (D-31, was `Allow`). Verify with test 1.5(c).
- [x] 1.5 Add `#[cfg(test)] mod tests` in `audit_inspector.rs` (style of `egress_inspector.rs`, `tempfile` dirs, `#[serial]` where the env var is touched): (a) two requests → no results (D-31, was `Allow` ×2) and exactly two new JSONL lines, each with `ts`, `session_id`, `tool_request_id`, `tool_name`, `args_sha256` (64 hex) and existing lines preserved; (b) argument `echo sk-test-SECRET123` does not appear in the file, identical args give identical hashes; (c) `GOOSE_AUDIT_ASK="developer__shell, other"` → `RequireApproval` for `developer__shell`, no result for an unlisted tool and when unset (D-31); (d) path whose parent is a regular file (unwritable) → `inspect` returns `Ok` containing `Deny` for every request, not `Err`; (e) missing parent dir is created. Verify: `cargo test -p goose -p goose-cli audit_inspector` passes.

## 2. Registration

- [x] 2.1 In `StateMachineServices::create_tool_inspection_manager` (`crates/goose/src/agents/services.rs`) add `AuditInspector::new()` as the first `add_inspector` call, before `SecurityInspector`. Verify with 2.2.
- [x] 2.2 Extend `test_tool_inspection_manager_has_all_inspectors` in `services.rs` to assert `inspector_names()[0] == "audit"` and that the existing five inspectors are still present. Verify: `cargo test -p goose -p goose-cli test_tool_inspection_manager_has_all_inspectors` passes.

## 3. Quality gates

- [x] 3.1 `cargo fmt --check` reports no changes. (PASS in gate/round3-nextest/summary-full.md)
- [x] 3.2 `cargo clippy --all-targets -- -D warnings` passes. (PASS in gate/round3-nextest/summary-full.md)
- [x] 3.3 Full `cargo test -p goose -p goose-cli` shows no failures outside the 26-test baseline in DT-02 (compare failing test names, not only counts); new tests from 1.5 and 2.2 pass. Evidence (18 dic 2026, nextest per D-34/D-35): 3155 passed / 21 failed, 0 outside the baseline. 4 of the 21 (`developer_shell_cleanup`, SIGABRT) were missed by the first version of the factory script and added to the baseline as DT-19: the sandbox blocks `ps` (EPERM), unrelated to this change. See gate/round3-nextest/.

## 4. End-to-end verification (real session)

- [x] 4.1 Build the CLI and run a real session that calls at least one tool (for example a shell `ls`); verify new lines appear in `audit.jsonl` under goose's state dir, with the fields of 1.5(a) and no raw arguments (grep for the command text returns nothing).
- [x] 4.2 Run a session with `GOOSE_AUDIT_ASK=<that tool's full name>` in Auto mode; verify goose asks for approval before running the tool and the request is still recorded.

## Workflow follow-up

- Architect approves this proposal before `/opsx:apply`; implementation by opencode inside the sandbox, verification by the evaluator on a different model.
- Copy proposed debt DT-10, DT-11, DT-12 (design.md) into `docs_pathv3/07-deuda-tecnica.md` once approved.
- Archive the change after review; no push or merge by agents.

## 5. Fix after gate round 1 (D-31)

- [x] 5.1 In `audit_inspector.rs`, return no `InspectionResult` for requests the audit does not gate (unlisted tools and malformed requests); keep `RequireApproval` for `GOOSE_AUDIT_ASK` tools and `Deny` on write failure; still write one line per request. Update tests 1.5(a), (c) and the malformed test to assert no result. Verify: `cargo test -p goose -p goose-cli audit_inspector` passes.
- [x] 5.2 Prove the security alert survives: `cargo test -p goose -p goose-cli security_inspection_requires_approval_in_auto_mode` passes with a writable goose state dir (`GOOSE_PATH_ROOT` set to a temp dir).
- [x] 5.3 D-32: in `audit_inspector.rs` create `audit.jsonl` with mode 0600 on Unix (`#[cfg(unix)]`, `OpenOptionsExt::mode(0o600)`), and add a `#[cfg(unix)]` test that the file's permission bits are 0600 after the first write. Verify: `cargo test -p goose -p goose-cli audit_inspector` passes.
