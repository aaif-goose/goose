//! Turns that finished downstream but never returned.
//!
//! Live failure (2026-10-16, parent `rtr-…-4b0fc8eb`): a router-owned wake
//! turn streamed its final answer at 16:34:07 and the adapter's last frame was
//! a cost-bearing `usage_update` stamped `_claude/origin: task-notification`
//! at 16:34:10. claude-agent-acp had folded a background task's notification
//! into the turn's last model cycle, so the cycle's `result` carried the
//! notification's (autonomous) origin. The adapter files autonomous results
//! away from the user turn and absorbs the trailing `idle` as that result's
//! debt, so the `session/prompt` it owed the router was never answered.
//! `session::send_primary_prompt` waited on it without bound, the wake task
//! never dropped its `PromptActivity`, and for three hours every wake was held
//! and every operator prompt queued behind it.
//!
//! Two defenses live here:
//!
//! 1. **Folded-result settle** (every primary turn): a turn whose adapter has
//!    sent an autonomous-origin result frame, and nothing after it for a short
//!    grace, is over. The router sends `session/cancel` (which settles the
//!    adapter's orphaned turn) and ends the turn with the output it streamed.
//! 2. **Stuck-turn watchdog** (every planner parent and child turn): a turn
//!    with no downstream progress — no session update, callback, tool call or
//!    LLM request/response — for `routers.planner.stuck_turn_secs` is
//!    cancelled; if it does not end within `stuck_turn_cancel_secs` it is
//!    released (the client's prompt answers `cancelled`, the `PromptActivity`
//!    drops) and its adapter process is restarted. Queued operator input then
//!    runs first and pending wakes after, through the ordinary wake loop. A
//!    tool call that keeps reporting is progress; one silent for the limit is
//!    not. A turn parked on its router-managed background terminals, or
//!    waiting on the operator, waits on someone else: that time is not
//!    silence, and the quiet window starts over when the wait ends (live
//!    2026-11-12: a turn parked 64 minutes was cancelled on the tick after its
//!    watcher exited, before the resumed adapter sent its first frame).
//!    An adapter that answers the stall cancel but keeps streaming runs a turn
//!    no client prompt can see; that counts as ignoring the cancel, and its
//!    adapter is restarted.
//!    An open foreground tool call whose command is still running is not
//!    silence either: adapters such as Antigravity stream nothing while a
//!    shell command runs (live 2026-12-11: a parent's 11-minute fold test was
//!    cancelled at 10 minutes and killed with its adapter). The running
//!    command is a live adapter descendant born during this turn; the
//!    adapter's own resident children (its CLI, MCP bridges) predate the turn
//!    and never count. Test duration is never a stall.
//! 3. **Adapter without its tools** (every planner parent turn): grok-1.0.70 can
//!    leave a session with an MCP catalog that stays empty for good (`search_tool`
//!    answers "still connecting" and `use_tool` answers "Tool not found", for an
//!    hour on 2026-11-04, on a process that had sat idle since its probe). A
//!    parent without the router's tools cannot admit or finish anything and
//!    waiting does not help, so the first such failure replaces the adapter.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_client_protocol::Error as AcpError;
use agent_client_protocol::schema::v1::{CancelNotification, PromptResponse, StopReason};
use serde_json::Value;

use crate::session::Shared;

#[derive(Debug, Clone)]
pub struct TurnProgress {
    pub at: Instant,
    /// Actual agent output or tool activity in this prompt, excluding adapter notices.
    pub agent_activity: bool,
    /// When the last such agent output or tool activity arrived.
    pub agent_at: Option<Instant>,
    /// When the adapter last reported a result frame attributed to an
    /// autonomous cycle, with nothing after it.
    pub autonomous_result_at: Option<Instant>,
    /// Foreground ACP tool calls that have not reported a terminal status.
    pub active_tools: BTreeSet<String>,
    /// The turn started at least one tool call.
    pub tools_seen: bool,
    /// A router tool the adapter says does not exist.
    pub missing_router_tool: Option<String>,
    /// The first adapter notice of this turn (an informational message, such
    /// as a hook warning), or a `HOOK_SOURCE_BROKEN` line wherever it appears.
    /// It names the cause when a child never starts its task.
    pub adapter_notice: Option<String>,
}

