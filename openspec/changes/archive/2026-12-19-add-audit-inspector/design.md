# Design

## Context

See proposal.md for motivation and specs/tool-call-audit/spec.md for the required behavior. Facts from the current code (branch `platform`, 17 Dec 2026) that shape the approach:

- **Inspector contract** (`crates/goose/src/tool_inspection.rs`): `#[async_trait] trait ToolInspector: Send + Sync` with `fn name(&self) -> &'static str`, `async fn inspect(&self, session_id: &str, tool_requests: &[ToolRequest], messages: &[Message], goose_mode: GooseMode) -> anyhow::Result<Vec<InspectionResult>>`, default `fn is_enabled(&self) -> bool { true }`, and `fn as_any(&self) -> &dyn std::any::Any`.
- **`InspectionResult`** fields: `tool_request_id: String`, `action: InspectionAction`, `reason: String`, `confidence: f32`, `inspector_name: String`, `finding_id: Option<String>`. `InspectionAction` is `Allow | Deny | RequireApproval(Option<String>)`.
- **Errors fail open.** `ToolInspectionManager::inspect_tools` logs an inspector's `Err` with `tracing::error!` and continues with the other inspectors ("Continue with other inspectors even if one fails"). An `Err` from the audit is therefore equivalent to Allow.
- **How results merge.** `GooseToolApproval::check` (`agents/state_machine/tool_approval.rs`) calls `inspect_tools`, then `PermissionInspector::process_inspection_results`, which takes the `"permission"` inspector's results as baseline and applies every other inspector's results through `apply_inspection_results_to_permissions`: `Deny` moves the request to `denied`, `RequireApproval` moves it out of `approved` (unless denied), `Allow` never overrides. So a non-permission `RequireApproval` beats Auto mode's Allow, and a `Deny` beats everything. The allow/deny/approval merge does not depend on registration order, **but the approval prompt does**: `GooseToolApproval::check` takes the prompt from the *first* inspection result for the request id and uses it only if that result is `RequireApproval(Some(msg))`. An inspector registered earlier that returns any result for the request (even `Allow`) hides a later inspector's message (D-31).
- **Registration** happens in the private associated fn `StateMachineServices::create_tool_inspection_manager` in `crates/goose/src/agents/services.rs` (security, egress, adversary, permission, repetition). The existing test `test_tool_inspection_manager_has_all_inspectors` in the same file checks names via `ToolInspectionManager::inspector_names()`.
- **Pattern to follow:** `EgressInspector` (`crates/goose/src/security/egress_inspector.rs`): unit struct, `new()`, `Default`, `impl ToolInspector` with `name`, `as_any`, `inspect`; tests in a `#[cfg(test)] mod tests` in the same file.
- **Paths and config:** `crate::config::paths::Paths::in_state_dir("audit.jsonl")` (= `Paths::state_dir().join(..)`); `Config::global().get_param::<String>("GOOSE_AUDIT_ASK")` checks the uppercased env var first, then the config file.
- `ToolRequest` (from `oi-kit-provider-types`) has `id` and `tool_call: Result<CallToolRequestParams, _>`; `CallToolRequestParams` has `name` and `arguments: Option<JsonObject>`.
- `serde_json` is built with `preserve_order` in this workspace (enabled by `oi-kit-*` crates), so argument maps keep the key order the model emitted.

## Goals / Non-Goals

**Goals:**
- One record per tool request, written before the tool runs, with no raw arguments.
- Fail closed when the record cannot be written, in a way the inspector chain actually enforces.
- Smallest possible footprint in upstream files (`security/mod.rs`, `agents/services.rs`) to keep the weekly upstream rebase cheap.

**Non-Goals:**
- Recording the final outcome of each request (approved by user, denied, tool result). The audit records requests as they enter approval.
- Log rotation, retention, remote shipping, tamper-evidence (hash chain, signatures).
- Salted/keyed hashing (see DT-01).
- Any UI, and any change to the other inspectors' behavior.

## Decisions

### D-26 — Store SHA-256 of the arguments, never the arguments (architect decision, 17 Dec 2026)

