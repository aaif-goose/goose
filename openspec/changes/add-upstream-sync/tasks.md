# Tasks

Scope: touch only `scripts/platform/upstream-sync.sh`, `scripts/platform/tests/upstream-sync.test.sh`, `scripts/platform/README.md`, `docs/upstream-sync.md` and this change folder. No Rust, TypeScript, `Cargo.*`, `.github/` or `ui/desktop`. Never run `git push`. Experiment only inside `mktemp -d` under `$TMPDIR`; never run `git init`, `git add` or `git commit` inside the goose-platform repo from a scratch directory.

## 1. Script: guards and check mode

- [x] 1.1 Create `scripts/platform/upstream-sync.sh` (bash, `set -euo pipefail`, English comments only where needed) with argument parsing and exit codes from design D-B, and guards from spec "Safety guards" (dirty tree, upstream ≠ `aaif-goose/goose`, origin not the fork, today's sync branch exists, local `platform` ≠ `origin/platform`). Verify: test cases 2.1–2.3 pass.
- [x] 1.2 Implement `--check`: fetch, behind/ahead counts, files changed on both sides since the merge base; exit 0 / 10. Verify: test cases for "behind" and "up to date" pass.

## 2. Tests (fixture repos, no network)

- [x] 2.1 Create `scripts/platform/tests/upstream-sync.test.sh` per design D-E with a fixture builder (fake upstream, fork, clone in `mktemp -d`, remotes as local paths) and an `UPSTREAM_SYNC_ALLOW_ANY_UPSTREAM`-style test hook only if needed to accept the fixture URL; the hook must not be reachable from the default code path in real use (document it in the script header).
- [x] 2.2 Guard cases: dirty tree, wrong upstream, existing sync branch → exit 2, no branch created.
- [x] 2.3 Check cases: behind (exit 10, counts, shared-file list) and up to date (exit 0).

## 3. Prepare, conflicts, continue, abort

- [x] 3.1 Prepare mode per D-A/D-B: branch `sync/upstream-YYYYMMDD` from `platform`, merge `upstream/main` with per-command rerere, merge commit message from D-B. Verify test: clean merge → parents = platform tip + upstream tip; `platform` unchanged.
- [x] 3.2 Conflict handling per D-C: exit 3, conflicted merge left in place, report lists files as shared / fork-owned. Verify test: a shared-file conflict is classified as shared and no merge commit exists.
- [x] 3.3 `--continue`: refuse with conflict markers or unmerged paths; else commit and update the report. `--abort`: abort merge, delete sync branch, return to the starting branch. Verify tests for both.
- [x] 3.4 Report per D-D and spec "Sync report and shipping route": range, fork files touched by upstream, conflicts/resolution, next verification command, protected-path detection and shipping route. Verify test: a fixture where upstream changes `.github/workflows/x.yml` → report says ship with `scripts/platform/ship.sh` from the architect's terminal.
- [x] 3.5 Assert in every test that no push happened (fixture remotes' refs unchanged). `shellcheck scripts/platform/upstream-sync.sh scripts/platform/tests/upstream-sync.test.sh` clean; `bash scripts/platform/tests/upstream-sync.test.sh` all pass.

## 4. Runbook and README

- [x] 4.1 Write `docs/upstream-sync.md` (English): cadence (from Q3), prerequisites (`allowed_domains: github.com`), steps check → prepare → resolve (factory round, rule from D-C) → `run-change.sh --full` against the baseline → ship (route from the report) → merge with "Create a merge commit" (reason from D-A) → delete sync branch; rollback with `git revert -m 1`; troubleshooting. Verify: covers every point of spec "Verified before merge".
- [x] 4.2 Add one entry for `upstream-sync.sh` to `scripts/platform/README.md` (Spanish, like the rest of the file), noting it runs inside the sandbox and never pushes.

## 5. Verification

- [ ] 5.1 Self-check against every scenario of `specs/upstream-sync/spec.md`; `git diff --stat platform` shows only the files in Scope.
- [ ] 5.2 Dry run against the real repo: `scripts/platform/upstream-sync.sh --check` prints the real drift (≈41 behind) and exits 10; no branch created.
- [ ] 5.3 Evaluator (different model) checks the spec scenarios against the code and tests; result in `evaluation.md`.

## Workflow follow-up

- Ship this change with `scripts/platform/ship.sh --watch` from the architect's terminal (protected path), merge with a merge commit.
- First real sync with the merged script as its own PR (`sync/upstream-YYYYMMDD`), full gate, architect merges.
- `/opsx:archive`.