impl TurnProgress {
    fn new(at: Instant) -> Self {
        Self {
            at,
            agent_activity: false,
            agent_at: None,
            autonomous_result_at: None,
            active_tools: BTreeSet::new(),
            tools_seen: false,
            missing_router_tool: None,
            adapter_notice: None,
        }
    }

    fn note_adapter_notice(&mut self, params: &Value) {
        let Some(update) = params.get("update") else {
            return;
        };
        let text = match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("notice") if update["severity"] == "warning" => update["description"]
                .as_str()
                .filter(|description| !description.trim().is_empty())
                .or_else(|| update["title"].as_str()),
            Some("agent_message_chunk" | "agent_thought_chunk") => update
                .pointer("/content/text")
                .and_then(Value::as_str)
                .filter(|_| {
                    update
                        .pointer("/_meta/claudeCode/kind")
                        .and_then(Value::as_str)
                        == Some("informational")
                }),
            Some("tool_call_update" | "tool_call")
                if update.get("status").and_then(Value::as_str) == Some("failed") =>
            {
                update.pointer("/rawOutput/message").and_then(Value::as_str)
            }
            _ => None,
        };
        let Some(text) = text else {
            return;
        };
        let lines = || text.lines().map(str::trim).filter(|line| !line.is_empty());
        let bounded = |line: &str| line.chars().take(300).collect::<String>();
        if let Some(broken) = lines().find(|line| line.contains("HOOK_SOURCE_BROKEN")) {
            if !self
                .adapter_notice
                .as_deref()
                .is_some_and(|notice| notice.contains("HOOK_SOURCE_BROKEN"))
            {
                self.adapter_notice = Some(bounded(broken));
            }
        } else if self.adapter_notice.is_none() {
            self.adapter_notice = lines().next().map(bounded);
        }
    }

    fn note_tool(&mut self, params: &Value) {
        let Some(update) = params.get("update") else {
            return;
        };
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        if !matches!(kind, Some("tool_call" | "tool_call_update")) {
            return;
        }
        let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
            return;
        };
        self.tools_seen = true;
        if let Some(tool) = missing_router_tool(update) {
            self.missing_router_tool = Some(tool);
        }
        match update.get("status").and_then(Value::as_str) {
            Some("completed" | "failed" | "cancelled") => {
                self.active_tools.remove(id);
            }
            Some("pending" | "in_progress") => {
                self.active_tools.insert(id.into());
            }
            None if kind == Some("tool_call") => {
                self.active_tools.insert(id.into());
            }
            _ => {}
        }
    }
}

/// The router tool a failed tool call names as not found.
fn missing_router_tool(update: &Value) -> Option<String> {
    if update.get("status").and_then(Value::as_str) != Some("failed") {
        return None;
    }
    let message = update.pointer("/rawOutput/message")?.as_str()?;
    let tool = message.strip_prefix("Tool not found: ")?;
    tool.trim_start_matches("mcp__")
        .starts_with("router-")
        .then(|| tool.to_string())
}

fn take_missing_router_tool(shared: &Shared, sid: &str) -> Option<String> {
    shared
        .turn_progress
        .lock()
        .unwrap()
        .get_mut(sid)?
        .missing_router_tool
        .take()
}

/// Any downstream progress for `sid` (a router or delegate session id).
pub fn note_progress(shared: &Shared, sid: &str) {
    let now = Instant::now();
    let mut progress = shared.turn_progress.lock().unwrap();
    let current = progress
        .entry(sid.to_string())
        .or_insert_with(|| TurnProgress::new(now));
    current.at = now;
    current.autonomous_result_at = None;
}

/// A `session/update` from the downstream. A cost-bearing `usage_update`
/// is the adapter's result frame; its `_claude/origin` says whose cycle it
/// closed.
pub fn note_update(shared: &Shared, sid: &str, params: &Value) {
    let autonomous = is_autonomous_result(params);
    let now = Instant::now();
    let mut progress = shared.turn_progress.lock().unwrap();
    let current = progress
        .entry(sid.to_string())
        .or_insert_with(|| TurnProgress::new(now));
    current.at = now;
    if is_agent_activity(params) {
        current.agent_activity = true;
        current.agent_at = Some(now);
    }
    current.autonomous_result_at = autonomous.then_some(now);
    current.note_tool(params);
    current.note_adapter_notice(params);
}

