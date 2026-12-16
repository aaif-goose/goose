//! Durable planner assignments and revision-bound receipts. MCP callers can
//! report evidence, but cannot manufacture user authorization or change roles.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use agent_client_protocol::schema::v1::{ContentBlock, PromptRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::config::PlannerPhase;
use crate::planner_skills::{PlannerRole, ResolvedPlanner, ResolvedSkill, content_hash};
use crate::session::Shared;
use crate::state::StateStore;

pub const TOOL_NAME: &str = "planner_workflow";
pub(crate) const REVIEW_BEFORE_DISPATCH: &str = "For a review-pending work_id, the parent must use planner_workflow review on the submitted revision \
     before delegate_task. Accept for finish-work or reject with bounded corrections for implementation.";

/// Inventory rows exclude accumulated handoffs, proofs and prior assignments. Those
/// remain available through a targeted full status read. Even one reconciled work
/// can otherwise exceed an adapter's entire tool-result allowance.
pub fn work_census(
    run: &PlannerRun,
    offset: usize,
    work_id: Option<&str>,
    actor: Option<&str>,
) -> Result<Value, String> {
    let visible: Vec<_> = run
        .works
        .iter()
        .filter(|(id, _)| {
            work_id.is_none_or(|wanted| wanted == id.as_str())
                && actor.is_none_or(|owned| owned == id.as_str())
        })
        .collect();
    let membership = content_hash(
        &serde_json::to_string(&visible.iter().map(|(id, _)| id).collect::<Vec<_>>())
            .expect("work ids serialize"),
    );
    let mut rows = Vec::new();
    let mut bytes = 0;
    for (id, work) in visible.iter().skip(offset).take(32) {
        let row = work.status.with_dispatch_guidance(
            json!({"work_id":id, "plan_id":work.spec.plan_id, "status":work.status,
            "child_id":work.child_id, "attempt":work.attempt, "paused":work.paused,
            "revision":work.artifact.as_ref().map(|artifact| &artifact.revision),
            "accepted":work.review.as_ref().map(|review| review.accepted),
            "reconciliation_required":work.reconciliation.required,
            "ready_at_ms":work.ready_at_ms}),
        );
        let size = row.to_string().len();
        if size > 12_000 {
            return Err("planner census identity exceeds page allowance".into());
        }
        if !rows.is_empty() && bytes + size > 12_000 {
            break;
        }
        bytes += size;
        rows.push(row);
    }
    let next = offset.saturating_add(rows.len());
    Ok(
        json!({"revision":run.revision, "works":rows, "offset":offset,
        "next_offset":(next < visible.len()).then_some(next),
        "matched_works":visible.len(), "membership":membership}),
    )
}

