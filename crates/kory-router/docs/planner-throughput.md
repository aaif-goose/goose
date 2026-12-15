# Durable planner progress

All new fields default when loading older runs. Ordinary loading retains its policy
snapshot. Explicit `implement` after a completed drain and ended attempts refreshes
skills, retaining prior snapshots. Adoption preserves releases, recovery, observations
and policy history; retrying a partial adoption preserves newer destination progress.
An explicit `implement` in a new session may also adopt a paused run after every
attempt ended and its owner stopped. Ordinary session loading never resumes it.
No API grants deployment authority.

For a work census, use `planner_workflow` with `action: "status"` and
`works_only: true`. Follow `next_offset` until it is null. This pages only visible
matching work records, without repeating run-wide input, wake, release and capacity
histories. Use `work_id` for one work's full scope and handoff; normal status retains
the run-wide view. Worker queries remain restricted to their own assignment.

Adoption and explicit implementation after a completed drain mark unfinished allocated works
`reconciliation.required`. The affected assignment cannot dispatch before this custody pass;
independent admissions, capacity wakes and release/audit wakes continue. Source ownership,
dependency and hold checks still apply; a missing recovery workspace never freezes the whole
queue. Parent `reconcile {key, work, source_revision, evidence}` supplies
the complete current WorkSpec (same admitted plan), a full source commit already in its
restored workspace HEAD, and evidence paths. It requires an ended/dead attempt, preserves prior
specs, fences the old child and invalidates stale acceptance. Dispatch and artifacts check the
source ancestry again. Both fresh and continued prompts include current scope and custody.
Never treat a checkpoint note or copied files as an updated assignment.

A duplicate v2 admission names a nonretired matching identity ahead of retired
predecessors. Reconcile that identity for a bounded correction; finished
work can reopen while its prior release remains frozen, retaining the prior
completion and release checkpoints. A retired-only match remains refused and
requires inspecting its successor custody; retirement itself cannot be reopened.

For unfinished work, a disposed, abandoned or replaced release is historical membership.
The parent can reconcile custody after the old attempt ends if the WorkSpec is
unchanged and the preserved revision is still the exact clean worktree HEAD and
origin branch tip. Any membership in an open or unreplaced failed round blocks this path.
Reconciliation leaves release checkpoints and proof receipts intact.

Parent `retire {key, work_id, reason, evidence}` is a terminal disposition for obsolete work,
not successful integration. It requires an ended attempt, no membership in an active release
(one not disposed, abandoned or replaced) and a host response `{"verified_action":"retire"}` after checking the trusted assignment and parent
takeover evidence. Chordzy permits only obsolete release/prod-smoke workers. The router retains
source/evidence, clears retry/recovery wakes and never creates an integration receipt or deletes
the worktree. Release proof obligations remain with the parent.

Works never own files. Live works may change the same files at once, and each
worker reconciles its own branch with its base before handing back; a legacy
`owned_paths` key is accepted and ignored. `dependencies` requires
integration. `ready_dependencies` maps work IDs to exact accepted SHAs, which callers
merge, qualify and carry in the release. Artifact `integration_requirements` maps
receipt keys to release-owned recipes. Acceptance may precede these proofs; integration
requires every key. `unresolved` blocks acceptance. Identical packet replay preserves
review/receipts; changes invalidate them.

Worker dispatch and follow-up context, and targeted `status` reads, expose
`related_ready_sources`: other same-plan accepted or finished heads whose review
matches the artifact revision and whose attempt has ended. Scope, changed paths
and evidence let a repair discover already-qualified work before recreating it.
The `selected` flag reflects the assignment's existing `ready_dependencies`;
discovery never selects or merges a head. Unselected applicable source still needs
parent reconciliation. Queue reads stay compact; unrelated, unreviewed, active and
integrated work is excluded.

