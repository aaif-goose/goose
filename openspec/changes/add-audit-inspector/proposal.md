# Proposal

## Why

goose starts in `GooseMode::Auto`, which approves every tool call, and today nothing durable records which tools the agent called. Without an append-only trail of tool requests there is no way to reconstruct what the agent did in a session. This is the first change of the platform fork (path v3, phase F0) and the base the later security phases (F5, F6) build on.

## What Changes

- New tool inspector `AuditInspector` (inspector name `"audit"`) in `crates/goose/src/security/audit_inspector.rs`, declared in `crates/goose/src/security/mod.rs`.
- For every tool request it receives, it appends one JSON line to `audit.jsonl` in goose's state directory with the timestamp, session id, tool request id, tool name and the SHA-256 of the tool arguments. Raw arguments are never written.
- A new config parameter `GOOSE_AUDIT_ASK` (comma-separated tool names, read through goose's config, so it can also be set as an environment variable) makes the inspector require user approval for the listed tools, even in Auto mode.
- If the audit line cannot be written, the inspector denies the tool request (fail-closed): no tool action runs without an audit record.
- `AuditInspector` is registered first in the tool inspection manager, ahead of the existing inspectors.
- Unit tests in `audit_inspector.rs` and an updated inspector-registration test in `agents/services.rs`.

Not breaking for upstream users in normal operation: with `GOOSE_AUDIT_ASK` unset and a writable state directory the inspector only allows and records. It does become **BREAKING** in one situation by design: when the state directory is not writable, every tool call is denied.

## Capabilities

### New Capabilities
- `tool-call-audit`: durable, privacy-preserving record of every tool request the agent makes, plus the operator controls tied to it (per-tool approval list and the behavior when the record cannot be written).

### Modified Capabilities
<!-- none: openspec/specs/ is empty in this fork -->

## Impact

- Code: `crates/goose/src/security/audit_inspector.rs` (new), `crates/goose/src/security/mod.rs` (one `pub mod`), `crates/goose/src/agents/services.rs` (`create_tool_inspection_manager` registration and its existing registration test).
- Runtime: new file `audit.jsonl` under `Paths::state_dir()`; it grows without bound (rotation is out of scope, see design.md).
- Dependencies: none new. `sha2`, `serde_json`, `chrono` are already dependencies of the `goose` crate; `tempfile` and `serial_test` are already dev-dependencies.
- Out of scope (do not touch): `ui/desktop`, the behavior of the other inspectors (security, egress, adversary, permission, repetition), `Cargo.toml`/`Cargo.lock` beyond what is strictly needed (expected: no change), and any new dependency.
- Decision record: architect decisions D-26 (hash, not arguments) and D-27 (fail-closed Deny) in `docs_pathv3/02-decisiones.md`; accepted tech debt DT-01 (unsalted hash) in `docs_pathv3/07-deuda-tecnica.md`.