Tool arguments can carry tokens, passwords, keys and personal data (inferred: shell commands, file contents, email bodies). The OWASP Logging Cheat Sheet, section "Data to exclude", says such data "should usually not be recorded directly in the logs, but instead should be removed, masked, sanitized, hashed, or encrypted". Hashing keeps the property that matters for the audit (prove that two calls had the same arguments, or match a call against arguments recovered elsewhere) without storing the content.

- Hash input: `serde_json::to_vec` of the arguments object as received (`None` → `{}`). Output: lowercase hex, 64 chars.
- Alternatives considered: raw arguments (rejected: secrets in a plaintext file); masking with regexes (rejected: incomplete by construction); encryption (rejected for now: needs key management that arrives in F6); HMAC with a secret key (deferred, DT-01).
- Source: OWASP Logging Cheat Sheet — https://cheatsheetseries.owasp.org/cheatsheets/Logging_Cheat_Sheet.html ("Data to exclude"). Record: `docs_pathv3/02-decisiones.md` D-26.

### D-27 — If `audit.jsonl` cannot be written: Deny (fail-closed), returned as `Ok`, never `Err` (architect decision, 17 Dec 2026)

goose starts in `GooseMode::Auto`, which approves every tool; the audit is then the only record of what the agent did. A tool action without a record is the outcome to avoid, so a write failure denies the request.

- **How:** on write failure `inspect` returns `Ok(results)` with one `InspectionResult { action: InspectionAction::Deny, reason: "audit record could not be written: …", confidence: 1.0, inspector_name: "audit", finding_id: None, .. }` per tool request in the batch, and logs once with `tracing::error!`. It never returns `Err`, because `ToolInspectionManager::inspect_tools` turns an inspector `Err` into "continue" — fail-open in practice.
- Alternatives considered: **Allow** (agent never stops, but actions go unrecorded; OWASP's general stance that logging failures should not stop the application); **RequireApproval** (NIST's "degraded mode": the user approves each action while the log is down). The architect chose Deny.
- Sources: NIST SP 800-53 Rev. 5, AU-5 "Response to Audit Logging Process Failures" (alert on failure, organization-defined additional action) and enhancement AU-5(4) "Shutdown on Failure" (full or partial shutdown, or degraded operational mode) — https://csf.tools/reference/nist-sp-800-53/r5/au/au-5/ . Code evidence: `crates/goose/src/tool_inspection.rs`, `inspect_tools`, `Err(e)` arm. Record: `docs_pathv3/02-decisiones.md` D-27.

### D-A — One write per batch, opened in append mode

Serialize all lines of a batch into one buffer and write it with a single `write_all` on a file opened with `OpenOptions::new().create(true).append(true)`, after `std::fs::create_dir_all` on the parent. Any error in these steps is the D-27 failure path. File I/O is synchronous std I/O inside the async fn, like other small writes in the crate; the volume is one small write per model turn. Alternative: a background writer task with a channel (rejected: the result must be known before returning the decision, and it adds lifecycle).

### D-B — Inspector holds its audit path; `new()` resolves the default

Deviation from the "empty struct" of `EgressInspector`: `AuditInspector { path: PathBuf }`. `new()` sets `Paths::in_state_dir("audit.jsonl")`; a `pub(crate) fn with_path(path: PathBuf) -> Self` lets tests point at a `tempfile` directory and at an unwritable location without touching `GOOSE_PATH_ROOT` (the logging tests that use it are already in the DT-02 failure baseline). `Default` delegates to `new()`.

### D-C — `GOOSE_AUDIT_ASK` read on every `inspect` call

Read `Config::global().get_param::<String>("GOOSE_AUDIT_ASK")` per batch, split on `,`, trim, drop empties, exact match on the full tool name (for example `developer__shell`). Missing or unparseable value → empty list. Reading each time means a config change applies without restarting the agent; the cost is one config lookup per turn. Tests set the env var under `#[serial]` (`serial_test` is already a dev-dependency and used in `config/base.rs`).

### D-D — Decision per request

1. Write the batch. If it fails → Deny for every request in the batch (D-27). 
2. Otherwise, for each request: tool name in the ask list → `RequireApproval(Some("Tool '<name>' is in GOOSE_AUDIT_ASK and needs approval"))` with `confidence: 1.0`; else **no result** for that request (D-31). An `Allow` never changes the merged decision, and an explicit `Allow` from the first-registered inspector hid the security inspector's alert in the approval prompt (gate of 17 Dec 2026, `security_inspection_requires_approval_in_auto_mode`).
3. Malformed requests (`tool_call` is `Err`) get a line with `tool_name: null`, `args_sha256: null` and no result; goose already rejects them downstream.