Parent `finalize {key, work_id, receipt}` requires an ended accepted attempt and clean
exact worktree. The configured integrate-check host receives the trusted assignment,
verifies custody/resources and returns exit 0 with `{"verified_action":"finalize"}`.
An old host's bare exit 0 is refused. Otherwise use the child finished path.

## Release checkpoints

Parent `release {key, release_id, checkpoint}` records stage, full revision and evidence.
Selection also contains nonempty works (work IDs → finished accepted SHAs); a repair
selection may name replaces (an unreplaced failed release). Later stages omit those fields.

If a merge reorder changes only the commit ID, repeat `selected` under a fresh operation
key for the same release before `candidate-passed`. Change only the revision to the
actual remote staging tip. Preserve the original evidence and add the new selection
marker to its file. Both commits must have identical trees and staging must carry
every selected head and reviewed dependency. Selection authority and repository
checks run again. Both selections remain in history and subsequent checkpoints
must use the corrected candidate until the production merge.

Batching excludes finished revisions already contained in the repository's actual
`origin` staging branch. Selection reads its remote tip once and verifies ancestry
using local Git objects; it neither fetches nor writes refs. Missing remote/object
data, timeouts and failed ancestry checks leave heads waiting. This exemption only
prevents redundant source selection: it never integrates a work, clears owed proofs,
qualifies a failed/unchecked selection or bypasses the trusted release host.

Before a new selection, the same configured integrate-check host receives
`action: release-selection-check`, session id, ledger revision, release id,
checkpoint, durable human/repair input provenance (including withdrawal), and
reviewed source dependency maps, admitted plan paths, artifact revisions and the
existing verified `execution_context`. The latter is derived from the original
human implementation command and durable command ledger, never caller evidence.
`selected_works` contains the existing durable Work records for only the selected IDs,
including their artifact checks, unresolved scope, integration proof recipes and accepted
review. This lets repository policy distinguish outstanding requirements from completed
evidence. These records come from router state, never a caller-supplied completion assertion;
they do not themselves qualify a plan or satisfy any of its outstanding proofs.
For an older live owner, the installed CLI's `state-query v1 planner-works` reads these
same existing records without restarting that owner. The host supplies the session,
minimum observed ledger revision and selected work IDs; absent work or older state refuses.
The host must still match artifact revisions to its original selection request.
It must explicitly return
`verified_action: release-selection-check`. An active repair hold must be checked
even if the caller omitted it; an older/unavailable host fails closed.
The reply may supply `release_batch_target`, a positive integer controlling the
minimum batch fill when other finished heads wait. Without it, the target remains
twelve. This is repository policy from the configured host, never caller evidence;
for example a repository admitting one proven head at a time returns one. It is
not a maximum or a qualification waiver: permitted riders may accompany that head,
and exact finished revisions, dependencies, holds and every release gate still apply.
Malformed values fail closed. The host's final release check retains repository
admission authority; reducing the target cannot itself admit or deploy anything.
The host may return `selection_attestation` containing `session_id`, `run_revision`,
`release_id`, `candidate`, `hold_input_id`, `human_input_id`, `repairs` and `allowed`
(both work-to-full-SHA maps). This is host output only, never a planner argument.
The host verifies the originating human invocation, active unchanged hold and exact
authorized repair scope. The router independently verifies durable human provenance,
non-withdrawal, all identity/revision bindings and that `allowed` equals the repairs'
qualified reviewed dependency closure and the selected works. A valid attestation
exempts only ordinary batch fill; every other gate and final release host check runs.
Absent, stale, malformed or model-forged authority grants no exemption. Evidence
`repair-hold` names the attested hold input. Hosts must explicitly refuse a hold whose
actual originating authority cannot be verified; quoted instructions and agent-origin
transport are not authority. No current-session activation is implied by this contract.
Repository enforcement policy may use the already admitted human implementation
scope to restrict selection to a hold's owning guide and reviewed dependencies;
this does not require a new human command naming exact revisions. The host must
refuse absent execution provenance, out-of-scope or unadmitted work and mismatched
revisions. Repeated receipts for the same unchanged hold are one restriction, not
independent authorizations. Such policy cannot admit work or waive qualification.

