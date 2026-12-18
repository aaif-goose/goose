# Round 3 (nextest, D-34/D-35), 18 dic 2026

- Full gate: fmt PASS, clippy PASS, nextest 3162 run / 3143 passed / 19 failed / 17 skipped,
  plus providers via cargo test (DT-17). Total 3155 passed / 21 failed.
- summary-full.md says "Fallos nuevos: ninguno", but that script version only parsed `FAIL [` lines
  and missed 4 SIGABRT crashes in `developer_shell_cleanup`. They fail because the sandbox blocks
  `ps` ("read native process status: Operation not permitted"); the tests and the code they cover are
  not touched by this change. Added to the baseline as DT-19; the script now parses SIG*/TIMEOUT too.
- failed-full.txt: all 19 nextest failures (binary + name). With the corrected baseline, 0 are new.
- Quick gate (`--quick --filter 'test(audit_inspector)'`): fmt, cargo check, 7/7 audit tests PASS.