/// The adapter notice recorded for the current (or just-ended) turn of `sid`.
pub fn adapter_notice(shared: &Shared, sid: &str) -> Option<String> {
    shared
        .turn_progress
        .lock()
        .unwrap()
        .get(sid)?
        .adapter_notice
        .clone()
}

/// Why a planner child failed the empty-turn fence. A child that never once
/// produced agent output or tool activity failed to start its task, which is
/// reported as `startup-no-task-activity` with the adapter's own notice, if
/// any, instead of a generic stall.
pub fn inactive_turns_reason(turns: u32, ever_active: bool, notice: Option<&str>) -> String {
    if ever_active {
        return format!(
            "worker hook returned {turns} consecutive turns without agent output or tool activity; reconcile the worker's runtime prerequisites before retrying"
        );
    }
    let notice = notice
        .map(|notice| format!(" adapter: {notice};"))
        .unwrap_or_default();
    format!(
        "startup-no-task-activity:{notice} no agent output or tool activity in any of {turns} turns; reconcile the worker's runtime prerequisites before retrying"
    )
}

/// The current (or just-ended) turn for `sid` started a tool call.
pub(crate) fn tools_seen(shared: &Shared, sid: &str) -> bool {
    shared
        .turn_progress
        .lock()
        .unwrap()
        .get(sid)
        .is_some_and(|p| p.tools_seen)
}

/// The adapter process behind one turn and the descendants it already had
/// when the turn began.
#[derive(Debug, Clone)]
pub(crate) struct CommandWatch {
    adapter: crate::transport::ProcessIdentity,
    before: BTreeSet<(i32, u64)>,
}

impl CommandWatch {
    /// Snapshot the adapter running `process_key`, or `None` when its
    /// identity or process table cannot be read.
    pub(crate) fn start(shared: &Shared, process_key: &str) -> Option<Self> {
        let adapter = *shared.process_identities.lock().unwrap().get(process_key)?;
        Self::with(adapter, crate::resource_guard::descendant_identities)
    }

    fn with(
        adapter: crate::transport::ProcessIdentity,
        read: impl Fn(u32) -> Option<BTreeSet<(i32, u64)>>,
    ) -> Option<Self> {
        let before = read(adapter.pid)?;
        (crate::resource_guard::process_birth(adapter.pid) == Some(adapter.birth))
            .then_some(Self { adapter, before })
    }

    /// The same adapter still runs a process it started after the snapshot.
    pub(crate) fn command_running(&self) -> bool {
        crate::resource_guard::process_birth(self.adapter.pid) == Some(self.adapter.birth)
            && self.running_in(crate::resource_guard::descendant_identities(
                self.adapter.pid,
            ))
    }

    fn running_in(&self, now: Option<BTreeSet<(i32, u64)>>) -> bool {
        now.is_some_and(|now| now.difference(&self.before).next().is_some())
    }
}

/// The parent session's adapter, snapshotted for this turn.
fn parent_command_watch(shared: &Shared, sid: &str) -> Option<CommandWatch> {
    let key = shared
        .with_session(sid, |s| s.pin.as_ref().map(|pin| pin.process_key.0.clone()))
        .flatten()?;
    CommandWatch::start(shared, &key)
}

/// A delegate sub-session's adapter, snapshotted for this turn.
pub(crate) fn delegate_command_watch(shared: &Shared, sub_sid: &str) -> Option<CommandWatch> {
    let key = shared
        .live_delegates
        .lock()
        .unwrap()
        .values()
        .find(|d| d.sub_sid == sub_sid)
        .map(|d| d.process_key.0.clone())?;
    CommandWatch::start(shared, &key)
}

/// A quiet turn still runs a foreground command: an open tool call backed by
/// a process its adapter started during this turn.
pub(crate) fn foreground_command_running(
    shared: &Shared,
    sid: &str,
    watch: Option<&CommandWatch>,
) -> bool {
    tools_in_flight(shared, sid) && watch.is_some_and(CommandWatch::command_running)
}

pub(crate) fn tools_in_flight(shared: &Shared, sid: &str) -> bool {
    shared
        .turn_progress
        .lock()
        .unwrap()
        .get(sid)
        .is_some_and(|p| !p.active_tools.is_empty())
}

