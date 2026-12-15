//! The native implement-all watcher's guarantees, enforced by the router for
//! planner runs (beside the capacity enforcement in `planner_capacity`):
//!
//! - **Audit** (`routers.planner.audit`): a repository host reports the run's
//!   defects. The capacity tick asks it at most every `interval_secs` and at
//!   every parent turn end; any defect, or a host that cannot answer, wakes
//!   the idle parent with an `audit:` wake that never gives up.
//! - **Turn-end gate**: when the parent's turn ends while audit defects exist,
//!   or while free slots and unheld capacity candidates exist, the router
//!   re-prompts it at once (`gate:`), then after 30 s, 2 min and every 5 min,
//!   with no cap: the native Stop guard.
//! - **Completion, holds, integration**: `complete` needs a clean
//!   `completing` audit; a `hold` needs the audit's `hold_check`; `integrate`
//!   and a blocked/watching `disposition` need `routers.planner.integrate_check`.
//! - **Planner children**: a `delegate_stop` the lifecycle host refuses with
//!   exit 2 (dirty or unpushed source) interrupts the work so it is resumed to
//!   commit and push, and is accepted rather than redelivered forever.
//! - **Native adoption**: a run's first `planner_allocate` first asks the
//!   workspace host to take over an active native implement-all run.
//!
//! A host that fails, times out or answers malformed JSON is never read as
//! clean.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::config::PlannerWorkspaceConfig;
use crate::planner_capacity::{self, HOLD_MS};
use crate::planner_workflow::{self, PlannerRun, RunStatus, Wake, WorkStatus};
use crate::session::Shared;

/// Delay before each turn-end re-prompt of a parent that keeps ending its
/// turn on the same defects; the last entry repeats with no cap.
pub const GATE_BACKOFF_SECS: [i64; 4] = [0, 30, 120, 300];
/// Delay before each host-requested continuation of a planner child; the
/// last entry repeats with no cap.
pub const CHILD_CONTINUE_BACKOFF_SECS: [u64; 4] = [0, 30, 120, 300];
/// Redelivery spacing of an unacknowledged planner wake after its first,
/// second and later deliveries. Wakes are never dropped.
pub const WAKE_RETRY_SECS: [i64; 3] = [30, 120, 300];
/// Attempts at the workspace host's `adopt-native` (one try, three retries).
const ADOPT_ATTEMPTS: usize = 4;
const ADOPT_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

/// When an unacknowledged wake delivered `deliveries` times is due again.
pub fn wake_retry_secs(deliveries: u32) -> i64 {
    WAKE_RETRY_SECS[(deliveries.saturating_sub(1) as usize).min(WAKE_RETRY_SECS.len() - 1)]
}

/// Redelivery spacing of an unacknowledged durable planner wake (a recovery or child wake, never
/// queued input): the input schedule, then 15 min, 30 min and hourly with no cap. Its text is
/// unchanged; a new or changed condition is a new wake and goes at once. Chordzy 2026-11-20: 61
/// recovery wakes the parent could not yet reconcile came back every 5 min (up to 42 deliveries
/// each), a parent turn every couple of minutes repeating the same text.
pub const PLANNER_WAKE_RETRY_SECS: [i64; 6] = [30, 120, 300, 900, 1800, 3600];

pub fn planner_wake_retry_secs(deliveries: u32) -> i64 {
    PLANNER_WAKE_RETRY_SECS
        [(deliveries.saturating_sub(1) as usize).min(PLANNER_WAKE_RETRY_SECS.len() - 1)]
}

/// Longest spacing of an unchanged audit wake to an idle parent.
pub const UNCHANGED_AUDIT_MAX_SECS: i64 = 900;

/// Spacing of an audit wake whose full notice is unchanged after `repeats` identical sends:
/// `wait`, doubled per repeat, at most 15 min. A changed notice resets it to `wait`.
pub fn unchanged_audit_wait(wait: i64, repeats: u32) -> i64 {
    (wait << repeats.min(5)).clamp(wait, UNCHANGED_AUDIT_MAX_SECS.max(wait))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Defect {
    pub code: String,
    /// The host scoped this dispatch request to one unstaffed correction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unstarted_correction: Option<String>,
    #[serde(default)]
    pub detail: String,
    /// The repository owns transition policy; the router only delivers urgency.
    #[serde(default)]
    pub urgent: bool,
    /// An actionable duty that must be resolved before acknowledging its audit
    /// or gate wake. Repository policy owns eligibility, never model prose.
    #[serde(default)]
    pub blocks_acknowledgement: bool,
}

/// The audit host's last answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditSnapshot {
    pub at_ms: i64,
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub defects: Vec<Defect>,
    /// Keep the host's ordered answer available for receipt checks when the
    /// actionable list has advanced since that answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_defects: Option<Vec<Defect>>,
    #[serde(default)]
    pub observed: BTreeSet<String>,
    #[serde(default)]
    pub completed_guides: Option<BTreeSet<String>>,
}

impl AuditSnapshot {
    pub(crate) fn actionable(&self) -> bool {
        self.ok && self.defects.iter().any(|d| d.blocks_acknowledgement)
    }
}

pub(crate) const ACTIONABLE_GATE: &str = "gate:actionable:";

/// Turn-end gate state: the backoff step of the next re-prompt. (Which turn
/// end was last judged is in-process, like the turn ends themselves.)
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GateState {
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub last_at: i64,
}

