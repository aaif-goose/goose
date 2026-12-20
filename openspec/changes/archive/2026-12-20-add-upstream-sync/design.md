# Design

## Context

- `origin` = fork `jestebanvelasquez/goose_platform`, `upstream` = `aaif-goose/goose`. `platform` is the fork's integration branch; it is public, protected (no force-push, no delete, Platform CI required: `scripts/platform/protect-branches.sh`) and was cut from upstream `main` (merge base `aef2817a3`, 2026-12-16).
- Upstream release tags (`v1.6x.0`) live on release branches, not on `main`: `v1.64.0` is not an ancestor of `upstream/main` (checked 2026-12-20). The fork follows `main`.
- Files changed by both sides today: `crates/goose/src/agents/services.rs` (the fork registers the audit inspector there). Fork-only paths: `openspec/`, `docs/threat-model.md`, `scripts/platform/`, `.github/workflows/platform-ci.yml`, `crates/goose/src/security/audit_inspector.rs`, one line in `crates/goose/src/security/mod.rs`.
- Upstream regularly changes `.github/workflows/*` (3 files in the current 41-commit range). The ship-agent refuses branches that touch `.github/`, `.claude/`, `.githooks`, `scripts/platform/` or `CODEOWNERS` (`fabrica/ship-agent/ship-agent.sh::is_protected_path`, D-44).
- The sandbox can fetch from GitHub (with `github.com` allowed) and commit locally, but cannot write `.git/config` and cannot push (global pre-push hook + D-28). `scripts/platform/lib.sh::require_human` blocks the push scripts when `CLAUDECODE` is set; the sync script must run *inside* the sandbox, so it does not call `require_human`.

## Goals / Non-Goals

Goals: one command for each step of a sync; conflicts surfaced, classified and resolved explicitly; nothing reaches `platform` without the full gate and the architect's merge.

Non-Goals: scheduled/automatic syncs (see Q3); GitHub Actions; changing the ship-agent; syncing release branches or tags; resolving conflicts inside the script.

## Decisions

### D-A Merge, not rebase (Q1 a)
Merge `upstream/main` into `sync/upstream-YYYYMMDD` (created from `platform`), PR into `platform`, merged with a merge commit. Rebasing `platform` onto upstream rewrites published history and needs a force-push, which branch protection forbids; Pro Git: "Do not rebase commits that exist outside your repository and that people may have based work on." A squash or rebase merge of the sync PR would drop the link to upstream history and make the next sync re-conflict, so the runbook requires "Create a merge commit" (`ship.sh --auto-merge` already uses `gh pr merge --merge`).

### D-B Script modes and exit codes
`scripts/platform/upstream-sync.sh [--check | --continue | --abort] [--upstream-ref upstream/main] [--base platform] [--report PATH]`.
- Exit codes: 0 ok / up to date; 10 behind (check only); 3 conflict; 2 usage or guard failure; 1 unexpected error.
- Fetch: `git fetch --no-tags upstream main` and `git fetch origin platform` (the runbook gives the `allowed_domains`). Uses local `platform` and fails if it differs from `origin/platform`.
- rerere is enabled per command (`git -c rerere.enabled=true -c rerere.autoupdate=false merge ...`) because the sandbox cannot write `.git/config`; recorded resolutions in `.git/rr-cache` help the next sync but are never auto-staged.
- Merge commit message: `Merge upstream aaif-goose/goose main (<short-sha>) into platform` plus the upstream range.

### D-C Conflict classification
For each conflicted path: **shared** if upstream and the fork both changed it since the merge base; **fork-owned** otherwise (fork-only path that upstream started touching). The report lists both groups with the hunks' line counts. Resolution happens in a factory round (opencode) on the sync branch, guided by one rule: keep upstream's behavior and re-apply the fork's change on top; any deviation is written in the report. `--continue` checks `git diff --check` and `git ls-files -u` before committing.

### D-D Report location
Default report path: `.handoff/upstream-sync/sync-YYYYMMDD.md` (untracked, already ignored like other `.handoff/` files); the runbook copies the final report into the sync PR body. Not committed to `platform` so syncs do not add noise to the tree.

### D-E Tests
`scripts/platform/tests/upstream-sync.test.sh`: builds a fake upstream, fork and clone with `git init` under `mktemp -d` (no network, remotes are local paths with `protocol.file.allow=always` set per command), and asserts exit codes, branches, parents of the merge commit, report contents and that `platform` never moves. Runs with `bash`, checked with `shellcheck`.

## Open questions (architect decides)

- **Q1 Strategy.** (a) Merge upstream into a sync branch + PR merged with a merge commit *(recommended: no force-push on protected `platform`, history preserved; Pro Git "The Perils of Rebasing", GitHub Docs "Syncing a fork")*; (b) rebase `platform` onto upstream (path v3 wording; linear history, but force-push on a public protected branch and every sync rewrites the fork's 24 commits); (c) rebase a copy and keep `platform` as is (history diverges, two lines to maintain).
- **Q2 Where the script lives and how it ships.** (a) `scripts/platform/upstream-sync.sh`; this PR, and sync PRs that bring upstream `.github/` changes, are shipped by you with `scripts/platform/ship.sh --watch` from Terminal.app *(recommended: fork automation lives together and protected paths always get your hands; source: D-44 protected paths)*; (b) put it in `scripts/sync/` so the ship-agent can send it (but sync PRs with `.github/` changes still need your terminal); (c) put it in the fabrica repo (`h-e-owner-fabrica`) and keep only the runbook in the fork.
- **Q3 Cadence and trigger.** (a) Weekly, run when you say "sync" in a thread; `--check` exit codes make it schedulable later *(recommended: first 2–3 syncs by hand to learn the conflicts; debt DT for automating)*; (b) a weekly local scheduled task that runs `--check` and, if behind, prepares the branch and sends you the ship command; (c) a GitHub Action cron that only reports drift (needs `.github/`, and `GITHUB_TOKEN` cannot push workflow-file changes, so it cannot open the sync PR itself).

## Decisions taken

- Q1: (a) merge upstream `main` into `sync/upstream-YYYYMMDD`, PR merged with a merge commit. Architect, 2026-12-20.
- Q2: (a) `scripts/platform/upstream-sync.sh`; shipped by the architect with `scripts/platform/ship.sh` from his terminal. Architect, 2026-12-20.
- Q3: (a) weekly, run on the architect's request; `--check` exit codes keep it schedulable later. Architect, 2026-12-20.

## Risks / Trade-offs

- [Upstream conflicts in `services.rs` every sync] → keep the fork's edit there minimal; rerere remembers resolutions; report flags it.
- [Upstream adds failing tests or changes the baseline] → full gate compares against `fabrica/baseline-failures.txt`; new failures block the sync PR and are recorded as DT or fixed in the sync branch.
- [Large upstream ranges are hard to review] → weekly cadence keeps ranges small; the report lists fork files upstream touched.
- [Sync PRs need the architect's terminal when upstream touches `.github/`] → accepted for now; a ship-agent rule for "upstream-verbatim" protected changes is a possible follow-up (proposed DT).

## Migration Plan

Additive. Rollback of a merged sync: `git revert -m 1 <merge-commit>` on a branch + PR (no force-push); the runbook documents it.