fn is_agent_activity(params: &Value) -> bool {
    params.get("update").is_some_and(|update| {
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("tool_call" | "tool_call_update") => true,
            Some("agent_message_chunk" | "agent_thought_chunk") => {
                update
                    .pointer("/_meta/claudeCode/kind")
                    .and_then(Value::as_str)
                    != Some("informational")
            }
            _ => false,
        }
    })
}

pub fn had_agent_activity(shared: &Shared, sid: &str) -> bool {
    shared
        .turn_progress
        .lock()
        .unwrap()
        .get(sid)
        .is_some_and(|p| p.agent_activity)
}

fn is_autonomous_result(params: &Value) -> bool {
    params.get("update").is_some_and(|u| {
        u.get("sessionUpdate").and_then(Value::as_str) == Some("usage_update")
            && u.get("cost").is_some()
            && u.get("_meta")
                .and_then(|m| m.get("_claude/origin"))
                .and_then(|o| o.get("kind"))
                .and_then(Value::as_str)
                .is_some_and(|kind| kind != "human")
    })
}

/// The turn for `sid` starts now: earlier frames belong to earlier turns.
pub fn begin(shared: &Shared, sid: &str) {
    shared
        .turn_progress
        .lock()
        .unwrap()
        .insert(sid.to_string(), TurnProgress::new(Instant::now()));
}

pub fn last_progress(shared: &Shared, sid: &str) -> Option<Instant> {
    shared.turn_progress.lock().unwrap().get(sid).map(|p| p.at)
}

/// How long `sid` has made no downstream progress, counted from `started`
/// at the earliest.
pub fn quiet_for(shared: &Shared, sid: &str, started: Instant) -> Duration {
    last_progress(shared, sid)
        .map_or(started, |at| at.max(started))
        .elapsed()
}

/// The silence after an autonomous result frame that ends the turn. Short
/// enough to beat the stuck-turn watchdog, long enough for a real followup
/// cycle to start streaming.
pub fn folded_result_grace(shared: &Shared) -> Duration {
    let stuck = shared.cfg.routers.planner.stuck_turn_secs;
    let secs = if stuck == 0 {
        30
    } else {
        (stuck / 2).clamp(1, 30)
    };
    Duration::from_secs(secs)
}

/// Whether the adapter closed this turn's last cycle under an autonomous
/// origin (sent after `since`) and has been silent for the grace since.
pub fn folded_result(shared: &Shared, sid: &str, since: Instant) -> bool {
    let grace = folded_result_grace(shared);
    shared
        .turn_progress
        .lock()
        .unwrap()
        .get(sid)
        .and_then(|p| p.autonomous_result_at)
        .is_some_and(|at| at >= since && at.elapsed() >= grace)
}

pub fn stuck_limit(shared: &Shared) -> Option<Duration> {
    let secs = shared.cfg.routers.planner.stuck_turn_secs;
    (secs != 0).then(|| Duration::from_secs(secs))
}

pub fn cancel_grace(shared: &Shared) -> Duration {
    Duration::from_secs(shared.cfg.routers.planner.stuck_turn_cancel_secs)
}

/// A stalled watchdog fired on this parent's current turn. The wake loop
/// redelivers that turn's wakes immediately instead of backing off.
pub fn take_stalled(shared: &Shared, sid: &str) -> bool {
    crate::planner_guard::with_runtime(shared, sid, |rt| std::mem::take(&mut rt.stalled))
}

/// The operator is owed an answer to a permission request: the turn waits
/// on them, not on the adapter.
fn awaiting_operator(shared: &Shared, sid: &str) -> bool {
    crate::planner_workflow::load(shared, sid)
        .ok()
        .flatten()
        .is_some_and(|run| !run.approval_waits.is_empty())
}

/// A replacement that also lacks the tools is not fixed by another one.
const MAX_TOOL_REPLACEMENTS: u32 = 3;

