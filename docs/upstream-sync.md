# Upstream sync runbook

How the fork's `platform` branch is kept in sync with upstream `aaif-goose/goose` `main`.

- **Cadence:** weekly, run when the architect says "sync" in a thread (the first
  2–3 syncs are done by hand to learn the conflicts; automation is deferred debt).
- **Strategy:** merge `upstream/main` into a dedicated branch `sync/upstream-YYYYMMDD`
  created from `platform`, then open a PR into `platform` and merge it with a merge
  commit. Never rebase (design D-A).
- **Tool:** `scripts/platform/upstream-sync.sh`, run **inside the sandbox**. It
  fetches and commits locally but **never pushes** and **never changes** `platform`
  or `main`. All of this file's steps are about the sync; a separate PR merges this
  change itself.

## Prerequisites

- Remotes configured by `scripts/platform/setup-once.sh`: `origin` = the fork
  (`…/goose_platform`), `upstream` = `aaif-goose/goose` (read-only).
- Sandbox network: `allowed_domains: github.com` so the script can `git fetch`.
- A clean work tree (no uncommitted tracked changes) and local `platform` in sync
  with `origin/platform`. The script refuses to run otherwise.

## Script modes and exit codes

```
upstream-sync.sh [--check | --continue | --abort] [--upstream-ref upstream/main] [--base platform] [--report PATH]
```

| Mode        | What it does |
|-------------|--------------|
| `--check`   | Read-only drift report (behind/ahead counts, files changed on both sides). |
| *(default)* | Prepare: create `sync/upstream-YYYYMMDD` from `platform` and merge `upstream/main`. |
| `--continue`| After resolving conflicts, commit the merge and update the report. |
| `--abort`   | Abort the merge, delete the sync branch, return to the starting branch. |

Exit codes: `0` ok / up to date, `10` behind (`--check` only), `3` conflict,
`2` usage or guard failure, `1` unexpected error.

## Steps

1. **Check.** `scripts/platform/upstream-sync.sh --check` prints how far `platform`
   is behind and ahead of upstream and which files both sides changed since the
   merge base. Exit `10` means behind; exit `0` means up to date (stop here).

2. **Prepare.** `scripts/platform/upstream-sync.sh` (no flags) creates
   `sync/upstream-YYYYMMDD` from `platform` and merges `upstream/main` into it with
   a merge commit (`Merge upstream aaif-goose/goose main (<sha>) into platform`).
   rerere is enabled per command so recorded resolutions in `.git/rr-cache` help the
   next sync but are never auto-staged. A clean merge writes the sync report and
   exits `0`.

3. **Resolve (factory round).** If the merge exits `3`, the conflicted merge is left
   on the sync branch and the report lists each conflicted file as **shared**
   (upstream and the fork both changed it) or **fork-owned** (a fork-only path
   upstream started touching). Resolve in a factory round (opencode) on the sync
   branch with one rule: **keep upstream's behavior and re-apply the fork's change on
   top**; any deviation is written in the report. Never blanket-resolve with
   `-X ours` / `-X theirs`.

4. **Continue.** `scripts/platform/upstream-sync.sh --continue` refuses unless the
   current branch is the recorded sync branch, and while conflict markers (staged
   or unstaged) or unmerged paths remain (`git ls-files -u`, a staged-marker scan,
   `git diff --check`); otherwise it creates the merge commit and updates the
   report with how each file was resolved. To bail out instead, `--abort` drops the
   branch and returns to the starting branch.

5. **Gate.** Run the factory full gate against the baseline
   (`run-change.sh --full`). **Do not merge until it passes with no new failures**
   against `fabrica/baseline-failures.txt`; new failures block the sync PR (record
   as DT or fix on the sync branch).

6. **Ship.** Follow the route printed in the report's "Shipping route" section. If
   the sync branch changes a protected path (`.github/`, `.claude/`, `.githooks`,
   `scripts/platform/`, a `CODEOWNERS` file), ship it yourself from your own
   terminal with `scripts/platform/ship.sh --watch`; otherwise the ship-agent can
   ship it.

7. **Merge.** Open the PR into `platform` and merge with **"Create a merge commit"**
   (`gh pr merge --merge` / `ship.sh --auto-merge`). Do not squash or rebase: a
   squash or rebase merge would drop the link to upstream history and make the next
   sync re-conflict (design D-A).

8. **Delete the sync branch.** After the merge, delete `sync/upstream-YYYYMMDD`
   locally and on the fork.

## Sync report

Each prepared sync writes `scripts/platform/upstream-sync.sh`'s report to
`.handoff/upstream-sync/sync-YYYYMMDD.md` (untracked and ignored, so syncs add no
noise to the tree). It lists the upstream commit range merged, the fork files
upstream touched, conflicts and their resolution, the verification command to run
next, and the protected-path/shipping-route decision. Copy the final report into the
sync PR body.

## Rollback

To undo a merged sync, revert the merge commit on a branch and PR it (no force-push,
`platform` and `main` are protected):

```
git switch -c revert/sync-YYYYMMDD platform
git revert -m 1 <merge-commit>
# ship and merge the revert PR with a merge commit
```

## Troubleshooting

- **"work tree has uncommitted tracked changes"** — commit or stash first.
- **"upstream remote is …" / "no 'upstream' remote"** — run
  `scripts/platform/setup-once.sh` to configure `upstream = aaif-goose/goose`.
- **"origin … is not the fork"** — `origin` must be the fork (`…/goose_platform`),
  fetch and push URLs equal.
- **"local 'platform' … differs from origin/platform"** — update local `platform`
  from the fork first; the script never moves `platform` on its own.
- **"branch 'sync/upstream-YYYYMMDD' already exists"** — an earlier sync is still in
  progress; run `--continue` or `--abort`, or retry on a fresh date.
- **Conflict keeps happening in `crates/goose/src/agents/services.rs`** — that is
  expected: the fork registers the audit inspector there. Keep the fork's edit there
  minimal; rerere remembers the resolution and the report flags it.
