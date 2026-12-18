# Gate final ronda 2 (D-31 + D-32), 17 dic 2026
- D-32 change: audit.jsonl opened with OpenOptionsExt::mode(0o600) under #[cfg(unix)]; new test test_audit_file_is_created_with_0600_permissions.
- cargo fmt --check: exit 0. cargo clippy --all-targets -- -D warnings (workspace): exit 0. (opencode reported `cargo clippy -p goose` alone fails: that is DT-07, sqlx proc-macro with -p goose only; workspace clippy is the gate.)
- audit_inspector tests: 7/7 pass.
- agents::state_machine with its own GOOSE_PATH_ROOT, --test-threads=1: 178/178 pass, including security_inspection_requires_approval_in_auto_mode.
- Full parallel run with shared GOOSE_PATH_ROOT: pass 3091, fail 88 (86 names). This time ~62 state_machine tests + 6 summon fail with "The user has declined to run this tool". Cause verified: crates/goose/src/plugins/discovery.rs:290 sets GOOSE_PATH_ROOT=None via env_lock during its test; concurrently running agent-loop tests then resolve the real ~/.local/state/goose, which the sandbox makes unwritable, so the audit fail-closes (D-27). In the previous full run (before D-32) the same suite had 0 state_machine failures: the outcome depends on test interleaving. This is DT-16 (agent-loop tests depend on a writable, isolated goose state dir).
- The acp::response_builder flake from the previous run did not reappear.
- Remaining failures otherwise match DT-02/DT-03 (signal_tests, logging, codemode/write_file, provider tests).