### D-32 — `audit.jsonl` is created with mode 0600 on Unix (architect decision, 17 Dec 2026)

Open the file with `std::os::unix::fs::OpenOptionsExt::mode(0o600)` under `#[cfg(unix)]`; the mode applies only when the file is created (existing files keep their mode). Reason: the file lists tool names, session ids and argument hashes; other local users should not read it. Sources: automated security review of commit `b0b9b1858`; OWASP Logging Cheat Sheet (protect log data at rest from unauthorized access). Pays DT-15.

### D-31 — The audit returns results only when it gates (architect decision, 17 Dec 2026)

Replaces the "every request gets a result" part of the original D-D. Alternative considered: change `tool_approval.rs` to prefer another inspector's `RequireApproval` message (rejected: touches an upstream file outside this change's scope). Known limit: when a tool is both in `GOOSE_AUDIT_ASK` and flagged by the security inspector, the audit's `RequireApproval` comes first and its message is the one shown; the request still needs approval. Sources: gate outputs and `evaluation.md` (round 1), commit security review. Record: `docs_pathv3/02-decisiones.md` D-31.

### D-E — Registered first

`tool_inspection_manager.add_inspector(Box::new(AuditInspector::new()))` becomes the first line after `ToolInspectionManager::new()` in `create_tool_inspection_manager`. The allow/deny merge does not depend on order, but the approval prompt does (see Context and D-31); "first" means the audit is invoked before the others and its line is written before any other inspector runs (including the LLM-based adversary inspector). The existing test is extended to assert `inspector_names()[0] == "audit"`.

## Risks / Trade-offs

- [A full disk or a read-only state dir stops every tool call] → intended (D-27). The deny reason and the error log name the cause; the fix is operational (free space, fix permissions).
- [Unsalted SHA-256 of short, predictable arguments can be brute-forced] → accepted as DT-01; revisit with HMAC keyed from the F6 secrets broker when the audit starts to see email or calendar data (F5).
- [Hash depends on key order because `serde_json` has `preserve_order` on] → two semantically equal calls with different key order hash differently. Acceptable for an audit of what was actually sent; proposed as new debt DT-10.
- [The audit records requests, not outcomes] → a reader cannot tell from `audit.jsonl` alone whether a request was approved, denied by another inspector, or what it returned. Proposed as new debt DT-11 (record the decision/outcome in a later change, likely with the F4 journal).
- [`audit.jsonl` grows without bound and is a plain file the agent's own shell tool could edit or delete] → no rotation and no tamper-evidence in this change. Proposed as new debt DT-12 (rotation + append-only/tamper-evident storage, F6/F9).
- [Concurrent sessions in the same process or several goose processes append to the same file] → `O_APPEND` with one `write_all` per batch keeps lines from interleaving for typical batch sizes on local filesystems; not guaranteed for very large writes. Acceptable for F0.
- [Sync file I/O inside async] → one small write per turn; negligible.

## Tech debt introduced or touched by this change

| ID | Status | Debt | Pay when |
|----|--------|------|----------|
| DT-01 | Accepted (existing, D-26) | Unsalted SHA-256 of arguments | F5/F6: HMAC with a key from the secrets broker |
| DT-10 | Open (approved 17 Dec 2026) | Argument hash depends on JSON key order (`serde_json` `preserve_order`) | If hashes are ever compared across providers/models: canonicalize (sorted keys) before hashing |
| DT-11 | Open (approved 17 Dec 2026) | Audit records the request, not the final decision or result | F4 (durable journal): add decision/outcome records |
| DT-12 | Open (approved 17 Dec 2026) | No rotation, retention or tamper-evidence for `audit.jsonl`; the agent's shell can modify it | F6 (security) / F9 (production): rotation, write outside the agent's reach, hash chain |

Test baseline to compare against: DT-02 (26 known failures). Build environment workarounds: DT-06, DT-07, DT-08; stack size: DT-03.

## Migration Plan

No data migration. Deploy = build the fork. Rollback = remove the `add_inspector(AuditInspector)` line (or revert the change); `audit.jsonl` can be left in place or deleted.