#[derive(Deserialize)]
struct AuditReply {
    #[serde(default)]
    defects: Vec<Defect>,
    #[serde(default)]
    hold_valid: Option<bool>,
    #[serde(default)]
    reason: Option<String>,
    /// Optional observations from the repository's existing CI/rollout
    /// readers. They wake the parent; they never satisfy a release gate.
    #[serde(default)]
    observations: BTreeMap<String, Observation>,
    #[serde(default)]
    completed_guides: Option<BTreeSet<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub revision: String,
    pub reference: String,
    pub state: ObservationState,
    pub evidence: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObservationState {
    Pending,
    Passed,
    Failed,
    Unknown,
}

fn validate_observations(observations: &BTreeMap<String, Observation>) -> Result<(), String> {
    if observations.len() > 128 {
        return Err("audit returned more than 128 observations".into());
    }
    for (id, observation) in observations {
        if id.trim().is_empty()
            || id.len() > 256
            || observation.revision.len() != 40
            || !observation.revision.bytes().all(|b| b.is_ascii_hexdigit())
            || !planner_workflow::valid_evidence(&observation.reference)
            || !planner_workflow::valid_evidence(&observation.evidence)
        {
            return Err(
                "audit observation requires an id, full revision, exact reference and evidence"
                    .into(),
            );
        }
    }
    Ok(())
}

// An audit can straddle a handoff. The host selects the provider from the
// parked handoff, so an active attempt's branch result cannot answer it.
fn current_ci_target(request: &PlannerRun, current: &PlannerRun, id: &str) -> bool {
    let Some(work_id) = id.strip_prefix("ci:") else {
        return true;
    };
    if matches!(work_id, "staging" | "production") {
        return true;
    }
    let waiting =
        |work: &&planner_workflow::Work| planner_capacity::own_build_revision(work).is_some();
    match (
        request.works.get(work_id).filter(waiting),
        current.works.get(work_id).filter(waiting),
    ) {
        (None, None) => true,
        (Some(before), Some(after)) => {
            !before.reconciliation.required
                && !after.reconciliation.required
                && before.handoff == after.handoff
                && matches!((&before.attempt, &after.attempt), (Some(a), Some(b))
                    if a.ended && b.ended && a.id == b.id)
        }
        _ => false,
    }
}

fn record_observations(
    run: &mut PlannerRun,
    sid: &str,
    observations: &BTreeMap<String, Observation>,
    observed: &BTreeSet<String>,
) {
    for (id, observation) in observations {
        if !observed.contains(id) || run.observations.get(id) == Some(observation) {
            continue;
        }
        // One pending wake per observed target; the model sees the latest
        // actionable delta. Existing conversation history is not pruned.
        run.observations.insert(id.clone(), observation.clone());
        let wake_id = format!("observation:{id}");
        if observation.state != ObservationState::Pending {
            run.wakes.insert(wake_id, Wake {
                work_id: sid.into(),
                reason: format!("Repository observation {id}: {:?} for {} at {}. Evidence: {}. Reconcile the exact revision and advance its next required step; this observation is not an acceptance, smoke or completion receipt.", observation.state, observation.reference, observation.revision, observation.evidence),
                ..Default::default()
            });
        } else if let Some(wake) = run.wakes.get_mut(&wake_id) {
            wake.acknowledged = true;
        }
    }
}

/// In-process state of one planner session that never needs to survive the
/// router: its parent's turn ends, the child sessions a drain may cancel and
/// an active drain.
#[derive(Default)]
pub struct SessionRuntime {
    pub adoption_notice: Option<String>,
    pub turn_ends: u64,
    pub turn_ended_at: i64,
    /// The last turn end the gate judged.
    pub gate_seen: u64,
    /// A router-owned turn (wake delivery) holds the parent now; operator
    /// input preempts it (`crate::planner_preempt`).
    pub router_turn: bool,
    /// The operator's explicit `/implement` is the running turn. It is the
    /// run's own work, not a conversation, so failed-environment wakes may be
    /// steered into it (never cancelled): one such turn spent 43 minutes
    /// admitting 50 workers while staging and production stayed failed.
    pub command_turn: bool,
    /// Consecutive router-owned turns that ended without one tool call while
    /// staging or production was failed (`crate::planner_wake::deliver`).
    pub inert_turns: u32,
    /// That router-owned turn was cancelled for operator input: its wakes
    /// stay pending and are redelivered after the operator's turn.
    pub preempted: bool,
    /// The stuck-turn watchdog cancelled or released the current turn
    /// (`crate::planner_watchdog`): its wakes go again at once.
    pub stalled: bool,
    /// Times this parent's adapter was replaced for having no router tools.
    pub tool_replacements: u32,
    /// Pending wake ids and `input:<id>` keys already steered into the current
    /// router-owned turn (`crate::planner_wake::steer_pending`); cleared when
    /// that turn ends, because the boundary delivers them for real.
    pub steered: std::collections::HashSet<String>,
    /// Parent-owned input ids delivered to the current primary turn
    /// (`crate::planner_workflow::acknowledge_answered_inputs`).
    pub turn_inputs: std::collections::BTreeSet<String>,
    /// A steer request is in flight for this session (one at a time).
    pub steering: bool,
    /// Session-wide throttle, retained across parent turn boundaries.
    pub last_steer: Option<std::time::Instant>,
    /// Last safe wake-loop decision emitted for external health observers.
    pub wake_delivery_observation: Option<crate::planner_wake::DeliveryObservation>,
    /// When each queued item last cancelled a router-owned turn because
    /// steering was declined (`crate::planner_wake::preempt_allowed`).
    /// Retained across turns: the cancel is what ends the turn.
    pub turn_cancels: HashMap<String, (std::time::Instant, u32)>,
    /// Each work's latest child session (process key, downstream session id).
    pub children: HashMap<String, (crate::downstream::ProcessKey, String)>,
    pub drain: Option<crate::planner_shutdown::Drain>,
    /// Every `_router/shutdown_progress` this session sent, in order.
    pub progress: Vec<Value>,
    /// The idle parent is parked on a gate that waits for a person
    /// (`crate::planner_wake::parked_reason`): the reason, when it was first
    /// seen and when the operator was last told.
    pub parked: Option<Parked>,
}

/// An idle planner parent that no wake can reach, and why (see
/// `crate::planner_wake::parked_reason`).
#[derive(Debug, Clone)]
pub struct Parked {
    pub reason: String,
    pub since: i64,
    pub last_notice: i64,
}

pub fn with_runtime<T>(shared: &Shared, sid: &str, f: impl FnOnce(&mut SessionRuntime) -> T) -> T {
    f(shared
        .planner_runtime
        .lock()
        .unwrap()
        .entry(sid.to_string())
        .or_default())
}

/// The parent's turn ended at `at` (unix seconds): the gate evaluates it and
/// the next tick audits.
pub fn parent_turn_ended(shared: &Shared, sid: &str, at: i64) {
    if let Err(error) = planner_workflow::reconcile_delivered_inputs(shared, sid) {
        tracing::warn!(session = sid, %error, "input acknowledgment reconciliation failed");
    }
    with_runtime(shared, sid, |rt| {
        rt.turn_ends += 1;
        rt.turn_ended_at = at;
        if rt.command_turn {
            rt.command_turn = false;
            rt.steered.clear();
        }
    });
}

fn turn_info(shared: &Shared, sid: &str) -> (u64, i64) {
    shared
        .planner_runtime
        .lock()
        .unwrap()
        .get(sid)
        .map_or((0, 0), |rt| (rt.turn_ends, rt.turn_ended_at))
}

/// Remember the child session a planner work's turn runs on, so a drain can
/// cancel it.
pub fn track_child(
    shared: &Shared,
    sid: &str,
    work_id: &str,
    process_key: crate::downstream::ProcessKey,
    downstream_sid: String,
) {
    with_runtime(shared, sid, |rt| {
        rt.children
            .insert(work_id.to_string(), (process_key, downstream_sid));
    });
}

pub struct HostOutput {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl HostOutput {
    pub fn describe(&self) -> String {
        let status = self
            .code
            .map_or_else(|| "a signal".to_string(), |c| format!("exit status {c}"));
        let stderr = self.stderr.chars().take(500).collect::<String>();
        if stderr.is_empty() {
            status
        } else {
            format!("{status}: {stderr}")
        }
    }
}

/// Launch a repository host like `workspace`: no shell, cwd = the session
/// repository, one JSON object on stdin. `Err` is a spawn failure or timeout.
pub async fn run_host(
    label: &str,
    command: &str,
    args: &[String],
    timeout_ms: u64,
    cwd: &Path,
    input: &Value,
) -> Result<HostOutput, String> {
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{label} `{command}` failed to start: {e}"))?;
    let _process = crate::transport::DownstreamPidGuard::new(child.id());
    if let Some(mut stdin) = child.stdin.take() {
        // A host that never reads stdin must not fail the call.
        let _ = stdin.write_all(input.to_string().as_bytes()).await;
    }
    let output = tokio::time::timeout(
        std::time::Duration::from_millis(timeout_ms),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| format!("{label} timed out after {timeout_ms} ms"))?
    .map_err(|e| format!("{label} failed: {e}"))?;
    Ok(HostOutput {
        code: output.status.code(),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
    })
}

fn session_cwd(shared: &Shared, sid: &str) -> Result<std::path::PathBuf, String> {
    shared
        .with_session(sid, |s| s.cwd.clone())
        .ok_or_else(|| "the parent session is not loaded".to_string())
}

/// The works every host request carries.
pub fn works_json(run: &PlannerRun) -> Vec<Value> {
    let now = chrono::Utc::now().timestamp();
    run.works
        .iter()
        .map(|(id, w)| {
            json!({"work_id":id,"plan_id":w.spec.plan_id,"status":w.status,
                "external_id":w.spec.external_id,
                "attempt_active":w.attempt.as_ref().is_some_and(|attempt| !attempt.ended),
                "paused":w.paused,
                // A host that tells the parent to dispatch a work must know it
                // first needs the parent's `reconcile`.
                "reconciliation_required":w.reconciliation.required,
                // A dependency wait is not idle capacity the parent can refill.
                // Reuse the dispatch gate, including exact accepted-source dependencies.
                "dependencies_ready":planner_workflow::dependencies_ready(run, w).is_ok(),
                // This is only the native recovery gate. Allocation belongs to the host:
                // a missing guide, incompatible lease or unsupported id can still refuse.
                // Never advertise these unchecked works as dispatch_ready.
                "recovery_prerequisites_met":planner_capacity::recovery_prerequisite(run, w).is_none(),
                "waiting_build_revision":planner_capacity::waiting_on_build(run, w, now)
                    .then(|| &run.observations[&format!("ci:{id}")].revision),
                "revision":w.artifact.as_ref().map(|a| &a.revision)})
        })
        .collect()
}

pub fn active_holds(run: &PlannerRun, now_ms: i64) -> Vec<&planner_capacity::Hold> {
    run.capacity
        .holds
        .values()
        .filter(|h| h.expires_at_ms > now_ms)
        .collect()
}

fn audit_configured(shared: &Shared) -> bool {
    shared.cfg.routers.planner.audit.is_some()
}

/// Ask the audit host. `None` when none is configured; `Err` when it could
/// not answer (never a clean audit).
async fn audit(
    shared: &Shared,
    sid: &str,
    run: &PlannerRun,
    now_ms: i64,
    completing: bool,
    hold_check: Option<Value>,
) -> Option<Result<AuditReply, String>> {
    let cfg = shared.cfg.routers.planner.audit.clone()?;
    let cwd = match session_cwd(shared, sid) {
        Ok(cwd) => cwd,
        Err(error) => return Some(Err(error)),
    };
    let (_, max, free) = planner_capacity::slots(shared, run);
    let mut input = json!({"event":"audit","cwd":cwd,"session_id":sid,"free":free,"max":max,
        "run_status":run.status,"completing":completing,"works":works_json(run),
        "holds":active_holds(run, now_ms),"releases":run.releases,"observations":run.observations});
    if let Some(check) = hold_check {
        input["hold_check"] = check;
    }
    let answer = match run_host(
        "audit host",
        &cfg.command,
        &cfg.args,
        cfg.timeout_ms,
        &cwd,
        &input,
    )
    .await
    {
        Ok(out) if out.code == Some(0) => serde_json::from_slice::<AuditReply>(&out.stdout)
            .map_err(|e| format!("audit host returned invalid JSON: {e}"))
            .and_then(|reply| {
                validate_observations(&reply.observations)?;
                Ok(reply)
            }),
        Ok(out) => Err(format!("audit host exited with {}", out.describe())),
        Err(error) => Err(error),
    };
    if let Err(error) = &answer {
        tracing::error!(session = sid, %error, "planner audit host unavailable; an unknown audit is not a clean one");
    }
    Some(answer)
}

/// The capacity tick's audit: at most every `interval_secs`, and again after
/// every parent turn end, whatever the free slots.
pub async fn audit_tick(shared: &Arc<Shared>, sid: &str, now: i64) {
    let Some(cfg) = shared.cfg.routers.planner.audit.clone() else {
        return;
    };
    let Some(run) = planner_workflow::load(shared, sid).ok().flatten() else {
        return;
    };
    let now_ms = now * 1000;
    let (_, ended_at) = turn_info(shared, sid);
    let due = run.capacity.audit.as_ref().is_none_or(|a| {
        now_ms - a.at_ms >= cfg.interval_secs as i64 * 1000 || ended_at * 1000 > a.at_ms
    });
    if !due {
        return;
    }
    let started = std::time::Instant::now();
    let Some(answer) = audit(shared, sid, &run, now_ms, false, None).await else {
        return;
    };
    // Freshness begins at the answer. A slow host must not return a snapshot
    // already stale enough to restart workers parked on its pending CI result.
    // Preserve the caller's logical clock (including monotonic host duration),
    // but do not let a delayed capacity tick backdate a real host response.
    // The tick may have awaited worker recovery before entering this call.
    let answered_at_ms = now_ms
        .saturating_add((started.elapsed().as_secs() as i64).saturating_mul(1000))
        .max(chrono::Utc::now().timestamp().saturating_mul(1000));
    let observations = answer
        .as_ref()
        .ok()
        .map(|reply| reply.observations.clone())
        .unwrap_or_default();
    let snapshot = match answer {
        Ok(reply) => AuditSnapshot {
            at_ms: answered_at_ms,
            ok: true,
            error: None,
            defects: reply.defects,
            host_defects: None,
            observed: reply.observations.keys().cloned().collect(),
            completed_guides: reply.completed_guides,
        },
        Err(error) => AuditSnapshot {
            at_ms: answered_at_ms,
            ok: false,
            error: Some(error),
            defects: Vec::new(),
            host_defects: None,
            observed: BTreeSet::new(),
            completed_guides: None,
        },
    };
    if let Err(error) = planner_workflow::mutate(shared, sid, |current| {
        let mut accepted = snapshot.clone();
        retain_unstarted(
            &mut accepted,
            &current.works,
            &mut current.capacity.correction_started,
        );
        accepted
            .observed
            .retain(|id| current_ci_target(&run, current, id));
        record_observations(current, sid, &observations, &accepted.observed);
        if current.completed_guides_at_start.is_none() {
            current.completed_guides_at_start = accepted.completed_guides.clone();
        }
        // A turn returning is not evidence that its blocking duties cleared.
        // Retire delivered reminders only on a successful recheck. A changed
        // duty needs a fresh gate rather than the previous gate's stale text.
        if accepted.ok {
            let cleared = !accepted.actionable();
            let changed = current.capacity.audit.as_ref().is_none_or(|previous| {
                previous
                    .defects
                    .iter()
                    .filter(|d| d.blocks_acknowledgement)
                    .ne(accepted.defects.iter().filter(|d| d.blocks_acknowledgement))
            });
            for (id, wake) in &mut current.wakes {
                if !wake.acknowledged
                    && wake.claim_pid == 0
                    && ((id.starts_with(ACTIONABLE_GATE) && (cleared || changed))
                        || (cleared && wake.deliveries > 0 && id.starts_with("audit:")))
                {
                    wake.acknowledged = true;
                }
            }
        }
        current.capacity.audit = Some(accepted);
        Ok(())
    }) {
        tracing::warn!(session = sid, %error, "audit snapshot not saved");
    }
}

/// The audit's open findings, one line each; an unavailable host is one.
pub fn audit_findings(run: &PlannerRun) -> Vec<String> {
    snapshot_findings(run.capacity.audit.as_ref(), false)
}

fn snapshot_findings(audit: Option<&AuditSnapshot>, urgent_only: bool) -> Vec<String> {
    match audit {
        None => Vec::new(),
        Some(a) if !a.ok => vec![format!(
            "audit host UNAVAILABLE ({}): an unavailable audit is never a clean one",
            a.error.as_deref().unwrap_or("no answer")
        )],
        Some(a) => a
            .defects
            .iter()
            .filter(|d| !urgent_only || d.urgent)
            .map(|d| format!("{}: {}", d.code, d.detail))
            .collect(),
    }
}

/// Whether the last audit left anything open (defects, or no answer).
pub fn audit_open(run: &PlannerRun) -> bool {
    !audit_findings(run).is_empty()
}

fn pending_wake(run: &PlannerRun, prefix: &str) -> bool {
    run.wakes
        .iter()
        .any(|(id, w)| id.starts_with(prefix) && !w.acknowledged)
}

/// The audit findings one parent context (its downstream session) has received in full.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditDelivered {
    pub context: String,
    pub findings: BTreeSet<String>,
    /// The unshortened notice of the last audit wake, so an unchanged audit is recognized
    /// whatever form this context received it in.
    #[serde(default)]
    pub last_key: String,
    /// Consecutive audit wakes sent with that same notice.
    #[serde(default)]
    pub repeats: u32,
}

/// Characters of an unchanged finding a repeated audit wake keeps.
const AUDIT_REPEAT_CHARS: usize = 120;
const AUDIT_PROMPT_CHARS: usize = 12_000;
const AUDIT_FINDING_CHARS: usize = 1_200;
const AUDIT_READ_NOTICE: &str = "Audit previews may be shortened or omitted. Read planner_workflow action audit-findings (offset 0); follow next_offset and next_detail_offset with the returned revision to retrieve complete findings. Omitted findings remain owed.\n";

fn preview(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

pub(crate) fn wake_preview(id: &str, reason: &str, batch_size: usize) -> String {
    if id.starts_with("audit:") || id.starts_with("gate:") {
        let budget = AUDIT_PROMPT_CHARS / batch_size.max(1);
        if reason.chars().count() > budget {
            return format!("{}\n{AUDIT_READ_NOTICE}", preview(reason, budget));
        }
    }
    reason.to_owned()
}

/// The finding lines of one audit wake, and how many were shortened. A finding the current parent
/// context already received in full is cut to its first characters; new or changed findings
/// come first, within a total budget even in a fresh context. Chordzy 2026-11-20: the whole list (about 27 kB, 36 of its lines unchanged
/// flake findings) went out with every audit wake, roughly 900k tokens of router text in five hours,
/// so the parent filled its 1M-token context and handed off about hourly.
pub(crate) fn audit_wake_lines(
    findings: &[String],
    delivered: &BTreeSet<String>,
) -> (Vec<String>, usize) {
    let (seen, fresh): (Vec<&String>, Vec<&String>) = findings
        .iter()
        .partition(|finding| delivered.contains(*finding));
    let mut lines = Vec::new();
    let mut remaining = AUDIT_PROMPT_CHARS;
    for finding in fresh.into_iter().chain(seen.iter().copied()) {
        let repeated = delivered.contains(finding);
        let line = if repeated && finding.chars().count() > AUDIT_REPEAT_CHARS {
            format!("{} (unchanged)", preview(finding, AUDIT_REPEAT_CHARS))
        } else {
            preview(finding, AUDIT_FINDING_CHARS)
        };
        let cost = line.chars().count() + 3;
        if cost > remaining {
            break;
        }
        remaining -= cost;
        lines.push(line);
    }
    (lines, seen.len())
}

/// A bounded, lossless read. Character offsets allow even one oversized Unicode finding
/// to be drained. Content identity survives unrelated run updates and unchanged host audits.
pub fn audit_findings_page(
    run: &PlannerRun,
    offset: usize,
    detail_offset: usize,
    revision: Option<&str>,
) -> Result<Value, String> {
    use sha2::{Digest, Sha256};
    let findings = audit_findings(run);
    let identity = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&findings).unwrap())
    );
    if revision.is_some_and(|expected| expected != identity) {
        return Err("audit findings changed; restart at offset 0".into());
    }
    if (offset != 0 || detail_offset != 0) && revision.is_none() {
        return Err("continuing audit findings requires the returned revision".into());
    }
    if offset > findings.len()
        || (offset == findings.len() && detail_offset != 0)
        || findings
            .get(offset)
            .is_some_and(|f| detail_offset > f.chars().count())
    {
        return Err("audit finding offset is out of range".into());
    }
    let mut entries = Vec::new();
    let mut remaining = AUDIT_PROMPT_CHARS;
    let (mut index, mut start) = (offset, detail_offset);
    while index < findings.len() && remaining > 0 && entries.len() < 32 {
        let text: String = findings[index]
            .chars()
            .skip(start)
            .take(remaining)
            .collect();
        let end = start + text.chars().count();
        let complete = end == findings[index].chars().count();
        remaining -= text.chars().count();
        entries.push(json!({"index":index,"detail_offset":start,"text":text,"complete":complete}));
        if complete {
            index += 1;
            start = 0;
        } else {
            start = end;
        }
    }
    Ok(
        json!({"revision":identity,"total":findings.len(),"findings":entries,
        "next_offset":(index < findings.len()).then_some(index),
        "next_detail_offset":start,"complete":index == findings.len()}),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorrectionPreview {
    targets: BTreeSet<String>,
    // Preserve independent gate instructions when replacing an obsolete preview.
    gate_tail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorrectionStarted {
    pub work_id: String,
    pub attempt_id: String,
    pub at_ms: i64,
}

fn retain_unstarted(
    audit: &mut AuditSnapshot,
    works: &BTreeMap<String, planner_workflow::Work>,
    started: &mut Option<CorrectionStarted>,
) {
    let mut expired = BTreeSet::new();
    for id in audit
        .defects
        .iter()
        .filter_map(|d| d.unstarted_correction.as_ref())
    {
        let Some(work) = works.get(id) else { continue };
        if let Some(attempt) = work.attempt.as_ref().filter(|a| !a.ended) {
            *started = Some(CorrectionStarted {
                work_id: id.clone(),
                attempt_id: attempt.id.clone(),
                at_ms: chrono::Utc::now().timestamp_millis(),
            });
        } else if work.status == WorkStatus::Corrections {
            continue;
        }
        expired.insert(id.clone());
    }
    if !expired.is_empty() {
        audit
            .host_defects
            .get_or_insert_with(|| audit.defects.clone());
        audit.defects.retain(|d| {
            d.unstarted_correction
                .as_ref()
                .is_none_or(|id| !expired.contains(id))
        });
    }
}

fn correction_targets(run: &PlannerRun) -> BTreeSet<String> {
    run.capacity
        .audit
        .iter()
        .flat_map(|a| &a.defects)
        .filter_map(|d| d.unstarted_correction.clone())
        .collect()
}

// A queued preview may predate the latest audit. Reconcile on the same revision
// that commits an attempt, preserving a claimed delivery until its owner releases it.
pub(crate) fn reconcile_corrections(run: &mut PlannerRun) {
    if let Some(audit) = &mut run.capacity.audit {
        retain_unstarted(audit, &run.works, &mut run.capacity.correction_started);
    }
    let targets = correction_targets(run);
    let mut replacements = [None, None];
    for (id, wake) in &mut run.wakes {
        if wake.correction_preview.is_none() || crate::planner_wake::claimed(wake, id) {
            continue;
        }
        let preview = wake.correction_preview.as_mut().unwrap();
        if wake.acknowledged {
            wake.correction_preview = None;
            continue;
        }
        if preview.targets.is_subset(&targets) {
            continue;
        }
        let urgent_only = id.starts_with("audit:release:")
            && !crate::planner_wake::failed_environment(&run.observations);
        let lines = replacements[usize::from(urgent_only)].get_or_insert_with(|| {
            let findings = snapshot_findings(run.capacity.audit.as_ref(), urgent_only);
            audit_wake_lines(&findings, &BTreeSet::new()).0
        });
        if lines.is_empty() {
            if preview.gate_tail.is_empty() {
                wake.acknowledged = true;
            } else {
                wake.reason = std::mem::take(&mut preview.gate_tail);
            }
            wake.correction_preview = None;
            continue;
        }
        wake.reason = format!(
            "Dispatch changed. Review the current duties.\n- {}\n{AUDIT_READ_NOTICE}{}",
            lines.join("\n- "),
            preview.gate_tail
        );
        preview.targets.clone_from(&targets);
    }
}

fn insert_wake(run: &mut PlannerRun, prefix: &str, sid: &str, reason: String, gate_tail: &str) {
    let targets = correction_targets(run);
    run.wakes.insert(
        format!("{prefix}{}", uuid::Uuid::new_v4()),
        Wake {
            reason,
            correction_preview: (!targets.is_empty()
                && (prefix.starts_with("audit:") || prefix.starts_with("gate:")))
            .then(|| CorrectionPreview {
                targets,
                gate_tail: gate_tail.to_string(),
            }),
            work_id: sid.to_string(),
            ..Default::default()
        },
    );
}

/// An idle parent with open audit findings gets an `audit:` wake after
/// `wake_after_secs`, and another every `wake_after_secs` while they remain,
/// with no limit. Failed environments use the same path during busy coordination,
/// and host-declared urgent transitions use an independent repeat clock and release priority. Ordinary findings still
/// wait for idleness; a pending turn-end gate already carries them.
pub(crate) fn urgent_audit(run: &PlannerRun) -> bool {
    crate::planner_wake::failed_environment(&run.observations)
        || run
            .capacity
            .audit
            .as_ref()
            .is_some_and(|audit| audit.ok && audit.defects.iter().any(|defect| defect.urgent))
}

pub fn audit_wake(shared: &Shared, sid: &str, run: &PlannerRun, now: i64, last: i64) {
    if !audit_configured(shared) {
        return;
    }
    let release_audit = urgent_audit(run);
    if !release_audit && pending_wake(run, "audit:release:") {
        let _ = planner_workflow::mutate(shared, sid, |run| {
            for (id, wake) in &mut run.wakes {
                if id.starts_with("audit:release:") {
                    wake.acknowledged = true;
                }
            }
            Ok(())
        });
    }
    // A changing routine census must not continually re-interrupt an unchanged
    // urgent transition. Ordinary findings still remain in the audit snapshot
    // and turn-end gate; only the host-declared urgent subset goes mid-turn.
    let findings = snapshot_findings(
        run.capacity.audit.as_ref(),
        release_audit && !crate::planner_wake::failed_environment(&run.observations),
    );
    if findings.is_empty() {
        if pending_wake(run, "audit:") {
            let _ = planner_workflow::mutate(shared, sid, |run| {
                for (_, w) in run
                    .wakes
                    .iter_mut()
                    .filter(|(id, w)| id.starts_with("audit:") && !w.acknowledged)
                {
                    w.acknowledged = true;
                }
                Ok(())
            });
        }
        return;
    }
    let wait = planner_capacity::timing(shared).wake_after_secs as i64;
    let prefix = if release_audit {
        "audit:release:"
    } else {
        "audit:"
    };
    let last = if release_audit {
        run.capacity.last_audit_wake_at
    } else {
        last.max(run.capacity.last_audit_wake_at)
    };
    if (!release_audit && pending_wake(run, prefix))
        || (!release_audit && pending_wake(run, "gate:"))
        || now - last < wait
    {
        return;
    }
    let unavailable = run.capacity.audit.as_ref().is_some_and(|a| !a.ok);
    // A handoff opens a new downstream session, which has seen nothing yet.
    let context = shared
        .with_session(sid, |session| {
            session.pin.as_ref().map(|pin| pin.downstream_sid.clone())
        })
        .flatten()
        .unwrap_or_default();
    let delivered = run
        .capacity
        .audit_delivered
        .as_ref()
        .filter(|delivered| !context.is_empty() && delivered.context == context)
        .map(|delivered| delivered.findings.clone())
        .unwrap_or_default();
    let (lines, _) = audit_wake_lines(&findings, &delivered);
    let compose = |lines: &[String], note: &str| {
        let reason = if unavailable {
            format!(
                "audit: the audit host is UNAVAILABLE: {}. An unavailable audit is never a clean \
                 one: fix the host (its command, exit status and JSON) now; `complete` is refused \
                 until it answers. This wake repeats every {wait} s.",
                lines.join("\n- ")
            )
        } else {
            format!(
                "audit: the run auditor reports {} defect(s) the native implement-all watcher \
                 would not let this run sit on:\n- {}\n{note}Each is a defect in this run, not a \
                 state to wait in: act on every one now (start the release or smoke it owes, \
                 record the disposition, fix the root or disk). This wake repeats every {wait} s \
                 while any remains.",
                findings.len(),
                lines.join("\n- ")
            )
        };
        // While ownership recovery is pending, the parent cannot admit or dispatch
        // the inventory that answers these findings; say so instead of demanding
        // actions the run refuses.
        match crate::planner_adopt::pending_notice(run) {
            Some(notice) => format!("{reason}\n{notice}"),
            None => reason,
        }
    };
    // `key` is the unshortened notice: whether an audit is unchanged never depends on what
    // this context has already seen. `reason` is what the parent receives.
    let key = compose(&findings, "");
    let reason = format!("{}\n{AUDIT_READ_NOTICE}", compose(&lines, ""));
    let unchanged = |run: &PlannerRun| {
        run.capacity
            .audit_delivered
            .as_ref()
            .is_some_and(|delivered| delivered.last_key == key)
    };
    // The same notice again backs off; any change goes at the ordinary cadence.
    if unchanged(run) {
        let repeats = run
            .capacity
            .audit_delivered
            .as_ref()
            .map_or(0, |d| d.repeats);
        if now - last < unchanged_audit_wait(wait, repeats) {
            return;
        }
    }
    // An unchanged delivered audit must not repeatedly interrupt an active
    // repair or release. Idle parents retain the existing repeat cadence.
    if release_audit
        && !pending_wake(run, prefix)
        && shared
            .with_session(sid, |session| session.prompt_activity > 0)
            .unwrap_or(false)
        && run.wakes.keys().any(|id| id.starts_with(prefix))
        && unchanged(run)
    {
        return;
    }
    let sampled = run;
    let _ = planner_workflow::mutate(shared, sid, |run| {
        if correction_targets(sampled) != correction_targets(run) {
            return Ok(());
        }
        // Keep an unchanged notification and any claimed delivery. An unclaimed,
        // obsolete urgent wake must not hide a different current obligation just
        // because the parent has not acknowledged the earlier one yet.
        let same = unchanged(run);
        if run.wakes.iter().any(|(id, wake)| {
            id.starts_with(prefix)
                && !wake.acknowledged
                && (!release_audit || same || wake.claim_pid != 0)
        }) {
            return Ok(());
        }
        for (id, wake) in &mut run.wakes {
            if id.starts_with(prefix) && !wake.acknowledged {
                wake.acknowledged = true;
            }
        }
        run.capacity.last_audit_wake_at = now;
        let mut seen = delivered.clone();
        if !unavailable && !context.is_empty() {
            seen.extend(
                findings
                    .iter()
                    .filter(|finding| lines.contains(finding))
                    .cloned(),
            );
        }
        let repeats = if same {
            run.capacity
                .audit_delivered
                .as_ref()
                .map_or(0, |d| d.repeats)
                + 1
        } else {
            0
        };
        run.capacity.audit_delivered = Some(AuditDelivered {
            context: context.clone(),
            findings: seen,
            last_key: key.clone(),
            repeats,
        });
        insert_wake(run, prefix, sid, reason.clone(), "");
        Ok(())
    });
}

/// The native Stop guard: a parent whose turn ended while audit findings
/// remain, or while a slot is free and the capacity host lists an unheld
/// candidate, is re-prompted at once, then after 30 s, 2 min and every 5 min
/// of further turn ends, with no cap.
pub fn gate_tick(shared: &Shared, sid: &str, run: &PlannerRun, now: i64) {
    let (turns, ended_at) = turn_info(shared, sid);
    let seen = with_runtime(shared, sid, |rt| rt.gate_seen);
    if turns == 0 || turns <= seen {
        return;
    }
    let judged = |shared: &Shared| with_runtime(shared, sid, |rt| rt.gate_seen = turns);
    // Judge the turn on an audit taken after it ended.
    if audit_configured(shared)
        && run
            .capacity
            .audit
            .as_ref()
            .is_none_or(|a| a.at_ms < ended_at * 1000)
    {
        return;
    }
    let findings = audit_findings(run);
    let (live, max, free) = planner_capacity::slots(shared, run);
    let pending = crate::planner_adopt::pending_notice(run);
    // Pending adoption refuses admission, and an awaiting-human hold covers
    // every candidate: neither is the gate's to demand.
    let unheld = if free > 0 && pending.is_none() && planner_capacity::human_hold(run).is_none() {
        planner_capacity::unheld_candidates(run, now * 1000)
    } else {
        Vec::new()
    };
    if findings.is_empty() && unheld.is_empty() {
        judged(shared);
        if run.capacity.gate.count != 0 {
            let _ = planner_workflow::mutate(shared, sid, |run| {
                run.capacity.gate.count = 0;
                Ok(())
            });
        }
        return;
    }
    let actionable = run
        .capacity
        .audit
        .as_ref()
        .is_some_and(AuditSnapshot::actionable);
    let prefix = if actionable { ACTIONABLE_GATE } else { "gate:" };
    let step = if actionable {
        0
    } else {
        (run.capacity.gate.count as usize).min(GATE_BACKOFF_SECS.len() - 1)
    };
    if now < ended_at + GATE_BACKOFF_SECS[step] || pending_wake(run, prefix) {
        return;
    }
    let next = GATE_BACKOFF_SECS[(step + 1).min(GATE_BACKOFF_SECS.len() - 1)];
    let mut text = String::from(
        "gate: your turn ended while this run still owes work the native implement-all Stop \
         guard never lets a parent stop on.\n",
    );
    if !findings.is_empty() {
        let (lines, _) = audit_wake_lines(&findings, &BTreeSet::new());
        text.push_str(&format!(
            "Audit defects ({}):\n- {}\n{AUDIT_READ_NOTICE}",
            findings.len(),
            lines.join("\n- ")
        ));
    }
    let tail_start = text.len();
    if let Some(notice) = &pending {
        text.push_str(notice);
        text.push('\n');
    }
    if !unheld.is_empty() {
        text.push_str(&format!(
            "{live} of {max} worker slots are in use, {free} free, and the capacity host lists \
             unheld candidates, in priority order:\n"
        ));
        for (i, c) in unheld.iter().enumerate() {
            text.push_str(&format!(
                "{}. work_id {} (external_id {}, plan {})\n",
                i + 1,
                c.work.work_id,
                c.work.external_id.as_deref().unwrap_or("none"),
                c.work.plan_id
            ));
        }
        text.push_str(&format!(
            "Admit up to {free} of them now, in order, and start each one, or record a `hold` \
             (source-conflict, dependency or disk-floor) for each one you skip.\n"
        ));
    }
    let tail_end = text.len();
    if actionable {
        text.push_str("Resolve the blocking duties before acknowledging. An unchanged audit still requires action.\n");
    } else {
        text.push_str(&format!(
            "Do not end your turn on these. This is turn-end re-prompt {}; while any remains, the \
         next comes {next} s after your next turn end (immediately, then 30 s, 2 min, then \
         every 5 min, with no limit).",
            run.capacity.gate.count + 1
        ));
    }
    let sampled = run;
    let saved = planner_workflow::mutate(shared, sid, |run| {
        if correction_targets(sampled) != correction_targets(run) {
            return Err("correction dispatch changed during gate evaluation".into());
        }
        if pending_wake(run, prefix) {
            return Ok(());
        }
        run.capacity.gate.count += 1;
        run.capacity.gate.last_at = now;
        insert_wake(run, prefix, sid, text.clone(), &text[tail_start..tail_end]);
        Ok(())
    });
    if saved.is_ok() {
        judged(shared);
    }
}

/// Audit/gate acknowledgement is resolution, not a way to dismiss an actionable
/// repository duty. Always ask afresh: the old snapshot may predate the merge.
pub async fn acknowledgement_check(
    shared: &Shared,
    sid: &str,
    run: &PlannerRun,
    wake_id: &str,
) -> Result<(), String> {
    if run.status != RunStatus::Running
        || !(wake_id.starts_with("audit:") || wake_id.starts_with("gate:"))
    {
        return Ok(());
    }
    match audit(
        shared,
        sid,
        run,
        chrono::Utc::now().timestamp_millis(),
        false,
        None,
    )
    .await
    {
        None => Ok(()),
        Some(Err(error)) => Err(format!(
            "wake acknowledgement refused: audit evidence is unavailable ({error}); retain the duty and retry"
        )),
        Some(Ok(reply)) => {
            let unresolved: Vec<_> = reply
                .defects
                .iter()
                .filter(|defect| defect.blocks_acknowledgement)
                .collect();
            if unresolved.is_empty() {
                return Ok(());
            }
            Err(format!(
                "wake acknowledgement refused: actionable duties remain: {}. Resolve them first; waiting for another candidate is not resolution.",
                unresolved
                    .iter()
                    .map(|defect| format!("{}: {}", defect.code, defect.detail))
                    .collect::<Vec<_>>()
                    .join("; ")
            ))
        }
    }
}

/// `complete` needs a `completing` audit with no defects.
pub async fn completion_audit(shared: &Shared, sid: &str, run: &PlannerRun) -> Result<(), String> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    match audit(shared, sid, run, now_ms, true, None).await {
        None => Ok(()),
        Some(Err(error)) => Err(format!(
            "completion refused: the audit host is UNAVAILABLE ({error}). An unavailable audit \
             is not a clean one; fix the host and retry."
        )),
        Some(Ok(reply)) if reply.defects.is_empty() => Ok(()),
        Some(Ok(reply)) => Err(format!(
            "completion refused: the run auditor reports {} defect(s): {}",
            reply.defects.len(),
            reply
                .defects
                .iter()
                .map(|d| format!("{}: {}", d.code, d.detail))
                .collect::<Vec<_>>()
                .join("; ")
        )),
    }
}

/// A `hold` is verified by the audit host's `hold_check`.
pub async fn verify_hold(
    shared: &Shared,
    sid: &str,
    run: &PlannerRun,
    plan_id: &str,
    reason: &str,
    detail: &str,
) -> Result<(), String> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let check = json!({"plan_id":plan_id,"reason":reason,"detail":detail.trim(),
        "expires_at_ms":now_ms + HOLD_MS});
    match audit(shared, sid, run, now_ms, false, Some(check)).await {
        None => Ok(()),
        Some(Err(error)) => Err(format!(
            "hold not recorded: the audit host is UNAVAILABLE ({error}), so the hold cannot be \
             verified. This is retryable: retry the same hold once the host answers."
        )),
        Some(Ok(reply)) if reply.hold_valid == Some(false) => Err(format!(
            "hold refused: the audit host could not verify it: {}",
            reply.reason.as_deref().unwrap_or("no reason given")
        )),
        Some(Ok(_)) => Ok(()),
    }
}