/// The installed CLI can read the same census while an older owner keeps its
/// workers running. Ownership and membership come from the same durable snapshot.
pub fn persisted_work_census(
    revision: u64,
    document: Value,
    offset: usize,
) -> Result<Value, String> {
    let mut run: PlannerRun =
        serde_json::from_value(document).map_err(|_| "invalid planner run")?;
    run.revision = revision;
    let mut page = work_census(&run, offset, None, None)?;
    page["run_status"] = json!(run.status);
    page["owner"] = json!(run.owner);
    page["superseded_by"] = json!(run.superseded_by);
    Ok(page)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannerRun {
    #[serde(skip)]
    pub revision: u64,
    pub policy: ResolvedPlanner,
    #[serde(default)]
    pub prior_policies: Vec<ResolvedPlanner>,
    pub phase: PlannerPhase,
    pub coordinator: bool,
    pub status: RunStatus,
    pub execution_request: Option<String>,
    #[serde(default)]
    pub execution_input_id: Option<String>,
    pub commands: BTreeSet<String>,
    pub works: BTreeMap<String, Work>,
    #[serde(default)]
    pub releases: BTreeMap<String, crate::planner_release::Release>,
    #[serde(default)]
    pub observations: BTreeMap<String, crate::planner_guard::Observation>,
    #[serde(default)]
    pub completed_guides_at_start: Option<BTreeSet<String>>,
    pub inputs: BTreeMap<String, InputReceipt>,
    #[serde(default)]
    pub parent_queue: Vec<QueuedParentInput>,
    pub wakes: BTreeMap<String, Wake>,
    #[serde(default)]
    pub approval_waits: BTreeSet<String>,
    pub receipts: BTreeMap<String, String>,
    /// Heartbeat wakes sent since a worker last ran; spaces the next one out.
    #[serde(default)]
    pub idle_heartbeats: u32,
    /// Router-enforced worker capacity: host candidates, holds, capacity
    /// wakes, auto-admissions and worker resumptions.
    #[serde(default)]
    pub capacity: crate::planner_capacity::CapacityState,
    /// The router process that owns this run (it has the parent session
    /// loaded). A run whose owner died can be resumed by a new `/implement`
    /// in the same checkout (`crate::planner_adopt`).
    #[serde(default)]
    pub owner: Option<RunOwner>,
    /// Unix second at which `owner` last confirmed it still has the parent
    /// session loaded and drives this run (`crate::planner_adopt::heartbeat`,
    /// refreshed by the wake loop). `0` is a run saved by a router that
    /// predates heartbeats: its owner is trusted while that process exists.
    #[serde(default)]
    pub owner_heartbeat_at: i64,
    /// The session that adopted this run's works, holds, queue and wakes.
    #[serde(default)]
    pub superseded_by: Option<String>,
    /// The parent's resume point, kept in the state database with the run when
    /// `routers.planner.continuation` names no file. Adoption carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation: Option<ContinuationNote>,
    /// The last deterministic checkpoint (live, handoff or shutdown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<CheckpointReceipt>,
    /// Unix second of a human Stop on this coordinator with Auto-ship off.
    /// Router-started turns and queued agent input stay parked while workers
    /// keep running. A hold saved on a non-coordinator run is inert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_stop_at: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContinuationNote {
    pub text: String,
    pub saved_at_ms: i64,
    /// The session whose parent recorded it.
    pub session_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckpointReceipt {
    pub event: String,
    pub run_revision: u64,
    pub saved_at_ms: i64,
}

/// Longest resume note the parent may record.
pub const CONTINUATION_LIMIT: usize = 20_000;

/// Where the parent records its resume point: the configured file, or the
/// `record-continuation` action that stores it in the state database.
pub fn continuation_target(planner: &crate::config::PlannerRouterConfig) -> String {
    match &planner.continuation {
        Some(path) => path.clone(),
        None => "the run's resume note (planner_workflow `record-continuation` with `text`)".into(),
    }
}

/// The database resume note for a resumed or replacement parent, if any.
pub fn continuation_brief(run: &PlannerRun) -> Option<String> {
    let note = run.continuation.as_ref()?;
    let saved = chrono::DateTime::from_timestamp_millis(note.saved_at_ms)
        .map(|at| at.to_rfc3339())
        .unwrap_or_default();
    Some(format!(
        "Recorded resume note (saved {saved} by parent {}; current planner_workflow state wins over it):\n{}",
        note.session_id, note.text
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOwner {
    pub pid: u32,
    pub started_at_ms: u64,
}

impl RunOwner {
    pub fn current() -> Self {
        let (pid, started_at_ms) = process_identity();
        Self { pid, started_at_ms }
    }

    pub fn alive(&self) -> bool {
        owner_alive(&Attempt {
            id: String::new(),
            router_pid: self.pid,
            router_started_at_ms: self.started_at_ms,
            delegate_id: None,
            ended: false,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunStatus {
    Running,
    Paused,
    Cancelled,
    Complete,
    /// A `_router/planner_shutdown` drain is stopping the run. Nothing is
    /// admitted or resumed; it ends `paused`. A drain cut short by a router
    /// exit stays here, and `/implement` resumes it like `paused`.
    Draining,
    /// Another session adopted this run (`superseded_by`); it continues
    /// there and never resumes here.
    Superseded,
}

impl PlannerRun {
    // CI observations are addressed to the parent, so retiring the child's
    // own notifications misses them. An audit can also finish after retirement.
    // Keep the observation and wake as history without claiming a passing build.
    fn settle_retired_ci(&mut self) {
        for (id, wake) in &mut self.wakes {
            if wake.acknowledged {
                continue;
            }
            if let Some(work_id) = id.strip_prefix("observation:ci:")
                && !matches!(work_id, "staging" | "production")
                && self
                    .works
                    .get(work_id)
                    .is_some_and(|work| work.status == WorkStatus::Retired)
            {
                wake.acknowledged = true;
                wake.retired_ci_at_ms = Some(chrono::Utc::now().timestamp_millis());
            }
        }
    }

    /// Recovery notices on a dormant disposition are historical until the
    /// work becomes runnable again. Keep the notice and the source fence.
    fn dormant_recovery_wake(&self, id: &str) -> bool {
        id.strip_prefix("recovery:")
            .and_then(|work_id| self.works.get(work_id))
            .is_some_and(|work| work.status.dormant_disposition())
    }

    pub(crate) fn pending_wakes(&self) -> impl Iterator<Item = (&String, &Wake)> {
        self.wakes
            .iter()
            .filter(|(id, wake)| !wake.acknowledged && !self.dormant_recovery_wake(id))
    }

    /// Non-coordinator runs keep receiving corrections and wakes after cancel.
    pub fn stopped_by_client(&self) -> bool {
        self.client_stop_at.is_some() && self.parent_role()
    }

    /// The session is this run's durable parent and keeps the planning pool.
    /// Runs recorded before the parent role was stored are recognized by an
    /// execution request that an implementation command or the accepted-plan
    /// handoff admitted.
    pub fn parent_role(&self) -> bool {
        self.coordinator
            || (self.phase == PlannerPhase::Implementation
                && self.execution_input_id.as_ref().is_some_and(|id| {
                    self.commands.contains(id)
                        || self.inputs.get(id).is_some_and(|input| {
                            input.origin == "human"
                                && parent_handoff(&PromptRequest::new(
                                    id.clone(),
                                    vec![ContentBlock::from(input.text.clone())],
                                ))
                        })
                }))
    }
}

/// A run's stored `draining` that no drain in this router owns: the router
/// that drained it died, so it resumes like `paused`.
fn stale_drain(shared: &Shared, sid: &str, status: RunStatus) -> bool {
    status == RunStatus::Draining && !crate::planner_shutdown::draining(shared, sid)
}

/// Reads and discards a removed field's value.
fn drop_legacy_field<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| ())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkSpec {
    pub work_id: String,
    pub plan_id: String,
    pub scope: String,
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// Exact accepted upstream revisions sufficient for source work. These
    /// never satisfy the existing integrated dependencies or release gates.
    #[serde(default)]
    pub ready_dependencies: BTreeMap<String, String>,
    /// Removed: works never own files. Workers change the same files at once and
    /// each reconciles its own branch with its base. A saved run or a caller
    /// that still sends `owned_paths` has it accepted and dropped, so
    /// `deny_unknown_fields` does not turn the removal into refused admissions.
    #[serde(
        default,
        rename = "owned_paths",
        skip_serializing,
        deserialize_with = "drop_legacy_field"
    )]
    #[doc(hidden)]
    pub legacy_owned_paths: (),
    #[serde(default)]
    pub required_checks: Vec<String>,
    #[serde(default)]
    pub required_integration_evidence: Vec<String>,
    /// Optional repository pool the host should allocate from. Older saved
    /// work specs omit this and continue to use the host's default pool.
    #[serde(default)]
    pub repository: Option<String>,
    /// Repository-defined ticket or artifact identity. The core treats it as
    /// opaque; a host lifecycle gate enforces service-specific constraints.
    pub external_id: Option<String>,
    /// Version of the worker's persisted completion contract. Absent and `1`
    /// mean the legacy contract; `2` is the current contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_contract_version: Option<u32>,
}

/// The release that still holds this work, if any. Disposed, abandoned and
/// replaced rounds are history: they keep their receipts but hold nothing.
fn active_membership<'a>(run: &'a PlannerRun, work_id: &str) -> Option<&'a str> {
    run.releases
        .iter()
        .find(|(_, release)| release.active() && release.works.contains_key(work_id))
        .map(|(id, _)| id.as_str())
}

fn validate_work_spec(work: &WorkSpec) -> Result<(), String> {
    if work
        .completion_contract_version
        .is_some_and(|version| !matches!(version, 1 | 2))
    {
        return Err(format!(
            "unsupported completion contract version: {:?}",
            work.completion_contract_version
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkStatus {
    Retired,
    Admitted,
    Allocating,
    Running,
    ReviewPending,
    Corrections,
    Accepted,
    Finished,
    Integrated,
    Blocked,
    Watching,
    Interrupted,
}

impl WorkStatus {
    fn with_dispatch_guidance(self, mut row: Value) -> Value {
        if self == Self::ReviewPending {
            row["dispatch_blocker"] = json!(REVIEW_BEFORE_DISPATCH);
        }
        row
    }

    pub(crate) fn dormant_disposition(self) -> bool {
        matches!(self, Self::Blocked | Self::Watching)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Work {
    #[serde(default)]
    pub reconciliation: Reconciliation,
    pub spec: WorkSpec,
    pub child_id: String,
    pub status: WorkStatus,
    pub workspace: Option<Workspace>,
    pub attempt: Option<Attempt>,
    pub artifact: Option<Artifact>,
    pub review: Option<Review>,
    pub finish: Option<Receipt>,
    pub integration: Option<Receipt>,
    pub reason: Option<String>,
    pub last_output: Option<String>,
    #[serde(default)]
    pub paused: bool,
    /// Unknown for work adopted from older routers; never invent an age.
    #[serde(default)]
    pub ready_at_ms: Option<i64>,
    /// The structured handoff the current attempt recorded (`worker_handoff`),
    /// so its end reads as that handoff rather than as a lost attempt.
    #[serde(default)]
    pub handoff: Option<crate::delegate_hook::Handoff>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Reconciliation {
    pub required: bool,
    pub source_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_custody: Option<ResumeCustody>,
    pub evidence: Vec<String>,
    pub prior_specs: Vec<WorkSpec>,
    /// Terminal corrections retain the completed assignment's proof. A
    /// correction is a new attempt for the same work identity, never a rewrite
    /// of the release record that accepted the earlier revision.
    #[serde(default)]
    pub prior_completions: Vec<CompletionRecord>,
    /// Production-passed releases (id -> released revision) whose revision this
    /// work's reconciled source carries forward. Such a release may be disposed
    /// without this work's integration receipt: the continuing work owns it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub released: BTreeMap<String, String>,
    /// The completion contract version the trusted allocator holds for this
    /// work's existing lease, recorded when it refused a different spec
    /// version. `reconcile` may restate the work under it; nothing else does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_contract_version: Option<u32>,
}

/// Facts verified by a successful historical reconciliation, retained even if
/// the worker subsequently pushes its local source or ends its new attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeCustody {
    pub key: String,
    pub source_revision: String,
    pub origin_revision: String,
    pub prior_attempt_id: String,
    pub release_revisions: BTreeMap<String, String>,
    pub router_pid: u32,
    pub router_started_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionRecord {
    pub spec: WorkSpec,
    pub status: WorkStatus,
    pub artifact: Option<Artifact>,
    pub review: Option<Review>,
    pub finish: Option<Receipt>,
    pub integration: Option<Receipt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub path: PathBuf,
    pub lease: String,
    /// Trusted allocator's persisted contract. A matching resumed lease can
    /// recover an omitted native field; it cannot change an explicit version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_contract_version: Option<u32>,
    /// Host allocator supplies per-child runtime context, never model prose.
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    /// Client-specific tools rebound by the trusted host allocator.
    #[serde(default)]
    pub mcp_servers: Vec<agent_client_protocol::schema::v1::McpServer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attempt {
    pub id: String,
    pub router_pid: u32,
    pub router_started_at_ms: u64,
    pub delegate_id: Option<String>,
    pub ended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub revision: String,
    pub changed_paths: Vec<String>,
    pub checks: BTreeMap<String, String>,
    pub evidence: Vec<String>,
    #[serde(default)]
    pub unresolved: Vec<String>,
    /// Proof recipes owned by integration, rather than worker acceptance.
    #[serde(default)]
    pub integration_requirements: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Review {
    pub revision: String,
    pub accepted: bool,
    pub evidence: Vec<String>,
    pub corrections: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub revision: String,
    pub evidence: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputReceipt {
    pub origin: String,
    /// Earlier-session input delivered again solely to reconcile its receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replayed_from: Option<String>,
    pub text: String,
    pub attachments: Vec<Value>,
    pub owner: Option<String>,
    pub acknowledged: bool,
    #[serde(default)]
    pub delivered_to: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputWithdrawal {
    pub at_ms: i64,
    pub reason: String,
}

impl InputReceipt {
    pub fn resolved(&self) -> bool {
        self.acknowledged
    }
}

/// Explicit reconciliation closes both records in one revision. Delivery
/// alone is never acknowledgment, nor proof that the requested work succeeded.
fn acknowledge_input(
    run: &mut PlannerRun,
    sid: &str,
    id: &str,
    owner: Option<String>,
) -> Result<(), String> {
    if owner
        .as_ref()
        .is_some_and(|owner| !run.works.contains_key(owner))
    {
        return Err("input owner is not an admitted work identity".into());
    }
    if crate::planner_input::withdrawal(run, id).is_some() {
        return Ok(()); // already explicitly reconciled by withdrawal
    }
    let input = run.inputs.get_mut(id).ok_or("unknown input receipt")?;
    // Adoption replays historical input to the parent for receipt reconciliation,
    // even when the old run assigned it to a work that never received it. Keep
    // that owner, but use the actual replay delivery; never invent child delivery.
    let parent_replay = input.replayed_from.is_some() && input.delivered_to.contains(sid);
    let owner = if parent_replay && owner.is_none() {
        input.owner.clone()
    } else {
        owner
    };
    if input.owner.is_some() && input.owner != owner {
        return Err("input correction must retain its original work owner".into());
    }
    if !parent_replay && !input.delivered_to.contains(owner.as_deref().unwrap_or(sid)) {
        return Err(
            "original input and attachments have no delivery receipt for this owner".into(),
        );
    }
    input.owner = owner;
    input.acknowledged = true;
    if let Some(wake) = run.wakes.get_mut(&format!("input:{id}")) {
        wake.acknowledged = true;
    }
    run.parent_queue.retain(|queued| queued.input_id != id);
    Ok(())
}

/// An input steered into the session's running turn has been delivered: record the receipt and
/// acknowledge it now. The turn-end reconciliation below never runs for a turn that does not end
/// (an operator command turn runs for the life of the run), so a steered input stayed pending and
/// the run a restart adopted replayed every steer ever made into it at once.
pub fn acknowledge_steered_input(run: &mut PlannerRun, id: &str, sid: &str) {
    if let Some(input) = run.inputs.get_mut(id) {
        input.delivered_to.insert(sid.to_string());
        input.acknowledged = true;
    }
    if let Some(wake) = run.wakes.get_mut(&format!("input:{id}")) {
        wake.acknowledged = true;
    }
    run.parent_queue.retain(|queued| queued.input_id != id);
}

/// Direct/steered input used to remain unacknowledged silently until adoption
/// recreated it as fresh work. Demand reconciliation at the ordinary turn end.
pub fn reconcile_delivered_inputs(shared: &Shared, sid: &str) -> Result<(), String> {
    if load(shared, sid)?.is_none() {
        return Ok(());
    }
    mutate(shared, sid, |run| {
        if !matches!(run.status, RunStatus::Running | RunStatus::Draining) { return Ok(()) }
        for (id, input) in &run.inputs {
            if run.commands.contains(id) || input.resolved() || input.owner.is_some() || !input.delivered_to.contains(sid) { continue }
            let wake = run.wakes.entry(format!("input:{id}")).or_default();
            // Keep a live delivery's claim and retry/backoff. A separate wake
            // acknowledgment cannot make an unresolved input disappear.
            wake.work_id = sid.into();
            wake.acknowledged = false;
            wake.reason = format!("Input {id} (origin: {}) was delivered but your turn ended without its acknowledgment. Reconcile the action already taken, record acknowledge-input, and continue useful work. Do not repeat a completed action; acknowledgment records handling, not a release or completion verdict.", input.origin);
        }
        Ok(())
    }).map(|_| ())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedParentInput {
    pub input_id: String,
    pub request: PromptRequest,
}

#[derive(Clone)]
pub struct PendingDelivery {
    pub parent_sid: String,
    pub owner: String,
    pub input_ids: Vec<String>,
    pub persistence_failed: bool,
}

pub fn queue_delivery(
    shared: &Shared,
    state_sid: &str,
    parent_sid: &str,
    owner: &str,
    ids: Vec<String>,
) {
    if !ids.is_empty() && load(shared, parent_sid).ok().flatten().is_some() {
        shared.planner_deliveries.lock().unwrap().insert(
            state_sid.into(),
            PendingDelivery {
                parent_sid: parent_sid.into(),
                owner: owner.into(),
                input_ids: ids,
                persistence_failed: false,
            },
        );
    }
}

pub fn confirm_delivery(shared: &Shared, state_sid: &str) -> Result<(), String> {
    let delivery = {
        let mut deliveries = shared.planner_deliveries.lock().unwrap();
        if deliveries
            .get(state_sid)
            .is_some_and(|delivery| delivery.persistence_failed)
        {
            return Ok(());
        }
        deliveries.remove(state_sid)
    };
    if let Some(delivery) = delivery {
        for id in &delivery.input_ids {
            if let Err(error) =
                mark_input_delivered(shared, &delivery.parent_sid, id, &delivery.owner)
            {
                shared
                    .planner_deliveries
                    .lock()
                    .unwrap()
                    .insert(state_sid.into(), delivery);
                return Err(error);
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Wake {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction_preview: Option<crate::planner_guard::CorrectionPreview>,
    pub work_id: String,
    pub acknowledged: bool,
    /// Exact branch CI notice settled by verified work retirement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_ci_at_ms: Option<i64>,
    #[serde(default)]
    pub deliveries: u32,
    #[serde(default)]
    pub retry_after: i64,
    #[serde(default)]
    pub claim_pid: u32,
    #[serde(default)]
    pub claim_started_at_ms: u64,
    /// An external message's body was already shown to the operator
    /// (`external_message::announce`); later deliveries repeat the headline.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub announced: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Operation {
    AuditFindings {
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        detail_offset: usize,
        #[serde(default)]
        revision: Option<String>,
    },
    Status {
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        work_id: Option<String>,
        #[serde(default)]
        works_only: bool,
    },
    Admit {
        key: String,
        work: WorkSpec,
    },
    /// Explicit parent handoff of the current scope and preserved source after recovery,
    /// or a bounded correction that reopens its terminal identity.
    Reconcile {
        key: String,
        work: WorkSpec,
        source_revision: String,
        evidence: Vec<String>,
    },
    Retire {
        key: String,
        work_id: String,
        reason: String,
        evidence: BTreeMap<String, String>,
    },
    Artifact {
        key: String,
        work_id: String,
        attempt_id: String,
        artifact: Artifact,
    },
    Review {
        key: String,
        work_id: String,
        revision: String,
        accepted: bool,
        evidence: Vec<String>,
        corrections: Option<String>,
    },
    Finished {
        key: String,
        work_id: String,
        attempt_id: String,
        receipt: Receipt,
    },
    /// Parent records a mechanical handoff only when the trusted repository
    /// host verifies custody and closed resources. Review stays independent.
    Finalize {
        key: String,
        work_id: String,
        receipt: Receipt,
    },
    Integrate {
        key: String,
        work_id: String,
        receipt: Receipt,
    },
    Release {
        key: String,
        release_id: String,
        checkpoint: crate::planner_release::Checkpoint,
    },
    Disposition {
        key: String,
        work_id: String,
        status: WorkStatus,
        reason: String,
    },
    AcknowledgeInput {
        key: String,
        input_id: String,
        owner: Option<String>,
    },
    AcknowledgeWake {
        key: String,
        wake_id: String,
    },
    /// Keep one capacity-host candidate unadmitted for 30 minutes. The only
    /// way a candidate may stay out of a free slot.
    Hold {
        key: String,
        plan_id: String,
        reason: String,
        detail: String,
    },
    Complete {
        key: String,
        queue_evidence: String,
    },
    /// Parent records its exact resume point in the state database.
    RecordContinuation {
        key: String,
        text: String,
    },
}

#[derive(Debug, Clone)]
pub struct WorkerIdentity {
    pub work_id: String,
    pub attempt_id: String,
}

pub fn load(shared: &Shared, sid: &str) -> Result<Option<PlannerRun>, String> {
    load_cached(&shared.state.lock().unwrap(), sid).map(|run| run.map(|run| (*run).clone()))
}

/// The stored run. Every one-second tick loads it several times, and a long
/// run's document is tens of megabytes: it is parsed once per revision.
fn load_cached(state: &StateStore, sid: &str) -> Result<Option<Arc<PlannerRun>>, String> {
    let Some(revision) = state.planner_revision(sid)? else {
        return Ok(None);
    };
    if let Some(run) = state.cached_planner_run(sid, revision) {
        return Ok(Some(run));
    }
    let Some((revision, value)) = state.planner_run(sid)? else {
        return Ok(None);
    };
    let mut run: PlannerRun = serde_json::from_value(value).map_err(|e| e.to_string())?;
    run.revision = revision;
    // Older runs can already contain a pending notice at first delivery.
    run.settle_retired_ci();
    crate::planner_guard::reconcile_corrections(&mut run);
    let run = Arc::new(run);
    state.cache_planner_run(sid, run.clone());
    Ok(Some(run))
}

pub fn save(shared: &Shared, sid: &str, run: &mut PlannerRun) -> Result<(), String> {
    run.settle_retired_ci();
    crate::planner_guard::reconcile_corrections(run);
    let state = shared.state.lock().unwrap();
    let mut events = Vec::new();
    if shared.cfg.delegation.lifecycle_hook.is_some() {
        // A run whose stored revision moved on fails its save below, so the
        // document it was loaded from is what this save replaces.
        let previous = load_cached(&state, sid)?;
        for (wake_id, wake) in &run.wakes {
            if wake.retired_ci_at_ms.is_none()
                && previous
                    .as_ref()
                    .is_none_or(|previous| !previous.wakes.contains_key(wake_id))
            {
                events.push(wake_event(sid, run, wake_id, wake).to_string());
            }
        }
        // A work that reached `integrated` in this save: the router no longer
        // needs its workspace, so the host may give it back.
        for (work_id, work) in &run.works {
            let was_integrated = previous
                .as_ref()
                .and_then(|previous| previous.works.get(work_id))
                .is_some_and(|work| work.status == WorkStatus::Integrated);
            if work.status == WorkStatus::Integrated && !was_integrated {
                events.push(work_finished_event(sid, work_id, work).to_string());
            }
        }
    }
    compact_settled_wakes(&mut run.wakes);
    run.revision = state.save_planner_run_with_wakes(sid, run.revision, run, &events)?;
    state.cache_planner_run(sid, Arc::new(run.clone()));
    Ok(())
}

/// Longest reason kept on a wake that was acknowledged: enough to say why it
/// was sent, without the census or evidence its message listed.
const SETTLED_WAKE_REASON: usize = 1_000;

/// An acknowledged wake stays as the record that its id was delivered, which
/// is what stops it being issued again. Its message was already delivered, and
/// kept whole those messages became most of a long run's document, rewritten
/// on every save. The adoption handoff is still read after acknowledgment.
fn compact_settled_wakes(wakes: &mut BTreeMap<String, Wake>) {
    for (id, wake) in wakes {
        if !wake.acknowledged || wake.claim_pid != 0 || id == "adoption:handoff" {
            continue;
        }
        // An already compacted reason is one mark longer than the limit.
        if let Some((end, _)) = wake.reason.char_indices().nth(SETTLED_WAKE_REASON)
            && wake.reason[end..].chars().nth(1).is_some()
        {
            wake.reason.truncate(end);
            wake.reason.push('…');
        }
    }
}

#[cfg(test)]
mod settled_wake_tests {
    use super::*;

    #[test]
    fn only_settled_wakes_lose_their_message_and_none_lose_their_id() {
        let wake = |acknowledged, claim_pid| Wake {
            reason: "é".repeat(5_000),
            acknowledged,
            claim_pid,
            ..Default::default()
        };
        let mut wakes = BTreeMap::from([
            ("audit:done".to_string(), wake(true, 0)),
            ("audit:pending".to_string(), wake(false, 0)),
            ("audit:delivering".to_string(), wake(true, 7)),
            ("adoption:handoff".to_string(), wake(true, 0)),
        ]);
        let ids: Vec<String> = wakes.keys().cloned().collect();
        compact_settled_wakes(&mut wakes);
        let compacted = wakes.clone();
        compact_settled_wakes(&mut wakes);

        assert_eq!(wakes.keys().cloned().collect::<Vec<_>>(), ids);
        let length = |id: &str| wakes[id].reason.chars().count();
        assert_eq!(length("audit:done"), SETTLED_WAKE_REASON + 1);
        assert_eq!(wakes["audit:done"].reason, compacted["audit:done"].reason);
        for id in ["audit:pending", "audit:delivering", "adoption:handoff"] {
            assert_eq!(length(id), 5_000, "{id}");
        }
    }
}

fn wake_event(sid: &str, run: &PlannerRun, wake_id: &str, wake: &Wake) -> Value {
    let (pid, started) = process_identity();
    json!({"event":"planner_wake","wake_id":wake_id,"parent_router_session_id":sid,
        "work_id":wake.work_id,"reason":wake.reason,"revision":run.revision+1,
        "attempt_id":run.works.get(&wake.work_id).and_then(|w| w.attempt.as_ref()).map(|a| &a.id),
        "router_pid":pid,"router_started_at_ms":started})
}

/// `work_finished`: a work reached its terminal `integrated` state (only then:
/// `integrate` still verifies the workspace HEAD, so a `finished` work keeps
/// it). Sent once per transition, through the same outbox as `planner_wake`,
/// so a host can retire the workspace. `worker_id` is the work's child id
/// (what the host's allocation lease records) and `cwd` its workspace path.
pub fn work_finished_event(sid: &str, work_id: &str, work: &Work) -> Value {
    let (pid, started) = process_identity();
    json!({"event":"work_finished","work_id":work_id,"plan_id":work.spec.plan_id,
        "external_id":work.spec.external_id,"status":work.status,
        "parent_router_session_id":sid,"worker_id":work.child_id,"child_id":work.child_id,
        "cwd":work.workspace.as_ref().map(|w| w.path.display().to_string()),
        "lease":work.workspace.as_ref().map(|w| &w.lease),
        "attempt_id":work.attempt.as_ref().map(|a| &a.id),
        "attempt_ended":work.attempt.as_ref().is_none_or(|a| a.ended),
        "revision":work.integration.as_ref().map(|r| &r.revision),
        "router_pid":pid,"router_started_at_ms":started})
}

fn concurrent(error: &str) -> bool {
    error.starts_with("planner state changed concurrently")
}

/// Reapply a typed synchronous mutation against the latest revision. A
/// conflict must never discard user input or the only child-stop receipt.
pub fn mutate(
    shared: &Shared,
    sid: &str,
    mut apply: impl FnMut(&mut PlannerRun) -> Result<(), String>,
) -> Result<PlannerRun, String> {
    for _ in 0..16 {
        let mut run = load(shared, sid)?.ok_or("planner state missing")?;
        apply(&mut run)?;
        match save(shared, sid, &mut run) {
            Ok(()) => return Ok(run),
            Err(e) if concurrent(&e) => continue,
            Err(e) => return Err(e),
        }
    }
    Err("planner mutation remained contended after bounded reconciliation; retry this same operation".into())
}

pub fn ensure(shared: &Shared, sid: &str) -> Result<PlannerRun, String> {
    if let Some(run) = load(shared, sid)? {
        return Ok(run);
    }
    let (cwd, coordinator) = shared
        .with_session(sid, |s| (s.cwd.clone(), s.coordinator))
        .ok_or("planner session no longer exists")?;
    let mut run = PlannerRun {
        revision: 0,
        policy: crate::planner_skills::resolve(&shared.cfg.routers.planner, &cwd)?,
        prior_policies: Vec::new(),
        phase: PlannerPhase::Planning,
        coordinator,
        status: RunStatus::Running,
        execution_request: None,
        execution_input_id: None,
        commands: BTreeSet::new(),
        works: BTreeMap::new(),
        releases: BTreeMap::new(),
        observations: BTreeMap::new(),
        completed_guides_at_start: None,
        inputs: BTreeMap::new(),
        parent_queue: Vec::new(),
        wakes: BTreeMap::new(),
        approval_waits: BTreeSet::new(),
        receipts: BTreeMap::new(),
        idle_heartbeats: 0,
        capacity: Default::default(),
        owner: Some(RunOwner::current()),
        owner_heartbeat_at: chrono::Utc::now().timestamp(),
        superseded_by: None,
        continuation: None,
        checkpoint: None,
        client_stop_at: None,
    };
    if let Err(e) = save(shared, sid, &mut run) {
        if concurrent(&e) {
            return load(shared, sid)?.ok_or(e);
        }
        return Err(e);
    }
    Ok(run)
}

/// ACP prompt requests originate at the client. Clients sending model or
/// automatic input must mark it, and internal role invocations are excluded.
pub fn human_prompt(req: &PromptRequest) -> bool {
    let meta = req.meta.as_ref().and_then(|m| m.get("router_acp"));
    !meta.is_some_and(|m| {
        m.get("planner_role").is_some()
            || m.get("agent_origin").and_then(Value::as_bool) == Some(true)
            || m.get("origin")
                .and_then(Value::as_str)
                .is_some_and(|s| s != "human" && s != "user")
    })
}

pub fn command(req: &PromptRequest) -> Option<PlannerPhase> {
    leading_command(req).map(|c| c.phase)
}

/// A slash `/plan` or `/implement` (or a client's expansion of one) opts a
/// session on any strategy into the planner workflow. Prose such as
/// "implement the login fix" is never a command: only the typed slash
/// command states the intent.
pub fn explicit_command(req: &PromptRequest) -> bool {
    leading_command(req).is_some()
}

/// The operator's leading mode command, the text block that carries it, and
/// its arguments.
struct LeadingCommand {
    phase: PlannerPhase,
    block: usize,
    args: String,
}

/// goose adds a `<turn-context>` span (its own block or inside the typed one),
/// and when a typed `/plan` or `/implement` names a repository skill it sends
/// that skill's expansion in its place: `# Loaded Skill: implement (skill)`,
/// the skill text, then `ARGUMENTS: <typed arguments>`. Both are the same
/// authentic leading command.
fn leading_command(req: &PromptRequest) -> Option<LeadingCommand> {
    if !human_prompt(req) {
        return None;
    }
    let (block, text) = req.prompt.iter().enumerate().find_map(|(i, b)| match b {
        ContentBlock::Text(t) => {
            let typed = crate::accounts::without_turn_context(&t.text);
            (!typed.trim().is_empty()).then_some(Some((i, typed)))
        }
        _ => Some(None),
    })??;
    let typed = text.trim_start();
    if let Some(loaded) = typed.strip_prefix("# Loaded Skill: ") {
        let name = loaded.split_whitespace().next()?;
        if !loaded[name.len()..].trim_start().starts_with("(skill)") {
            return None;
        }
        let phase = match name {
            "plan" => PlannerPhase::Planning,
            "implement" => PlannerPhase::Implementation,
            _ => return None,
        };
        let content = typed
            .rsplit_once("\n## Supporting Files")
            .map_or(typed, |(c, _)| c);
        let args = content
            .rsplit_once("\nARGUMENTS:")
            .map(|(_, a)| a.lines().next().unwrap_or("").trim().to_string())
            .unwrap_or_default();
        return Some(LeadingCommand { phase, block, args });
    }
    let (verb, args) = typed
        .split_once(char::is_whitespace)
        .map_or((typed, ""), |(v, a)| (v, a.trim_start()));
    let phase = match verb {
        "/plan" => PlannerPhase::Planning,
        "/implement" => PlannerPhase::Implementation,
        _ => return None,
    };
    Some(LeadingCommand {
        phase,
        block,
        args: args.trim_end().to_string(),
    })
}

/// Run before ticket/skill expansion. The original text and attachments stay
/// in the input receipt. The delivered command becomes an internal role
/// invocation so a provider cannot recursively execute the slash command.
pub fn user_command(
    shared: &Arc<Shared>,
    sid: &str,
    req: &mut PromptRequest,
) -> Result<Option<PlannerPhase>, String> {
    let original = req.clone();
    user_command_from_original(shared, sid, &original, req, false)
}

pub(crate) fn user_command_from_original(
    shared: &Arc<Shared>,
    sid: &str,
    original: &PromptRequest,
    req: &mut PromptRequest,
    queued: bool,
) -> Result<Option<PlannerPhase>, String> {
    if command(req).is_some() && prompt_input_id(req).is_none() {
        let meta = req.meta.get_or_insert_with(Default::default);
        meta.entry("router_acp").or_insert_with(|| json!({}))["input_id"] =
            json!(uuid::Uuid::new_v4().to_string());
    }
    let mut original = original.clone();
    if prompt_input_id(&original).is_none() {
        original.meta = req.meta.clone();
    }
    for _ in 0..16 {
        let mut shaped = req.clone();
        match user_command_once(shared, sid, &original, &mut shaped, queued) {
            Err(e) if concurrent(&e) => continue,
            Ok(result) => {
                *req = shaped;
                return Ok(result);
            }
            Err(e) => return Err(e),
        }
    }
    Err("planner command remained contended; retry the same input identity".into())
}

fn user_command_once(
    shared: &Arc<Shared>,
    sid: &str,
    original: &PromptRequest,
    req: &mut PromptRequest,
    queued: bool,
) -> Result<Option<PlannerPhase>, String> {
    let Some(LeadingCommand { phase, args, .. }) = leading_command(req) else {
        return Ok(None);
    };
    let mut run = ensure(shared, sid)?;
    if run.status == RunStatus::Superseded {
        return Err(format!(
            "this planner run was resumed by session {}; continue it there",
            run.superseded_by.as_deref().unwrap_or("(unknown)")
        ));
    }
    if run.status == RunStatus::Draining && crate::planner_shutdown::draining(shared, sid) {
        return Err(
            "the planner run is shutting down; once its drain reports `drained`, /implement \
             resumes it"
                .into(),
        );
    }
    let input_id = record_input(&mut run, original)?;
    let first_admission = run.commands.insert(input_id.clone());
    if !first_admission && !queued {
        return Err(format!(
            "planner command {input_id} was already admitted; resume the recorded run instead of replaying it"
        ));
    }
    let resuming = matches!(
        run.status,
        RunStatus::Paused | RunStatus::Cancelled | RunStatus::Draining
    );
    // Ordinary load/resume retains the immutable policy snapshot. A new
    // explicit implementation command after a completed drain is the safe
    // boundary for installing revised repository skills, with old policy
    // retained for audit and all work/review/release records preserved.
    if first_admission
        && !queued
        && resuming
        && phase == PlannerPhase::Implementation
        && run
            .works
            .values()
            .all(|work| work.attempt.as_ref().is_none_or(|attempt| attempt.ended))
    {
        let cwd = shared
            .with_session(sid, |s| s.cwd.clone())
            .ok_or("planner session missing")?;
        let policy = crate::planner_skills::resolve(&shared.cfg.routers.planner, &cwd)?;
        if policy.identity != run.policy.identity {
            run.prior_policies
                .push(std::mem::replace(&mut run.policy, policy));
        }
        // Custody-aware, as adoption is. Chordzy 2026-11-19: this blanket mark re-owed
        // all 104 works adoption had just verified clean, so after every Kory restart
        // the parent reconciled about 100 works by hand while 1 to 19 of 50 workers ran.
        // A clean, unchanged tree needs nothing. No probe runs here (this can run inside
        // a save-retry loop, like adoption's merge): every markable work is deferred at
        // once, and the background custody pass checks it.
        let deadline = std::time::Instant::now();
        for work in run.works.values_mut() {
            mark_adopted_reconciliation_by(work, Some(deadline));
        }
    }
    run.phase = phase;
    // An implementation command makes this session the run's durable parent.
    // The parent selects, assigns and reviews work, so its model pool is the
    // planning pool whatever the workflow phase; children keep theirs.
    run.coordinator |= phase == PlannerPhase::Implementation
        || shared.with_session(sid, |s| s.coordinator).unwrap_or(false);
    if phase == PlannerPhase::Implementation || run.status == RunStatus::Complete {
        if resuming {
            run.approval_waits.clear();
        }
        run.status = RunStatus::Running;
    }
    if first_admission && !queued {
        for wake in run.wakes.values_mut().filter(|w| !w.acknowledged) {
            wake.deliveries = 0;
            wake.retry_after = 0;
        }
    }
    if phase == PlannerPhase::Implementation {
        run.execution_request = Some(display_text(original));
        run.execution_input_id = Some(input_id.clone());
    }
    shape_command(shared, sid, &mut run, req, &input_id)?;
    save(shared, sid, &mut run)?;
    shared.with_session(sid, |s| s.coordinator |= run.coordinator);
    let entrypoint_name = match phase {
        PlannerPhase::Planning => "plan",
        PlannerPhase::Implementation => "implement",
    };
    let typed = format!("{entrypoint_name} {args}");
    shared.with_session(sid, |s| {
        s.planner_command_text = Some(typed.trim_end().to_string());
        s.planner_explicit_phase = Some(phase);
    });
    Ok(Some(phase))
}

/// Refresh an already admitted command after adoption. This reads the new
/// parent's role without re-admitting input or writing the adopted run: its
/// audit and lifecycle writers must not contend with presentation of a prompt.
pub fn reshape_admitted_command(
    shared: &Arc<Shared>,
    sid: &str,
    original: &PromptRequest,
    req: &mut PromptRequest,
) -> Result<(), String> {
    let Some(LeadingCommand { phase, .. }) = leading_command(req) else {
        return Err("admitted command is missing its command text".into());
    };
    let mut run = load(shared, sid)?.ok_or("planner run missing")?;
    let input_id = prompt_input_id(req)
        .ok_or("admitted command has no input identity")?
        .to_string();
    if run.status != RunStatus::Running
        || run.phase != phase
        || !run.commands.contains(&input_id)
        || !run.inputs.contains_key(&input_id)
        || run.execution_input_id.as_deref() != Some(&input_id)
    {
        return Err("command is not the running planner's admitted implementation input".into());
    }
    let mut original = original.clone();
    if prompt_input_id(&original).is_none() {
        original.meta = req.meta.clone();
    }
    if prompt_input_id(&original) != Some(input_id.as_str()) {
        return Err("admitted command input identity changed".into());
    }
    // Validate without reapplying admission side effects, including clearing
    // human holds that may have arrived with the adopted state.
    validate_input(&run.inputs[&input_id], &input_receipt(&original))?;
    shape_command(shared, sid, &mut run, req, &input_id)
}

fn shape_command(
    shared: &Arc<Shared>,
    sid: &str,
    run: &mut PlannerRun,
    req: &mut PromptRequest,
    input_id: &str,
) -> Result<(), String> {
    let LeadingCommand { phase, block, args } =
        leading_command(req).ok_or("admitted command is missing its command text")?;
    let role = crate::planner_wake::parent_role(run, true, &[]);
    let entrypoint_name = match phase {
        PlannerPhase::Planning => "plan",
        PlannerPhase::Implementation => "implement",
    };
    let cwd = shared
        .with_session(sid, |s| s.cwd.clone())
        .ok_or("planner session missing")?;
    let entrypoint = crate::planner_skills::repository_skill(&cwd, entrypoint_name)?;
    let mut instructions = run.policy.instructions(role);
    // Role selection cannot discard the explicitly invoked workflow's scope
    // or restrictions. Only the role actually being delivered can supply an
    // identical source already; a worker role is not part of a parent prompt.
    if let Some(skill) = entrypoint {
        let selected = &run.policy.roles[&role];
        if skill.source != selected.source || skill.hash != selected.hash {
            append_entrypoint(&mut instructions, &skill);
        }
        if phase == PlannerPhase::Implementation {
            run.policy_entrypoint(input_id, &skill);
        }
    }
    if let Some(roadmap) = &run.policy.roadmap {
        instructions.push_str(&format!("\nConfigured roadmap: {}", roadmap.display()));
    }
    // The command's own block becomes the role invocation, so a client's
    // expanded skill text is not sent to the provider a second time.
    if let Some(ContentBlock::Text(first)) = req.prompt.get_mut(block) {
        first.text = format!(
            "{instructions}\n[Original user command: {entrypoint_name}, input: {input_id}]\nArguments: {args}"
        );
    }
    let meta = req.meta.get_or_insert_with(Default::default);
    let router_meta = meta.entry("router_acp").or_insert_with(|| json!({}));
    router_meta["planner_role"] = json!(role);
    router_meta["planner_input_id"] = json!(input_id);
    Ok(())
}

fn append_entrypoint(instructions: &mut String, skill: &ResolvedSkill) {
    instructions.push_str(&format!(
        "\n[Explicit repository entrypoint: {}]\nSource: {}\nContent hash: {}\nPreserve this invoked workflow's scope and restrictions; perform only duties belonging to the current role.\n{}",
        skill.name, skill.source, skill.hash, skill.text
    ));
}

fn display_text(req: &PromptRequest) -> String {
    req.prompt
        .iter()
        .filter_map(|b| {
            if let ContentBlock::Text(t) = b {
                Some(t.text.as_str())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn record_input(run: &mut PlannerRun, req: &PromptRequest) -> Result<String, String> {
    let id = req
        .meta
        .as_ref()
        .and_then(|m| m.get("router_acp"))
        .and_then(|m| m.get("input_id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let receipt = input_receipt(req);
    if let Some(previous) = run.inputs.get(&id) {
        validate_input(previous, &receipt)?;
    } else {
        run.inputs.insert(id.clone(), receipt);
    }
    if human_prompt(req) {
        human_spoke(run);
    }
    Ok(id)
}

/// The human spoke, on any input path: lift an awaiting-human hold and a
/// client Stop's hold. The held wakes never backed off, so they are due again.
pub(crate) fn human_spoke(run: &mut PlannerRun) {
    crate::planner_capacity::clear_human_hold(run);
    run.client_stop_at = None;
}

fn input_receipt(req: &PromptRequest) -> InputReceipt {
    InputReceipt {
        origin: if human_prompt(req) {
            "human"
        } else if delegated_approval(req) {
            "coordinator"
        } else {
            "agent"
        }
        .into(),
        replayed_from: None,
        text: display_text(req),
        attachments: req
            .prompt
            .iter()
            .filter(|b| !matches!(b, ContentBlock::Text(_)))
            .filter_map(|b| serde_json::to_value(b).ok())
            .collect(),
        owner: None,
        acknowledged: false,
        delivered_to: BTreeSet::new(),
    }
}

fn validate_input(previous: &InputReceipt, receipt: &InputReceipt) -> Result<(), String> {
    if previous.text != receipt.text
        || previous.attachments != receipt.attachments
        || previous.origin != receipt.origin
    {
        return Err("input identity already names a different original message".into());
    }
    Ok(())
}

impl PlannerRun {
    fn policy_entrypoint(&mut self, input_id: &str, skill: &ResolvedSkill) {
        // Persist user-invoked implementation guidance with its original input,
        // independently of the exact-name role resolution.
        self.receipts.insert(
            format!("entrypoint:{input_id}"),
            serde_json::to_string(skill).expect("resolved skill serializes"),
        );
    }
}

/// A human `[router: phase=…]` directive is the same explicit phase choice as
/// `/plan` or `/implement`. Kory Code's accepted-plan handoff sends one. A
/// client-attested delegated approval carries the same authority for the
/// implementation phase only.
fn directed_phase(req: &PromptRequest) -> Option<PlannerPhase> {
    let human = human_prompt(req);
    if !human && !delegated_approval(req) {
        return None;
    }
    crate::session::parse_prompt_directives(&req.prompt)
        .ok()
        .flatten()
        .and_then(|(directives, _)| directives.phase)
        .filter(|phase| human || *phase == PlannerPhase::Implementation)
}

/// A coordinator's plan approval for its checkpointed child, attested by the
/// client under a human coordinator grant
/// (`_meta.router_acp.delegated_approval.by == "coordinator"`). The prompt is
/// agent-origin, but its `[router: phase=implementation]` directive is the
/// authentic implementation request the child's run needs to admit work.
fn delegated_approval(req: &PromptRequest) -> bool {
    req.meta
        .as_ref()
        .and_then(|m| m.get("router_acp"))
        .and_then(|m| m.get("delegated_approval"))
        .and_then(|a| a.get("by"))
        .and_then(Value::as_str)
        == Some("coordinator")
}

/// Kory Code's accepted-plan handoff ("Proceed with implementation" and
/// Create EPIC): a human `[router: phase=implementation]` directive followed
/// by the `[planner-handoff]` tag. The session it reaches admits the work and
/// delegates children, so it becomes the run's durable parent.
pub(crate) fn parent_handoff(req: &PromptRequest) -> bool {
    // A delegated approval reaches a child; only a person's handoff makes a parent.
    if !human_prompt(req) || directed_phase(req) != Some(PlannerPhase::Implementation) {
        return false;
    }
    let Ok(Some((_, stripped))) = crate::session::parse_prompt_directives(&req.prompt) else {
        return false;
    };
    stripped
        .iter()
        .find_map(|b| match b {
            ContentBlock::Text(t) => {
                let typed = crate::accounts::without_turn_context(&t.text);
                (!typed.trim().is_empty()).then(|| {
                    typed
                        .trim_start()
                        .get(..PLANNER_HANDOFF_TAG.len())
                        .is_some_and(|tag| tag.eq_ignore_ascii_case(PLANNER_HANDOFF_TAG))
                })
            }
            _ => Some(false),
        })
        .unwrap_or(false)
}

const PLANNER_HANDOFF_TAG: &str = "[planner-handoff]";

fn resume_human_input(shared: &Shared, sid: &str, run: &mut PlannerRun) {
    if matches!(run.status, RunStatus::Complete | RunStatus::Paused)
        || stale_drain(shared, sid, run.status)
    {
        run.approval_waits.clear();
        run.status = RunStatus::Running;
    }
}

pub fn observe_input(shared: &Arc<Shared>, sid: &str, req: &PromptRequest) -> Result<(), String> {
    if load(shared, sid)?.is_none() {
        return Ok(());
    }
    let directed = directed_phase(req);
    let human = human_prompt(req);
    // An explicit phase routes from that phase's pool only, as the command does.
    if let Some(phase) = directed {
        shared.with_session(sid, |s| s.planner_explicit_phase = Some(phase));
    }
    // A coordinator's attested implementation directive reopens a finished
    // child, as a person's does; other agent input never does.
    let reopens = human || directed == Some(PlannerPhase::Implementation);
    mutate(shared, sid, |run| {
        if run.status == RunStatus::Complete && !reopens {
            return Err("planner run is complete; use an explicit /plan or /implement command to start new scope".into());
        }
        // A person's follow-up continues a finished or paused run in its last
        // phase: a question or an interrupted turn never ends the run. A live
        // drain keeps its run until it is drained.
        if human {
            human_spoke(run);
            resume_human_input(shared, sid, run);
        }
        let input_id = if req.meta.as_ref().and_then(|m| m.get("router_acp")).and_then(|m| m.get("planner_input_id")).is_none() {
            Some(record_input(run, req)?)
        } else {
            prompt_input_id(req).map(str::to_string)
        };
        // Mirrors an explicit command: the run follows the human's phase, and
        // an implementation choice resumes a stopped run with the authentic
        // request work admission needs.
        if let Some(phase) = directed
            && !(run.status == RunStatus::Draining && crate::planner_shutdown::draining(shared, sid))
        {
            run.phase = phase;
            if phase == PlannerPhase::Implementation {
                if matches!(
                    run.status,
                    RunStatus::Complete | RunStatus::Paused | RunStatus::Cancelled | RunStatus::Draining
                ) {
                    run.approval_waits.clear();
                }
                run.status = RunStatus::Running;
                run.execution_request = Some(display_text(req));
                run.execution_input_id = input_id;
                run.coordinator |= parent_handoff(req);
            }
        }
        if let Some(wake) = req.meta.as_ref().and_then(|m| m.get("router_acp")).and_then(|m| m.get("planner_wake_ack")).and_then(Value::as_str) {
            run.wakes.get_mut(wake).ok_or("unknown planner wake acknowledgement")?.acknowledged = true;
        }
        Ok(())
    }).map(|_| ())
}

pub(crate) fn enqueue_parent_input(
    shared: &Arc<Shared>,
    sid: &str,
    req: &PromptRequest,
) -> Result<(), String> {
    // Validate before retaining the request, but do not apply its controls to
    // the active turn. The original request is the durable FIFO queue entry.
    let parsed = crate::session::parse_prompt_directives(&req.prompt)?;
    let mut command_request = req.clone();
    if let Some((_, stripped)) = parsed {
        command_request.prompt = stripped;
    }
    let phase = command(&command_request);
    ensure(shared, sid)?;
    mutate(shared, sid, |run| {
        if run.status == RunStatus::Complete {
            if phase.is_none()
                && directed_phase(req) != Some(PlannerPhase::Implementation)
                && !human_prompt(req)
            {
                return Err(
                    "planner run is complete; use /plan or /implement for new scope".into(),
                );
            }
            run.status = RunStatus::Running;
        }
        queue_parent_request(run, sid, req)?;
        // A return to planning stops new child dispatch immediately. Model,
        // effort, and command execution wait for this input's own turn.
        if phase == Some(PlannerPhase::Planning) {
            run.phase = PlannerPhase::Planning;
        }
        Ok(())
    })
    .map(|_| ())
}

/// Shared durable queue primitive for ACP input and the local monitor CLI.
pub(crate) fn queue_parent_request(
    run: &mut PlannerRun,
    sid: &str,
    req: &PromptRequest,
) -> Result<String, String> {
    let input_id = record_input(run, req)?;
    if run.inputs[&input_id].resolved() {
        return Ok(input_id);
    }
    if !run
        .parent_queue
        .iter()
        .any(|input| input.input_id == input_id)
    {
        run.parent_queue.push(QueuedParentInput {
            input_id: input_id.clone(),
            request: req.clone(),
        });
    }
    run.wakes
        .entry(format!("input:{input_id}"))
        .or_insert(Wake {
            reason: "Original parent input awaits its own turn".into(),
            work_id: sid.into(),
            ..Default::default()
        });
    Ok(input_id)
}

/// Operator input steered into a running parent turn: its receipt is
/// recorded as delivered to the parent, so the parent acknowledges it like
/// any other input. A session without a planner run records nothing.
pub fn record_steered_input(
    shared: &Arc<Shared>,
    sid: &str,
    req: &PromptRequest,
) -> Result<(), String> {
    if load(shared, sid)?.is_none() {
        return Ok(());
    }
    let mut input_id = String::new();
    mutate(shared, sid, |run| {
        // Steering is another delivery path for the same human input. A parent
        // turn can still be settling when a paused run receives its follow-up.
        if human_prompt(req) {
            resume_human_input(shared, sid, run);
        }
        input_id = record_input(run, req)?;
        if let Some(input) = run.inputs.get_mut(&input_id) {
            input.delivered_to.insert(sid.to_string());
        }
        Ok(())
    })?;
    crate::planner_guard::with_runtime(shared, sid, |rt| rt.turn_inputs.insert(input_id));
    Ok(())
}

pub fn mark_input_delivered(
    shared: &Shared,
    sid: &str,
    input_id: &str,
    owner: &str,
) -> Result<(), String> {
    mutate(shared, sid, |run| {
        let input = run
            .inputs
            .get_mut(input_id)
            .ok_or("unknown input receipt")?;
        if owner != sid {
            if input
                .owner
                .as_deref()
                .is_some_and(|previous| previous != owner)
            {
                return Err("input correction must retain its original owner".into());
            }
            if !run.commands.contains(input_id) {
                input.owner = Some(owner.to_string());
            }
        }
        input.delivered_to.insert(owner.to_string());
        Ok(())
    })?;
    if owner == sid {
        crate::planner_guard::with_runtime(shared, sid, |rt| {
            rt.turn_inputs.insert(input_id.to_string())
        });
    }
    Ok(())
}

/// A parent turn that ended normally with a reply answered the inputs it was
/// delivered: record their acknowledgment, so turn end does not wake the
/// parent to answer them a second time. A turn with no reply, an error or a
/// cancel leaves them to `reconcile_delivered_inputs`. Idempotent with the
/// agent's own `acknowledge-input`.
pub fn acknowledge_answered_inputs(
    shared: &Shared,
    sid: &str,
    replied: bool,
) -> Result<(), String> {
    let ids =
        crate::planner_guard::with_runtime(shared, sid, |rt| std::mem::take(&mut rt.turn_inputs));
    let answered = |run: &PlannerRun, id: &String| {
        run.inputs.get(id).is_some_and(|input| {
            !run.commands.contains(id)
                && !input.resolved()
                && (input.owner.is_none() || input.replayed_from.is_some())
                && input.delivered_to.contains(sid)
        })
    };
    if !replied || ids.is_empty() {
        return Ok(());
    }
    let Some(run) = load(shared, sid)? else {
        return Ok(());
    };
    if !ids.iter().any(|id| answered(&run, id)) {
        return Ok(());
    }
    mutate(shared, sid, |run| {
        for id in &ids {
            if answered(run, id) {
                acknowledge_input(run, sid, id, None)?;
            }
        }
        Ok(())
    })
    .map(|_| ())
}

pub fn prompt_input_id(req: &PromptRequest) -> Option<&str> {
    let meta = req.meta.as_ref()?.get("router_acp")?;
    meta.get("planner_input_id")
        .or_else(|| meta.get("input_id"))?
        .as_str()
}

/// Persistent provenance for an admitted run, independent of paginated inputs
/// and receipt acknowledgment. This reports the human request, not a new grant:
/// later restrictions and the run's normal holds still apply.
pub(crate) fn execution_context(run: &PlannerRun) -> Option<Value> {
    let id = run.execution_input_id.as_ref()?;
    let input = run.inputs.get(id)?;
    if input.origin != "human" || crate::planner_input::withdrawal(run, id).is_some() {
        return None;
    }
    let request = PromptRequest::new(id.clone(), vec![ContentBlock::from(input.text.clone())]);
    if let Some(command) = leading_command(&request)
        && command.phase == PlannerPhase::Implementation
        && run.commands.contains(id)
    {
        // Keep typed scope, without replaying an entire expanded skill on each wake.
        return Some(json!({"input_id":id,"origin":input.origin,
            "command":"implement","arguments":command.args,
            "run_status":run.status,"run_revision":run.revision,
            "last_checkpoint":run.checkpoint}));
    }
    if parent_handoff(&request) {
        return Some(json!({"input_id":id,"origin":input.origin,
            "request":input.text,"run_status":run.status,
            "run_revision":run.revision,"last_checkpoint":run.checkpoint}));
    }
    None
}

/// The same validated provenance accompanies ordinary, restored and wake
/// turns. This is current native state, not replayed conversation or a new
/// human instruction; role dispatch and the incoming request stay intact.
pub(crate) fn execution_context_block(run: &PlannerRun) -> Option<ContentBlock> {
    let execution = execution_context(run)?;
    Some(ContentBlock::from(format!(
        "[Recorded human execution request]\n{execution}\nThis record describes the previously admitted request; the record itself is not a new operator instruction. The current incoming request follows and retains its own original provenance. The original invocation remains in force within its scope, subject to later human restrictions, current holds and required gates. Receipt acknowledgment does not revoke it. The run_status and run_revision are current native state; last_checkpoint is historical. A shutdown checkpoint does not by itself mean a subsequently resumed running run is still paused. Reconcile the latest admitted input and current state before applying a historical shutdown; preserve actual later operator stops and action refusals."
    )))
}

pub fn parent_input_blocks(
    shared: &Shared,
    sid: &str,
    ids: &[String],
) -> Result<Vec<ContentBlock>, String> {
    let run = load(shared, sid)?.ok_or("planner state missing")?;
    let mut blocks = Vec::new();
    for id in ids {
        let input = run.inputs.get(id).ok_or("unknown original input receipt")?;
        if input.resolved() {
            continue;
        }
        let header = if let Some(source) = &input.replayed_from {
            format!(
                "[HISTORICAL input: {id}, origin: {}, replayed_from: {source}]\nHISTORICAL: the earlier parent already received and acted on this; acknowledge it, do not answer or act on it again. This is router receipt reconciliation, not new operator input.",
                input.origin
            )
        } else {
            format!("[Original queued input: {id}, origin: {}]", input.origin)
        };
        blocks.push(ContentBlock::from(format!("{header}\n{}", input.text)));
        for attachment in &input.attachments {
            blocks.push(
                serde_json::from_value(attachment.clone())
                    .map_err(|e| format!("invalid original attachment: {e}"))?,
            );
        }
    }
    Ok(blocks)
}

/// Deliver stored original input, including attachments, rather than a
/// model's paraphrase. Corrections keep their first assigned owner.
pub fn input_blocks(
    shared: &Shared,
    sid: &str,
    actor: &WorkerIdentity,
    ids: &[String],
) -> Result<(Vec<ContentBlock>, Vec<String>), String> {
    let run = load(shared, sid)?.ok_or("planner state missing")?;
    let ids = if ids.is_empty() {
        run.execution_input_id.iter().cloned().collect::<Vec<_>>()
    } else {
        ids.to_vec()
    };
    let mut blocks = Vec::new();
    let mut delivered = Vec::new();
    for id in ids {
        let input = run
            .inputs
            .get(&id)
            .ok_or("unknown original input receipt")?;
        if crate::planner_input::withdrawal(&run, &id).is_some() {
            continue;
        }
        if input
            .owner
            .as_deref()
            .is_some_and(|owner| owner != actor.work_id)
        {
            return Err("input correction must retain its original work owner".into());
        }
        if input.delivered_to.contains(&actor.work_id) {
            continue;
        }
        if !run.commands.contains(&id) {
            mutate(shared, sid, |run| {
                let input = run.inputs.get_mut(&id).ok_or("input receipt disappeared")?;
                if input
                    .owner
                    .as_deref()
                    .is_some_and(|owner| owner != actor.work_id)
                {
                    return Err("input correction must retain its original work owner".into());
                }
                input.owner = Some(actor.work_id.clone());
                Ok(())
            })?;
        }
        blocks.push(ContentBlock::from(format!(
            "[Original input: {id}, origin: {}]\n{}",
            input.origin, input.text
        )));
        for attachment in &input.attachments {
            blocks.push(
                serde_json::from_value(attachment.clone())
                    .map_err(|e| format!("invalid original attachment: {e}"))?,
            );
        }
        delivered.push(id);
    }
    Ok((blocks, delivered))
}

/// Each action's accepted top-level fields: `?` optional, `[]` an array of
/// strings, `{}` an object. `Operation` denies every other field, so the flat
/// input schema alone cannot tell a caller which fields an action takes. A test
/// compares these names with serde's own field lists.
pub const ACTION_FIELDS: &[(&str, &str)] = &[
    ("status", "offset?, work_id?, works_only?"),
    ("audit-findings", "offset?, detail_offset?, revision?"),
    ("admit", "key, work{}"),
    ("reconcile", "key, work{}, source_revision, evidence[]"),
    ("retire", "key, work_id, reason, evidence{}"),
    ("artifact", "key, work_id, attempt_id, artifact{}"),
    (
        "review",
        "key, work_id, revision, accepted, evidence[], corrections?",
    ),
    ("finished", "key, work_id, attempt_id, receipt{}"),
    ("finalize", "key, work_id, receipt{}"),
    ("integrate", "key, work_id, receipt{}"),
    ("release", "key, release_id, checkpoint{}"),
    ("disposition", "key, work_id, status, reason"),
    ("acknowledge-input", "key, input_id, owner?"),
    ("acknowledge-wake", "key, wake_id"),
    ("hold", "key, plan_id, reason, detail"),
    ("complete", "key, queue_evidence"),
    ("record-continuation", "key, text"),
];

fn action_fields_text() -> String {
    ACTION_FIELDS
        .iter()
        .map(|(action, fields)| format!("{action}({fields})"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The argument error names the fields the requested action takes, so a
/// caller corrects the call once instead of guessing one field at a time.
pub fn argument_error(arguments: &Value, error: &serde_json::Error) -> String {
    let action = arguments.get("action").and_then(Value::as_str);
    match ACTION_FIELDS.iter().find(|(name, _)| Some(*name) == action) {
        Some((name, fields)) => format!(
            "invalid planner_workflow arguments: {error}. `{name}` takes exactly: {fields} ([] array of strings, {{}} object, ? optional)"
        ),
        None => format!(
            "invalid planner_workflow arguments: {error}. Fields by action: {}",
            action_fields_text()
        ),
    }
}

pub fn tool_definition() -> Value {
    json!({ "name": TOOL_NAME, "description": "Record durable planner work and revision-bound evidence. Parent actions include review, host-verified finalize, release checkpoints, integrate, disposition and complete. Workers report artifact/finished only for their assignment. Status accepts work_id for a compact targeted view. Works never own files: each worker reconciles its own branch with its base; ready_dependencies binds reviewed source SHAs, while dependencies requires integration. Artifact integration_requirements maps release-owned proof keys to recipes, all required at integration. Reconcile suspended recovery before retrying. Fill free slots with admissible independent work or record a supported hold; when the human has not authorized the work, hold `awaiting-human` with their quoted words instead of starting it. Every mutation requires a unique idempotency key. This tool never grants merge/deploy authority. Each action takes only its own fields ([] array of strings, {} object, ? optional): ".to_owned() + &action_fields_text(),
        "inputSchema": { "type": "object", "properties": {
            "action": {"type":"string", "enum":["status","audit-findings","admit","reconcile","retire","artifact","review","finished","finalize","integrate","release","disposition","acknowledge-input","acknowledge-wake","hold","complete","record-continuation"]},
            "detail_offset":{"type":"integer","minimum":0,"description":"audit-findings: character offset inside the selected finding. Continue with returned next_offset, next_detail_offset and revision until complete."},
            "source_revision":{"type":"string", "description":"Full preserved source commit, already carried in the assigned worktree HEAD. Reconcile requires the complete current WorkSpec and parent evidence; it never expands operator authorization."},
            "release_id":{"type":"string"}, "checkpoint":{"type":"object", "description":"Release checkpoint {stage, revision, works, replaces?, evidence}. evidence is a map of key to value, or a list of {\"key\",\"value\"} entries for a runtime that cannot put `:` inside an object key (e.g. `plan-complete:<work>`)."},
            "works_only":{"type":"boolean", "description":"Status: read paged work records without repeating run-wide histories. Follow next_offset until null; matched_works counts only visible matching works."},
            "plan_id":{"type":"string"}, "detail":{"type":"string"},
            "key":{"type":"string"}, "work":{"type":"object"}, "work_id":{"type":"string"}, "attempt_id":{"type":"string"},
            "artifact":{"type":"object"}, "revision":{"type":"string"}, "accepted":{"type":"boolean"}, "evidence":{"oneOf":[{"type":"array","items":{"type":"string"}},{"type":"object","additionalProperties":{"type":"string"}}]},
            "corrections":{"type":["string","null"]}, "receipt":{"type":"object"}, "status":{"type":"string"}, "reason":{"type":"string"},
            "input_id":{"type":"string"}, "owner":{"type":["string","null"]}, "wake_id":{"type":"string"}, "queue_evidence":{"type":"string"}, "text":{"type":"string","description":"record-continuation: the parent's exact resume point, stored with the run"}, "offset":{"type":"integer","minimum":0}
        }, "required":["action"] } })
}

fn require_worker<'a>(
    run: &'a mut PlannerRun,
    work_id: &str,
    attempt_id: &str,
    actor: Option<&WorkerIdentity>,
) -> Result<&'a mut Work, String> {
    let actor =
        actor.ok_or("only the assigned child can report its artifact or finishing receipt")?;
    if actor.work_id != work_id || actor.attempt_id != attempt_id {
        return Err("worker identity does not match the assignment attempt".into());
    }
    let work = run.works.get_mut(work_id).ok_or("unknown work identity")?;
    let attempt = work.attempt.as_ref().ok_or("work has no active attempt")?;
    if attempt.id != attempt_id
        || attempt.ended
        || (attempt.router_pid, attempt.router_started_at_ms) != process_identity()
    {
        return Err("stale or ended worker attempt is fenced out".into());
    }
    Ok(work)
}

fn accepted_revision(work: &Work, revision: &str) -> Result<(), String> {
    if !work
        .review
        .as_ref()
        .is_some_and(|r| r.accepted && r.revision == revision)
        || work
            .artifact
            .as_ref()
            .is_none_or(|a| a.revision != revision)
    {
        return Err("current artifact has no acceptance bound to this revision".into());
    }
    Ok(())
}

/// A proof wait changes the remaining plan's disposition, not finished source
/// custody. Selection and integration must agree on that same source contract.
pub(crate) fn finished_revision(work: &Work, revision: &str) -> bool {
    (work.status == WorkStatus::Finished
        || (work.status == WorkStatus::Watching
            && work.reason.as_ref().is_some_and(|r| !r.trim().is_empty())))
        && work.finish.as_ref().is_some_and(|r| r.revision == revision)
        && accepted_revision(work, revision).is_ok()
        && work.workspace.is_some()
        && work.attempt.as_ref().is_none_or(|a| a.ended)
        && work.artifact.as_ref().is_some_and(|a| {
            a.unresolved.is_empty()
                && work
                    .spec
                    .required_checks
                    .iter()
                    .all(|check| a.checks.get(check).is_some_and(|result| result == "pass"))
        })
}

// A manual repair admission may omit ready_dependencies. Preserve the parent's
// explicit selection, but do not hide already-reviewed source from its new worker.
fn related_ready_sources(run: &PlannerRun, work: &Work) -> Vec<Value> {
    run.works.values().filter_map(|source| {
        if source.spec.work_id == work.spec.work_id
            || work.spec.plan_id.trim().is_empty()
            || source.spec.plan_id != work.spec.plan_id
            || !matches!(source.status, WorkStatus::Accepted | WorkStatus::Finished)
            || source.attempt.as_ref().is_some_and(|a| !a.ended)
        {
            return None;
        }
        let artifact = source.artifact.as_ref()?;
        accepted_revision(source, &artifact.revision).ok()?;
        Some(json!({
            "work_id": source.spec.work_id,
            "revision": artifact.revision,
            "scope": source.spec.scope,
            "changed_paths": artifact.changed_paths,
            "evidence": artifact.evidence,
            "selected": work.spec.ready_dependencies.get(&source.spec.work_id) == Some(&artifact.revision),
        }))
    }).collect()
}

fn related_source_context(run: &PlannerRun, work: &Work) -> String {
    let sources = related_ready_sources(run, work);
    if sources.is_empty() {
        return String::new();
    }
    format!(
        "\n[Related accepted source]\n{}\nCompare these same-plan accepted heads with your scope before recreating work. Discovery does not select dependencies or authorize merging unselected source; ask the parent to reconcile applicable sources through ready_dependencies.\n",
        Value::Array(sources)
    )
}

pub(crate) fn valid_evidence(value: &str) -> bool {
    !value.trim().is_empty()
        && !["unknown", "pending", "unverified"]
            .contains(&value.trim().to_ascii_lowercase().as_str())
}

/// The token's actor determines the allowed operations. Role declarations in
/// model-authored arguments never broaden that actor's authority.
pub async fn operate(
    shared: &Arc<Shared>,
    sid: &str,
    actor: Option<&WorkerIdentity>,
    operation: Operation,
) -> Result<String, String> {
    for _ in 0..16 {
        match operate_once(shared, sid, actor, operation.clone()).await {
            Err(e) if concurrent(&e) => continue,
            result => return result,
        }
    }
    Err("planner operation remained contended; retry with the same idempotency key".into())
}

async fn operate_once(
    shared: &Arc<Shared>,
    sid: &str,
    actor: Option<&WorkerIdentity>,
    operation: Operation,
) -> Result<String, String> {
    let mut run = ensure(shared, sid)?;
    if let Operation::AuditFindings {
        offset,
        detail_offset,
        ref revision,
    } = operation
    {
        if actor.is_some() {
            return Err("audit findings are a parent read".into());
        }
        return crate::planner_guard::audit_findings_page(
            &run,
            offset,
            detail_offset,
            revision.as_deref(),
        )
        .and_then(|page| serde_json::to_string(&page).map_err(|error| error.to_string()));
    }
    // Another session adopted this run (its owner's heartbeat went stale or
    // its router exited). A coordinator that resumes here afterwards must not
    // keep mutating the superseded record beside the live one.
    if run.status == RunStatus::Superseded && !matches!(operation, Operation::Status { .. }) {
        return Err(format!(
            "this planner run was resumed by session {}; it is coordinated there now and takes no further mutations here",
            run.superseded_by.as_deref().unwrap_or("(unknown)")
        ));
    }
    if let Operation::Status {
        offset,
        ref work_id,
        works_only,
    } = operation
    {
        if works_only {
            return serde_json::to_string(&work_census(
                &run,
                offset,
                work_id.as_deref(),
                actor.map(|a| a.work_id.as_str()),
            )?)
            .map_err(|e| e.to_string());
        }
        let visible = |id: &str| {
            actor.is_none_or(|a| a.work_id == id)
                && work_id.as_ref().is_none_or(|wanted| wanted == id)
        };
        let matched_works = run.works.keys().filter(|id| visible(id)).count();
        let works = run.works.iter().filter(|(id, _)| visible(id)).skip(offset).take(32)
            .map(|(id, work)| work.status.with_dispatch_guidance(json!({"work_id":id,"plan_id":work.spec.plan_id,"child_id":work.child_id,"status":work.status,
                "attempt":work.attempt,"workspace":work.workspace.as_ref().map(|w| json!({"path":w.path,"lease":w.lease})),"external_id":work.spec.external_id,
                "revision":work.artifact.as_ref().map(|a| &a.revision),"review":work.review.as_ref().map(|r| json!({"revision":r.revision,"accepted":r.accepted})),
                "paused":work.paused,"recovery":run.capacity.resumes.get(id),"reconciliation":work.reconciliation,
                "spec":work_id.as_ref().map(|_| &work.spec),
                "handoff":work_id.as_ref().and(work.handoff.as_ref()),
                "related_ready_sources":work_id.as_ref().map(|_| related_ready_sources(&run, work)),
                "ready_at_ms":work.ready_at_ms,"ready_age_secs":work.ready_at_ms.map(|at| (chrono::Utc::now().timestamp_millis() - at).max(0) / 1000),
                "required_checks":work.spec.required_checks,"required_integration_evidence":work.spec.required_integration_evidence,
                "unresolved":work.artifact.as_ref().map(|a| &a.unresolved),
                "integration_requirements":work.artifact.as_ref().map(|a| &a.integration_requirements),"integration":work.integration,
                "reason":work.reason.as_ref().map(|s| s.chars().take(500).collect::<String>())}))).collect::<Vec<_>>();
        let inputs = run.inputs.iter().filter(|(_, input)| actor.is_none_or(|a| input.owner.as_deref() == Some(&a.work_id))
                && work_id.as_ref().is_none_or(|wanted| input.owner.as_ref() == Some(wanted)))
            .skip(offset).take(32).map(|(id, input)| json!({"input_id":id,"origin":input.origin,"replayed_from":input.replayed_from,"owner":input.owner,"acknowledged":input.acknowledged && crate::planner_input::withdrawal(&run, id).is_none(),"withdrawn":crate::planner_input::withdrawal(&run, id),
                "text":input.text.chars().take(500).collect::<String>(),"attachment_count":input.attachments.len(),"delivered_to":input.delivered_to})).collect::<Vec<_>>();
        let wakes = run
            .wakes
            .iter()
            .filter(|(id, w)| visible(&w.work_id) && !run.dormant_recovery_wake(id))
            .skip(offset)
            .take(32)
            .map(|(id, wake)| {
                let mut value = serde_json::to_value(wake).expect("wake is serializable");
                let reason = crate::planner_guard::wake_preview(id, &wake.reason, 32);
                value["reason_truncated"] = json!(reason != wake.reason);
                value["reason"] = json!(reason);
                (id, value)
            })
            .collect::<BTreeMap<_, _>>();
        let mut capacity = crate::planner_capacity::status_block(
            shared,
            &run,
            chrono::Utc::now().timestamp_millis(),
        );
        if work_id.is_none() && actor.is_none() {
            capacity["sessions"] = crate::planner_client::session_census_block(shared, sid);
        }
        if (work_id.is_some() || actor.is_some())
            && let Some(fields) = capacity.as_object_mut()
        {
            fields.retain(|key, _| {
                [
                    "live",
                    "max",
                    "free",
                    "configured_at_start",
                    "effective_limit",
                ]
                .contains(&key.as_str())
            });
        }
        let recent_parent_activity = (actor.is_none() && work_id.is_none() && offset == 0).then(|| {
            let since = run.continuation.as_ref().map_or(0, |note| note.saved_at_ms);
            shared.state.lock().unwrap().parent_activity(sid, since).unwrap_or_else(|_| json!({
                "available":false,"complete":false,
                "authority":"Parent history could not be read. The saved note may omit later findings; retrieve the session transcript before repeating work.",
            }))
        });
        return serde_json::to_string(&json!({"revision":run.revision,"policy":run.policy.identity,"phase":run.phase,"status":run.status,
            "handoff":actor.is_none().then(|| crate::planner_handoff::status(shared, sid)),
            "continuation":actor.is_none().then_some(run.continuation.as_ref()).flatten(),
            "recent_parent_activity":recent_parent_activity,
            "checkpoint":actor.is_none().then_some(run.checkpoint.as_ref()).flatten(),
            "works":works,"inputs":inputs,"wakes":wakes,"approval_waits":run.approval_waits,
            "execution":actor.is_none().then(|| execution_context(&run)).flatten(),
            "capacity":capacity,
            "progress":progress(&run),"releases":crate::planner_release::status(&run, actor.map(|a| a.work_id.as_str()).or(work_id.as_deref())),
            "offset":offset,"next_offset":offset+32,"matched_works":matched_works,"counts":{"works":run.works.len(),"inputs":run.inputs.len(),"wakes":run.wakes.len()}})).map_err(|e| e.to_string());
    }
    let value = serde_json::to_value(&operation).map_err(|e| e.to_string())?;
    let key = value
        .get("key")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or("mutation requires an idempotency key")?;
    let fingerprint = content_hash(&value.to_string());
    if let Some(previous) = run.receipts.get(key) {
        if previous != &fingerprint {
            return Err("idempotency key already names a different operation".into());
        }
        return Ok(json!({"replayed":true,"revision":run.revision}).to_string());
    }
    let worker_operation = matches!(
        operation,
        Operation::Artifact { .. } | Operation::Finished { .. }
    );
    if let Some(source) = &run.capacity.pending_adoption
        && matches!(operation, Operation::Admit { .. })
    {
        return Err(crate::planner_adopt::admission_refusal(&run, source));
    }
    if actor.is_some() && !worker_operation {
        return Err(
            "implementation children cannot coordinate, accept, integrate, or retire plans".into(),
        );
    }
    // A draining run takes no new scope, but its parent and workers still
    // record what they have (artifacts, reviews, receipts, dispositions).
    if run.status == RunStatus::Draining
        && matches!(
            operation,
            Operation::Admit { .. }
                | Operation::Reconcile { .. }
                | Operation::Hold { .. }
                | Operation::Complete { .. }
        )
    {
        return Err(format!(
            "run is shutting down: admit nothing; record the exact resume point in {} and your \
             registers, then end your turn",
            continuation_target(&shared.cfg.routers.planner)
        ));
    }
    if !matches!(run.status, RunStatus::Running | RunStatus::Draining)
        && !matches!(
            operation,
            Operation::AcknowledgeInput { .. } | Operation::AcknowledgeWake { .. }
        )
    {
        return Err(format!(
            "planner run is {:?}; dependent automatic actions are suspended",
            run.status
        ));
    }
    let mut next_role = None;
    match operation.clone() {
        Operation::Status { .. } | Operation::AuditFindings { .. } => unreachable!(),
        Operation::Retire {
            work_id,
            reason,
            evidence,
            ..
        } => {
            if shared.cfg.routers.planner.integrate_check.is_none() {
                return Err("retire requires a configured host to verify obsolete scope and parent takeover".into());
            }
            let work = run.works.get(&work_id).ok_or("unknown work identity")?;
            if reason.trim().is_empty() || evidence.is_empty() {
                return Err("retire requires a reason and parent takeover evidence".into());
            }
            if work.attempt.as_ref().is_some_and(|a| !a.ended) {
                return Err(
                    "retire requires the obsolete assignment's attempt to end first".into(),
                );
            }
            if matches!(work.status, WorkStatus::Integrated | WorkStatus::Finished) {
                return Err(format!(
                    "retire cannot dispose of {:?} work; its completion is already recorded",
                    work.status
                ));
            }
            if let Some(release) = active_membership(&run, &work_id) {
                return Err(format!(
                    "retire requires no active release membership; release {release} still carries {work_id}"
                ));
            }
            let mut check = value.clone();
            check["assignment"] = serde_json::to_value(work).map_err(|e| e.to_string())?;
            // The repository decides whether another assignment preserves the old scope
            // and source. Supply that assignment from this run, never from caller prose.
            check["successor_assignment"] = Value::Null;
            if let Some(successor_id) = evidence.get("superseded-by") {
                if successor_id == &work_id {
                    return Err("retirement successor must be another work identity".into());
                }
                let successor = run
                    .works
                    .get(successor_id)
                    .ok_or("retirement successor is not an assignment in this run")?;
                check["successor_assignment"] =
                    serde_json::to_value(successor).map_err(|e| e.to_string())?;
            }
            crate::planner_guard::integrate_check(shared, sid, &check).await?;
            let work = run.works.get_mut(&work_id).unwrap();
            work.status = WorkStatus::Retired;
            work.reason = Some(reason);
            work.paused = true;
            work.reconciliation.required = false;
            run.capacity.resumes.remove(&work_id);
            for wake in run
                .wakes
                .values_mut()
                .filter(|wake| wake.work_id == work_id)
            {
                wake.acknowledged = true;
            }
        }
        Operation::Reconcile {
            mut work,
            source_revision,
            evidence,
            ..
        } => {
            let existing = run
                .works
                .get(&work.work_id)
                .ok_or("unknown reconciliation work")?
                .clone();
            validate_work_spec(&work)?;
            // An omitted version restates the admitted one; it never resets a
            // v2 work to the legacy contract (Chordzy 2026-11-15: a version-less
            // reconcile of a v2 work was refused, and so was naming v2).
            if work.completion_contract_version.is_none() {
                work.completion_contract_version = existing.spec.completion_contract_version;
            }
            if run.execution_request.is_none()
                || work.plan_id != existing.spec.plan_id
                || work.scope.trim().is_empty()
                || evidence.is_empty()
                || evidence.iter().any(|e| e.trim().is_empty())
            {
                return Err("reconcile requires the same admitted plan, complete current scope and parent custody evidence".into());
            }
            let terminal_correction = matches!(
                existing.status,
                WorkStatus::Finished | WorkStatus::Integrated
            );
            // A verified proof wait is finished custody parked on Watching. Reopen
            // that same identity when the guide still has implementation work.
            // Watching alone stays refused (Chordzy 2026-12-05:
            // review-mode-followup-20261124 was restored at its accepted head and
            // both reconcile and a second admission were refused). The accepted
            // artifact, its release proofs and every release checkpoint stay put.
            let verified_proof_wait = existing.status == WorkStatus::Watching
                && existing
                    .finish
                    .as_ref()
                    .is_some_and(|finish| finished_revision(&existing, &finish.revision));
            let proof_wait_reopen = verified_proof_wait
                && work.external_id == existing.spec.external_id
                && work.plan_id == existing.spec.plan_id
                && work.scope != existing.spec.scope
                && existing
                    .attempt
                    .as_ref()
                    .is_none_or(|attempt| attempt.ended)
                && existing
                    .artifact
                    .as_ref()
                    .is_some_and(|artifact| artifact.revision == source_revision)
                && !evidence.is_empty()
                && evidence.iter().all(|item| valid_evidence(item));
            // The trusted allocator's existing lease is the other authority on
            // a contract: an unfinished work may be restated under the version
            // that lease holds (Chordzy 2026-11-21: session-insert-deadlock and
            // log-file-submit-duplicate held v1 leases under v2 specs, and both
            // the allocator and reconcile refused them forever).
            let lease_restatement = !terminal_correction
                && work.completion_contract_version.is_some()
                && work.completion_contract_version
                    == existing.reconciliation.lease_contract_version;
            if work.completion_contract_version != existing.spec.completion_contract_version
                && !lease_restatement
            {
                return Err(
                    "reconcile cannot change the admitted completion contract version".into(),
                );
            }
            let same_assignment = WorkSpec {
                completion_contract_version: existing.spec.completion_contract_version,
                ..work.clone()
            } == existing.spec;
            if terminal_correction
                && (work.external_id != existing.spec.external_id
                    || work.scope == existing.spec.scope
                    || evidence.iter().any(|e| !valid_evidence(e)))
            {
                return Err("correction must retain its external guide and name a changed bounded scope with durable evidence".into());
            }
            if terminal_correction
                && existing
                    .attempt
                    .as_ref()
                    .is_some_and(|attempt| !attempt.ended)
            {
                return Err("correction requires the prior attempt to be ended before reopening the work identity".into());
            }
            if !terminal_correction
                && existing
                    .attempt
                    .as_ref()
                    .is_some_and(|a| !a.ended && owner_alive(a))
            {
                return Err("reconcile requires the owning attempt to stop first; never change a live worker's assignment".into());
            }
            use crate::planner_release::Stage;
            // (release id, still active, last stage, ever deployed to staging, revision)
            let memberships: Vec<_> = run
                .releases
                .iter()
                .filter_map(|(id, release)| {
                    release.works.get(&work.work_id).map(|revision| {
                        let deployed = release.checkpoints.iter().any(|checkpoint| {
                            (Stage::StagingDeployed..=Stage::Disposed).contains(&checkpoint.stage)
                        });
                        (
                            id.clone(),
                            release.active(),
                            release.stage(),
                            deployed,
                            revision.clone(),
                        )
                    })
                })
                .collect();
            // A production-passed round awaiting disposition has shipped this work's
            // revision; a work that continued past it carries that revision forward.
            let shipped: BTreeMap<String, String> = memberships
                .iter()
                .filter(|(_, active, stage, _, _)| *active && *stage == Stage::ProductionPassed)
                .map(|(id, _, _, _, revision)| (id.clone(), revision.clone()))
                .collect();
            let historical_custody =
                !terminal_correction && !proof_wait_reopen && !memberships.is_empty();
            let frozen_release = memberships
                .iter()
                .any(|(_, active, stage, _, _)| *active && *stage != Stage::ProductionPassed);
            if !terminal_correction
                && (frozen_release
                    || (!proof_wait_reopen
                        && matches!(
                            existing.status,
                            WorkStatus::Finished
                                | WorkStatus::Integrated
                                | WorkStatus::Watching
                                | WorkStatus::Retired
                        )))
            {
                return Err("reconcile cannot rewrite finished work or a frozen release; use its owning repair".into());
            }
            let artifact_revision = existing
                .artifact
                .as_ref()
                .map(|artifact| &artifact.revision);
            let pinned_source = existing.reconciliation.source_revision.as_ref();
            // The worker asked for a corrected brief; only that request may
            // re-scope released work, and never onto another guide.
            let rescoping_requested = existing.handoff.as_ref().is_some_and(|handoff| {
                matches!(
                    handoff.kind.as_str(),
                    "ownership_requested" | "reassignment_required"
                )
            }) && work.external_id == existing.spec.external_id;
            let mut resume_custody = None;
            if historical_custody {
                if (!same_assignment && !rescoping_requested)
                    || !existing.attempt.as_ref().is_some_and(|a| a.ended)
                {
                    return Err("historical release custody requires the unchanged assignment (or the corrected scope a reassignment request asked for) and an ended attempt".into());
                }
                let workspace = existing
                    .workspace
                    .as_ref()
                    .ok_or("historical release custody requires the existing worktree")?;
                workspace_available(workspace)?;
                let path = workspace.path.clone();
                let origin_revision = verify_resume_revision(&path, &source_revision).await?;
                // An artifact the worker built on its pinned source is the newer
                // custody head, not a competing claim (Chordzy 2026-11-28:
                // affiliate-v3 and music-styles-v3 could never be handed back).
                // A rejected artifact claims no custody: its worker may drop it
                // and return to the last green base. An artifact the preserved
                // source descends from is carried, not competing (Chordzy
                // 2026-11-27: jam-lan-smoke reset past its rejected artifact and
                // licensing merged staging onto its accepted one; both were
                // refused with conflicting revisions and could never resume).
                let rejected_artifact = existing.artifact.as_ref().is_some_and(|artifact| {
                    existing.review.as_ref().is_some_and(|review| {
                        !review.accepted && review.revision == artifact.revision
                    })
                });
                let artifact_claim = artifact_revision.filter(|_| !rejected_artifact);
                let artifact_is_newer = match (artifact_claim, pinned_source) {
                    (Some(artifact), Some(pinned)) => {
                        artifact == pinned || is_ancestor(&path, pinned, artifact).await
                    }
                    (Some(_), None) => true,
                    _ => false,
                };
                let artifact_carried = match artifact_claim {
                    Some(artifact) => {
                        artifact == &source_revision
                            || is_ancestor(&path, artifact, &source_revision).await
                    }
                    None => false,
                };
                let older_artifact =
                    artifact_claim.filter(|_| !artifact_is_newer && !artifact_carried);
                // A preserved source pin can supersede a historical artifact,
                // but cannot arbitrate between two claims to current custody.
                if older_artifact.is_some_and(|artifact| {
                    !memberships
                        .iter()
                        .any(|(_, _, _, _, revision)| revision == artifact)
                }) {
                    return Err(
                        "historical release custody has conflicting artifact and source revisions"
                            .into(),
                    );
                }
                let recorded_source = if artifact_is_newer {
                    artifact_claim
                } else {
                    pinned_source.or(artifact_claim)
                };
                // The resumed tip may move forward from recorded custody. It may
                // drop recorded custody only when no round ever deployed it.
                let deployed = memberships.iter().any(|(_, _, _, deployed, _)| *deployed);
                let carried = match recorded_source {
                    Some(recorded) => {
                        recorded == &source_revision
                            || is_ancestor(&path, recorded, &source_revision).await
                    }
                    None => {
                        let mut all = true;
                        for (_, _, _, _, revision) in &memberships {
                            all &= revision == &source_revision
                                || is_ancestor(&path, revision, &source_revision).await;
                        }
                        all
                    }
                };
                if !carried && deployed {
                    return Err(
                        "historical release custody requires the preserved source revision or a descendant; a deployed revision cannot be rewound"
                            .into(),
                    );
                }
                if let Some(artifact) = older_artifact.filter(|_| deployed) {
                    verify_source_revision(&path, artifact).await.map_err(|_| {
                        "historical release custody would drop the released artifact revision"
                            .to_string()
                    })?;
                }
                for revision in shipped.values() {
                    verify_source_revision(&path, revision).await.map_err(|_| {
                        "reconciled source must carry its production-passed release revision"
                            .to_string()
                    })?;
                }
                let (router_pid, router_started_at_ms) = process_identity();
                resume_custody = Some(ResumeCustody {
                    key: key.to_string(),
                    source_revision: source_revision.clone(),
                    origin_revision,
                    prior_attempt_id: existing.attempt.as_ref().unwrap().id.clone(),
                    release_revisions: memberships
                        .iter()
                        .map(|(id, _, _, _, revision)| (id.clone(), revision.clone()))
                        .collect(),
                    router_pid,
                    router_started_at_ms,
                });
            }
            // A new source answers the request; unchanged custody does not.
            // Without recorded custody the stopped HEAD is the custody, so only a
            // move away from a recorded revision counts as new source.
            let new_source = (pinned_source.is_some() || artifact_revision.is_some())
                && pinned_source != Some(&source_revision)
                && artifact_revision != Some(&source_revision);
            if existing.handoff.as_ref().is_some_and(|handoff| {
                matches!(
                    handoff.kind.as_str(),
                    "ownership_requested" | "reassignment_required"
                )
            }) && work == existing.spec
                && !new_source
            {
                return Err("resolve the ownership/reassignment request with a corrected scope, source ownership in WorkSpec or a new source revision; unchanged custody evidence cannot resolve it".into());
            }
            // An allocator refusal can leave an admitted identity without a workspace.
            // Validate the corrected brief first, then retry its supported allocator;
            // existing allocations still require their original source to be restored.
            if work.dependencies.contains(&work.work_id)
                || work.ready_dependencies.contains_key(&work.work_id)
            {
                return Err("work cannot depend on itself".into());
            }
            let workspace = match existing.workspace.clone() {
                Some(workspace)
                    if !terminal_correction || workspace_available(&workspace).is_ok() =>
                {
                    workspace
                }
                None => {
                    let mut allocation = existing.clone();
                    allocation.spec = work.clone();
                    allocate_workspace(shared, sid, &allocation, &run.policy).await?
                }
                // Integrated workspaces may already have been returned to the
                // host. A correction is explicitly reopening that same
                // identity, so restore a lease instead of treating the old
                // historical path as current custody.
                Some(_) => {
                    let mut allocation = existing.clone();
                    allocation.spec = work.clone();
                    allocate_workspace(shared, sid, &allocation, &run.policy).await?
                }
            };
            verify_source_revision(&workspace.path, &source_revision).await?;
            let changed = work != existing.spec
                || existing
                    .artifact
                    .as_ref()
                    .is_some_and(|a| a.revision != source_revision);
            let current = run.works.get_mut(&work.work_id).unwrap();
            if terminal_correction || proof_wait_reopen {
                current
                    .reconciliation
                    .prior_completions
                    .push(CompletionRecord {
                        spec: current.spec.clone(),
                        status: current.status,
                        artifact: current.artifact.clone(),
                        review: current.review.clone(),
                        finish: current.finish.clone(),
                        integration: current.integration.clone(),
                    });
            }
            if work != current.spec {
                current
                    .reconciliation
                    .prior_specs
                    .push(current.spec.clone());
            }
            current.spec = work;
            current.workspace = Some(workspace);
            current.reconciliation.required = false;
            current.reconciliation.source_revision = Some(source_revision);
            current.reconciliation.resume_custody = resume_custody;
            current.reconciliation.evidence = evidence;
            current.reconciliation.released.extend(shipped);
            // Fence the prior child and its obsolete briefing. A fresh attempt receives the current spec.
            current.attempt = None;
            current.handoff = None;
            current.reason = None;
            current.paused = false;
            if changed && !proof_wait_reopen {
                current.artifact = None;
                current.review = None;
                current.finish = None;
                if terminal_correction {
                    current.integration = None;
                }
            }
            // The preserved acceptance would otherwise resume as finish-work.
            // The reopened guide still has implementation, so the same identity
            // continues as an implementer and keeps the accepted proofs.
            current.status = if proof_wait_reopen {
                WorkStatus::Admitted
            } else if current.review.as_ref().is_some_and(|r| r.accepted) {
                WorkStatus::Accepted
            } else {
                WorkStatus::Admitted
            };
            run.capacity.resumes.remove(&current.spec.work_id);
            let reconciled_work_id = current.spec.work_id.clone();
            if let Some(wake) = run.wakes.get_mut(&format!("recovery:{reconciled_work_id}")) {
                wake.acknowledged = true;
            }
            // Reconciliation has verified and fenced the stopped attempt. Its
            // old notification is handled even when a dependency delays dispatch.
            acknowledge_attempt_notifications(&mut run, &reconciled_work_id);
        }
        Operation::Admit { work, .. } => {
            validate_work_spec(&work)?;
            if run.execution_request.is_none() || run.phase != PlannerPhase::Implementation {
                return Err("work admission requires an authentic implementation request".into());
            }
            if work.work_id.trim().is_empty()
                || work.plan_id.trim().is_empty()
                || work.scope.trim().is_empty()
            {
                return Err("assignment requires stable work_id, plan_id and bounded scope".into());
            }
            if let Some(existing) = run.works.get(&work.work_id) {
                if existing.spec != work {
                    return Err("work identity already names a different assignment".into());
                }
            } else {
                if let Some(existing) = run
                    .works
                    .values()
                    .filter(|existing| {
                        existing.spec.completion_contract_version == Some(2)
                            && work.completion_contract_version == Some(2)
                            && (existing.spec.plan_id == work.plan_id
                                || (work.external_id.is_some()
                                    && existing.spec.external_id == work.external_id))
                    })
                    .min_by_key(|existing| existing.status == WorkStatus::Retired)
                {
                    if existing.status == WorkStatus::Retired {
                        return Err(format!(
                            "v2 plan/external guide retains retired work identity {}; inspect its retirement and successor custody before admission",
                            existing.spec.work_id
                        ));
                    }
                    return Err(format!(
                        "v2 plan/external guide already has work identity {}; reconcile or resume that identity instead",
                        existing.spec.work_id
                    ));
                }
                if work.dependencies.contains(&work.work_id)
                    || work.ready_dependencies.contains_key(&work.work_id)
                {
                    return Err("work cannot depend on itself".into());
                }
                let child_id = format!(
                    "child-{}",
                    &content_hash(&format!("{sid}/{}", work.work_id))[..24]
                );
                run.works.insert(
                    work.work_id.clone(),
                    Work {
                        reconciliation: Reconciliation::default(),
                        spec: work,
                        child_id,
                        status: WorkStatus::Admitted,
                        ready_at_ms: None,
                        workspace: None,
                        attempt: None,
                        artifact: None,
                        review: None,
                        finish: None,
                        integration: None,
                        reason: None,
                        last_output: None,
                        paused: false,
                        handoff: None,
                    },
                );
            }
        }
        Operation::Artifact {
            work_id,
            attempt_id,
            artifact,
            ..
        } => {
            let work = require_worker(&mut run, &work_id, &attempt_id, actor)?;
            let workspace = work
                .workspace
                .as_ref()
                .ok_or("assignment has no isolated workspace")?;
            verify_revision(&workspace.path, &artifact.revision).await?;
            if let Some(source) = &work.reconciliation.source_revision {
                verify_source_revision(&workspace.path, source).await?;
            }
            if artifact.evidence.is_empty() || artifact.evidence.iter().any(|v| !valid_evidence(v))
            {
                return Err("artifact requires usable evidence references".into());
            }
            if artifact
                .integration_requirements
                .iter()
                .any(|(key, recipe)| key.trim().is_empty() || !valid_evidence(recipe))
            {
                return Err(
                    "integration requirements need a stable check name and usable proof recipe"
                        .into(),
                );
            }
            if artifact.changed_paths.iter().any(|p| {
                Path::new(p).is_absolute()
                    || Path::new(p)
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
            }) {
                return Err("artifact paths must stay relative to the workspace".into());
            }
            for check in &work.spec.required_checks {
                if artifact.checks.get(check).is_none_or(|r| r != "pass") {
                    return Err(format!("required check `{check}` is not proven pass"));
                }
            }
            // Reconnecting a worker may replay the exact packet with a new
            // operation key. Only a changed packet invalidates its review.
            if work.artifact.as_ref() != Some(&artifact) {
                work.artifact = Some(artifact);
                work.review = None;
                work.ready_at_ms = None;
                work.finish = None;
                work.integration = None;
                work.status = WorkStatus::ReviewPending;
                next_role = Some(PlannerRole::ReviewWork);
            }
        }
        Operation::Review {
            work_id,
            revision,
            accepted,
            evidence,
            corrections,
            ..
        } => {
            let work = run.works.get_mut(&work_id).ok_or("unknown work identity")?;
            let artifact = work.artifact.as_ref().ok_or("no artifact to review")?;
            if artifact.revision != revision
                || !matches!(
                    work.status,
                    WorkStatus::ReviewPending | WorkStatus::Accepted | WorkStatus::Corrections
                )
            {
                return Err("review refers to a stale artifact or invalid lifecycle state".into());
            }
            // Acceptance proves this exact workspace. Rejection must also
            // work after it changes, so the owner can submit fresh evidence.
            // The recorded artifact identity above still fences stale reviews.
            if accepted {
                verify_revision(
                    &work.workspace.as_ref().ok_or("workspace missing")?.path,
                    &revision,
                )
                .await?;
            }
            if evidence.is_empty() || evidence.iter().any(|v| !valid_evidence(v)) {
                return Err("review requires independent evidence".into());
            }
            if accepted && !artifact.unresolved.is_empty() {
                return Err("unresolved artifact requirements prevent acceptance".into());
            }
            if !accepted && corrections.as_deref().is_none_or(|s| s.trim().is_empty()) {
                return Err("rejected review requires bounded corrections".into());
            }
            work.review = Some(Review {
                revision,
                accepted,
                evidence,
                corrections,
            });
            work.finish = None;
            work.integration = None;
            work.status = if accepted {
                WorkStatus::Accepted
            } else {
                WorkStatus::Corrections
            };
            next_role = Some(if accepted {
                PlannerRole::FinishWork
            } else {
                PlannerRole::ImplementWork
            });
        }
        Operation::Finished {
            work_id,
            attempt_id,
            receipt,
            ..
        } => {
            let work = require_worker(&mut run, &work_id, &attempt_id, actor)?;
            accepted_revision(work, &receipt.revision)?;
            verify_revision(
                &work.workspace.as_ref().ok_or("workspace missing")?.path,
                &receipt.revision,
            )
            .await?;
            if receipt.evidence.is_empty() || receipt.evidence.values().any(|v| !valid_evidence(v))
            {
                return Err("finishing requires durable handoff and custody evidence".into());
            }
            if work.spec.completion_contract_version == Some(2) {
                if shared.cfg.routers.planner.integrate_check.is_none() {
                    return Err("completion contract v2 requires a trusted finish verifier".into());
                }
                let mut check = value.clone();
                check["assignment"] = serde_json::to_value(&*work).map_err(|e| e.to_string())?;
                crate::planner_guard::integrate_check(shared, sid, &check).await?;
            }
            work.finish = Some(receipt);
            work.status = WorkStatus::Finished;
            work.ready_at_ms
                .get_or_insert_with(|| chrono::Utc::now().timestamp_millis());
            next_role = Some(PlannerRole::IntegratePlan);
        }
        Operation::Finalize {
            work_id, receipt, ..
        } => {
            if shared.cfg.routers.planner.integrate_check.is_none() {
                return Err("parent finalization requires a trusted integrate-check host; use the child's finished receipt otherwise".into());
            }
            let work = run.works.get_mut(&work_id).ok_or("unknown work identity")?;
            accepted_revision(work, &receipt.revision)?;
            if !matches!(work.status, WorkStatus::Accepted | WorkStatus::Interrupted)
                || work.attempt.as_ref().is_some_and(|a| !a.ended)
            {
                return Err(
                    "parent finalization requires an accepted revision and an ended attempt".into(),
                );
            }
            verify_revision(
                &work.workspace.as_ref().ok_or("workspace missing")?.path,
                &receipt.revision,
            )
            .await?;
            if receipt.evidence.is_empty() || receipt.evidence.values().any(|v| !valid_evidence(v))
            {
                return Err("finalization requires durable handoff and custody evidence".into());
            }
            let mut check = value.clone();
            check["assignment"] = serde_json::to_value(&*work).map_err(|e| e.to_string())?;
            crate::planner_guard::integrate_check(shared, sid, &check).await?;
            work.finish = Some(receipt);
            work.status = WorkStatus::Finished;
            work.ready_at_ms
                .get_or_insert_with(|| chrono::Utc::now().timestamp_millis());
            next_role = Some(PlannerRole::IntegratePlan);
        }
        Operation::Integrate {
            work_id, receipt, ..
        } => {
            crate::planner_release::integration_allowed(&run, &work_id, &receipt)?;
            let work = run.works.get_mut(&work_id).ok_or("unknown work identity")?;
            accepted_revision(work, &receipt.revision)?;
            if !finished_revision(work, &receipt.revision) {
                return Err("integration requires the finished accepted revision".into());
            }
            if work.attempt.as_ref().is_some_and(|a| !a.ended) {
                return Err("integration waits until the child has handed back its turn".into());
            }
            verify_revision(
                &work.workspace.as_ref().ok_or("workspace missing")?.path,
                &receipt.revision,
            )
            .await?;
            if receipt.evidence.is_empty() || receipt.evidence.values().any(|v| !valid_evidence(v))
            {
                return Err("integration requires verified disposition evidence".into());
            }
            for required in work.spec.required_integration_evidence.iter().chain(
                work.artifact
                    .iter()
                    .flat_map(|a| a.integration_requirements.keys()),
            ) {
                if !receipt
                    .evidence
                    .get(required)
                    .is_some_and(|v| valid_evidence(v))
                {
                    return Err(format!(
                        "required integration evidence `{required}` is missing"
                    ));
                }
            }
            crate::planner_guard::integrate_check(shared, sid, &value).await?;
            let work = run.works.get_mut(&work_id).ok_or("unknown work identity")?;
            work.integration = Some(receipt);
            work.status = WorkStatus::Integrated;
            next_role = Some(PlannerRole::SelectPlan);
        }
        Operation::Release {
            release_id,
            checkpoint,
            ..
        } => {
            if shared.cfg.routers.planner.integrate_check.is_none() {
                return Err("release checkpoints require a trusted integrate-check host".into());
            }
            let cwd = shared
                .with_session(sid, |session| session.cwd.clone())
                .ok_or("unknown planner session")?;
            let (attestation, batch_target) = if checkpoint.stage
                == crate::planner_release::Stage::Selected
                && run
                    .releases
                    .get(&release_id)
                    .is_none_or(|release| release.corrects_selection(&checkpoint))
            {
                // Construct the authority request from durable state, not caller
                // fields. The host must fail closed on an active unbound hold.
                let inputs = run
                    .inputs
                    .iter()
                    .filter(|(id, input)| id.starts_with("repair-") || input.origin == "human")
                    .map(|(id, input)| {
                        (
                            id,
                            json!({"origin":input.origin,"text":input.text,
                        "withdrawn":crate::planner_input::withdrawal(&run, id).is_some()}),
                        )
                    })
                    .collect::<BTreeMap<_, _>>();
                let reply = crate::planner_guard::integrate_reply(
                    shared,
                    sid,
                    &json!({
                        "action":"release-selection-check", "session_id":sid,
                        "run_revision":run.revision, "release_id":release_id,
                        "checkpoint":checkpoint, "inputs":inputs,
                        "execution_context":execution_context(&run),
                        "admitted_plans":run.works.iter().filter_map(|(id, work)|
                            work.spec.external_id.as_ref().map(|plan| (id, plan))).collect::<BTreeMap<_, _>>(),
                        "artifact_revisions":run.works.iter().filter_map(|(id, work)|
                            work.artifact.as_ref().map(|artifact| (id, &artifact.revision))).collect::<BTreeMap<_, _>>(),
                        "selected_works":checkpoint.works.keys().filter_map(|id|
                            run.works.get(id).map(|work| (id, work))).collect::<BTreeMap<_, _>>(),
                        "source_dependencies":run.works.iter().map(|(id, work)|
                            (id, &work.spec.ready_dependencies)).collect::<BTreeMap<_, _>>()
                    }),
                )
                .await?;
                let batch_target = crate::planner_release::batch_target_from_host(&reply)?;
                let attestation = reply
                    .get("selection_attestation")
                    .filter(|v| !v.is_null())
                    .map(|v| {
                        serde_json::from_value::<crate::planner_release::SelectionAttestation>(
                            v.clone(),
                        )
                        .map_err(|e| format!("invalid host selection attestation: {e}"))
                    })
                    .transpose()?;
                (attestation, batch_target)
            } else {
                (
                    None,
                    crate::planner_release::batch_target_from_host(&Value::Null)?,
                )
            };
            crate::planner_release::record_in_checkout_with_policy(
                &mut run,
                &release_id,
                &checkpoint,
                &cwd,
                attestation.as_ref().map(|a| (sid, a)),
                batch_target,
            )
            .await?;
            let mut check = value.clone();
            check["release_record"] =
                serde_json::to_value(&run.releases[&release_id]).map_err(|e| e.to_string())?;
            check["release_record"]["plans"] = json!(
                run.releases[&release_id]
                    .works
                    .keys()
                    .filter_map(|id| run
                        .works
                        .get(id)
                        .and_then(|work| work.spec.external_id.as_ref())
                        .map(|path| (id, path)))
                    .collect::<BTreeMap<_, _>>()
            );
            check["release_record"]["source_dependencies"] = json!(
                run.releases[&release_id]
                    .works
                    .keys()
                    .filter_map(|id| run.works.get(id))
                    .flat_map(|work| work.spec.ready_dependencies.iter())
                    .collect::<BTreeMap<_, _>>()
            );
            // The host verifies the carried round's production failure from its own record.
            if let Some((previous, release)) = checkpoint
                .evidence
                .get(crate::planner_release::SUPERSEDES_PRODUCTION)
                .and_then(|previous| {
                    run.releases
                        .get(previous)
                        .map(|release| (previous, release))
                })
            {
                check["superseded_release"] = json!({"release_id": previous, "record": release});
            }
            crate::planner_guard::integrate_check(shared, sid, &check).await?;
        }
        Operation::Disposition {
            work_id,
            status,
            reason,
            ..
        } => {
            if !matches!(status, WorkStatus::Blocked | WorkStatus::Watching)
                || reason.trim().is_empty()
            {
                return Err("disposition requires blocked/watching with a concrete reason".into());
            }
            let work = run.works.get_mut(&work_id).ok_or("unknown work identity")?;
            if work.attempt.as_ref().is_some_and(|a| !a.ended) {
                return Err("cannot dispose active worker scope".into());
            }
            if work.status == WorkStatus::Integrated {
                return Err("integrated work cannot be silently reclassified".into());
            }
            let mut check = value.clone();
            check["assignment"] = serde_json::to_value(&*work).map_err(|e| e.to_string())?;
            crate::planner_guard::integrate_check(shared, sid, &check).await?;
            let work = run.works.get_mut(&work_id).ok_or("unknown work identity")?;
            work.status = status;
            work.reason = Some(reason);
        }
        Operation::AcknowledgeInput {
            input_id, owner, ..
        } => {
            acknowledge_input(&mut run, sid, &input_id, owner)?;
        }
        Operation::AcknowledgeWake { wake_id, .. } => {
            crate::planner_guard::acknowledgement_check(shared, sid, &run, &wake_id).await?;
            if let Some(id) = wake_id.strip_prefix("input:") {
                let owner = run
                    .inputs
                    .get(id)
                    .ok_or("unknown input receipt")?
                    .owner
                    .clone();
                acknowledge_input(&mut run, sid, id, owner)?;
            }
            run.wakes
                .get_mut(&wake_id)
                .ok_or("unknown wake receipt")?
                .acknowledged = true;
        }
        Operation::RecordContinuation { text, .. } => {
            let text = text.trim();
            if text.is_empty() || text.chars().count() > CONTINUATION_LIMIT {
                return Err(format!(
                    "record-continuation requires 1 to {CONTINUATION_LIMIT} characters of text"
                ));
            }
            run.continuation = Some(ContinuationNote {
                text: text.to_string(),
                saved_at_ms: chrono::Utc::now().timestamp_millis(),
                session_id: sid.to_string(),
            });
        }
        Operation::Hold {
            plan_id,
            reason,
            detail,
            ..
        } => {
            // The router's own evidence rules first, then the host's check.
            let mut probe = run.clone();
            crate::planner_capacity::record_hold(
                &mut probe,
                &plan_id,
                &reason,
                &detail,
                chrono::Utc::now().timestamp_millis(),
            )?;
            // The audit host verifies candidate evidence; a human's withheld
            // authorization is the human's to lift, not the host's to check.
            if reason != crate::planner_capacity::AWAITING_HUMAN {
                crate::planner_guard::verify_hold(shared, sid, &run, &plan_id, &reason, &detail)
                    .await?;
            }
            crate::planner_capacity::record_hold(
                &mut run,
                &plan_id,
                &reason,
                &detail,
                chrono::Utc::now().timestamp_millis(),
            )?;
        }
        Operation::Complete { queue_evidence, .. } => {
            if !valid_evidence(&queue_evidence) {
                return Err("completion requires a verified queue/disposition result".into());
            }
            if run
                .releases
                .values()
                .any(crate::planner_release::Release::active)
            {
                return Err("completion requires every release's verified plan disposition".into());
            }
            let pending = run
                .works
                .iter()
                .filter(|(_, w)| {
                    !matches!(w.status, WorkStatus::Integrated | WorkStatus::Retired)
                        || w.attempt.as_ref().is_some_and(|a| !a.ended)
                })
                .map(|(id, w)| format!("{id} ({:?})", w.status))
                .collect::<Vec<_>>();
            if !pending.is_empty()
                || run.inputs.values().any(|i| !i.resolved())
                || run.wakes.values().any(|w| !w.acknowledged)
            {
                return Err(format!(
                    "completion requires all admitted scope, input and wakes to be reconciled; blocked/watching scope remains explicitly pending. Unfinished works: [{}]",
                    pending.join(", ")
                ));
            }
            // The capacity host decides whether admissible work remains; an
            // unknown answer is never "no work".
            crate::planner_capacity::completion_allowed(shared, sid, &run).await?;
            // The auditor's completing pass (CONTINUE finished, every lane
            // and disposition closed) has the last word.
            crate::planner_guard::completion_audit(shared, sid, &run).await?;
            run.status = RunStatus::Complete;
        }
    }
    run.receipts.insert(key.to_string(), fingerprint);
    save(shared, sid, &mut run)?;
    crate::planner_handoff::operated(shared, sid, &operation);
    // Deliver the queued `work_finished` now rather than on the next flusher
    // tick; a host that refuses it keeps it queued, never this operation.
    if matches!(operation, Operation::Integrate { .. })
        && let Some(hook) = shared.cfg.delegation.lifecycle_hook.clone()
    {
        let shared = shared.clone();
        tokio::spawn(async move {
            crate::delegate_hook::flush(&shared, &hook).await;
        });
    }
    Ok(json!({"revision":run.revision,"next_role":next_role,"instructions":next_role.map(|r| run.policy.instructions(r))}).to_string())
}

/// Every router git call runs without fsmonitor. Chordzy 2026-11-19: a host-wide
/// `core.fsmonitor=true` started a daemon per worktree, and two router git calls on
/// worker trees waited on one for 22 minutes. That hung the parent's `planner_workflow`
/// call and held a worktree's index.lock.
pub(crate) const NO_FSMONITOR: [&str; 2] = ["-c", "core.fsmonitor=false"];

async fn git(path: &Path, args: &[&str]) -> Result<String, String> {
    let output = tokio::process::Command::new("git")
        .args(NO_FSMONITOR)
        .arg("-C")
        .arg(path)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

async fn verify_revision(path: &Path, revision: &str) -> Result<(), String> {
    if git(path, &["rev-parse", "HEAD"]).await? != revision {
        return Err("workspace HEAD changed; submit its current artifact for fresh review".into());
    }
    if !git(
        path,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=normal",
        ],
    )
    .await?
    .is_empty()
    {
        return Err(
            "workspace has uncommitted changes; reviewed artifact is not the current workspace"
                .into(),
        );
    }
    Ok(())
}

async fn verify_resume_revision(path: &Path, revision: &str) -> Result<String, String> {
    verify_revision(path, revision).await?;
    const UNVERIFIED: &str =
        "historical release custody requires HEAD to contain the actual origin branch tip";
    let branch = git(path, &["symbolic-ref", "--quiet", "HEAD"])
        .await
        .ok()
        .filter(|branch| branch.starts_with("refs/heads/"))
        .ok_or(UNVERIFIED)?;
    // Read the actual remote; a stale tracking ref can hide a changed branch.
    let tip = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        git(
            path,
            &["ls-remote", "--exit-code", "--refs", "origin", &branch],
        ),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or(UNVERIFIED)?;
    let (remote_revision, remote_branch) = tip.split_once('\t').ok_or(UNVERIFIED)?;
    if remote_branch != branch
        || (remote_revision != revision && !is_ancestor(path, remote_revision, revision).await)
    {
        return Err(UNVERIFIED.into());
    }
    Ok(remote_revision.to_owned())
}

pub(crate) fn process_identity() -> (u32, u64) {
    #[cfg(target_os = "linux")]
    if let Some(started) = linux_process_start_identity(std::process::id()) {
        return (std::process::id(), started);
    }
    crate::delegate_hook::process_identity()
}

#[cfg(target_os = "linux")]
fn linux_process_start_identity(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .collect::<Vec<_>>();
    fields.get(19)?.parse().ok()
}

/// Whether a process with `pid` exists, by signal 0 rather than a spawned
/// `kill`, so file-descriptor or process exhaustion cannot read as a death.
/// Only "no such process" is absence; a permission refusal is a live process.
fn pid_exists(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 performs only the existence and permission check.
        if unsafe { libc::kill(pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

pub(crate) fn owner_alive(attempt: &Attempt) -> bool {
    if attempt.router_pid == 0 {
        return false;
    }
    // This router's own attempts need no probe. A probe that fails for any
    // reason but a missing process must not declare a live owner dead: the
    // wake loop ends every attempt it judges orphaned.
    if attempt.router_pid == std::process::id() {
        return (attempt.router_pid, attempt.router_started_at_ms) == process_identity();
    }
    if !pid_exists(attempt.router_pid) {
        return false;
    }

    #[cfg(target_os = "linux")]
    {
        linux_process_start_identity(attempt.router_pid)
            .is_none_or(|start| start == attempt.router_started_at_ms)
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

pub(crate) fn workspace_available(workspace: &Workspace) -> Result<(), String> {
    if !workspace.path.is_dir() {
        return Err(format!(
            "planner workspace unavailable: {}. Reconcile the allocation lease and restore the workspace before retrying; changing models cannot repair a missing directory",
            workspace.path.display()
        ));
    }
    Ok(())
}

fn continuation_role(work: &Work) -> PlannerRole {
    if matches!(work.status, WorkStatus::Accepted | WorkStatus::Interrupted)
        && work.artifact.as_ref().is_some_and(|artifact| {
            work.review
                .as_ref()
                .is_some_and(|review| review.accepted && review.revision == artifact.revision)
        })
    {
        PlannerRole::FinishWork
    } else {
        PlannerRole::ImplementWork
    }
}

/// Adoption after a router restart: a work whose custody is verifiably
/// unchanged needs no parent reconciliation. The 2026-11-18 restart marked all
/// 117 adopted works, and the parent spent hours reconciling them one call at a
/// time while the run sat at 0-3 of 50 workers. Custody is unchanged when no
/// attempt is still alive, the workspace is a clean git tree, and a submitted
/// artifact is still exactly its HEAD. Anything else (dirty, moved, missing,
/// live) is still marked, so the parent reconciles exactly what could be lost.
#[cfg(test)]
pub(crate) fn mark_adopted_reconciliation(work: &mut Work) {
    mark_adopted_reconciliation_by(work, None);
}

/// As `mark_adopted_reconciliation`, but once `deadline` has passed no more
/// custody is probed: the work is marked as before this optimization. Chordzy
/// 2026-11-19: with the operator's global `core.fsmonitor=true` every probed
/// tree started a daemon, and adopting 830 works took 5 min 42 s while Kory
/// sat at a blank screen. Adoption must stay bounded on any host.
pub(crate) fn mark_adopted_reconciliation_by(
    work: &mut Work,
    deadline: Option<std::time::Instant>,
) {
    let mut probe = work.clone();
    mark_reconciliation_required(&mut probe);
    if !probe.reconciliation.required {
        // Not a work adoption would mark: unchanged.
        *work = probe;
        return;
    }
    // An ownership/reassignment request is the parent's to answer; a clean tree
    // does not answer it (reconcile refuses unchanged custody for the same reason).
    // Chordzy 2026-12-10: adoption cleared a closure-only reassignment request on
    // a clean tree, and the host was ordered to redispatch it instead of retiring it.
    if awaits_parent_ownership(work) {
        mark_reconciliation_required(work);
        work.reconciliation.evidence = vec![PARENT_OWNERSHIP_OWED.into()];
        return;
    }
    // A work already owed is checked again rather than kept owed. Chordzy 2026-11-19: owed marks from
    // earlier restarts persisted on clean, unchanged trees (auth-server-v2), and the parent reconciled
    // them by hand after every restart. Never-started work has no custody at all: an admitted work with
    // no attempt and no tree was owed only because a workspace path had been reserved.
    if work.status == WorkStatus::Admitted
        && work.attempt.is_none()
        && work.workspace.as_ref().is_some_and(|w| !w.path.exists())
    {
        work.reconciliation.required = false;
        work.reconciliation.evidence = vec!["router: never started; nothing in custody".into()];
        return;
    }
    if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        mark_reconciliation_required(work);
        // `finish_deferred_custody` checks it after the parent has started.
        work.reconciliation.evidence = vec![DEFERRED_CUSTODY.into()];
        return;
    }
    match adopted_custody_head(work) {
        Some(head) => {
            work.reconciliation.required = false;
            work.reconciliation.source_revision = Some(head);
            work.reconciliation.evidence =
                vec!["router: clean workspace with unchanged HEAD at adoption".into()];
        }
        None => mark_reconciliation_required(work),
    }
}

/// Evidence on a work whose custody check the adoption budget cut off.
pub(crate) const DEFERRED_CUSTODY: &str = "router: custody check deferred past the adoption budget";

/// Evidence on an adopted work that still carries an unanswered ownership/reassignment request.
pub(crate) const PARENT_OWNERSHIP_OWED: &str =
    "router: ownership/reassignment request awaits the parent; clean custody cannot answer it";

/// The work's attempt asked the parent for ownership or reassignment and no
/// reconcile has answered it yet (reconcile clears the handoff when it does).
pub(crate) fn awaits_parent_ownership(work: &Work) -> bool {
    work.handoff.as_ref().is_some_and(|handoff| {
        matches!(
            handoff.kind.as_str(),
            "ownership_requested" | "reassignment_required"
        )
    })
}

/// Works whose custody check adoption deferred, oldest identity first, at most `limit`.
pub(crate) fn deferred_custody(
    works: &BTreeMap<String, Work>,
    limit: usize,
) -> Vec<(String, Work)> {
    works
        .iter()
        .filter(|(_, w)| {
            w.reconciliation.required
                && w.reconciliation
                    .evidence
                    .iter()
                    .any(|e| e == DEFERRED_CUSTODY)
        })
        .take(limit)
        .map(|(id, w)| (id.clone(), w.clone()))
        .collect()
}

/// Apply a deferred custody result: a clean, unchanged workspace needs no parent
/// reconciliation (the same judgment adoption makes); anything else stays owed.
pub(crate) fn settle_deferred_custody(work: &mut Work, head: Option<String>) {
    if !work
        .reconciliation
        .evidence
        .iter()
        .any(|e| e == DEFERRED_CUSTODY)
    {
        return;
    }
    // Deferred by an older owner: the request still needs the parent.
    if awaits_parent_ownership(work) {
        work.reconciliation.required = true;
        work.reconciliation.evidence = vec![PARENT_OWNERSHIP_OWED.into()];
        return;
    }
    match head {
        Some(head) => {
            work.reconciliation.required = false;
            work.reconciliation.source_revision = Some(head);
            work.reconciliation.evidence =
                vec!["router: clean workspace with unchanged HEAD after adoption".into()];
        }
        None => work.reconciliation.evidence.clear(),
    }
}

/// The workspace HEAD when adoption can verify unchanged custody, else None.
pub(crate) fn adopted_custody_head(work: &Work) -> Option<String> {
    if work
        .attempt
        .as_ref()
        .is_some_and(|a| !a.ended && owner_alive(a))
    {
        return None;
    }
    let path = &work.workspace.as_ref()?.path;
    if !path.is_dir() {
        return None;
    }
    // A read only: no fsmonitor daemon (a global `core.fsmonitor=true` starts
    // one per tree) and no optional index lock (a killed status strands it).
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(["-c", "core.fsmonitor=false", "-C"])
            .arg(path)
            .args(args)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    if !git(&["status", "--porcelain", "--untracked-files=normal"])?.is_empty() {
        return None;
    }
    let head = git(&["rev-parse", "HEAD"])?;
    if head.len() != 40 {
        return None;
    }
    if let Some(artifact) = &work.artifact
        && artifact.revision != head
    {
        return None;
    }
    Some(head)
}

pub(crate) fn mark_reconciliation_required(work: &mut Work) {
    if matches!(
        work.status,
        WorkStatus::Admitted
            | WorkStatus::Allocating
            | WorkStatus::Running
            | WorkStatus::Interrupted
            | WorkStatus::Corrections
            | WorkStatus::Accepted
    ) && work.workspace.is_some()
    {
        work.reconciliation.required = true;
    }
}

async fn is_ancestor(path: &Path, ancestor: &str, descendant: &str) -> bool {
    git(path, &["merge-base", "--is-ancestor", ancestor, descendant])
        .await
        .is_ok()
}

async fn verify_source_revision(path: &Path, revision: &str) -> Result<(), String> {
    if revision.len() != 40 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("reconciliation source_revision must be a full commit SHA".into());
    }
    git(path, &["merge-base", "--is-ancestor", revision, "HEAD"]).await
        .map_err(|_| "reconciled source is not carried in workspace HEAD; preserve and integrate it before proceeding".to_string())?;
    Ok(())
}

pub(crate) fn dependencies_ready(run: &PlannerRun, work: &Work) -> Result<(), String> {
    for id in &work.spec.dependencies {
        if !run
            .works
            .get(id)
            .is_some_and(|w| w.status == WorkStatus::Integrated)
        {
            return Err(format!("assignment dependencies are not integrated: {id}"));
        }
    }
    for (id, revision) in &work.spec.ready_dependencies {
        if !run.works.get(id).is_some_and(|w| {
            matches!(
                w.status,
                WorkStatus::Accepted | WorkStatus::Finished | WorkStatus::Integrated
            ) && w
                .review
                .as_ref()
                .is_some_and(|r| r.accepted && &r.revision == revision)
                && w.artifact.as_ref().is_some_and(|a| &a.revision == revision)
                && w.attempt.as_ref().is_none_or(|a| a.ended)
        }) {
            return Err(format!(
                "accepted source dependency {id}@{revision} is not ready"
            ));
        }
    }
    Ok(())
}

/// These are work counts, never a claim that a repository plan is complete.
pub fn progress(run: &PlannerRun) -> Value {
    let mut states = BTreeMap::<String, usize>::new();
    for work in run.works.values() {
        let state = serde_json::to_value(work.status).expect("work status is serializable");
        *states
            .entry(state.as_str().unwrap().to_string())
            .or_default() += 1;
    }
    let completed = run
        .capacity
        .audit
        .as_ref()
        .filter(|audit| audit.ok)
        .and_then(|audit| audit.completed_guides.as_ref());
    let newly_completed = completed
        .zip(run.completed_guides_at_start.as_ref())
        .map(|(current, initial)| current.difference(initial).collect::<Vec<_>>());
    json!({"work_states":states,
        "repository_completed_guides":completed.map(BTreeSet::len),"new_completed_guides_since_first_audit":newly_completed,
        "observed_at_ms":run.capacity.audit.as_ref().map(|audit| audit.at_ms),
        "awaiting_review":run.works.values().filter(|w| w.status == WorkStatus::ReviewPending).count(),
        "awaiting_integration":run.works.values().filter(|w| w.status == WorkStatus::Finished).count(),
        "integrated":run.works.values().filter(|w| w.status == WorkStatus::Integrated).count(),
        "recovery_required":run.capacity.resumes.iter().filter(|(id, r)| {
            r.suspended.is_some()
                && !run.works.get(*id).is_some_and(|work| work.status.dormant_disposition())
        }).map(|(id, _)| id).collect::<Vec<_>>()})
}

pub async fn begin_work(
    shared: &Arc<Shared>,
    sid: &str,
    work_id: &str,
) -> Result<(WorkerIdentity, Workspace, String, String), String> {
    for _ in 0..16 {
        match begin_work_once(shared, sid, work_id).await {
            Err(e) if concurrent(&e) => continue,
            result => return result,
        }
    }
    Err("assignment claim remained contended; retry the same work identity".into())
}

async fn begin_work_once(
    shared: &Arc<Shared>,
    sid: &str,
    work_id: &str,
) -> Result<(WorkerIdentity, Workspace, String, String), String> {
    let mut run = ensure(shared, sid)?;
    if run.status != RunStatus::Running
        || run.execution_request.is_none()
        || run.phase != PlannerPhase::Implementation
    {
        return Err("planner execution is not authorized or is suspended".into());
    }
    let snapshot = match run.works.get(work_id) {
        Some(work) => work.clone(),
        None => return Err(crate::planner_adopt::dispatch_refusal(&run, work_id)),
    };
    if snapshot.reconciliation.required {
        return Err("parent reconciliation required: record current scope and preserved source with planner_workflow reconcile before resuming".into());
    }
    if snapshot.paused {
        return Err(
            "assignment was stopped by the client; explicit child resume is required".into(),
        );
    }
    dependencies_ready(&run, &snapshot)?;
    if snapshot
        .attempt
        .as_ref()
        .is_some_and(|a| !a.ended && owner_alive(a))
    {
        return Err(
            "assignment already has a live owning attempt; send corrections to that child".into(),
        );
    }
    if snapshot.status == WorkStatus::ReviewPending {
        return Err(REVIEW_BEFORE_DISPATCH.into());
    }
    if !matches!(
        snapshot.status,
        WorkStatus::Admitted
            | WorkStatus::Allocating
            | WorkStatus::Corrections
            | WorkStatus::Interrupted
            | WorkStatus::Accepted
            | WorkStatus::Blocked
            | WorkStatus::Running
    ) {
        return Err("assignment is waiting for parent review or integration, not another implementation attempt".into());
    }
    if let Some(workspace) = &snapshot.workspace {
        workspace_available(workspace)?;
        if let Some(source) = &snapshot.reconciliation.source_revision {
            verify_source_revision(&workspace.path, source).await?;
        }
    }
    let role = continuation_role(&snapshot);
    if role == PlannerRole::FinishWork {
        let artifact = snapshot
            .artifact
            .as_ref()
            .ok_or("accepted artifact missing")?;
        verify_revision(
            &snapshot.workspace.as_ref().ok_or("workspace missing")?.path,
            &artifact.revision,
        )
        .await?;
    }
    let (router_pid, router_started_at_ms) = process_identity();
    let attempt_id = uuid::Uuid::new_v4().to_string();
    let work = run.works.get_mut(work_id).unwrap();
    work.attempt = Some(Attempt {
        id: attempt_id.clone(),
        router_pid,
        router_started_at_ms,
        delegate_id: None,
        ended: false,
    });
    work.status = WorkStatus::Allocating;
    // A new attempt starts clean; the previous failure stays in `last_output`.
    work.reason = None;
    work.handoff = None;
    save(shared, sid, &mut run)?;
    // The version the allocator holds for this work's own existing lease, when
    // it differs from the spec. Recorded on refusal so `reconcile` can restate it.
    let mut lease_contract_version = None;
    let allocation = async {
        let workspace = match snapshot.workspace.clone() {
            Some(previous) if run.policy.workspace.is_some() => {
                // A saved workspace owns source and a lease, not an eternal snapshot
                // of its launch environment. Let the repository refresh tooling on
                // every attempt, including recovery after a router/host crash.
                let refreshed = allocate_workspace(shared, sid, &snapshot, &run.policy).await?;
                if refreshed.path != previous.path || refreshed.lease != previous.lease {
                    return Err(
                        "workspace refresh changed the existing source path or lease".into(),
                    );
                }
                refreshed
            }
            Some(workspace) => workspace,
            None => allocate_workspace(shared, sid, &snapshot, &run.policy).await?,
        };
        workspace_available(&workspace)?;
        allocator_contract_recovery(&snapshot, &workspace).inspect_err(|_| {
            let same_lease = snapshot.workspace.as_ref().is_some_and(|previous| {
                previous.path == workspace.path && previous.lease == workspace.lease
            });
            lease_contract_version = workspace
                .completion_contract_version
                .filter(|version| same_lease && matches!(version, 1 | 2));
        })?;
        shared.state.lock().unwrap().claim_planner_workspace(
            &workspace.path,
            sid,
            work_id,
            &workspace.lease,
        )?;
        Ok::<_, String>(workspace)
    }
    .await;
    let workspace = match allocation {
        Ok(workspace) => workspace,
        Err(error) => {
            mutate(shared, sid, |run| {
                let work = run.works.get_mut(work_id).ok_or("assignment disappeared")?;
                if let Some(attempt) = &mut work.attempt
                    && attempt.id == attempt_id
                {
                    attempt.ended = true;
                    work.status = WorkStatus::Interrupted;
                    work.reason = Some(error.clone());
                    if let Some(version) = lease_contract_version {
                        work.reconciliation.lease_contract_version = Some(version);
                        work.reason = Some(format!(
                            "{error}; its existing lease holds completion contract version \
                             {version}: reconcile it under that version to resume"
                        ));
                    }
                }
                Ok(())
            })?;
            return Err(error);
        }
    };
    // Allocation runs without a DB lock. Reconcile any input admitted while
    // it ran instead of overwriting that input with the earlier snapshot.
    let run = mutate(shared, sid, |run| {
        let suspended =
            run.status != RunStatus::Running || run.phase != PlannerPhase::Implementation;
        let work = run.works.get_mut(work_id).ok_or("assignment disappeared")?;
        let recovered_contract = allocator_contract_recovery(work, &workspace)?;
        let attempt = work
            .attempt
            .as_mut()
            .ok_or("allocation attempt disappeared")?;
        if attempt.id != attempt_id {
            return Err("workspace allocation lost its ownership fence".into());
        }
        if let Some(version) = recovered_contract {
            work.reconciliation.prior_specs.push(work.spec.clone());
            work.spec.completion_contract_version = Some(version);
        }
        work.workspace = Some(workspace.clone());
        work.reconciliation.lease_contract_version = None;
        if suspended {
            attempt.ended = true;
            work.status = WorkStatus::Interrupted;
        } else {
            work.status = if role == PlannerRole::FinishWork {
                WorkStatus::Accepted
            } else {
                WorkStatus::Running
            };
            acknowledge_attempt_notifications(run, work_id);
        }
        Ok(())
    })?;
    if run.status != RunStatus::Running || run.phase != PlannerPhase::Implementation {
        return Err("planner suspended during workspace allocation".into());
    }
    let mut instructions = run.policy.instructions(role);
    if role == PlannerRole::ImplementWork
        && let Some(text) = run
            .execution_input_id
            .as_ref()
            .and_then(|id| run.receipts.get(&format!("entrypoint:{id}")))
    {
        let skill: ResolvedSkill = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let selected = &run.policy.roles[&role];
        if skill.source != selected.source || skill.hash != selected.hash {
            append_entrypoint(&mut instructions, &skill);
        }
    }
    instructions.push_str(&format!("\n[Durable assignment]\nwork_id: {work_id}\nattempt_id: {attempt_id}\nchild_id: {}\nplan_id: {}\nAssigned scope: {}\nRequired checks: {:?}\nPrior evidence: {:?}\nPrior corrections: {:?}\nPrior output: {:?}\n", snapshot.child_id, snapshot.spec.plan_id, snapshot.spec.scope, snapshot.spec.required_checks, snapshot.artifact, snapshot.review, snapshot.last_output));
    // Superseded specifications and completion records stay in the durable ledger.
    // Replaying that archive into every new assignment made a resumed worker's
    // prompt exceed the adapter's input limit even though its current scope was small.
    let custody = json!({
        "required": snapshot.reconciliation.required,
        "source_revision": snapshot.reconciliation.source_revision,
        "evidence": snapshot.reconciliation.evidence,
        "prior_spec_count": snapshot.reconciliation.prior_specs.len(),
        "prior_completion_count": snapshot.reconciliation.prior_completions.len(),
    });
    instructions.push_str(&format!("\n[Current source custody]\n{custody}\nThis current assignment supersedes older briefs. Preserve and carry its source revision; do not reset transferred changes as foreign work. Superseded specifications and completion records remain in the planner ledger; they are not the current assignment.\n"));
    if role == PlannerRole::ImplementWork {
        instructions.push_str(&related_source_context(&run, &snapshot));
    }
    Ok((
        WorkerIdentity {
            work_id: work_id.into(),
            attempt_id,
        },
        workspace,
        snapshot.child_id,
        instructions,
    ))
}

async fn allocate_workspace(
    shared: &Shared,
    sid: &str,
    work: &Work,
    policy: &ResolvedPlanner,
) -> Result<Workspace, String> {
    let cwd = shared
        .with_session(sid, |s| s.cwd.clone())
        .ok_or("parent session missing")?;
    let workspace = if let Some(allocator) = &policy.workspace {
        // The run's first allocation first takes over an active native
        // implement-all run, so its workers and these never collide.
        crate::planner_guard::adopt_native_once(shared, sid, allocator).await;
        let mut cmd = tokio::process::Command::new(&allocator.command);
        cmd.args(&allocator.args)
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("workspace allocator failed to start: {e}"))?;
        let _process = crate::transport::DownstreamPidGuard::new(child.id());
        let mut stdin = child.stdin.take().ok_or("allocator stdin missing")?;
        stdin.write_all(json!({"event":"planner_allocate","session_id":sid,"work":work.spec,"child_id":work.child_id,
            "completion_contract_recovery":true}).to_string().as_bytes()).await.map_err(|e| e.to_string())?;
        drop(stdin);
        let output = tokio::time::timeout(
            std::time::Duration::from_millis(allocator.timeout_ms),
            child.wait_with_output(),
        )
        .await
        .map_err(|_| "workspace allocator timed out; reconcile its lease before retrying")?
        .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(format!(
                "workspace allocator refused assignment: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        serde_json::from_slice::<Workspace>(&output.stdout)
            .map_err(|e| format!("invalid allocator receipt: {e}"))?
    } else {
        let path = shared
            .cfg
            .state_file
            .parent()
            .ok_or("state DB requires a parent directory")?
            .join("planner-workspaces")
            .join(&work.child_id);
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .map_err(|e| e.to_string())?;
        if !path.exists() {
            let output = tokio::process::Command::new("git")
                .args(NO_FSMONITOR)
                .args(["clone", "--no-hardlinks", "--quiet"])
                .arg(&cwd)
                .arg(&path)
                .output()
                .await
                .map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err(format!(
                    "cannot allocate isolated clone: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            // Clone from the session repository, then restore its upstream.
            // Pushing must never target the parent's non-bare checkout.
            match git(&cwd, &["remote", "get-url", "origin"]).await {
                Ok(origin) => {
                    git(&path, &["remote", "set-url", "origin", &origin]).await?;
                }
                Err(_) => {
                    git(&path, &["remote", "remove", "origin"]).await?;
                }
            }
        }
        Workspace {
            path,
            lease: work.child_id.clone(),
            completion_contract_version: None,
            environment: BTreeMap::new(),
            mcp_servers: Vec::new(),
        }
    };
    let path = std::fs::canonicalize(&workspace.path)
        .map_err(|e| format!("allocated workspace is not accessible: {e}"))?;
    if path == std::fs::canonicalize(&cwd).map_err(|e| e.to_string())?
        || workspace.lease.trim().is_empty()
    {
        return Err(
            "allocator must return an isolated workspace and nonempty durable lease".into(),
        );
    }
    git(&path, &["rev-parse", "--show-toplevel"]).await?;
    Ok(Workspace {
        path,
        lease: workspace.lease,
        completion_contract_version: workspace.completion_contract_version,
        environment: workspace.environment,
        mcp_servers: workspace.mcp_servers,
    })
}

fn allocator_contract_recovery(work: &Work, workspace: &Workspace) -> Result<Option<u32>, String> {
    let Some(version) = workspace.completion_contract_version else {
        return Ok(None);
    };
    if !matches!(version, 1 | 2) {
        return Err("allocator returned an unsupported completion contract version".into());
    }
    if work.spec.completion_contract_version.unwrap_or(1) == version {
        return Ok(None);
    }
    if work.spec.completion_contract_version.is_none()
        && version == 2
        && work.workspace.as_ref().is_some_and(|previous| {
            previous.path == workspace.path && previous.lease == workspace.lease
        })
    {
        return Ok(Some(2));
    }
    Err("allocator cannot change an explicit completion contract or recover it without the same existing lease".into())
}

/// Keep the handoff a planner worker just recorded on its own attempt, so the
/// attempt's end names it. A stale attempt's handoff is ignored.
pub fn record_handoff(
    shared: &Arc<Shared>,
    sid: &str,
    actor: &WorkerIdentity,
    handoff: crate::delegate_hook::Handoff,
) -> Result<(), String> {
    mutate(shared, sid, |run| {
        let Some(work) = run.works.get_mut(&actor.work_id) else {
            return Ok(());
        };
        if work
            .attempt
            .as_ref()
            .is_some_and(|attempt| attempt.id == actor.attempt_id && !attempt.ended)
        {
            work.handoff = Some(handoff.clone());
            // The repository may switch pipelines without changing the commit.
            // Only an audit of the parked attempt can answer this new wait.
            if !matches!(actor.work_id.as_str(), "staging" | "production")
                && crate::planner_capacity::own_build_revision(work).is_some()
            {
                let id = format!("ci:{}", actor.work_id);
                run.observations.remove(&id);
                if let Some(audit) = &mut run.capacity.audit {
                    audit.observed.remove(&id);
                }
                if let Some(wake) = run.wakes.get_mut(&format!("observation:{id}")) {
                    wake.acknowledged = true;
                }
            }
            if matches!(
                handoff.kind.as_str(),
                "ownership_requested" | "reassignment_required"
            ) {
                // Replaying the same brief cannot resolve missing ownership.
                // Use the existing parent reconciliation path before dispatch.
                mark_reconciliation_required(work);
            }
        }
        Ok(())
    })
    .map(|_| ())
}

pub fn attempt_ended(
    shared: &Arc<Shared>,
    sid: &str,
    actor: &WorkerIdentity,
    delegate_id: Option<String>,
    output: String,
    failed: bool,
) -> Result<(), String> {
    let run = mutate(shared, sid, |run| {
        let work = run
            .works
            .get_mut(&actor.work_id)
            .ok_or("unknown work identity")?;
        let attempt = work.attempt.as_mut().ok_or("missing attempt")?;
        if attempt.id != actor.attempt_id {
            return Err("stale worker stop cannot alter a replacement attempt".into());
        }
        let new_completion = !attempt.ended;
        attempt.ended = true;
        attempt.delegate_id = delegate_id.clone();
        work.last_output = Some(output.clone());
        if work.status == WorkStatus::Running || work.status == WorkStatus::Allocating {
            work.status = WorkStatus::Interrupted;
            work.reason = Some(match &work.handoff {
                // The worker handed back on purpose (waiting, a question, a
                // lease); say so rather than reporting a lost attempt.
                Some(handoff) => {
                    let first = handoff
                        .message
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("")
                        .trim();
                    let first: String = first.chars().take(300).collect();
                    format!("handed off `{}`: {first}", handoff.kind)
                }
                None => "attempt stopped without a valid artifact/finishing receipt; reconcile before resuming"
                    .into(),
            });
        }
        if failed {
            // Keep the cause (a host refusal, a provider error) in the reason the
            // parent reads; the full text stays in `last_output`.
            let cause = output
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim();
            let cause: String = cause.chars().take(300).collect();
            work.reason = Some(if cause.is_empty() {
                "child turn failed; preserve recorded evidence and reconcile before retry".into()
            } else {
                format!(
                    "child turn failed: {cause}; preserve recorded evidence and reconcile before retry"
                )
            });
        }
        let wake_id = format!("{}:{}", actor.work_id, actor.attempt_id);
        let wake = run.wakes.entry(wake_id.clone()).or_insert(Wake {
            work_id: actor.work_id.clone(),
            reason: format!("child state: {:?}", work.status),
            ..Default::default()
        });
        if new_completion {
            wake.reason = format!("child state: {:?}", work.status);
            wake.acknowledged = false;
            wake.deliveries = 0;
            wake.retry_after = 0;
            wake.claim_pid = 0;
            wake.claim_started_at_ms = 0;
        }
        Ok(())
    })?;
    let wake_id = format!("{}:{}", actor.work_id, actor.attempt_id);
    let event = wake_event(sid, &run, &wake_id, &run.wakes[&wake_id]);
    if let Some(hook) = shared.cfg.delegation.lifecycle_hook.clone() {
        let shared = shared.clone();
        tokio::spawn(async move {
            crate::delegate_hook::flush(&shared, &hook).await;
        });
    }
    let caps = serde_json::to_value(shared.upstream_client_capabilities()).unwrap_or_default();
    if caps
        .pointer("/_meta/router_acp/planner_wake")
        .and_then(Value::as_bool)
        == Some(true)
        && let Some(upstream) = shared.upstream()
    {
        let notification =
            agent_client_protocol::UntypedMessage::new("router-acp/planner_wake", event)
                .map_err(|e| e.to_string())?;
        upstream
            .send_notification(notification)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn begin_followup(
    shared: &Arc<Shared>,
    sid: &str,
    actor: &WorkerIdentity,
) -> Result<String, String> {
    let mut context = String::new();
    mutate(shared, sid, |run| {
        // Shutdown interrupts existing turns; it never revives an idle child.
        if run.status != RunStatus::Running || run.phase != PlannerPhase::Implementation {
            return Err("planner run is suspended".into());
        }
        let work = run
            .works
            .get(&actor.work_id)
            .ok_or("unknown work identity")?;
        dependencies_ready(run, work)?;
        if work.reconciliation.required {
            return Err("parent reconciliation required before a child follow-up".into());
        }
        let work = run
            .works
            .get_mut(&actor.work_id)
            .ok_or("unknown work identity")?;
        let role = continuation_role(work);
        if let Some(workspace) = &work.workspace {
            workspace_available(workspace)?;
        }
        let attempt = work.attempt.as_mut().ok_or("assignment has no attempt")?;
        if work.paused {
            return Err(
                "assignment was stopped by the client; explicit child resume is required".into(),
            );
        }
        if attempt.id != actor.attempt_id || !attempt.ended {
            return Err("attempt is stale or already busy".into());
        }
        if !matches!(
            work.status,
            WorkStatus::Accepted | WorkStatus::Corrections | WorkStatus::Interrupted
        ) {
            return Err(
                "parent review must accept or return corrections before another child turn".into(),
            );
        }
        attempt.ended = false;
        work.status = if role == PlannerRole::FinishWork {
            WorkStatus::Accepted
        } else {
            WorkStatus::Running
        };
        context = format!(
            "{}\nwork_id: {}\nattempt_id: {}\nAcceptance/corrections: {:?}\nCurrent assignment: {:?}\nSource custody: {:?}",
            run.policy.instructions(role),
            actor.work_id,
            actor.attempt_id,
            work.review,
            work.spec,
            work.reconciliation
        );
        if role == PlannerRole::ImplementWork {
            context.push_str(&related_source_context(run, &run.works[&actor.work_id]));
        }
        acknowledge_attempt_notifications(run, &actor.work_id);
        Ok(())
    })?;
    Ok(context)
}

/// A successful resume/claim disposes of prior child-stop notifications. Keep the
/// records and their evidence, but do not repeatedly wake the parent about an
/// interruption whose ownership already advanced. Review, custody and allocation
/// fences must pass before calling this; the next stop re-arms its own notice.
fn acknowledge_attempt_notifications(run: &mut PlannerRun, work_id: &str) {
    let prefix = format!("{work_id}:");
    for (id, wake) in &mut run.wakes {
        if wake.work_id == work_id
            && wake.reason.starts_with("child state: ")
            && id
                .strip_prefix(&prefix)
                .is_some_and(|attempt| uuid::Uuid::parse_str(attempt).is_ok())
        {
            wake.acknowledged = true;
        }
    }
}

#[cfg(test)]
mod adoption_custody_tests {
    use super::*;

    fn git(dir: &std::path::Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git runs")
            .status
            .success();
        assert!(ok, "git {args:?} failed");
    }

    fn work(dir: &std::path::Path, artifact: Option<&str>) -> Work {
        let mut work: Work = serde_json::from_value(serde_json::json!({
            "spec": {"work_id": "w", "plan_id": "p", "scope": "s", "external_id": null},
            "child_id": "c", "status": "interrupted",
            "workspace": {"path": dir, "lease": "l"},
            "attempt": null, "artifact": null, "review": null, "finish": null,
            "integration": null, "reason": null, "last_output": null
        }))
        .expect("work fixture");
        work.artifact = artifact.map(|revision| Artifact {
            revision: revision.into(),
            changed_paths: vec![],
            checks: BTreeMap::new(),
            evidence: vec![],
            unresolved: vec![],
            integration_requirements: BTreeMap::new(),
        });
        work
    }

    /// 2026-11-18: a restart marked all 117 adopted works for one-by-one
    /// reconciliation. A clean tree whose HEAD is its artifact is resumable at
    /// once; dirty, moved or missing custody is still owed reconciliation.
    #[test]
    fn adoption_reconciles_only_custody_that_could_be_lost() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path();
        git(path, &["init", "-q"]);
        std::fs::write(path.join("a.txt"), "a").unwrap();
        git(path, &["add", "a.txt"]);
        git(
            path,
            &[
                "-c",
                "user.name=f",
                "-c",
                "user.email=f@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "a",
            ],
        );
        let head = String::from_utf8(
            std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();

        let mut clean = work(path, Some(&head));
        mark_adopted_reconciliation(&mut clean);
        assert!(
            !clean.reconciliation.required,
            "a clean tree at its artifact was marked"
        );
        assert_eq!(
            clean.reconciliation.source_revision.as_deref(),
            Some(head.as_str())
        );

        // 2026-11-19: past the adoption budget nothing is probed; the work reconciles as before.
        let mut late = work(path, Some(&head));
        mark_adopted_reconciliation_by(&mut late, Some(std::time::Instant::now()));
        assert!(
            late.reconciliation.required && late.reconciliation.source_revision.is_none(),
            "a work past the custody budget was probed instead of marked"
        );
        // The deferred check finishes later and clears it exactly as adoption would have.
        let works = BTreeMap::from([("late".to_string(), late.clone())]);
        let deferred = deferred_custody(&works, 50);
        assert_eq!(
            deferred.len(),
            1,
            "a deferred work was not listed for the background check"
        );
        settle_deferred_custody(&mut late, adopted_custody_head(&deferred[0].1));
        assert!(
            !late.reconciliation.required,
            "a clean deferred work stayed owed"
        );
        assert_eq!(
            late.reconciliation.source_revision.as_deref(),
            Some(head.as_str())
        );
        // 2026-11-19: a work already owed on a clean, unchanged tree is checked again and cleared.
        let mut owed_clean = work(path, Some(&head));
        owed_clean.reconciliation.required = true;
        mark_adopted_reconciliation_by(&mut owed_clean, None);
        assert!(
            !owed_clean.reconciliation.required,
            "an owed work on a clean tree stayed owed"
        );
        // A never-started work whose reserved tree does not exist has nothing in custody.
        let mut never = work(&path.join("never-created"), None);
        never.status = WorkStatus::Admitted;
        mark_adopted_reconciliation_by(&mut never, None);
        assert!(
            !never.reconciliation.required,
            "a never-started work without a tree was owed"
        );
        // A deferred work whose custody is not clean stays owed, and is not rechecked.
        let mut owed = work(path, Some(&"0".repeat(40)));
        mark_adopted_reconciliation_by(&mut owed, Some(std::time::Instant::now()));
        let owed_head = adopted_custody_head(&owed);
        settle_deferred_custody(&mut owed, owed_head);
        assert!(owed.reconciliation.required && owed.reconciliation.evidence.is_empty());

        let mut moved = work(path, Some(&"0".repeat(40)));
        mark_adopted_reconciliation(&mut moved);
        assert!(
            moved.reconciliation.required,
            "a HEAD past its artifact was not marked"
        );

        std::fs::write(path.join("b.txt"), "uncommitted").unwrap();
        let mut dirty = work(path, Some(&head));
        mark_adopted_reconciliation(&mut dirty);
        assert!(dirty.reconciliation.required, "a dirty tree was not marked");

        let mut missing = work(&path.join("gone"), None);
        mark_adopted_reconciliation(&mut missing);
        assert!(
            missing.reconciliation.required,
            "a missing tree was not marked"
        );

        let mut finished = work(path, Some(&head));
        finished.status = WorkStatus::Finished;
        mark_adopted_reconciliation(&mut finished);
        assert!(
            !finished.reconciliation.required && finished.reconciliation.evidence.is_empty(),
            "a finished work was touched"
        );
    }

    /// Chordzy 2026-12-10 (synth-physical-models-follow): an ended attempt handed off
    /// `reassignment_required` for parent retirement; adoption saw a clean tree, cleared
    /// reconciliation, and the work was offered for redispatch instead of the parent.
    #[test]
    fn adoption_keeps_an_unanswered_ownership_request_owed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path();
        git(path, &["init", "-q"]);
        std::fs::write(path.join("a.txt"), "a").unwrap();
        git(path, &["add", "a.txt"]);
        git(
            path,
            &[
                "-c",
                "user.name=f",
                "-c",
                "user.email=f@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "a",
            ],
        );
        let head = adopted_custody_head(&work(path, None)).expect("clean tree has a head");
        let requested = |kind: &str| {
            let mut w = work(path, Some(&head));
            w.attempt = Some(Attempt {
                id: "a1".into(),
                router_pid: 0,
                router_started_at_ms: 0,
                delegate_id: None,
                ended: true,
            });
            w.handoff = Some(crate::delegate_hook::Handoff {
                kind: kind.into(),
                message: "PARKED closure confirmed; ready for parent retirement".into(),
            });
            w
        };
        for kind in ["reassignment_required", "ownership_requested"] {
            let mut adopted = requested(kind);
            mark_adopted_reconciliation_by(&mut adopted, None);
            assert!(
                adopted.reconciliation.required
                    && adopted.reconciliation.evidence == vec![PARENT_OWNERSHIP_OWED.to_string()],
                "adoption cleared an unanswered {kind} on a clean tree"
            );
            // Past the budget it is not deferred to a check that would clear it.
            let mut late = requested(kind);
            mark_adopted_reconciliation_by(&mut late, Some(std::time::Instant::now()));
            assert!(late.reconciliation.required);
            assert!(deferred_custody(&BTreeMap::from([("w".to_string(), late)]), 50).is_empty());
            // A deferral an older owner already recorded stays owed when it settles.
            let mut older = requested(kind);
            older.reconciliation.required = true;
            older.reconciliation.evidence = vec![DEFERRED_CUSTODY.into()];
            settle_deferred_custody(&mut older, Some(head.clone()));
            assert!(
                older.reconciliation.required
                    && older.reconciliation.evidence == vec![PARENT_OWNERSHIP_OWED.to_string()],
                "a deferred {kind} was cleared by clean custody"
            );
        }
        // Neighbors: other handoffs (and no handoff) on a clean tree still clear at adoption.
        for kind in ["waiting", "commit_paths_ready"] {
            let mut neighbor = requested(kind);
            mark_adopted_reconciliation_by(&mut neighbor, None);
            assert!(
                !neighbor.reconciliation.required,
                "a clean {kind} work was owed reconciliation"
            );
        }
        let mut answered = requested("reassignment_required");
        answered.handoff = None;
        mark_adopted_reconciliation_by(&mut answered, None);
        assert!(
            !answered.reconciliation.required,
            "an answered request stayed owed"
        );
    }
}

#[cfg(test)]
mod liveness_tests {
    use super::*;

    #[test]
    fn this_routers_attempts_are_alive_without_a_probe() {
        let (router_pid, router_started_at_ms) = process_identity();
        let attempt = |pid, started| Attempt {
            id: "a".into(),
            router_pid: pid,
            router_started_at_ms: started,
            delegate_id: None,
            ended: false,
        };
        assert!(owner_alive(&attempt(router_pid, router_started_at_ms)));
        assert!(
            !owner_alive(&attempt(router_pid, router_started_at_ms + 1)),
            "a reused pid is not this router"
        );
        assert!(!owner_alive(&attempt(0, 0)));
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_process_is_absent_and_an_unsignalable_one_is_present() {
        assert!(pid_exists(std::process::id()));
        assert!(pid_exists(1), "launchd/init refuses signals but exists");
        assert!(!pid_exists(i32::MAX as u32), "no such process");
    }
}
