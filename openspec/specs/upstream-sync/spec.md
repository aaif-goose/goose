# upstream-sync Specification

## Purpose

Keep the fork's `platform` branch in sync with upstream `aaif-goose/goose` `main` in a repeatable, reviewable way that never rewrites published history and never pushes on its own.

## Requirements

### Requirement: Drift check
The sync tool SHALL offer a read-only check that fetches upstream and reports how many commits `platform` is behind and ahead of upstream `main`, and the files changed on both sides since their merge base.

#### Scenario: Platform is behind upstream
- **WHEN** the check runs and upstream `main` has commits not in `platform`
- **THEN** it prints the behind and ahead counts and the list of files changed on both sides, changes no branch, and exits with a distinct non-zero "behind" status

#### Scenario: Platform is up to date
- **WHEN** the check runs and every upstream `main` commit is already in `platform`
- **THEN** it reports "up to date" and exits 0

### Requirement: Sync by merge on a dedicated branch
The sync tool SHALL integrate upstream by merging upstream `main` into a new branch `sync/upstream-YYYYMMDD` created from `platform`. It SHALL NOT rebase, SHALL NOT modify `platform` or `main`, and SHALL NOT push any ref.

#### Scenario: Clean merge
- **WHEN** a sync is prepared and the merge has no conflicts
- **THEN** branch `sync/upstream-YYYYMMDD` exists with a merge commit whose parents are the `platform` tip and the upstream `main` tip, `platform` is unchanged, and a sync report is written

#### Scenario: No push
- **WHEN** any mode of the sync tool runs
- **THEN** no `git push` is executed and no remote ref changes

### Requirement: Conflicts stop the sync
On merge conflicts the sync tool SHALL stop, leave the conflicted merge on the sync branch, and write a conflict report that lists every conflicted file classified as fork-owned (a path only the fork changed) or shared (an upstream file the fork also modifies). It SHALL NOT resolve conflicts automatically with a blanket strategy (for example `-X ours` or `-X theirs`).

#### Scenario: Conflict in a shared file
- **WHEN** upstream and `platform` both changed the same lines of a file
- **THEN** the tool exits with a distinct "conflict" status, the report lists the file as shared, and no merge commit is created

#### Scenario: Continue after resolution
- **WHEN** conflicts were resolved and the continue mode runs
- **THEN** it refuses if any conflict markers or unmerged paths remain; otherwise it creates the merge commit and updates the report with how each file was resolved

#### Scenario: Abort
- **WHEN** the abort mode runs during a conflicted sync
- **THEN** the merge is aborted, the sync branch is deleted, and the tool returns to the branch it started from

### Requirement: Safety guards
The sync tool SHALL refuse to run when the work tree has tracked changes, when the `upstream` remote is not `aaif-goose/goose`, when `origin` is not the fork, or when the sync branch for today already exists.

#### Scenario: Dirty work tree
- **WHEN** a prepare runs with uncommitted tracked changes
- **THEN** it exits non-zero without creating a branch

#### Scenario: Wrong upstream
- **WHEN** the `upstream` remote points anywhere other than `aaif-goose/goose`
- **THEN** it exits non-zero before fetching

### Requirement: Sync report and shipping route
Each prepared sync SHALL produce a Markdown report with the upstream commit range merged, the fork files that upstream touched, the conflicts and their resolution, the verification command to run next, and whether the sync branch changes paths the ship-agent refuses, stating the shipping route that applies.

#### Scenario: Upstream changed protected paths
- **WHEN** the sync branch differs from `platform` under `.github/`, `.claude/`, `.githooks`, `scripts/platform/` or a `CODEOWNERS` file
- **THEN** the report says the branch must be shipped by the architect with `scripts/platform/ship.sh` from his own terminal, not through the ship-agent

### Requirement: Verified before merge
A sync branch SHALL be merged into `platform` only after the factory's full gate passes on it with no new failures against the baseline, and only through a pull request merged with a merge commit (not squash, not rebase), approved by the architect.

#### Scenario: Runbook states the merge rule
- **WHEN** the runbook is read
- **THEN** it states the full-gate requirement, the merge-commit rule with its reason, the weekly cadence and the rollback steps