/// Run one planner parent turn under the stuck-turn watchdog.
pub async fn guard_parent_turn<F>(
    shared: &Arc<Shared>,
    sid: &str,
    turn: F,
) -> Result<PromptResponse, AcpError>
where
    F: Future<Output = Result<PromptResponse, AcpError>>,
{
    let Some(limit) = stuck_limit(shared) else {
        return turn.await;
    };
    let mut started = Instant::now();
    begin(shared, sid);
    let mut commands = parent_command_watch(shared, sid);
    crate::planner_guard::with_runtime(shared, sid, |rt| rt.stalled = false);
    tokio::pin!(turn);
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    loop {
        let quiet = loop {
            tokio::select! {
                result = &mut turn => return result,
                _ = tick.tick() => {}
            }
            if let Some(tool) = take_missing_router_tool(shared, sid)
                && crate::planner_guard::with_runtime(shared, sid, |rt| {
                    rt.tool_replacements += 1;
                    rt.tool_replacements <= MAX_TOOL_REPLACEMENTS
                })
            {
                tracing::error!(
                    session = sid,
                    tool,
                    "adapter lost the router's tools; replacing it"
                );
                log_notice(
                    shared,
                    sid,
                    &format!("kory · the adapter has no {tool}: replacing it"),
                );
                with_runtime_stalled(shared, sid);
                cancel_downstream(shared, sid);
                let result = tokio::select! {
                    result = &mut turn => result,
                    _ = tokio::time::sleep(cancel_grace(shared)) => {
                        shared.with_session(sid, |s| s.cancelled = true);
                        shared.planner_deliveries.lock().unwrap().remove(sid);
                        shared.background_interrupts.lock().unwrap().remove(sid);
                        Ok(PromptResponse::new(StopReason::Cancelled))
                    }
                };
                restart_adapter(shared, sid).await;
                return result;
            }
            // A turn parked on its router-managed background terminals waits on
            // the router, not the adapter: that wait has its own completion.
            // An open question waits on the operator. Neither is silence, so
            // the quiet window starts over when the wait ends.
            let parked = shared
                .background_interrupts
                .lock()
                .unwrap()
                .contains_key(sid);
            if parked || awaiting_operator(shared, sid) {
                started = Instant::now();
                continue;
            }
            let quiet = quiet_for(shared, sid, started);
            if quiet >= limit {
                if foreground_command_running(shared, sid, commands.as_ref()) {
                    tracing::info!(
                        session = sid,
                        quiet_secs = quiet.as_secs(),
                        "planner parent turn quiet while its foreground command runs; not a stall"
                    );
                    started = Instant::now();
                    continue;
                }
                break quiet;
            }
        };
        let minutes = quiet.as_secs() / 60;
        let span = if minutes > 0 {
            format!("{minutes} min")
        } else {
            format!("{} s", quiet.as_secs())
        };
        tracing::error!(
            session = sid,
            quiet_secs = quiet.as_secs(),
            "planner parent turn stalled: no downstream progress; cancelling it"
        );
        log_notice(
            shared,
            sid,
            &format!("kory · parent turn stalled {span}: cancelling"),
        );
        with_runtime_stalled(shared, sid);
        let cancelled_at = Instant::now();
        let cancelled_pin = current_pin(shared, sid);
        cancel_downstream(shared, sid);
        let deadline = tokio::time::Instant::now() + cancel_grace(shared);
        let revived = loop {
            tokio::select! {
                result = &mut turn => {
                    if detached_after_cancel(shared, sid).await {
                        tracing::error!(
                            session = sid,
                            "stalled planner parent turn answered its cancel but kept running: restarting its adapter"
                        );
                        log_notice(
                            shared,
                            sid,
                            "kory · stalled parent turn kept running after its cancel: restarting its adapter",
                        );
                        restart_adapter(shared, sid).await;
                    }
                    return result;
                }
                _ = tokio::time::sleep_until(deadline) => break false,
                _ = tick.tick() => {}
            }
            if turn_revived(shared, sid, cancelled_at, cancelled_pin.as_deref()) {
                break true;
            }
        };
        if revived {
            // A failover reopened the turn on a new adapter, or the turn now
            // waits on the operator (an open question): it is live again, so
            // watch it afresh instead of restarting the adapter under it.
            tracing::warn!(
                session = sid,
                "stalled planner parent turn revived during its cancel grace"
            );
            log_notice(
                shared,
                sid,
                "kory · stalled parent turn came back: watching it again",
            );
            crate::planner_guard::with_runtime(shared, sid, |rt| rt.stalled = false);
            started = Instant::now();
            // A failover may have reopened the turn on another adapter.
            commands = parent_command_watch(shared, sid);
            continue;
        }
        tracing::error!(
            session = sid,
            "stalled planner parent turn ignored its cancel: releasing it and restarting its adapter"
        );
        log_notice(
            shared,
            sid,
            "kory · stalled parent turn ignored its cancel: released; restarting its adapter",
        );
        // The turn future is dropped on return; clear what it would have.
        shared.with_session(sid, |s| s.cancelled = true);
        shared.planner_deliveries.lock().unwrap().remove(sid);
        shared.background_interrupts.lock().unwrap().remove(sid);
        restart_adapter(shared, sid).await;
        return Ok(PromptResponse::new(StopReason::Cancelled));
    }
}

