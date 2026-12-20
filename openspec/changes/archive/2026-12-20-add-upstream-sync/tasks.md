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

- [x] 5.1 Self-check against every scenario of `specs/upstream-sync/spec.md`; `git diff --stat platform` shows only the files in Scope.
- [x] 5.2 Dry run against the real repo: `scripts/platform/upstream-sync.sh --check` prints the real drift (≈41 behind) and exits 10; no branch created.
- [x] 5.3 Evaluator (different model) checks the spec scenarios against the code and tests; result in `evaluation.md`.

## Workflow follow-up

- Ship this change with `scripts/platform/ship.sh --watch` from the architect's terminal (protected path), merge with a merge commit.
- First real sync with the merged script as its own PR (`sync/upstream-YYYYMMDD`), full gate, architect merges.
- `/opsx:archive`.

## 6. Fix round 1 (Kimi round 1 + security review)

Edit only `scripts/platform/upstream-sync.sh`, `scripts/platform/tests/upstream-sync.test.sh`, `docs/upstream-sync.md` (if behavior described changes) and tick boxes here. Add a failing test first for each item, then fix. Findings are in `evaluation-round1.md` (section "Defectos").

- [x] 6.1 (high) `--continue` must refuse unless the current branch is the sync branch recorded in the state file (and `MERGE_HEAD` exists); never commit on `platform`, `main` or any other branch. Test: start a conflicted sync, switch-simulate by checking state on another branch → exit 2, no commit.
- [x] 6.2 (high) `--continue` must detect conflict markers that are already staged: scan the staged content of every file that was conflicted (from the state file) and of `git diff --cached --name-only`, for lines starting with `<<<<<<< `, `=======` (exact line), `>>>>>>> `; refuse with exit 2 and list the files. Test: resolve by `git add` with markers left in → refused, no merge commit.
- [x] 6.3 (medium) Continue/abort must not depend on today's date: prepare writes a single state file at a fixed path (`.handoff/upstream-sync/state`) with sync branch, starting branch, report path, upstream sha and the conflicted-file list; continue/abort read only that file. Abort deletes exactly the recorded branch and returns to the recorded starting branch. Test: fake a different date between prepare and continue/abort (e.g. an env override of the date used only for the branch name) → both still work and the report keeps the conflict list.
- [x] 6.4 (medium) Origin guard: accept only GitHub remotes whose owner/repo is exactly `jestebanvelasquez/goose_platform` (case-insensitive; https or ssh forms), fetch and push URLs alike; local paths only via the existing test hook. Test: `other/goose_platform` and `/tmp/x/goose_platform` → exit 2.
- [x] 6.5 (medium) Distinguish merge failures: after a failed `git merge`, return 3 only if there are unmerged paths; otherwise abort the merge if one is in progress, print the git error and return 1. Test: a failing pre-merge condition without conflicts (e.g. untracked file that the merge would overwrite) → exit 1, not 3.
- [x] 6.6 (security + low) Never word-split path lists: read every git path list with `git -c core.quotePath=false ... -z` and `while IFS= read -r -d '' p`. Protected-path detection must fail closed: a path that cannot be parsed, is empty, or starts with `"` counts as protected. Test: upstream adds `.github/work flows/a b.yml` and a file with a space outside protected paths → report lists both correctly and says ship from the architect's terminal.
- [x] 6.7 (low) Fixtures set `protocol.file.allow=always` per command (`git -c`), per design D-E; options without a value (`--report`, `--base`, `--upstream-ref`) exit 2 with a usage message. Tests for both.
- [x] 6.8 `shellcheck` clean on both scripts and `bash scripts/platform/tests/upstream-sync.test.sh` all pass; paste the final pass/fail counts into this task line. → `pass: 105  fail: 0`; shellcheck exit 0.

## 7. Fix round 2 (first real run, after PR #2 merged)

Found when running `--check` for the first real sync: on macOS the script runs under `/bin/bash` 3.2, which has no associative arrays. `shared_files_nul` and `dedupe_nul` use `local -A`, fail inside process substitution, and return nothing: the shared-file list is always empty and protected-path detection fails open; then `print_indented "${sh_files[@]}"` dies with "unbound variable" under `set -u` (bash 3.2 treats an empty array as unset). Under `/bin/bash` the test suite gives 97 pass / 8 fail. Edit only `scripts/platform/upstream-sync.sh`, `scripts/platform/tests/upstream-sync.test.sh` and tick boxes here.

- [x] 7.1 Make both scripts bash 3.2 compatible: no `local -A`/`declare -A`, `mapfile`, `readarray`, `${x,,}`/`${x^^}`, `|&`, `;&`, negative array indexes; every expansion of a possibly empty array is safe under `set -u` (e.g. `${arr[@]+"${arr[@]}"}`). Keep paths NUL-safe (no word-splitting): e.g. compute shared files by sorting both NUL lists (`sort -z`) and `comm -12 -z` is NOT portable on macOS — prefer a pure-bash membership check over a newline-free temp file per list, or `git diff -z` + `grep -Fxz` if available on macOS; verify on macOS.
- [x] 7.2 Protected-path detection must fail closed if any helper fails (check exit codes of every pipeline/process substitution that feeds it; on failure treat the branch as protected and print an error).
- [x] 7.3 Tests run the script with `/bin/bash` explicitly (macOS system shell) and the test file itself must run under `/bin/bash`; add a test where upstream and platform share no files (check mode prints "files changed on both sides (0)" and exits 10, no "unbound variable"); add a test asserting the shared list contains a file both sides changed.
- [x] 7.4 `shellcheck` clean on both scripts; `/bin/bash scripts/platform/tests/upstream-sync.test.sh` and `/opt/homebrew/bin/bash scripts/platform/tests/upstream-sync.test.sh` both all pass; paste both counts here. → `/bin/bash`: `pass: 113  fail: 0`; `/opt/homebrew/bin/bash`: `pass: 113  fail: 0`; shellcheck exit 0.