/// `integrate`, and a `disposition` to blocked/watching, are passed to the
/// integrate-check host first: exit 0 accepts, exit 2 rejects with its
/// stderr, and anything else is a retryable refusal.
pub async fn integrate_check(shared: &Shared, sid: &str, operation: &Value) -> Result<(), String> {
    integrate_reply(shared, sid, operation).await.map(|_| ())
}

/// Structured data is trusted only when returned by the configured repository
/// enforcement process, never when supplied in a planner operation's evidence.
pub(crate) async fn integrate_reply(
    shared: &Shared,
    sid: &str,
    operation: &Value,
) -> Result<Value, String> {
    let Some(cfg) = shared.cfg.routers.planner.integrate_check.clone() else {
        return Ok(Value::Null);
    };
    let action = operation
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("operation")
        .to_string();
    let unavailable = |why: String| {
        format!(
            "{action} not recorded: the integrate-check host is unavailable ({why}), so the \
             receipt was not judged. This is retryable: retry the same operation once the host \
             answers."
        )
    };
    let cwd = session_cwd(shared, sid).map_err(unavailable)?;
    match run_host(
        "integrate-check host",
        &cfg.command,
        &cfg.args,
        cfg.timeout_ms,
        &cwd,
        operation,
    )
    .await
    {
        Ok(out) if out.code == Some(0) => {
            if matches!(
                action.as_str(),
                "finished" | "finalize" | "release" | "retire" | "release-selection-check"
            ) && serde_json::from_slice::<Value>(&out.stdout)
                .ok()
                .and_then(|v| {
                    v.get("verified_action")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .as_deref()
                != Some(&action)
            {
                return Err(format!(
                    "{action} not recorded: integrate-check host did not explicitly acknowledge this action; update the repository host before using it"
                ));
            }
            Ok(serde_json::from_slice(&out.stdout).unwrap_or(Value::Null))
        }
        Ok(out) if out.code == Some(2) => Err(format!(
            "{action} rejected by the integrate-check host: {}",
            if out.stderr.is_empty() {
                "no reason given"
            } else {
                &out.stderr
            }
        )),
        Ok(out) => Err(unavailable(format!("exited with {}", out.describe()))),
        Err(error) => Err(unavailable(error)),
    }
}

/// On a run's first `planner_allocate`, ask the workspace host to take over
/// an active native implement-all run (`{"event":"adopt-native"}`, retried on
/// a non-zero exit), and report the answer to the parent in a wake.
pub async fn adopt_native_once(shared: &Shared, sid: &str, allocator: &PlannerWorkspaceConfig) {
    // A no-op check must not bump the revision held by an allocating
    // reconciliation, or every bounded retry invalidates itself again.
    if planner_workflow::load(shared, sid)
        .ok()
        .flatten()
        .is_some_and(|run| run.capacity.native_adoption.is_some())
    {
        return;
    }
    let mut first = false;
    let claimed = planner_workflow::mutate(shared, sid, |run| {
        first = run.capacity.native_adoption.is_none();
        if first {
            run.capacity.native_adoption = Some(json!({"pending":true}));
        }
        Ok(())
    });
    if claimed.is_err() || !first {
        return;
    }
    let mut answer = Err("the parent session is not loaded".to_string());
    if let Ok(cwd) = session_cwd(shared, sid) {
        let input = json!({"event":"adopt-native","session_id":sid});
        for attempt in 0..ADOPT_ATTEMPTS {
            answer = match run_host(
                "workspace host",
                &allocator.command,
                &allocator.args,
                allocator.timeout_ms,
                &cwd,
                &input,
            )
            .await
            {
                Ok(out) if out.code == Some(0) => adoption_reply(&out.stdout),
                Ok(out) => Err(format!("exited with {}", out.describe())),
                Err(error) => Err(error),
            };
            if answer.is_ok() || attempt + 1 == ADOPT_ATTEMPTS {
                break;
            }
            tokio::time::sleep(ADOPT_RETRY_DELAY).await;
        }
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let (record, reason) = match &answer {
        Ok(reply) => {
            let adopted = reply.get("adopted").cloned().unwrap_or(Value::Null);
            let reason = if adopted.is_null() {
                "adopt-native: no native implement-all run was active in this checkout; there \
                 was nothing to take over."
                    .to_string()
            } else {
                format!(
                    "adopt-native: the router took over an active native implement-all run \
                     before this run's first workspace allocation. The workspace host cancelled \
                     it and handed its workers over:\n{}\nReconcile each handed-over worker now: \
                     admit its plan under the same work_id so its tree and branch are adopted, \
                     or retire it; never leave its source unowned.",
                    serde_json::to_string_pretty(&adopted).unwrap_or_default()
                )
            };
            (json!({"at_ms":now_ms,"ok":true,"adopted":adopted}), reason)
        }
        Err(error) => (
            json!({"at_ms":now_ms,"ok":false,"error":error}),
            format!(
                "adopt-native: the workspace host could not report a native implement-all run \
                 after {ADOPT_ATTEMPTS} tries ({error}). A native run may still be active in this \
                 checkout: check it (ImplementAllGuard status) and stop it before its workers and \
                 these collide."
            ),
        ),
    };
    let _ = planner_workflow::mutate(shared, sid, |run| {
        run.capacity.native_adoption = Some(record.clone());
        insert_wake(run, "adopt-native:", sid, reason.clone(), "");
        Ok(())
    });
}

fn adoption_reply(stdout: &[u8]) -> Result<Value, String> {
    serde_json::from_slice::<Value>(stdout)
        .ok()
        .filter(|v| v.get("adopted").is_some())
        .ok_or_else(|| "workspace host answered adopt-native without `adopted`".to_string())
}

/// A lifecycle host refused a planner child's `delegate_stop` with exit 2:
/// the worker stopped with dirty or unpushed source. Interrupt the work so
/// worker resumption brings it back to commit and push, and accept the event
/// (returns `true`) instead of redelivering it forever. `false` for anything
/// that is not a planner child's stop.
pub fn planner_stop_refused(shared: &Shared, payload: &str, stderr: &str) -> bool {
    let Ok(event) = serde_json::from_str::<Value>(payload) else {
        return false;
    };
    if event.get("event").and_then(Value::as_str) != Some("delegate_stop") {
        return false;
    }
    let (Some(sid), Some(worker)) = (
        event
            .get("parent_router_session_id")
            .and_then(Value::as_str),
        event.get("worker_id").and_then(Value::as_str),
    ) else {
        return false;
    };
    let Some(run) = planner_workflow::load(shared, sid).ok().flatten() else {
        return false;
    };
    let Some(work_id) = run
        .works
        .iter()
        .find(|(_, w)| w.child_id == worker)
        .map(|(id, _)| id.clone())
    else {
        return false;
    };
    let outcome = event
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or("stopped");
    let reason = format!(
        "worker stopped ({outcome}) with dirty or unpushed source: {}; it is resumed to commit \
         and push",
        stderr.chars().take(300).collect::<String>()
    );
    let saved = planner_workflow::mutate(shared, sid, |run| {
        let Some(work) = run.works.get_mut(&work_id) else {
            return Ok(());
        };
        // A live replacement attempt owns the work; its own stop is judged.
        if work.paused
            || work.attempt.as_ref().is_some_and(|a| !a.ended)
            || matches!(
                work.status,
                WorkStatus::Finished
                    | WorkStatus::Integrated
                    | WorkStatus::Blocked
                    | WorkStatus::Watching
            )
        {
            return Ok(());
        }
        work.status = WorkStatus::Interrupted;
        work.reason = Some(reason.clone());
        // A handoff would keep resumption away; the source is owed first.
        work.handoff = None;
        Ok(())
    });
    match saved {
        Ok(_) => {
            tracing::warn!(
                session = sid,
                work_id,
                "planner worker stopped with dirty or unpushed source; it will be resumed"
            );
            true
        }
        Err(error) => {
            tracing::warn!(session = sid, work_id, %error, "planner stop refusal not recorded; the event stays queued");
            false
        }
    }
}

/// Whether a planner child may take another host-requested continuation.
pub fn child_may_continue(
    shared: &Shared,
    sid: &str,
    identity: &planner_workflow::WorkerIdentity,
) -> bool {
    if crate::planner_shutdown::cancelled(shared, sid, &identity.work_id) {
        return false;
    }
    planner_workflow::load(shared, sid)
        .ok()
        .flatten()
        .is_some_and(|run| {
            run.status == RunStatus::Running
                && run.works.get(&identity.work_id).is_some_and(|w| {
                    !w.paused
                        && w.attempt
                            .as_ref()
                            .is_some_and(|a| a.id == identity.attempt_id && !a.ended)
                })
        })
}

/// Wait out a planner child's continuation backoff (`continued` earlier
/// continuations). `None`: stop continuing it (its run stopped, its work was
/// paused or is draining). `Some(None)`: send the host's message.
pub async fn child_continuation(
    shared: &Shared,
    sid: &str,
    identity: &planner_workflow::WorkerIdentity,
    continued: u32,
) -> Option<Option<String>> {
    let step = (continued as usize).min(CHILD_CONTINUE_BACKOFF_SECS.len() - 1);
    let until = std::time::Instant::now()
        + std::time::Duration::from_secs(CHILD_CONTINUE_BACKOFF_SECS[step]);
    loop {
        if !child_may_continue(shared, sid, identity) {
            return None;
        }
        if std::time::Instant::now() >= until {
            return Some(None);
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

/// The audit part of the census line every wake carries.
pub fn census(shared: &Shared, run: &PlannerRun) -> String {
    if !audit_configured(shared) {
        return String::new();
    }
    match &run.capacity.audit {
        None => " Audit: not run yet.".into(),
        Some(a) if !a.ok => format!(
            " Audit host UNAVAILABLE ({}): not a clean audit.",
            preview(
                a.error.as_deref().unwrap_or("no answer"),
                AUDIT_FINDING_CHARS
            )
        ),
        Some(a) if a.defects.is_empty() => " Audit: no defects.".into(),
        Some(a) => format!(
            " Audit defects: {}.",
            preview(
                &a.defects
                    .iter()
                    .map(|d| d.code.as_str())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(", "),
                AUDIT_FINDING_CHARS
            )
        ),
    }
}

/// The audit, gate and adoption part of `status`'s capacity block.
pub fn status_fields(shared: &Shared, run: &PlannerRun) -> BTreeMap<&'static str, Value> {
    let (findings, _) = audit_wake_lines(&audit_findings(run), &BTreeSet::new());
    let audit = run.capacity.audit.as_ref().map(|audit| {
        let mut remaining = AUDIT_PROMPT_CHARS;
        let defects = audit
            .defects
            .iter()
            .take_while(|defect| {
                let size = defect.code.chars().count() + defect.detail.chars().count();
                if size > remaining {
                    return false;
                }
                remaining -= size;
                true
            })
            .take(32)
            .collect::<Vec<_>>();
        json!({"at_ms":audit.at_ms,"ok":audit.ok,
            "error":audit.error.as_ref().map(|error| preview(error, AUDIT_FINDING_CHARS)),
            "defects":defects,"total_defects":audit.defects.len(),
            "preview_complete":defects.len() == audit.defects.len(),
            "read":AUDIT_READ_NOTICE})
    });
    BTreeMap::from([
        ("audit_configured", json!(audit_configured(shared))),
        ("audit", json!(audit)),
        ("audit_findings", json!(findings)),
        ("gate", json!(run.capacity.gate)),
        ("native_adoption", json!(run.capacity.native_adoption)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_wake_shortens_only_findings_this_context_already_received() {
        let long = format!("FLAKE_UNPROVEN: staging build 12606 {}", "x".repeat(300));
        let findings = vec![long.clone(), "STAGING_IDLE: ready heads".to_string()];
        // A small fresh audit (including after a handoff) retains complete findings.
        let (lines, repeated) = audit_wake_lines(&findings, &BTreeSet::new());
        assert_eq!((lines.clone(), repeated), (findings.clone(), 0));
        // The same context later: the unchanged long finding is cut, a new one is whole and first.
        let delivered: BTreeSet<String> = findings.iter().cloned().collect();
        let next = vec![long.clone(), "IDLE_UNDER_LIMIT: live=2/50".to_string()];
        let (lines, repeated) = audit_wake_lines(&next, &delivered);
        assert_eq!(repeated, 1);
        assert_eq!(lines[0], "IDLE_UNDER_LIMIT: live=2/50");
        assert!(lines[1].ends_with("… (unchanged)") && lines[1].chars().count() < 140);
        assert!(long.starts_with(lines[1].trim_end_matches("… (unchanged)")));
        // A changed finding is new text, so it is delivered whole again.
        let changed = format!("{long} 2 of 5");
        let (lines, repeated) = audit_wake_lines(std::slice::from_ref(&changed), &delivered);
        assert_eq!((lines, repeated), (vec![changed], 0));
    }

    #[test]
    fn audit_previews_bound_fresh_repeated_and_retained_wakes() {
        let findings = (0..1300)
            .map(|i| format!("D{i}: {}", "é".repeat(600)))
            .collect::<Vec<_>>();
        for delivered in [BTreeSet::new(), findings.iter().cloned().collect()] {
            let (lines, _) = audit_wake_lines(&findings, &delivered);
            assert!(lines.join("\n- ").chars().count() <= AUDIT_PROMPT_CHARS);
            assert!(lines.len() < findings.len());
        }
        let legacy = findings.join("\n");
        for batch in [1, 32] {
            let rendered = wake_preview("audit:legacy", &legacy, batch);
            assert!(
                rendered.chars().count()
                    <= AUDIT_PROMPT_CHARS / batch + AUDIT_READ_NOTICE.chars().count() + 2
            );
        }
        assert_eq!(wake_preview("input:operator", &legacy, 32), legacy);
    }

    #[cfg(unix)]
    async fn wait_for_pidfile(path: &Path) -> libc::pid_t {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Ok(text) = std::fs::read_to_string(path)
                    && let Ok(pid) = text.trim().parse::<libc::pid_t>()
                    && pid > 0
                {
                    return pid;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("descendant pidfile should be written")
    }

    #[cfg(unix)]
    async fn assert_process_exited(pid: libc::pid_t) {
        let exited = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let alive = unsafe { libc::kill(pid, 0) } == 0
                    || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
                if !alive {
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or(false);
        if !exited {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            panic!("host descendant pid {pid} remained alive after host future ended");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_host_cancellation_terminates_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("descendant.pid");
        let cwd = dir.path().to_path_buf();
        let args = vec![
            "-c".to_string(),
            "sleep 60 & echo $! > \"$1\"; wait".to_string(),
            "host-cancel-test".to_string(),
            pidfile.to_string_lossy().into_owned(),
        ];
        let handle = tokio::spawn(async move {
            run_host("test host", "/bin/sh", &args, 60_000, &cwd, &json!({})).await
        });
        let descendant = wait_for_pidfile(&pidfile).await;
        assert_eq!(
            unsafe { libc::kill(descendant, 0) },
            0,
            "descendant should be running before cancellation"
        );
        handle.abort();
        let _ = handle.await;
        assert_process_exited(descendant).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_host_timeout_terminates_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("descendant.pid");
        let args = vec![
            "-c".to_string(),
            "sleep 60 & echo $! > \"$1\"; wait".to_string(),
            "host-timeout-test".to_string(),
            pidfile.to_string_lossy().into_owned(),
        ];
        let result = run_host("test host", "/bin/sh", &args, 500, dir.path(), &json!({})).await;
        let error = result.err().expect("slow host should time out");
        assert!(error.contains("timed out"), "unexpected error: {error}");
        let descendant = wait_for_pidfile(&pidfile).await;
        assert_process_exited(descendant).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_host_returns_normal_output() {
        let dir = tempfile::tempdir().unwrap();
        let args = vec!["-c".to_string(), "cat".to_string()];
        let input = json!({"ok": true, "n": 42});
        let output = run_host("test host", "/bin/sh", &args, 5_000, dir.path(), &input)
            .await
            .expect("normal host should succeed");
        assert_eq!(output.code, Some(0));
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            input
        );
    }
}