/// How long, after a stall-cancelled turn returns, its adapter is watched
/// for output that no client prompt would carry.
const DETACH_SETTLE: Duration = Duration::from_secs(5);

/// The stall-cancelled turn just returned. `true` when its adapter keeps
/// producing agent output anyway: claude-agent-acp can answer the cancel and
/// still run the cycle it had started (live 2026-11-12, a child that worked
/// for hours with no open client prompt while every later prompt queued).
async fn detached_after_cancel(shared: &Shared, sid: &str) -> bool {
    let returned = Instant::now();
    let settle = DETACH_SETTLE.min(cancel_grace(shared));
    while returned.elapsed() < settle {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let detached = shared
            .turn_progress
            .lock()
            .unwrap()
            .get(sid)
            .and_then(|p| p.agent_at)
            .is_some_and(|at| at > returned);
        if detached {
            return true;
        }
    }
    false
}

fn current_pin(shared: &Shared, sid: &str) -> Option<String> {
    shared
        .with_session(sid, |s| s.pin.as_ref().map(|p| p.downstream_sid.clone()))
        .flatten()
}

/// After the stall cancel went out at `cancelled_at`, the turn came back to
/// life: it now waits on the operator, it moved to another adapter session,
/// or that adapter streamed fresh progress.
fn turn_revived(
    shared: &Shared,
    sid: &str,
    cancelled_at: Instant,
    cancelled_pin: Option<&str>,
) -> bool {
    awaiting_operator(shared, sid)
        || current_pin(shared, sid).as_deref() != cancelled_pin
        || last_progress(shared, sid).is_some_and(|at| at > cancelled_at)
}

fn with_runtime_stalled(shared: &Shared, sid: &str) {
    crate::planner_guard::with_runtime(shared, sid, |rt| rt.stalled = true);
}

fn log_notice(shared: &Arc<Shared>, sid: &str, text: &str) {
    shared.state.lock().unwrap().log(
        sid,
        &crate::state::LogEntry {
            kind: "router_notice".into(),
            role: "router".into(),
            summary: text.to_string(),
            ..Default::default()
        },
    );
    crate::session::notify_user(shared, sid, text);
    crate::session::flush_pending_disclosure(shared, sid);
}

/// `session/cancel` to the turn's adapter. The router's own turn keeps
/// waiting, so only a real answer from the adapter ends it within the grace.
fn cancel_downstream(shared: &Arc<Shared>, sid: &str) {
    let pin = shared.with_session(sid, |s| s.pin.clone()).flatten();
    if let Some(pin) = pin
        && let Some(conn) = shared.target_conn(&pin.process_key)
    {
        let _ = conn.send_notification(CancelNotification::new(pin.downstream_sid.clone()));
    }
}