| Ordered stage | Evidence key |
|---|---|
| selected | selection |
| candidate-passed | candidate-build |
| staging-deployed | staging-rollout |
| staging-passed | staging-smoke |
| production-merged | production-pr |
| production-deployed | production-rollout |
| production-passed | production-smoke |
| disposed | disposition-commit |

A nonterminal stage can become failed with failure evidence. Failed candidates never
advance; select a repair. Dropped heads remain owed and still require passing proof.
A candidate not yet merged to production may be abandoned with abandonment evidence
to free staging for an isolated repair if preceding production fails. Its work stays
unfinished. A production-merged candidate cannot be abandoned.
The staging lane reopens at production merge; the next production merge waits for the
previous pass. Revision changes only at production merge. Disposed requires all selected
integration receipts. Each transition needs the integrate-check host, which receives
release_record including guide paths, checks real repository proof and returns exit 0
with `{"verified_action":"release"}`. Missing, crashed and old hosts cannot record it.
Replays are idempotent; selected work integration names its passing release-round.

## Observations and progress

### Messages from a local monitor

`router-acp send-input --session <router-id> --cwd <checkout> --id <stable-id>
--message-file <UTF-8-file>` queues a correction for a running parent (`planner-input`
is its older name; a session without a planner run takes the same command through
its own per-session queue instead, see the README). Use `-` for
stdin, or `--status` instead of `--cwd`/`--message-file` to read its receipt. The
optional `--state` points to the normal state-layout root, not a shard. The command
uses StateStore and revision-checked writes to the existing FIFO input queue; it
does not launch an adapter, take over ownership, interrupt a turn, or read provider
credentials. Existing routers that support queued parent input deliver it at the
next idle opportunity, ahead of ordinary wakes. Approval waits remain effective.
The active router tries to steer queued agent input into its own running turn. If
the adapter declines, it uses normal preemption to create that idle opportunity,
preserving the interrupted wakes and prioritizing any queued operator input.
Once delivery starts, an agent-origin correction is router-owned: live operator
input can steer it, or cancel it when steering is unavailable. An interrupted
correction stays queued for redelivery after the operator's turn. Actual operator
turns remain protected and preserve their FIFO queue behavior.

Messages are explicitly agent-origin and cannot authorize new scope, change phase,
resume a paused run, or acknowledge an operator decision. Sending requires an exact
checkout match and a running run with a live owner. Reuse an id when retrying an
uncertain submission: identical content returns its existing receipt even after
delivery; changed content with that id fails. Send a new correction with a new id.
Output contains only metadata, never the message or other conversation contents.
`queued`, `delivered`, and `acknowledged` are separate facts; acknowledgment does
not prove the requested code or release completed. A dead owner after enqueue
leaves the message durable for the normal adoption path. Maximum message size is
64 KiB. The command relies on local state-file permissions, like `adopt-run`.

Audit requests carry releases and previous observations. Hosts may return up to 128
observations: stable IDs → `{revision, reference, state, evidence}` with a full SHA and
pending/passed/failed/unknown state. Unchanged values produce no new wake. Changes
coalesce by target. Operator input leads delivery, then release/observations, recovery,
other work and routine reminders. Conversation history remains intact. Observations
never accept work or pass gates. Fresh `ci:<work_id>` observations can park explicitly
matching waiting handoffs; failed/stale observers cannot silently hold work forever.

Hosts may return completed_guides, the actual landed Completed inventory. Progress
reports that separately from work counts, with new paths relative to the first audit.
It does not certify independent review. Missing inventory stays unknown. Ready age is
measured only for new finishing receipts. Existing Kory wake text and targeted status
show releases, proof keys and recovery without adding a scheduler.
