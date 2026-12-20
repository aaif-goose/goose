# Proposal

## Why

The fork's branch `platform` was cut from upstream `aaif-goose/goose` `main` on 2026-12-16 and has not been synced since: on 2026-12-20 upstream `main` is 41 commits ahead and `platform` carries 24 commits of its own. Path v3 (phase F0) asks for a weekly sync with upstream, run by the agents and approved by the architect, but there is no script or runbook, so every sync would be improvised and conflicts with the fork's own changes would be resolved ad hoc.

## What Changes

- New script `scripts/platform/upstream-sync.sh` (bash), run inside the Claude Code sandbox, with modes:
  - `--check`: fetch upstream, report how far `platform` is behind/ahead and which files both sides changed since the merge base (likely conflicts). Read-only.
  - default (prepare): create branch `sync/upstream-YYYYMMDD` from `platform` and merge `upstream/main` into it; on conflict, stop and write a conflict report; never auto-resolve.
  - `--continue` / `--abort`: finish or drop a sync after conflicts are resolved.
- The script never pushes, never changes `platform` or `main`, and refuses to run if `upstream` is not `aaif-goose/goose` or the work tree is dirty.
- A sync report (Markdown) per run: upstream range merged, conflicts and how they were resolved, files of the fork touched by upstream, and whether the sync branch touches paths the ship-agent refuses (`.github/`, `scripts/platform/`, ...), which decides how it is shipped.
- New runbook `docs/upstream-sync.md`: weekly cadence, steps (check → prepare → resolve → gate `run-change.sh --full` → ship → merge with a merge commit), conflict policy and rollback.
- A bash test script with throwaway fixture repos (no network) covering clean merge, conflict, continue, abort and the guards.

No Rust, TypeScript or Cargo changes. Not breaking.

## Capabilities

### New Capabilities
- `upstream-sync`: how the fork's `platform` branch is kept in sync with upstream `aaif-goose/goose`: check, prepare, conflict handling, verification and shipping rules.

### Modified Capabilities
<!-- none -->

## Impact

- Files: `scripts/platform/upstream-sync.sh`, `scripts/platform/tests/upstream-sync.test.sh`, `scripts/platform/README.md` (one entry), `docs/upstream-sync.md`, `openspec/changes/add-upstream-sync/`.
- Shipping: `scripts/platform/` is a protected path for the ship-agent (D-44), so this change and any sync branch that brings upstream `.github/` changes are shipped by the architect with `scripts/platform/ship.sh` from his own terminal (see design Q2).
- Out of scope: running the first real sync (it is the verification step after this change merges, as its own PR); GitHub Actions workflows; changing the ship-agent; any goose code.
- Sources: Pro Git, "Rebasing — The Perils of Rebasing" (https://git-scm.com/book/en/v2/Git-Branching-Rebasing); GitHub Docs, "Syncing a fork" (https://docs.github.com/en/pull-requests/collaborating-with-pull-requests/working-with-forks/syncing-a-fork); git-rerere docs (https://git-scm.com/docs/git-rerere); path v3 F0 change 3.