/// Replace the adapter that holds the stalled turn, then reopen the session
/// on the same model at its next turn (a fresh downstream session with the
/// SQLite history lookup, the dead-downstream path).
async fn restart_adapter(shared: &Arc<Shared>, sid: &str) {
    let Some(pin) = shared.with_session(sid, |s| s.pin.clone()).flatten() else {
        return;
    };
    match crate::downstream::restart_stalled(shared, &pin.process_key).await {
        Ok(()) => {
            tracing::warn!(session = sid, target = %pin.process_key, "restarted the adapter of a stalled turn")
        }
        Err(error) => {
            tracing::error!(session = sid, target = %pin.process_key, %error, "could not restart the adapter of a stalled turn");
            // Still drop the stalled route: its session can never answer.
            shared.mark_target_dead(&pin.process_key, "stalled turn ignored its cancel");
        }
    }
    shared.with_session(sid, |s| {
        if s.pending_switch.is_none() {
            s.pending_switch = Some(crate::session::SwitchRequest {
                target: pin.candidate.clone(),
                reason: "stalled turn: adapter restarted".into(),
                handoff: crate::session::HandoffStyle::Full,
                user_pick: false,
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only a process started after the turn's snapshot is the running
    // command; resident children, exited commands and unreadable process
    // tables are not.
    #[test]
    fn running_command_is_a_descendant_born_after_the_snapshot() {
        let watch = CommandWatch {
            adapter: crate::transport::ProcessIdentity { pid: 1, birth: 1 },
            before: BTreeSet::from([(5, 50)]),
        };
        assert!(!watch.running_in(Some(BTreeSet::from([(5, 50)]))));
        assert!(!watch.running_in(Some(BTreeSet::new())));
        assert!(!watch.running_in(None));
        assert!(watch.running_in(Some(BTreeSet::from([(5, 50), (9, 90)]))));
        // A recycled PID with a new birth is a new process.
        assert!(watch.running_in(Some(BTreeSet::from([(5, 51)]))));
    }

    // Live 2026-12-11: an Antigravity parent's fold test streamed nothing for
    // 10 minutes and was cancelled with its adapter. A fake adapter with a
    // resident child (its MCP bridge) is not running a command until it
    // starts one, and is again not once that command and the adapter end.
    #[test]
    fn adapter_command_started_during_the_turn_is_detected() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut adapter = Command::new("/bin/sh")
            .args(["-c", "sleep 30 & read line; sleep 30; echo done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = adapter.id();
        let wait_until = |what: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !what() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            what()
        };
        assert!(wait_until(&|| {
            crate::resource_guard::descendant_identities(pid).is_some_and(|d| !d.is_empty())
        }));
        let identity = crate::transport::ProcessIdentity {
            pid,
            birth: crate::resource_guard::process_birth(pid).unwrap(),
        };
        let watch =
            CommandWatch::with(identity, crate::resource_guard::descendant_identities).unwrap();
        assert!(!watch.command_running(), "a resident child is no command");
        adapter.stdin.take().unwrap().write_all(b"go\n").unwrap();
        assert!(wait_until(&|| watch.command_running()));
        // A recycled adapter PID never vouches for the snapshot's adapter.
        let stale = CommandWatch {
            adapter: crate::transport::ProcessIdentity {
                pid,
                birth: identity.birth + 1,
            },
            before: watch.before.clone(),
        };
        assert!(!stale.command_running());
        for child in crate::resource_guard::descendant_identities(pid).unwrap() {
            unsafe { libc::kill(child.0, libc::SIGKILL) };
        }
        adapter.kill().unwrap();
        adapter.wait().unwrap();
        assert!(wait_until(&|| !watch.command_running()));
    }

    #[test]
    fn warning_with_blank_description_uses_its_title() {
        let mut progress = TurnProgress::new(Instant::now());
        progress.note_adapter_notice(&json_update(json!({
            "sessionUpdate": "notice",
            "severity": "warning",
            "title": "PreToolUse hook blocked the tool call",
            "description": " \n"
        })));
        assert_eq!(
            progress.adapter_notice.as_deref(),
            Some("PreToolUse hook blocked the tool call")
        );
    }

    // A child that never starts names its adapter's notice, and a broken hook
    // source wins over an earlier generic warning. A child that did work and
    // then stalled keeps the stall message: startup is not blamed for it.
    #[test]
    fn a_child_that_never_starts_reports_its_adapter_notice() {
        let notice = |text: &str| {
            json_update(json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text},
                "_meta": {"claudeCode": {"kind": "informational"}}
            }))
        };
        let mut progress = TurnProgress::new(Instant::now());
        progress.note_adapter_notice(&json_update(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "real model output"}
        })));
        assert_eq!(
            progress.adapter_notice, None,
            "model output is not a notice"
        );
        progress.note_adapter_notice(&notice("\n  MCP server datadog failed to start\nmore"));
        assert_eq!(
            progress.adapter_notice.as_deref(),
            Some("MCP server datadog failed to start")
        );
        progress.note_adapter_notice(&json_update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "t", "status": "failed",
            "rawOutput": {"message": "hook failed\nHOOK_SOURCE_BROKEN .agents/hooks/Guard.cs"}
        })));
        progress.note_adapter_notice(&notice("a later warning"));
        assert_eq!(
            progress.adapter_notice.as_deref(),
            Some("HOOK_SOURCE_BROKEN .agents/hooks/Guard.cs")
        );

        let startup = inactive_turns_reason(3, false, progress.adapter_notice.as_deref());
        assert!(
            startup.starts_with("startup-no-task-activity:"),
            "{startup}"
        );
        assert!(
            startup.contains("HOOK_SOURCE_BROKEN .agents/hooks/Guard.cs"),
            "{startup}"
        );
        assert!(inactive_turns_reason(3, false, None).starts_with("startup-no-task-activity:"));
        let stalled = inactive_turns_reason(3, true, Some("ignored"));
        assert!(!stalled.contains("startup-no-task-activity"), "{stalled}");
        assert!(stalled.contains("3 consecutive turns"), "{stalled}");
    }

    fn json_update(update: Value) -> Value {
        serde_json::json!({"sessionId": "s", "update": update})
    }
    use serde_json::json;

    #[test]
    fn only_a_failed_lookup_of_a_router_tool_means_the_adapter_lost_its_tools() {
        let failed = |message: &str| serde_json::json!({"status": "failed", "rawOutput": {"message": message}});
        assert_eq!(
            missing_router_tool(&failed("Tool not found: router-delegate__planner_workflow"))
                .as_deref(),
            Some("router-delegate__planner_workflow")
        );
        assert!(missing_router_tool(&failed("Tool not found: buildkite__list")).is_none());
        assert!(missing_router_tool(&failed("boom")).is_none());
        let running = serde_json::json!({"status": "in_progress",
            "rawOutput": {"message": "Tool not found: router-delegate__x"}});
        assert!(missing_router_tool(&running).is_none());
    }

    #[test]
    fn adapter_warnings_are_not_agent_work_but_tools_and_agent_chunks_are() {
        let warning = serde_json::json!({"update": {"sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "hook failed"},
            "_meta": {"claudeCode": {"kind": "informational", "level": "warning"}}}});
        assert!(!is_agent_activity(&warning));
        for kind in [
            "tool_call",
            "tool_call_update",
            "agent_message_chunk",
            "agent_thought_chunk",
        ] {
            assert!(is_agent_activity(
                &serde_json::json!({"update": {"sessionUpdate": kind}})
            ));
        }
        assert!(!is_agent_activity(
            &serde_json::json!({"update": {"sessionUpdate": "usage_update"}})
        ));
    }

    #[test]
    fn all_parallel_tools_must_finish_before_automatic_steering() {
        let mut progress = TurnProgress::new(Instant::now());
        let update = |id: &str, status: &str| {
            serde_json::json!({"update": {
            "sessionUpdate":"tool_call_update", "toolCallId":id, "status":status }})
        };
        progress.note_tool(&update("edit", "pending"));
        progress.note_tool(&update("git", "in_progress"));
        progress.note_tool(&serde_json::json!({"update": {
            "sessionUpdate":"tool_call_update", "toolCallId":"edit", "content":[] }}));
        progress.note_tool(&update("edit", "completed"));
        assert_eq!(progress.active_tools, BTreeSet::from(["git".to_string()]));
        progress.note_tool(&update("git", "failed"));
        progress.note_tool(&update("already-finished", "completed"));
        assert!(progress.active_tools.is_empty());
    }

    #[test]
    fn only_a_cost_bearing_autonomous_usage_update_is_a_folded_result() {
        let human = serde_json::json!({"update": {"sessionUpdate": "usage_update", "cost": {"amount": 1.0},
            "_meta": {"_claude/origin": {"kind": "human"}}}});
        let folded = serde_json::json!({"update": {"sessionUpdate": "usage_update", "cost": {"amount": 1.0},
            "_meta": {"_claude/origin": {"kind": "task-notification", "producer": "session-task"}}}});
        let midturn = serde_json::json!({"update": {"sessionUpdate": "usage_update", "used": 1,
            "_meta": {"_claude/origin": {"kind": "task-notification"}}}});
        // The frames as claude-agent-acp 0.86.0 sent them on the live parent.
        assert!(!is_autonomous_result(&human));
        assert!(is_autonomous_result(&folded));
        assert!(!is_autonomous_result(&midturn));
        let chunk = serde_json::json!({"update": {"sessionUpdate": "agent_message_chunk"}});
        assert!(!is_autonomous_result(&chunk));
    }
}
