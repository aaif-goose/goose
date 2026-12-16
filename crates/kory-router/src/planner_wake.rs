//! One router-owned idle-parent wake loop. Pending wakes survive process exit,
//! but execution requires a running router and an explicitly loaded session.

use std::sync::Arc;

use agent_client_protocol::schema::v1::{ContentBlock, PromptRequest};
use serde_json::{Value, json};

use crate::planner_guard::{ACTIONABLE_GATE, AuditSnapshot};
use crate::planner_skills::PlannerRole;
use crate::planner_workflow::{self, RunStatus, WorkerIdentity};
use crate::session::Shared;

/// Evidence of the wake loop's actual decision, not a reconstruction from
/// delivery counters. A pending wake may legitimately wait for a tool or turn.
#[derive(Clone, serde::Serialize)]
pub struct DeliveryObservation {
    owner_pid: u32,
    owner_started_at_ms: u64,
    at: i64,
    eligible_since: Option<i64>,
    reason: String,
    wake: Option<String>,
}

impl DeliveryObservation {
    fn next(previous: Option<&Self>, reason: &str, eligible: Option<&str>, now: i64) -> Self {
        let (owner_pid, owner_started_at_ms) = planner_workflow::process_identity();
        Self {
            owner_pid,
            owner_started_at_ms,
            at: now,
            eligible_since: eligible
                .filter(|_| reason != "active-turn-boundary")
                .map(|key| {
                    previous
                        .filter(|old| old.wake.as_deref() == Some(key))
                        .and_then(|old| old.eligible_since)
                        .unwrap_or(now)
                }),
            reason: reason.into(),
            wake: eligible.map(str::to_string),
        }
    }
}

fn observe_delivery(shared: &Shared, sid: &str, reason: &str, eligible: Option<&str>) {
    let now = chrono::Utc::now().timestamp();
    let observation = crate::planner_guard::with_runtime(shared, sid, |rt| {
        let old = rt.wake_delivery_observation.as_ref();
        let next = DeliveryObservation::next(old, reason, eligible, now);
        if old.is_some_and(|old| {
            old.reason == next.reason && old.wake == next.wake && now - old.at < 30
        }) {
            return None;
        }
        rt.wake_delivery_observation = Some(next.clone());
        Some(next)
    });
    if let Some(observation) = observation {
        shared.state.lock().unwrap().log(
            sid,
            &crate::state::LogEntry {
                kind: "planner_wake_observation".into(),
                role: "router".into(),
                summary: reason.into(),
                detail: Some(serde_json::to_value(observation).expect("scalar wake observation")),
                ..Default::default()
            },
        );
    }
}

pub(crate) struct PromptActivity {
    shared: Arc<Shared>,
    sid: String,
    wake: bool,
}

impl PromptActivity {
    pub(crate) fn client(shared: &Arc<Shared>, sid: &str) -> Self {
        shared.with_session(sid, |s| {
            s.prompt_activity += 1;
        });
        Self {
            shared: shared.clone(),
            sid: sid.into(),
            wake: false,
        }
    }

    pub(crate) fn idle(shared: &Arc<Shared>, sid: &str) -> Option<Self> {
        Self::try_idle(shared, sid).ok()
    }

    pub(crate) fn try_idle(shared: &Arc<Shared>, sid: &str) -> Result<Self, &'static str> {
        shared
            .with_session(sid, |s| {
                if s.parent_handoff.cutting_over {
                    return Err("context-handoff");
                }
                if s.pinning {
                    return Err("pinning");
                }
                if s.pin.is_none() {
                    return Err("missing-pin");
                }
                if s.capturing_summary.is_some() {
                    return Err("summary-capture");
                }
                if s.prompt_activity != 0 {
                    return Err(if s.activity_busy {
                        "protected-turn"
                    } else {
                        "prompt-activity"
                    });
                }
                // A cancel ends the interrupted turn, not the run.
                s.prompt_activity += 1;
                s.planner_wake_active = true;
                s.cancelled = false;
                Ok(())
            })
            .ok_or("missing-session")??;
        Ok(Self {
            shared: shared.clone(),
            sid: sid.into(),
            wake: true,
        })
    }
}

impl Drop for PromptActivity {
    fn drop(&mut self) {
        let ended = self.shared.with_session(&self.sid, |s| {
            s.prompt_activity = s.prompt_activity.saturating_sub(1);
            if self.wake {
                s.planner_wake_active = false;
            }
            s.prompt_activity == 0
        });
        // The parent's turn is over: the turn-end gate judges it.
        if ended == Some(true) {
            crate::planner_guard::parent_turn_ended(
                &self.shared,
                &self.sid,
                chrono::Utc::now().timestamp(),
            );
        }
    }
}

/// Persist unanswered permission/question callbacks. A disconnect is not an
/// answer, so recovery cannot silently treat the approval as granted.
pub(crate) fn approval_started(shared: &Arc<Shared>, sid: &str, id: &str) -> Result<(), String> {
    if planner_workflow::load(shared, sid)?.is_none() {
        return Ok(());
    }
    planner_workflow::mutate(shared, sid, |run| {
        run.approval_waits.insert(id.into());
        Ok(())
    })
    .map(|_| ())
}

pub(crate) fn approval_answered(shared: &Arc<Shared>, sid: &str, id: &str) -> Result<(), String> {
    if planner_workflow::load(shared, sid)?.is_none() {
        return Ok(());
    }
    planner_workflow::mutate(shared, sid, |run| {
        run.approval_waits.remove(id);
        Ok(())
    })
    .map(|_| ())
}

pub(crate) fn spawn(shared: &Arc<Shared>) -> tokio::task::JoinHandle<()> {
    let shared = shared.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        loop {
            tick.tick().await;
            let ids = shared
                .sessions
                .lock()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>();
            for sid in ids {
                // `send-input` to this session's delegates (planner workers
                // included): they are not router sessions, so the router
                // that has their parent loaded delivers to them.
                crate::session_input::tick_delegates(&shared, &sid);
                let Some(run) = planner_workflow::load(&shared, &sid).ok().flatten() else {
                    // No planner run: the only router-owned delivery this
                    // session takes is `send-input` (`crate::session_input`).
                    crate::session_input::tick(&shared, &sid);
                    continue;
                };
                // This router has the parent loaded: it owns the run and
                // confirms so on a heartbeat. A run whose owner died, or whose
                // owner stopped confirming it, is what a new `/implement`
                // resumes (`crate::planner_adopt`).
                if run.status == RunStatus::Superseded {
                    superseded_notice(&shared, &sid, &run);
                    continue;
                }
                if let Err(error) = crate::planner_adopt::heartbeat(
                    shared.as_ref(),
                    &sid,
                    &run,
                    chrono::Utc::now().timestamp(),
                ) {
                    tracing::warn!(session = sid, %error, "planner ownership heartbeat not saved");
                }
                finish_deferred_custody(&shared, &sid, &run);
                restart_toolless_workers(&shared, &sid);
                // A missed stop caused by router death is reconciled before
                // parent work resumes. Never infer that the child survived.
                for (id, work) in &run.works {
                    if let Some(attempt) = &work.attempt
                        && !attempt.ended
                        && !planner_workflow::owner_alive(attempt)
                    {
                        let actor = WorkerIdentity {
                            work_id: id.clone(),
                            attempt_id: attempt.id.clone(),
                        };
                        let _ = planner_workflow::attempt_ended(&shared, &sid, &actor, None,
                                "Owning router exited. Reconcile preserved workspace/evidence before replacement.".into(), true);
                    }
                }
                close_stale_delegates(&shared, &sid, &run);
                let now = chrono::Utc::now().timestamp();
                heartbeat(&shared, &sid, &run, now);
                crate::planner_capacity::spawn_tick(&shared, &sid, now);
                parked_notice(&shared, &sid, &run, now);
                if crate::planner_handoff::tick(&shared, &sid, &run) {
                    observe_delivery(&shared, &sid, "context-handoff", None);
                    continue;
                }
                // Neither a new turn nor a steer: the human stopped this coordinator.
                if run.stopped_by_client() {
                    observe_delivery(&shared, &sid, "client-stop-hold", None);
                    continue;
                }
                let queued_input = run.parent_queue.first().is_some_and(|input| {
                    run.wakes
                        .get(&format!("input:{}", input.input_id))
                        .is_some_and(|wake| wake.retry_after <= chrono::Utc::now().timestamp())
                });
                if !run.parent_queue.is_empty() && !queued_input {
                    observe_delivery(&shared, &sid, "input-backoff", None);
                    continue;
                }
                // Planner wakes never give up: an undelivered or unanswered
                // wake is retried on a capped backoff, not dropped.
                if run.status != RunStatus::Running
                    || !run.approval_waits.is_empty()
                    || (!queued_input && run.pending_wakes().next().is_none())
                {
                    observe_delivery(&shared, &sid, "run-or-approval-gate", None);
                    continue;
                }
                // Dropping an idle claim records a turn end. A retry timer
                // alone must not keep moving the gate's post-turn audit fence.
                if !queued_input
                    && shared.with_session(&sid, |s| s.prompt_activity == 0) == Some(true)
                    && !run.pending_wakes().any(|(id, wake)| due(wake, id, now))
                {
                    observe_delivery(&shared, &sid, "run-or-approval-gate", None);
                    continue;
                }
                let activity = match PromptActivity::try_idle(&shared, &sid) {
                    Ok(activity) => activity,
                    Err(reason @ ("protected-turn" | "prompt-activity")) => {
                        steer_pending(&shared, &sid, &run, reason);
                        continue;
                    }
                    Err(reason) => {
                        observe_delivery(&shared, &sid, reason, None);
                        continue;
                    }
                };
                observe_delivery(&shared, &sid, "idle-dispatch-started", None);
                // Agent corrections, like wakes, must yield to live operator
                // input. Only an actual operator request owns a protected turn.
                let router_owned = run
                    .parent_queue
                    .first()
                    .is_none_or(|input| !planner_workflow::human_prompt(&input.request));
                if router_owned {
                    crate::planner_preempt::begin_router_turn(&shared, &sid);
                }
                let shared = shared.clone();
                tokio::spawn(async move {
                    let _activity = activity;
                    match deliver(&shared, &sid).await {
                        Ok(()) => crate::session::clear_delivery_failure(&shared, &sid),
                        Err(error) => {
                            crate::session::record_delivery_failure(&shared, &sid, &error);
                            tracing::warn!(session = sid, %error, "planner wake remains pending for bounded retry or explicit resume");
                        }
                    }
                    if router_owned {
                        crate::planner_preempt::end_router_turn(&shared, &sid);
                    }
                });
            }
        }
    })
}

/// A loaded parent whose run another session adopted: say so once. The run
/// takes no further mutations here (`planner_workflow::operate`), so the
/// coordinator must continue in the adopting session.
fn superseded_notice(shared: &Arc<Shared>, sid: &str, run: &planner_workflow::PlannerRun) {
    let notice = format!(
        "kory · this planner run was resumed by session {}; it is coordinated there now",
        run.superseded_by.as_deref().unwrap_or("(unknown)")
    );
    let fresh = crate::planner_guard::with_runtime(shared, sid, |rt| {
        if rt.adoption_notice.as_deref() == Some(&notice) {
            return false;
        }
        rt.adoption_notice = Some(notice.clone());
        true
    });
    if fresh {
        crate::session::notify_user(shared, sid, notice);
    }
}

/// End the attempt of each worker whose `router-worker` helper never connected, so the
/// work is resumed with a fresh connection instead of running toolless (it cannot call
/// `worker_handoff`). Durable work and its tree are kept; only the process stops.
fn restart_toolless_workers(shared: &Arc<Shared>, sid: &str) {
    for (router_sid, child, identity) in crate::delegate_mcp::toolless_workers(shared) {
        if router_sid != sid {
            continue;
        }
        tracing::warn!(
            session = sid,
            child,
            work = identity.work_id,
            "router-worker never connected; restarting the worker"
        );
        crate::planner_client::stop_child(shared, sid, &child);
        let _ = planner_workflow::attempt_ended(
            shared,
            sid,
            &identity,
            None,
            "Router: this worker's router-worker tools never connected, so it could not hand off. Resume it; the new attempt gets a fresh connection.".into(),
            true,
        );
    }
    let live: std::collections::HashSet<String> = shared
        .delegate_tokens
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    shared
        .worker_token_minted
        .lock()
        .unwrap()
        .retain(|token, _| live.contains(token));
}

/// One batch of deferred custody checks at a time, process-wide.
static DEFERRED_CUSTODY_RUNNING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
const DEFERRED_CUSTODY_BATCH: usize = 50;

/// Finish the custody checks adoption's 30 s budget cut off, off the critical path.
/// Chordzy 2026-11-19: after each Kory restart about 100 of 830 adopted works stayed
/// `reconcile-required` only because the budget ran out, and the parent reconciled
/// them by hand for over an hour while 3 to 19 of 50 workers ran. A clean, unchanged
/// workspace is cleared exactly as adoption would have; anything else stays owed.
fn finish_deferred_custody(shared: &Arc<Shared>, sid: &str, run: &planner_workflow::PlannerRun) {
    use std::sync::atomic::Ordering;
    let batch = planner_workflow::deferred_custody(&run.works, DEFERRED_CUSTODY_BATCH);
    if batch.is_empty() || DEFERRED_CUSTODY_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let shared = shared.clone();
    let sid = sid.to_string();
    tokio::spawn(async move {
        let checked = tokio::task::spawn_blocking(move || {
            batch
                .into_iter()
                .map(|(id, work)| (id, planner_workflow::adopted_custody_head(&work)))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let cleared = checked.iter().filter(|(_, head)| head.is_some()).count();
        let saved = planner_workflow::mutate(&shared, &sid, |run| {
            for (id, head) in &checked {
                if let Some(work) = run.works.get_mut(id) {
                    planner_workflow::settle_deferred_custody(work, head.clone());
                }
            }
            Ok(())
        });
        if let Err(error) = saved {
            tracing::warn!(session = sid, %error, "deferred custody results not saved");
        } else {
            tracing::info!(
                session = sid,
                checked = checked.len(),
                cleared,
                "deferred adoption custody checked"
            );
        }
        DEFERRED_CUSTODY_RUNNING.store(false, Ordering::SeqCst);
    });
}

/// A router-owned turn is in flight and something actionable is pending. A
/// parent that spends half an hour on receipts otherwise learns of a failed CI
/// job, a release transition or a monitor correction only at its next turn
/// boundary (2026-10-18: three staging smoke jobs failed and two corrections
/// queued while the parent rewrote CONTINUE; nothing reached it for 25 minutes).
/// Deliver automatic items only at a router-owned parked boundary, once per
/// item per turn. Active adapter turns retain their items for normal delivery;
/// `_session/steering` is reserved for explicitly interrupting input. An operator turn
/// is never steered into (`router_turn_in_flight` is false for it), and an item
/// a delivery already claims is left to that delivery.
/// At most one steer per session per `STEER_INTERVAL_SECS`, and only the urgent
/// items: on 2026-10-18 the first version steered 47 routine `observation:ci:<work>`
/// wakes into one parent turn in 47 seconds, one per tick, and the parent read
/// the flood as operator speech.
const STEER_INTERVAL_SECS: u64 = 60;

fn claim_steer(rt: &mut crate::planner_guard::SessionRuntime, now: std::time::Instant) -> bool {
    if rt.steering
        || rt
            .last_steer
            .is_some_and(|last| now.saturating_duration_since(last).as_secs() < STEER_INTERVAL_SECS)
    {
        return false;
    }
    rt.steering = true;
    rt.last_steer = Some(now);
    true
}

fn steer_pending(
    shared: &Arc<Shared>,
    sid: &str,
    run: &planner_workflow::PlannerRun,
    refusal: &str,
) {
    let command_turn = !crate::planner_preempt::router_turn_in_flight(shared, sid)
        && crate::planner_guard::with_runtime(shared, sid, |rt| rt.command_turn);
    if !(crate::planner_preempt::router_turn_in_flight(shared, sid) || command_turn) {
        observe_delivery(shared, sid, refusal, None);
        return;
    }
    let steered = crate::planner_guard::with_runtime(shared, sid, |rt| rt.steered.clone());
    let parked = shared
        .background_interrupts
        .lock()
        .unwrap()
        .contains_key(sid);
    // The model has ended its turn while the client still owns a terminal.
    // Ordinary results can reach that boundary without interrupting work.
    // Use the run's normal pending filter, including dormant custody exclusions.
    let pending = parked.then(|| {
        run.pending_wakes()
            .map(|(id, wake)| (id.clone(), wake.clone()))
            .collect()
    });
    let Some((key, text)) = pending_steer_at_boundary(
        &run.parent_queue,
        pending.as_ref().unwrap_or(&run.wakes),
        &steered,
        &run.works,
        parked.then(|| chrono::Utc::now().timestamp()),
    ) else {
        observe_delivery(shared, sid, "no-pending-steer", None);
        return;
    };
    let queued = key
        .strip_prefix("input:")
        .and_then(|id| run.parent_queue.iter().find(|input| input.input_id == id));
    // `send-input --interrupt`: the sender judged that the parent must read
    // this now. It skips the wait for in-flight tool calls (a native steer may
    // then abort an edit, which the sender accepted), the steering interval
    // and the `/implement`-turn restriction. Everything else waits for tools.
    let interrupt =
        queued.is_some_and(|input| crate::external_message::interrupt_of(&input.request));
    // `[router: switch=…]` takes effect only when a prompt starts a turn. Never
    // steer it into the running one (it reached the current model as text and the
    // parent stayed put, 2026-12-10); `--interrupt` ends that turn instead.
    let switches = queued.is_some_and(|input| {
        crate::session::requests_model_switch(&crate::external_message::message_of(&input.request))
    });
    if !interrupt && crate::planner_watchdog::tools_in_flight(shared, sid) {
        observe_delivery(shared, sid, "tools-in-flight", None);
        return;
    }
    // Adapter steering can cancel a tool that starts after our last update.
    // Only a router-owned parked boundary is atomic with automatic delivery.
    // Active turns retain the durable item for their normal next delivery.
    if !interrupt && !parked {
        observe_delivery(shared, sid, "active-turn-boundary", Some(&key));
        return;
    }
    let release_audit = key.starts_with("audit:release:");
    let ownership = run
        .wakes
        .get(&key)
        .is_some_and(|wake| ownership_handoff(&key, wake, &run.works));
    let ordinary = !key.starts_with("input:")
        && !ownership
        && !release_audit
        && !key.starts_with("release:")
        && !key.starts_with("capacity:")
        && !key.starts_with("observation:ci-job-failures");
    let claimed = crate::planner_guard::with_runtime(shared, sid, |rt| {
        if interrupt && !rt.steering {
            rt.steering = true;
            rt.last_steer = Some(std::time::Instant::now());
            return true;
        }
        claim_steer(rt, std::time::Instant::now())
    });
    if !claimed {
        observe_delivery(shared, sid, "steer-in-flight-or-backoff", Some(&key));
        return;
    }
    observe_delivery(shared, sid, "steer-attempt", Some(&key));
    let deliveries = run.wakes.get(&key).map_or(0, |w| w.deliveries);
    // Inputs are steered once by id; a wake is recorded with its content (`steer_mark`).
    let mark = match run.wakes.get(&key) {
        Some(wake) if !key.starts_with("input:") => steer_mark(&key, &wake.reason),
        _ => key.clone(),
    };
    let announced = queued.map(|input| {
        (
            input.input_id.clone(),
            crate::external_message::sender_of(&input.request),
            crate::external_message::message_of(&input.request),
            run.wakes.get(&key).map_or(0, |w| w.deliveries),
        )
    });
    let shared = shared.clone();
    let sid = sid.to_string();
    tokio::spawn(async move {
        // Recheck foreground work before waking a parked model; the atomic
        // parked channel below also protects a turn that resumes after this check.
        if !interrupt && crate::planner_watchdog::tools_in_flight(&shared, &sid) {
            crate::planner_guard::with_runtime(&shared, &sid, |rt| {
                rt.steering = false;
                rt.last_steer = None;
            });
            return;
        }
        let blocks = vec![ContentBlock::from(text.clone())];
        // Agent-origin corrections redirect the parent, not its already-owned
        // proof or install. A parked parent can read them immediately through
        // the same terminal-preserving boundary as an ordinary wake.
        let injected = if switches {
            false
        } else if crate::planner_preempt::wake_background(
            &shared,
            &sid,
            &blocks,
            Some((&key, ordinary)),
        ) {
            true
        } else if interrupt {
            crate::planner_preempt::steer_interrupting(&shared, &sid, &blocks).await
        } else {
            // If the parked wait settled after selection, do not fall through
            // to adapter steering or cancellation of the newly active turn.
            false
        };
        crate::planner_guard::with_runtime(&shared, &sid, |rt| {
            rt.steering = false;
            if injected && (rt.router_turn || rt.command_turn) {
                rt.steered.insert(mark.clone());
            }
        });
        if injected {
            shared.state.lock().unwrap().log(
                &sid,
                &crate::state::LogEntry {
                    kind: "planner_steer".into(),
                    role: "router".into(),
                    summary: format!("Steered pending {key} into the running parent turn"),
                    detail: Some(Value::from(text)),
                    ..Default::default()
                },
            );
            if let Some(id) = key.strip_prefix("input:") {
                let _ = planner_workflow::mutate(&shared, &sid, |run| {
                    planner_workflow::acknowledge_steered_input(run, id, &sid);
                    Ok(())
                });
            }
            if let Some((input_id, sender, message, deliveries)) = &announced {
                let mut first = false;
                let _ = planner_workflow::mutate(&shared, &sid, |run| {
                    if let Some(wake) = run.wakes.get_mut(&key) {
                        first = !wake.announced;
                        wake.announced = true;
                    }
                    Ok(())
                });
                let how = if interrupt { "interrupt" } else { "steered" };
                crate::external_message::announce(
                    &shared,
                    &sid,
                    input_id,
                    sender.as_deref(),
                    message,
                    how,
                    (*deliveries).max(1),
                    first,
                );
            }
        } else if interrupt
            && crate::planner_guard::with_runtime(&shared, &sid, |rt| {
                preempt_allowed(
                    &rt.turn_cancels,
                    &key,
                    deliveries,
                    interrupt,
                    std::time::Instant::now(),
                )
            })
            && crate::planner_guard::with_runtime(&shared, &sid, |rt| {
                crate::planner_preempt::interruptible_turn(rt.router_turn, rt.command_turn)
            })
            && planner_workflow::load(&shared, &sid)
                .ok()
                .flatten()
                .filter(|current| {
                    current.status == RunStatus::Running
                        && current.approval_waits.is_empty()
                        && current
                            .parent_queue
                            .first()
                            .is_none_or(|input| !planner_workflow::human_prompt(&input.request))
                })
                .and_then(|current| {
                    pending_steer(
                        &current.parent_queue,
                        &current.wakes,
                        &Default::default(),
                        &current.works,
                    )
                })
                .is_some_and(|(pending, _)| pending == key)
        {
            // Only explicitly interrupting input may use cancellation when
            // the adapter declines steering. Recheck
            // after the request: withdrawal, acknowledgment, a live delivery or
            // queued operator input may have superseded this correction.
            crate::planner_guard::with_runtime(&shared, &sid, |rt| {
                rt.turn_cancels
                    .insert(key.clone(), (std::time::Instant::now(), deliveries));
            });
            // The next turn delivers the queue head. Without this, cancelling for
            // this interrupt only redelivered the older correction the cancelled
            // turn was carrying, again and again (Chordzy 2026-12-10).
            let _ = planner_workflow::mutate(&shared, &sid, |run| {
                promote_interrupting_input(&mut run.parent_queue, &key);
                Ok(())
            });
            let ended = crate::planner_preempt::cancel_for_interrupt(&shared, &sid).await;
            shared.state.lock().unwrap().log(
                &sid,
                &crate::state::LogEntry {
                    kind: "planner_input_preempt".into(),
                    role: "router".into(),
                    summary: format!(
                        "Queued parent item {key}: steering declined; router turn ended={ended}"
                    ),
                    ..Default::default()
                },
            );
        }
    });
}

/// One explicitly interrupting input may cancel again only after this long.
const CANCEL_SAME_ITEM_SECS: u64 = 15 * 60;

/// Whether a queued item whose steering was declined may cancel the running
/// router-owned turn now. A cancel exists to get the item delivered at the next
/// boundary; cancelling for the same item again before that turn has had time
/// to act delivers nothing and stops the parent from ever acting. A run on
/// 2026-11-14 logged `planner_handoff_preempt` for one ended worker's ownership
/// handoff every minute for 40 minutes: each wake started a parent turn and the
/// still-pending handoff cancelled it, so no orchestration ran while production
/// was failed and its repair worker sat interrupted. Once the item has been
/// delivered after its cancel (`deliveries` grew), the cancel has done its job
/// and that item never cancels again: the same day a release audit that had
/// already been delivered cancelled the turn every two to three minutes, and
/// each cancel ended the repair worker the parent had just dispatched. An
/// `--interrupt` input keeps its authority to cancel once whatever else just
/// cancelled. Pure, for tests.
/// Move the interrupting input `key` (`input:<id>`) to the front of the parent
/// queue so the turn after its cancellation delivers it. Operator prompts are
/// never displaced. Pure, for tests.
pub(crate) fn promote_interrupting_input(
    queue: &mut Vec<planner_workflow::QueuedParentInput>,
    key: &str,
) -> bool {
    let Some(id) = key.strip_prefix("input:") else {
        return false;
    };
    let Some(index) = queue.iter().position(|input| input.input_id == id) else {
        return false;
    };
    if index == 0
        || queue[..index]
            .iter()
            .any(|input| planner_workflow::human_prompt(&input.request))
    {
        return false;
    }
    let input = queue.remove(index);
    queue.insert(0, input);
    true
}

pub(crate) fn preempt_allowed(
    cancels: &std::collections::HashMap<String, (std::time::Instant, u32)>,
    key: &str,
    deliveries: u32,
    interrupt: bool,
    now: std::time::Instant,
) -> bool {
    if !interrupt {
        return false;
    }
    let since = |at: &std::time::Instant| now.saturating_duration_since(*at).as_secs();
    if let Some((at, delivered_then)) = cancels.get(key)
        && (deliveries > *delivered_then || since(at) < CANCEL_SAME_ITEM_SECS)
    {
        return false;
    }
    true
}

fn ownership_handoff(
    id: &str,
    wake: &planner_workflow::Wake,
    works: &std::collections::BTreeMap<String, planner_workflow::Work>,
) -> bool {
    works.get(&wake.work_id).is_some_and(|work| {
        work.status == planner_workflow::WorkStatus::Interrupted
            && work.attempt.as_ref().is_some_and(|attempt| {
                attempt.ended && id == format!("{}:{}", wake.work_id, attempt.id)
            })
            && work.handoff.as_ref().is_some_and(|handoff| {
                matches!(
                    handoff.kind.as_str(),
                    "ownership_requested" | "reassignment_required"
                )
            })
    })
}

/// The one pending item to steer now: the queued agent correction first, then
/// an urgent release/failed-job/ownership wake, then capacity, skipping anything already
/// steered this turn or claimed by a live delivery. Pure, for tests.
pub(crate) fn pending_steer(
    queue: &[planner_workflow::QueuedParentInput],
    wakes: &std::collections::BTreeMap<String, planner_workflow::Wake>,
    steered: &std::collections::HashSet<String>,
    works: &std::collections::BTreeMap<String, planner_workflow::Work>,
) -> Option<(String, String)> {
    pending_steer_at_boundary(queue, wakes, steered, works, None)
}

pub(crate) fn claimed(wake: &planner_workflow::Wake, id: &str) -> bool {
    wake.claim_pid != 0
        && planner_workflow::owner_alive(&planner_workflow::Attempt {
            id: id.to_string(),
            router_pid: wake.claim_pid,
            router_started_at_ms: wake.claim_started_at_ms,
            delegate_id: None,
            ended: false,
        })
}

fn due(wake: &planner_workflow::Wake, id: &str, now: i64) -> bool {
    wake.retry_after <= now && !claimed(wake, id)
}

fn pending_steer_at_boundary(
    queue: &[planner_workflow::QueuedParentInput],
    wakes: &std::collections::BTreeMap<String, planner_workflow::Wake>,
    steered: &std::collections::HashSet<String>,
    works: &std::collections::BTreeMap<String, planner_workflow::Work>,
    parked_at: Option<i64>,
) -> Option<(String, String)> {
    let unacknowledged = |input: &&planner_workflow::QueuedParentInput| {
        !wakes
            .get(&format!("input:{}", input.input_id))
            .is_some_and(|w| w.acknowledged)
    };
    // An interrupting input (`send-input --interrupt`) is steered ahead of
    // older queued corrections; each still reaches its boundary in order.
    // Skip one a live delivery already claims: Chordzy 2026-11-19, an earlier
    // interrupt that had become the running turn's own prompt stayed claimed
    // until that 25-minute turn ended, and a later interrupt behind it was
    // never steered.
    let interrupting = queue.iter().filter(unacknowledged).find(|input| {
        let key = format!("input:{}", input.input_id);
        crate::external_message::interrupt_of(&input.request)
            && !steered.contains(&key)
            && !wakes.get(&key).is_some_and(|w| claimed(w, &key))
    });
    if let Some(input) = interrupting.or_else(|| queue.iter().find(unacknowledged)) {
        let key = format!("input:{}", input.input_id);
        let live_delivery = wakes.get(&key).is_some_and(|w| claimed(w, &key));
        if !steered.contains(&key)
            && !live_delivery
            && !planner_workflow::human_prompt(&input.request)
        {
            let body = input
                .request
                .prompt
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text(t) => Some(t.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let text = if crate::external_message::interrupt_of(&input.request) {
                format!(
                    "[Router steer — interrupt] This is router text, not operator input. Agent correction `{}` was sent as an \
                     interrupt: its sender judged it cannot wait for your current tool calls or this turn to end. Stop, read it \
                     now and act on it before continuing. It is redelivered for acknowledgment when this turn ends:\n{body}",
                    input.input_id
                )
            } else {
                format!(
                    "[Router steer] This is router text, not operator input. Agent correction `{}` is queued for this parent. It is redelivered for \
                     acknowledgment when this turn ends; read it now and act on it in this turn if it changes \
                     what you are doing:\n{body}",
                    input.input_id
                )
            };
            return Some((key, text));
        }
    }
    // Capacity starvation, release transitions and failed CI jobs can affect
    // coordination now. Routine branch observations still wait for the boundary.
    let (id, wake) = wakes
        .iter()
        .filter(|(id, w)| {
            !w.acknowledged
                // Input delivery has its own authority and deduplication above.
                // Never reinterpret a skipped input as an ordinary parked wake.
                && !id.starts_with("input:")
                && (parked_at.is_some_and(|now| w.retry_after <= now)
                    || id.starts_with("release:")
                    || id.starts_with("audit:release:")
                    || id.starts_with("observation:ci-job-failures")
                    || id.starts_with("capacity:")
                    || ownership_handoff(id, w, works))
                && !steered.contains(&steer_mark(id, &w.reason))
                && !claimed(w, id)
        })
        .min_by_key(|(id, wake)| {
            if parked_at.is_some() {
                delivery_priority(id, works.get(&wake.work_id).map(|work| work.status))
            } else if ownership_handoff(id, wake, works) {
                1
            } else {
                wake_priority(id)
            }
        })?;
    Some((
        id.clone(),
        format!(
            "[Router steer] This is router text, not operator input. Pending wake `{id}` (work {}): {}. It is redelivered when this turn ends; a failed \
             CI job, release transition, release audit, ownership handoff or unfilled capacity is actionable now, in this turn.",
            wake.work_id,
            crate::planner_guard::wake_preview(id, &wake.reason, 1)
        ),
    ))
}

/// The record of a steered wake: its id and the content it carried. A wake that
/// re-arms with new content (a failed-jobs observation naming new failures) is
/// steerable again in the same turn; an unchanged one is steered once. A
/// parent's router turn can last hours while its managed background watcher
/// parks, so an id-only record kept every later failure of the same build out
/// until the turn ended.
pub(crate) fn steer_mark(id: &str, reason: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    reason.hash(&mut hasher);
    format!("{id}#{:016x}", hasher.finish())
}

/// A planner worker's sub-session is kept open after its turn so the same
/// attempt can take a follow-up turn with its context. Each attempt runs in its
/// own agent process, so once the attempt can take no further turn (a newer
/// attempt replaced it, or its work is finished, integrated, blocked or
/// watching) the open session only holds memory: a long run left over a
/// hundred idle agent processes and their MCP servers behind. Close those.
pub fn close_stale_delegates(shared: &Arc<Shared>, sid: &str, run: &planner_workflow::PlannerRun) {
    use planner_workflow::WorkStatus;
    let stale = shared
        .live_delegates
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, d)| d.parent_sid == sid)
        .filter_map(|(id, d)| {
            let identity = d.planner.as_ref()?;
            let current = run.works.get(&identity.work_id).is_some_and(|w| {
                w.attempt.as_ref().is_some_and(|a| {
                    a.id == identity.attempt_id
                        && (!a.ended
                            || !matches!(
                                w.status,
                                WorkStatus::Finished
                                    | WorkStatus::Integrated
                                    | WorkStatus::Blocked
                                    | WorkStatus::Watching
                            ))
                })
            });
            (!current).then(|| id.clone())
        })
        .collect::<Vec<_>>();
    for delegate_id in stale {
        // A completing turn or an explicit close may get there first.
        let _ = crate::delegate_mcp::run_delegate_close(
            shared,
            sid,
            crate::delegate_mcp::DelegateCloseArgs { delegate_id },
        );
    }
}

/// A parent idle this long with a free worker slot gets a heartbeat wake, and
/// another every time it stays idle that long again. There is no backoff: a
/// run only ends when its work is done, and a parent that ended its turn on a
/// reason of its own is woken to act on it, not left to wait (a release once
/// sat overnight behind a "blocker" that was a defect in its own build).
const HEARTBEAT_SECS: i64 = 20 * 60;

pub fn live_workers(run: &planner_workflow::PlannerRun) -> usize {
    run.works
        .values()
        .filter(|w| w.attempt.as_ref().is_some_and(|a| !a.ended))
        .count()
}

/// The worker census every wake carries, so a parent below its limit sees the
/// free slots and the interrupted works waiting for a retry.
pub fn capacity_line(shared: &Arc<Shared>, run: &planner_workflow::PlannerRun) -> String {
    use crate::planner_guard::ObservationState;

    let cap = shared.delegate_limit();
    let live = live_workers(run);
    let now = chrono::Utc::now().timestamp();
    let mut waiting = Vec::new();
    let mut unknown = Vec::new();
    let mut interrupted = Vec::new();
    for (id, work) in &run.works {
        let state = crate::planner_capacity::fresh_build_state(run, work, now);
        if state == Some(ObservationState::Pending) {
            waiting.push(id.as_str());
        } else if work.status == planner_workflow::WorkStatus::Interrupted
            && !work.paused
            && run
                .capacity
                .resumes
                .get(id)
                .is_none_or(|r| r.suspended.is_none())
        {
            // Unavailable CI leaves automatic recovery on backoff. Asking the
            // parent to retry every waiter here would bypass that backoff.
            if state == Some(ObservationState::Unknown)
                && work.attempt.as_ref().is_some_and(|attempt| attempt.ended)
                && !work.reconciliation.required
            {
                unknown.push(id.as_str());
            } else {
                interrupted.push(id.as_str());
            }
        }
    }
    let mut line = format!(
        "[Capacity] {live} of {cap} worker slots in use, {} free.",
        cap.saturating_sub(live)
    );
    if !interrupted.is_empty() {
        line.push_str(&format!(
            " Interrupted, awaiting retry: {}.",
            interrupted.join(", ")
        ));
    }
    if !waiting.is_empty() {
        line.push_str(&format!(" Waiting for exact-head CI: {}. These owners handed back for fresh pending builds; do not retry unchanged waits merely to occupy worker slots. Resume on changed CI evidence or independent runnable scope.", waiting.join(", ")));
    }
    if !unknown.is_empty() {
        line.push_str(&format!(" Exact-head CI unknown: {}. Leave unchanged waits to automatic recovery with backoff. Recheck CI before manual retry.", unknown.join(", ")));
    }
    let recovery = run
        .capacity
        .resumes
        .iter()
        .filter(|(_, state)| state.suspended.is_some())
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    if !recovery.is_empty() {
        line.push_str(&format!(" Reconciliation required (automatic retries suspended): {}. Repair the prerequisite before an explicit retry; do not re-delegate an unchanged failure.", recovery.join(", ")));
    }
    let ready = run
        .works
        .values()
        .filter(|w| w.status == planner_workflow::WorkStatus::Finished)
        .count();
    let review = run
        .works
        .values()
        .filter(|w| w.status == planner_workflow::WorkStatus::ReviewPending)
        .count();
    line.push_str(&format!(" [Progress] {ready} work packets await integration; {review} await review. These are not completed plans. Prioritize actionable release gates and dispositions, while independent workers continue."));
    if let Some(at) = run
        .works
        .values()
        .filter(|work| work.status == planner_workflow::WorkStatus::Finished)
        .filter_map(|work| work.ready_at_ms)
        .min()
    {
        line.push_str(&format!(
            " Oldest measured ready packet: {}s.",
            (chrono::Utc::now().timestamp_millis() - at).max(0) / 1000
        ));
    }
    for (id, release) in run.releases.iter().filter(|(_, release)| release.active()) {
        line.push_str(&format!(" Release {id}: {:?}.", release.stage()));
    }
    if let Some(current) = run
        .capacity
        .audit
        .as_ref()
        .filter(|audit| audit.ok)
        .and_then(|audit| audit.completed_guides.as_ref())
        && let Some(initial) = &run.completed_guides_at_start
    {
        line.push_str(&format!(" Repository host confirms {} guides now in Completed on staging; {} new paths since this run's first audit.", current.len(), current.difference(initial).count()));
    }
    if live < cap
        && run.phase == crate::config::PlannerPhase::Implementation
        && crate::planner_capacity::human_hold(run).is_none()
    {
        line.push_str(
            " Re-read the plan source for work that became runnable since your last turn (a \
             changed roadmap, a cleared blocker, recovered host memory or disk), retry \
             works listed as awaiting retry, and fill the free slots; a reason recorded in an earlier turn \
             does not hold a slot without being re-checked now. Stopping is correct only when \
             all of the work is done; a claimed blocker is a defect to investigate.",
        );
    }
    line.push_str(&crate::planner_capacity::census(
        shared,
        run,
        chrono::Utc::now().timestamp_millis(),
    ));
    line.push_str(&crate::planner_guard::census(shared, run));
    line
}

/// A parent that ended its turn blocked on something outside the run (a
/// sign-in, host memory, a person, a roadmap that has since changed) may have
/// no child event coming that would wake it when that clears. While any
/// worker slot is free, wake it on a backed-off timer so it re-checks.
pub fn heartbeat(shared: &Arc<Shared>, sid: &str, run: &planner_workflow::PlannerRun, now: i64) {
    if run.status != RunStatus::Running
        // A planning parent has no authorized work to fill slots with: only
        // the human's accept moves it to implementation.
        || run.phase != crate::config::PlannerPhase::Implementation
        || crate::planner_capacity::human_hold(run).is_some()
        || !run.approval_waits.is_empty()
        || !run.parent_queue.is_empty()
        || run.pending_wakes().next().is_some()
        // Capacity wakes own an idle parent while the host lists unheld
        // candidates or cannot answer; the heartbeat stays for "no work".
        || crate::planner_capacity::supersedes_heartbeat(shared, run, now * 1000)
    {
        return;
    }
    let live = live_workers(run);
    let cap = shared.delegate_limit();
    // Full slots excuse the heartbeat only while the audit is clean.
    if live >= cap && !crate::planner_guard::audit_open(run) {
        if run.idle_heartbeats != 0 {
            let _ = planner_workflow::mutate(shared, sid, |run| {
                run.idle_heartbeats = 0;
                Ok(())
            });
        }
        return;
    }
    // An unloaded (unpinned) parent keeps the heartbeat pending until it is
    // loaded; delivery itself waits for that.
    if shared
        .with_session(sid, |s| s.prompt_activity != 0)
        .unwrap_or(true)
    {
        return;
    }
    let Some((last, _)) = shared.state.lock().unwrap().last_activity(sid) else {
        return;
    };
    let idle = now - last;
    if idle < HEARTBEAT_SECS {
        return;
    }
    let reason = format!(
        "heartbeat: {live} of {cap} worker slots are in use and the parent has been idle for {} \
         min. A run ends only when all of its work is done; any other reason to stop is a \
         hypothesis to disprove now, not a state to wait in. For each blocker your last turn \
         reported, prove where it is: reproduce it, check whether the previous build or path \
         worked, and probe the system yourself. Anything in our own code, build, config or \
         environment is a defect: admit a worker to fix it now. Even a proven human-only action \
         holds only its own item. Fill every free slot with other runnable work this turn.",
        idle / 60
    );
    let _ = planner_workflow::mutate(shared, sid, |run| {
        if run.pending_wakes().next().is_some() {
            return Ok(());
        }
        run.idle_heartbeats += 1;
        run.wakes.insert(
            format!("heartbeat:{}", uuid::Uuid::new_v4()),
            planner_workflow::Wake {
                reason: reason.clone(),
                ..Default::default()
            },
        );
        Ok(())
    });
}

/// Idle this long on a parked gate before the operator is told.
pub const PARKED_NOTICE_SECS: i64 = 10 * 60;
/// And again this often while it stays parked.
pub const PARKED_REPEAT_SECS: i64 = 30 * 60;

/// Why no wake, heartbeat, capacity wake or auto-admission reaches an idle
/// parent: each of these gates silences the loop by design, and each waits on
/// a person. None of them may stay invisible. LESSON (2026-10-27): an
/// `awaiting-human` hold that a steered "continue" never lifted parked a run
/// for ten hours with nothing in the log, the client or the status block
/// saying so.
pub fn parked_reason(run: &planner_workflow::PlannerRun) -> Option<String> {
    if run.status != RunStatus::Running || run.phase != crate::config::PlannerPhase::Implementation
    {
        return None;
    }
    if run.stopped_by_client() {
        return Some(
            "your Stop. Your next message resumes the parent; until then its wakes and queued \
             agent input wait, while admitted workers continue."
                .into(),
        );
    }
    if let Some(hold) = crate::planner_capacity::human_hold(run) {
        return Some(format!(
            "an awaiting-human hold on `{}` quoting {}. Your next message lifts it; until then \
             nothing new is admitted, while audits, in-flight wakes and other admitted work \
             continue.",
            hold.plan_id, hold.detail
        ));
    }
    if !run.approval_waits.is_empty() {
        let mut ids = run.approval_waits.iter().cloned().collect::<Vec<_>>();
        ids.truncate(3);
        return Some(format!(
            "{} unanswered permission or question request(s) ({}). The run continues once the \
             client answers them.",
            run.approval_waits.len(),
            ids.join(", ")
        ));
    }
    if let Some(input) = run.parent_queue.first() {
        return Some(format!(
            "queued operator input {} that has not been delivered yet.",
            input.input_id
        ));
    }
    None
}

/// Tell the operator, in the client and in the log, that their idle parent is
/// parked and why: once after `PARKED_NOTICE_SECS` of idleness, then every
/// `PARKED_REPEAT_SECS`, and again whenever the reason changes. The notice is
/// flushed at once because no turn is coming to carry it.
pub fn parked_notice(
    shared: &Arc<Shared>,
    sid: &str,
    run: &planner_workflow::PlannerRun,
    now: i64,
) {
    let Some(reason) = parked_reason(run) else {
        crate::planner_guard::with_runtime(shared, sid, |rt| rt.parked = None);
        return;
    };
    if shared
        .with_session(sid, |s| s.prompt_activity != 0 || s.pin.is_none())
        .unwrap_or(true)
    {
        return;
    }
    let Some((last, _)) = shared.state.lock().unwrap().last_activity(sid) else {
        return;
    };
    let parked = crate::planner_guard::with_runtime(shared, sid, |rt| match &mut rt.parked {
        Some(parked) if parked.reason == reason => {
            if now - parked.last_notice < PARKED_REPEAT_SECS {
                return None;
            }
            parked.last_notice = now;
            Some(parked.clone())
        }
        _ => {
            if now - last < PARKED_NOTICE_SECS {
                return None;
            }
            let parked = crate::planner_guard::Parked {
                reason: reason.clone(),
                since: last,
                last_notice: now,
            };
            rt.parked = Some(parked.clone());
            Some(parked)
        }
    });
    let Some(parked) = parked else {
        return;
    };
    let minutes = (now - parked.since) / 60;
    tracing::warn!(
        session = sid,
        parked_minutes = minutes,
        "planner parent parked, no wake can reach it: {reason}"
    );
    crate::session::notify_user(
        shared,
        sid,
        format!("kory · planner run parked for {minutes} min on {reason}"),
    );
    crate::session::flush_pending_disclosure(shared, sid);
}

fn environment_wake(id: &str) -> bool {
    matches!(
        id,
        "observation:ci:staging"
            | "observation:ci:production"
            | "observation:ci-job-failures:staging"
            | "observation:ci-job-failures:production"
            | "observation:smoke:staging"
            | "observation:smoke:production"
    )
}

fn integration_pending(
    observations: &std::collections::BTreeMap<String, crate::planner_guard::Observation>,
    mut work_states: impl Iterator<Item = planner_workflow::WorkStatus>,
    ids: &[String],
) -> bool {
    work_states.any(|state| state == planner_workflow::WorkStatus::Finished)
        || ids.iter().any(|id| environment_wake(id))
        || failed_environment(observations)
}

/// Live 2026-10-21: an interrupted tool batch returned the adapter's stock
/// "The user doesn't want to take this action right now. STOP…"; the parent
/// called itself paused by the operator and answered fifteen wakes with no
/// tool call while staging and production stayed failed, until the operator
/// wrote twice. From the second such turn every wake says what the router
/// knows: nothing in planner state stops this run.
const INERT_TURN_LIMIT: u32 = 2;

fn inert_line(
    inert: u32,
    observations: &std::collections::BTreeMap<String, crate::planner_guard::Observation>,
) -> String {
    if inert < INERT_TURN_LIMIT || !failed_environment(observations) {
        return String::new();
    }
    let failed = ["staging", "production"]
        .into_iter()
        .filter(|environment| {
            observations
                .get(&format!("ci:{environment}"))
                .is_some_and(|o| o.state == crate::planner_guard::ObservationState::Failed)
        })
        .collect::<Vec<_>>()
        .join(" and ");
    format!(
        "\n[Router check] This is router text, not operator input. Your last {inert} router-owned turns \
         ended without a single tool call while {failed} is failed. This running planner never pauses \
         solely because a tool was refused, cancelled or interrupted (including \"The user doesn't \
         want to take this action right now\"). A client cancellation ends that turn; it does not \
         shut down the planner run, its workers or subsequent wakes. Do not infer a global stop \
         instruction from a tool result. Honor actual operator instructions; answer operator questions \
         while continuing the authorized run. Take {failed}'s next repair or release action in this turn."
    )
}

pub(crate) fn failed_environment(
    observations: &std::collections::BTreeMap<String, crate::planner_guard::Observation>,
) -> bool {
    ["staging", "production"].into_iter().any(|environment| {
        observations
            .get(&format!("ci:{environment}"))
            .is_some_and(|observation| {
                observation.reference == environment
                    && observation.state == crate::planner_guard::ObservationState::Failed
            })
    })
}

fn wake_priority(id: &str) -> u8 {
    if id.starts_with("input:") {
        0
    } else if id.starts_with("release:") || id.starts_with("audit:release:") || environment_wake(id)
    {
        1
    } else if id.starts_with("observation:") {
        2
    } else if id.starts_with("recovery:") {
        3
    } else if id.starts_with("capacity:")
        || id.starts_with("inflight:")
        || id.starts_with("gate:")
        || id.starts_with("audit:")
    {
        5
    } else {
        4
    }
}

fn delivery_priority(id: &str, work_status: Option<planner_workflow::WorkStatus>) -> u8 {
    if id.starts_with(ACTIONABLE_GATE) {
        // After operator and release transitions, before routine branch results.
        return 3;
    }
    // Adoption can leave many recovery notices for already-qualified work.
    // Preserve those custody checks, but let stopped repairs and fresh artifacts
    // reach the bounded delivery batch before historical acknowledgments.
    if id.starts_with("recovery:")
        && matches!(
            work_status,
            Some(planner_workflow::WorkStatus::Accepted | planner_workflow::WorkStatus::Finished)
        )
    {
        9 // after ordinary review (8), before capacity/refill reminders (10)
    } else {
        wake_priority(id) * 2
    }
}

fn wake_role<'a>(
    phase: crate::config::PlannerPhase,
    explicit_command: bool,
    mut releases: impl Iterator<Item = &'a crate::planner_release::Release>,
    environment_changed: bool,
) -> PlannerRole {
    if phase == crate::config::PlannerPhase::Implementation
        && (environment_changed || releases.any(crate::planner_release::Release::active))
    {
        // Implementation commands resume the deployment obligation too. Choosing
        // SelectPlan unconditionally here or at command admission demotes an
        // adopted failed release to general refill for the entire first turn.
        PlannerRole::IntegratePlan
    } else if explicit_command {
        match phase {
            crate::config::PlannerPhase::Planning => PlannerRole::CreatePlan,
            crate::config::PlannerPhase::Implementation => PlannerRole::SelectPlan,
        }
    } else {
        PlannerRole::ReviewWork
    }
}

pub(crate) fn parent_role(
    run: &planner_workflow::PlannerRun,
    explicit_command: bool,
    ids: &[String],
) -> PlannerRole {
    wake_role(
        run.phase,
        explicit_command,
        run.releases.values(),
        integration_pending(
            &run.observations,
            run.works.values().map(|work| work.status),
            ids,
        ),
    )
}

fn finish_router_wake(
    id: &str,
    wake: &mut planner_workflow::Wake,
    audit: Option<&AuditSnapshot>,
    now: i64,
) {
    // Delivery has ended even when the duty remains actionable.
    wake.claim_pid = 0;
    wake.claim_started_at_ms = 0;
    if (id.starts_with(ACTIONABLE_GATE) || id.starts_with("audit:"))
        && audit.is_some_and(|a| !a.ok || a.actionable())
    {
        // The durable retry must survive an answer that dismissed the audit.
        // Do not let an unchanged actionable duty reach hourly child backoff.
        wake.retry_after = now + crate::planner_guard::wake_retry_secs(1);
    } else if crate::planner_capacity::ROUTER_WAKE_PREFIXES
        .iter()
        .any(|prefix| id.starts_with(prefix))
    {
        wake.acknowledged = true;
    }
}

/// A Stop can land after the idle loop's read; the claim re-checks it.
fn deliverable(run: &planner_workflow::PlannerRun) -> bool {
    run.status == RunStatus::Running && run.approval_waits.is_empty() && !run.stopped_by_client()
}

async fn deliver(shared: &Arc<Shared>, sid: &str) -> Result<(), String> {
    let run = planner_workflow::load(shared, sid)?.ok_or("planner state missing")?;
    if !deliverable(&run) {
        return Ok(());
    }
    if let Some(input) = run.parent_queue.first() {
        if planner_workflow::human_prompt(&input.request) {
            // Actual operator turns stay protected; monitor input does not.
            crate::planner_preempt::end_router_turn(shared, sid);
        }
        return deliver_queued_input(shared, sid, input.clone()).await;
    }
    let now = chrono::Utc::now().timestamp();
    let (pid, started) = planner_workflow::process_identity();
    let mut ids = Vec::new();
    let run = planner_workflow::mutate(shared, sid, |run| {
        ids.clear();
        if !deliverable(run) {
            return Ok(());
        }
        // Keep every durable wake, but actionable release/review transitions
        // lead repetitive capacity reminders. Operator input always wins.
        let mut ordered = run
            .pending_wakes()
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        ordered.sort_by_key(|id| {
            delivery_priority(
                id,
                run.works
                    .get(&run.wakes[id].work_id)
                    .map(|work| work.status),
            )
        });
        for id in ordered {
            let wake = run.wakes.get_mut(&id).expect("listed above");
            if !due(wake, &id, now) {
                continue;
            }
            wake.claim_pid = pid;
            wake.claim_started_at_ms = started;
            wake.deliveries += 1;
            wake.retry_after = now + crate::planner_guard::planner_wake_retry_secs(wake.deliveries);
            ids.push(id.clone());
            if ids.len() == 32 {
                break;
            }
        }
        Ok(())
    })?;
    if ids.is_empty() {
        return Ok(());
    }
    let wakes = ids.iter().map(|id| json!({"wake_id":id,"work_id":run.wakes[id].work_id,"reason":crate::planner_guard::wake_preview(id, &run.wakes[id].reason, ids.len())})).collect::<Vec<_>>();
    let input_ids = ids
        .iter()
        .filter_map(|id| id.strip_prefix("input:").map(str::to_string))
        .collect::<Vec<_>>();
    let role = parent_role(
        &run,
        input_ids.iter().any(|id| run.commands.contains(id)),
        &ids,
    );
    let task = if role == PlannerRole::IntegratePlan {
        "First advance the open release or reconcile its concrete repair/build prerequisite. Failed staging/production recovery takes priority over routine review and bulk refill; independent WIP workers continue. Then reconcile the supplied work identities as that prerequisite permits, acknowledging wakes only after their own reconciliation. Preserve human authorization and all release gates."
    } else {
        "Reconcile these exact work identities and their evidence. Acknowledge each wake through planner_workflow after reconciliation. Preserve human authorization. Continue independent authorized work, or report the concrete waiting reason."
    };
    let inert = crate::planner_guard::with_runtime(shared, sid, |rt| rt.inert_turns);
    let text = format!(
        "{}\n[Router-owned child wake]\n{}\n{}\n{task}{}",
        run.policy.instructions(role),
        serde_json::to_string(&wakes).map_err(|e| e.to_string())?,
        capacity_line(shared, &run),
        inert_line(inert, &run.observations)
    );
    let mut blocks = vec![ContentBlock::from(text)];
    blocks.extend(planner_workflow::parent_input_blocks(
        shared, sid, &input_ids,
    )?);
    planner_workflow::queue_delivery(shared, sid, sid, sid, input_ids);
    let prompt = PromptRequest::new(sid.to_string(), blocks).meta(
        serde_json::from_value::<agent_client_protocol::schema::v1::Meta>(
            json!({"router_acp":{"agent_origin":true,"origin":"planner-wake","planner_role":role}}),
        )
        .ok(),
    );
    shared.state.lock().unwrap().log(
        sid,
        &crate::state::LogEntry {
            kind: "planner_wake_delivery".into(),
            role: "router".into(),
            summary: "Resume exact idle parent for child reconciliation".into(),
            detail: Some(Value::from(wakes)),
            ..Default::default()
        },
    );
    let result =
        crate::session::run_primary_turn(shared.clone(), sid.to_string(), prompt, None).await;
    let acted = crate::planner_watchdog::tools_seen(shared, sid);
    // Cancelled for operator input, or by the stuck-turn watchdog: this turn
    // answered nothing, so its wakes stay pending and go again right after
    // the next turn (queued operator input first).
    let stalled = crate::planner_watchdog::take_stalled(shared, sid);
    let preempted = crate::planner_preempt::preempted(shared, sid) || stalled;
    if !preempted {
        let failed = planner_workflow::load(shared, sid)
            .ok()
            .flatten()
            .is_some_and(|current| failed_environment(&current.observations));
        crate::planner_guard::with_runtime(shared, sid, |rt| {
            rt.inert_turns = if !acted && failed {
                rt.inert_turns + 1
            } else {
                0
            };
        });
    }
    planner_workflow::mutate(shared, sid, |run| {
        for id in &ids {
            if let Some(wake) = run.wakes.get_mut(id)
                && wake.claim_pid == pid
                && wake.claim_started_at_ms == started
            {
                if preempted {
                    wake.claim_pid = 0;
                    wake.claim_started_at_ms = 0;
                    wake.retry_after = 0;
                    continue;
                }
                finish_router_wake(
                    id,
                    wake,
                    run.capacity.audit.as_ref(),
                    chrono::Utc::now().timestamp(),
                );
            }
        }
        Ok(())
    })?;
    result.map(|_| ()).map_err(|e| e.to_string())
}

fn claim_queued_input(
    shared: &Arc<Shared>,
    sid: &str,
    input: &planner_workflow::QueuedParentInput,
) -> Result<(planner_workflow::PlannerRun, bool), String> {
    let agent_input = !planner_workflow::human_prompt(&input.request);
    let wake_id = format!("input:{}", input.input_id);
    let (pid, started) = planner_workflow::process_identity();
    let mut first_announcement = false;
    let claimed = planner_workflow::mutate(shared, sid, |run| {
        // Shutdown can begin after the idle loop's read. A queued message
        // survives the drain; it does not authorize resuming the paused run.
        if run.stopped_by_client() {
            return Err("planner input waits for the human's next message after Stop".into());
        }
        if run.status != RunStatus::Running || !run.approval_waits.is_empty() {
            return Err("planner input waits for a resumed running session".into());
        }
        if run
            .inputs
            .get(&input.input_id)
            .is_some_and(|i| i.resolved())
        {
            return Err("original parent input is already resolved".into());
        }
        if run.parent_queue.first().map(|queued| &queued.input_id) != Some(&input.input_id) {
            return Err("original parent input is no longer first in the queue".into());
        }
        let wake = run
            .wakes
            .get_mut(&wake_id)
            .ok_or("queued input wake missing")?;
        if wake.claim_pid != 0
            && planner_workflow::owner_alive(&planner_workflow::Attempt {
                id: wake_id.clone(),
                router_pid: wake.claim_pid,
                router_started_at_ms: wake.claim_started_at_ms,
                delegate_id: None,
                ended: false,
            })
        {
            return Err("original parent input already has a live delivery owner".into());
        }
        wake.claim_pid = pid;
        wake.claim_started_at_ms = started;
        wake.deliveries += 1;
        wake.retry_after =
            chrono::Utc::now().timestamp() + crate::planner_guard::wake_retry_secs(wake.deliveries);
        first_announcement = agent_input && !wake.announced;
        wake.announced |= agent_input;
        Ok(())
    })?;
    Ok((claimed, first_announcement))
}

async fn deliver_queued_input(
    shared: &Arc<Shared>,
    sid: &str,
    input: planner_workflow::QueuedParentInput,
) -> Result<(), String> {
    let agent_input = !planner_workflow::human_prompt(&input.request);
    let wake_id = format!("input:{}", input.input_id);
    let (pid, started) = planner_workflow::process_identity();
    let (claimed, first_announcement) = claim_queued_input(shared, sid, &input)?;
    if agent_input {
        let attempt = claimed.wakes.get(&wake_id).map_or(1, |w| w.deliveries);
        crate::external_message::announce(
            shared,
            sid,
            &input.input_id,
            crate::external_message::sender_of(&input.request).as_deref(),
            &crate::external_message::message_of(&input.request),
            "turn",
            attempt,
            first_announcement,
        );
    }
    let result = match crate::session::prepare_queued_parent_prompt(
        shared.clone(),
        sid.into(),
        input.request,
    ) {
        Ok(req) => crate::session::run_primary_turn(shared.clone(), sid.into(), req, None).await,
        Err(error) => Err(error),
    };
    // Cancellation can return Ok(Cancelled). Keep an interrupted correction
    // durable until a subsequent delivery finishes, just as for normal wakes.
    let stalled = crate::planner_watchdog::take_stalled(shared, sid);
    let interrupted = agent_input
        && (crate::planner_preempt::preempted(shared, sid)
            || stalled
            || result.as_ref().is_ok_and(|reply| {
                reply.stop_reason == agent_client_protocol::schema::v1::StopReason::Cancelled
            }));
    planner_workflow::mutate(shared, sid, |run| {
        if let Some(wake) = run.wakes.get_mut(&wake_id)
            && wake.claim_pid == pid
            && wake.claim_started_at_ms == started
        {
            wake.claim_pid = 0;
            if interrupted {
                wake.retry_after = 0;
            } else if result.is_ok()
                && run.parent_queue.first().map(|queued| &queued.input_id) == Some(&input.input_id)
            {
                run.parent_queue.remove(0);
            }
        }
        Ok(())
    })?;
    if let Err(error) = &result {
        crate::session::notify_user(
            shared,
            sid,
            format!(
                "kory · original queued input {} remains pending: {error}",
                input.input_id
            ),
        );
    }
    result.map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod steer_tests {
    use super::*;
    use std::collections::{BTreeMap, HashSet};

    #[test]
    fn deferred_wakes_do_not_inherit_an_older_delivery_deadline() {
        let eligible = DeliveryObservation::next(None, "steer-attempt", Some("capacity:a"), 100);
        let retry = DeliveryObservation::next(
            Some(&eligible),
            "steer-in-flight-or-backoff",
            Some("capacity:a"),
            200,
        );
        assert_eq!(retry.eligible_since, Some(100));
        let waiting = DeliveryObservation::next(Some(&retry), "tools-in-flight", None, 300);
        assert_eq!(waiting.eligible_since, None);
        let boundary = DeliveryObservation::next(
            Some(&retry),
            "active-turn-boundary",
            Some("capacity:a"),
            300,
        );
        assert_eq!(
            boundary.eligible_since, None,
            "queued active-turn work has no delivery deadline"
        );
        assert_eq!(
            boundary.wake.as_deref(),
            Some("capacity:a"),
            "retain the deferred item's identity for recovery evidence"
        );
        let resumed =
            DeliveryObservation::next(Some(&waiting), "steer-attempt", Some("capacity:a"), 400);
        assert_eq!(resumed.eligible_since, Some(400));
        let replacement =
            DeliveryObservation::next(Some(&resumed), "steer-attempt", Some("capacity:b"), 500);
        assert_eq!(replacement.eligible_since, Some(500));
    }

    #[tokio::test]
    async fn shutdown_retains_queued_input_without_claiming_or_delivering_it() {
        use crate::config::Config;
        use crate::session::RouterSession;
        use crate::state::PersistedSession;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = Config::from_yaml(&format!(
            "router: planner\nstate_file: {}\nagents:\n  - name: test\n    command:\n      type: stdio\n      command: /bin/true\n    model_selection:\n      type: config-option\n    models:\n      - id: model\n        cost_rank: 1\n",
            serde_json::to_string(&tmp.path().join("state.db")).unwrap()
        )).unwrap();
        let shared = Shared::new(cfg.clone()).unwrap();
        let sid = "shutdown-queue";
        let persisted = PersistedSession {
            agent: "test".into(),
            model: "model".into(),
            downstream_session_id: "downstream".into(),
            cwd: tmp.path().into(),
            kind: "primary".into(),
            ..Default::default()
        };
        shared
            .state
            .lock()
            .unwrap()
            .upsert(sid.into(), persisted.clone());
        shared.sessions.lock().unwrap().insert(
            sid.into(),
            RouterSession::rehydrated(&cfg, &persisted, vec![]),
        );
        let request = PromptRequest::new(sid, vec![ContentBlock::from("retain this correction")])
            .meta(
                serde_json::from_value(
                    json!({"router_acp": {"input_id": "correction", "agent_origin": true}}),
                )
                .ok(),
            );
        planner_workflow::enqueue_parent_input(&shared, sid, &request).unwrap();
        let input = planner_workflow::load(&shared, sid)
            .unwrap()
            .unwrap()
            .parent_queue[0]
            .clone();
        for state in [
            RunStatus::Draining,
            RunStatus::Paused,
            RunStatus::Cancelled,
            RunStatus::Superseded,
        ] {
            planner_workflow::mutate(&shared, sid, |run| {
                run.status = state;
                Ok(())
            })
            .unwrap();
            let before = planner_workflow::load(&shared, sid).unwrap().unwrap();
            deliver(&shared, sid).await.unwrap();
            // Also exercise a delivery scheduled before shutdown changed state.
            assert!(claim_queued_input(&shared, sid, &input).is_err());
            let after = planner_workflow::load(&shared, sid).unwrap().unwrap();
            assert_eq!(after.revision, before.revision);
            assert_eq!(after.parent_queue[0].input_id, "correction");
            assert_eq!(after.wakes["input:correction"].deliveries, 0);
            assert!(!after.inputs["correction"].acknowledged);
        }
        // Explicit resumption makes the same retained input deliverable once.
        planner_workflow::mutate(&shared, sid, |run| {
            run.status = RunStatus::Running;
            Ok(())
        })
        .unwrap();
        let running = planner_workflow::load(&shared, sid).unwrap().unwrap();
        crate::planner_preempt::begin_router_turn(&shared, sid);
        crate::planner_watchdog::note_update(
            &shared,
            sid,
            &json!({"update": {
                "sessionUpdate": "tool_call", "toolCallId": "proof", "status": "in_progress"
            }}),
        );
        steer_pending(&shared, sid, &running, "prompt-activity");
        assert!(crate::planner_guard::with_runtime(&shared, sid, |rt| rt
            .wake_delivery_observation
            .as_ref()
            .unwrap()
            .eligible_since
            .is_none()));
        crate::planner_watchdog::note_update(
            &shared,
            sid,
            &json!({"update": {
                "sessionUpdate": "tool_call_update", "toolCallId": "proof", "status": "completed"
            }}),
        );
        // A parked boundary, unlike an active turn, is eligible for automatic delivery.
        let (parked, _receiver) = tokio::sync::oneshot::channel();
        shared
            .background_interrupts
            .lock()
            .unwrap()
            .insert(sid.into(), parked);
        // Keep this test on the synchronous delivery decision; an outstanding
        // attempt defers retry, but the actionable correction stays visible.
        crate::planner_guard::with_runtime(&shared, sid, |rt| {
            rt.steering = true;
        });
        steer_pending(&shared, sid, &running, "prompt-activity");
        assert!(crate::planner_guard::with_runtime(&shared, sid, |rt| rt
            .wake_delivery_observation
            .as_ref()
            .unwrap()
            .eligible_since
            .is_some()));
        crate::planner_guard::with_runtime(&shared, sid, |rt| {
            rt.steered.insert("input:correction".into());
        });
        steer_pending(&shared, sid, &running, "prompt-activity");
        assert!(crate::planner_guard::with_runtime(&shared, sid, |rt| rt
            .wake_delivery_observation
            .as_ref()
            .unwrap()
            .eligible_since
            .is_none()));
        let (claimed, announcement) = claim_queued_input(&shared, sid, &input).unwrap();
        assert!(announcement);
        assert_eq!(claimed.wakes["input:correction"].deliveries, 1);
        assert!(claim_queued_input(&shared, sid, &input).is_err());
    }

    #[tokio::test]
    async fn a_client_stop_holds_router_turns_across_a_restart_until_the_human_speaks() {
        use crate::config::Config;
        use crate::session::RouterSession;
        use crate::state::PersistedSession;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = Config::from_yaml(&format!(
            "router: planner\nstate_file: {}\nagents:\n  - name: test\n    command:\n      type: stdio\n      command: /bin/true\n    model_selection:\n      type: config-option\n    models:\n      - id: model\n        cost_rank: 1\n",
            serde_json::to_string(&tmp.path().join("state.db")).unwrap()
        )).unwrap();
        let sid = "stopped-parent";
        let persisted = PersistedSession {
            agent: "test".into(),
            model: "model".into(),
            downstream_session_id: "downstream".into(),
            cwd: tmp.path().into(),
            kind: "primary".into(),
            ..Default::default()
        };
        let open = || {
            let shared = Shared::new(cfg.clone()).unwrap();
            shared
                .state
                .lock()
                .unwrap()
                .upsert(sid.into(), persisted.clone());
            shared.sessions.lock().unwrap().insert(
                sid.into(),
                RouterSession::rehydrated(&cfg, &persisted, vec![]),
            );
            shared
        };
        let shared = open();
        let agent = PromptRequest::new(sid, vec![ContentBlock::from("review the children")]).meta(
            serde_json::from_value(
                json!({"router_acp": {"input_id": "relay", "agent_origin": true}}),
            )
            .ok(),
        );
        planner_workflow::enqueue_parent_input(&shared, sid, &agent).unwrap();
        planner_workflow::mutate(&shared, sid, |run| {
            run.phase = crate::config::PlannerPhase::Implementation;
            run.coordinator = true;
            run.client_stop_at = Some(1);
            // A worker result that lands during the hold.
            run.wakes.insert(
                "child:work-1".into(),
                planner_workflow::Wake {
                    reason: "worker handed off".into(),
                    ..Default::default()
                },
            );
            Ok(())
        })
        .unwrap();
        drop(shared);

        let shared = open();
        let held = planner_workflow::load(&shared, sid).unwrap().unwrap();
        assert_eq!(held.client_stop_at, Some(1), "the hold survives a restart");
        assert!(!deliverable(&held));
        assert!(parked_reason(&held).unwrap().contains("your Stop"));
        let mut child = held.clone();
        child.coordinator = false;
        assert!(!child.parent_role());
        assert!(
            !child.stopped_by_client(),
            "a saved Stop never holds a child"
        );
        assert!(deliverable(&child));
        let input = held.parent_queue[0].clone();
        assert!(claim_queued_input(&shared, sid, &input).is_err());
        deliver(&shared, sid).await.unwrap();
        let after = planner_workflow::load(&shared, sid).unwrap().unwrap();
        assert_eq!(after.revision, held.revision, "nothing was delivered");
        assert_eq!(after.wakes["input:relay"].deliveries, 0);
        assert!(after.pending_wakes().any(|(id, _)| id == "child:work-1"));

        let human = PromptRequest::new(sid, vec![ContentBlock::from("carry on")]);
        planner_workflow::mutate(&shared, sid, |run| {
            planner_workflow::record_input(run, &human).map(drop)
        })
        .unwrap();
        let released = planner_workflow::load(&shared, sid).unwrap().unwrap();
        assert!(released.client_stop_at.is_none());
        assert!(deliverable(&released));
        assert!(released.pending_wakes().any(|(id, _)| id == "child:work-1"));
        let (claimed, _) = claim_queued_input(&shared, sid, &input).unwrap();
        assert_eq!(claimed.wakes["input:relay"].deliveries, 1);
    }

    fn pending_steer(
        queue: &[planner_workflow::QueuedParentInput],
        wakes: &BTreeMap<String, planner_workflow::Wake>,
        steered: &HashSet<String>,
    ) -> Option<(String, String)> {
        super::pending_steer(queue, wakes, steered, &BTreeMap::new())
    }

    /// One pending handoff cancelled a parent's turn every minute for 40
    /// minutes (2026-11-14). A cancel for the same item waits out its window,
    /// another item waits out the shorter one, and an interrupt may still
    /// cancel once.
    #[test]
    fn a_declined_item_cancels_a_turn_once_per_window() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut cancels = std::collections::HashMap::new();
        let after = |secs: u64| start + Duration::from_secs(secs);
        let handoff = "smokescreen-deterministic-v3:ff346996";
        assert!(!preempt_allowed(&cancels, handoff, 0, false, start));
        cancels.insert(handoff.to_string(), (start, 0));
        // The loop that happened: the same undelivered item a minute later, and again.
        assert!(!preempt_allowed(&cancels, handoff, 0, false, after(60)));
        assert!(!preempt_allowed(
            &cancels,
            handoff,
            0,
            false,
            after(CANCEL_SAME_ITEM_SECS - 1)
        ));
        // Automatic work has no cancellation authority, however long it waits.
        assert!(!preempt_allowed(
            &cancels,
            handoff,
            0,
            false,
            after(CANCEL_SAME_ITEM_SECS)
        ));
        // A second worker's handoff may not take over the cancelling at once.
        let other = "lead-magnets-receipt401:671e23df";
        assert!(!preempt_allowed(&cancels, other, 0, false, after(60)));
        assert!(!preempt_allowed(
            &cancels,
            other,
            0,
            false,
            after(CANCEL_SAME_ITEM_SECS)
        ));
        // An interrupting input still cancels once, then waits like any item.
        let input = "input:monitor-fix";
        assert!(preempt_allowed(&cancels, input, 0, true, after(60)));
        cancels.insert(input.to_string(), (after(60), 0));
        assert!(!preempt_allowed(&cancels, input, 0, true, after(120)));
    }

    /// A release audit that had already been delivered cancelled the parent's
    /// turn every two to three minutes while production was failed, and each
    /// cancel ended the repair worker just dispatched (2026-11-14). Once an
    /// item is delivered after its cancel it never cancels again.
    #[test]
    fn a_delivered_item_never_cancels_again() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let audit = "audit:release:c794c9c1";
        let mut cancels = std::collections::HashMap::new();
        cancels.insert(audit.to_string(), (start, 3));
        let much_later = start + Duration::from_secs(CANCEL_SAME_ITEM_SECS * 10);
        assert!(!preempt_allowed(&cancels, audit, 4, false, much_later));
        assert!(!preempt_allowed(&cancels, audit, 4, true, much_later));
        // Not delivered since the cancel: the window alone decides.
        assert!(!preempt_allowed(&cancels, audit, 3, false, much_later));
        assert!(preempt_allowed(&cancels, audit, 3, true, much_later));
    }

    #[test]
    fn ownership_steering_requires_current_ended_attempt_and_pending_delivery() {
        let mut work: planner_workflow::Work = serde_json::from_value(json!({
            "spec": {"work_id":"repair", "plan_id":"repair", "scope":"repair"},
            "child_id":"child", "status":"interrupted",
            "attempt":{"id":"a", "router_pid":0, "router_started_at_ms":0, "ended":true},
            "handoff":{"kind":"ownership_requested", "message":"parent must grant source"}
        }))
        .unwrap();
        let wakes = BTreeMap::from([(
            "repair:a".into(),
            planner_workflow::Wake {
                work_id: "repair".into(),
                ..Default::default()
            },
        )]);
        let selected = |work: &planner_workflow::Work,
                        wakes: &BTreeMap<String, planner_workflow::Wake>| {
            super::pending_steer(
                &[],
                wakes,
                &HashSet::new(),
                &BTreeMap::from([("repair".into(), work.clone())]),
            )
        };
        assert!(selected(&work, &wakes).is_some());
        work.attempt.as_mut().unwrap().ended = false;
        assert!(selected(&work, &wakes).is_none());
        work.attempt.as_mut().unwrap().ended = true;
        work.attempt.as_mut().unwrap().id = "replacement".into();
        assert!(selected(&work, &wakes).is_none());
        work.attempt.as_mut().unwrap().id = "a".into();
        work.handoff.as_mut().unwrap().kind = "waiting".into();
        assert!(selected(&work, &wakes).is_none());
        work.handoff.as_mut().unwrap().kind = "reassignment_required".into();
        assert!(selected(&work, &wakes).is_some());
        let mut done = wakes.clone();
        done.get_mut("repair:a").unwrap().acknowledged = true;
        assert!(selected(&work, &done).is_none());
        let mut claimed = wakes.clone();
        let claim = claimed.get_mut("repair:a").unwrap();
        claim.claim_pid = std::process::id();
        claim.claim_started_at_ms = planner_workflow::process_identity().1;
        assert!(selected(&work, &claimed).is_none());
    }

    #[test]
    fn resolved_input_is_not_steered_even_if_a_stale_queue_entry_remains() {
        let queue = vec![input("withdrawn", true), input("pending", true)];
        let wakes = BTreeMap::from([(
            "input:withdrawn".into(),
            planner_workflow::Wake {
                acknowledged: true,
                ..Default::default()
            },
        )]);
        assert!(pending_steer(&queue[..1], &wakes, &HashSet::new()).is_none());
        assert_eq!(
            pending_steer(&queue, &wakes, &HashSet::new()).unwrap().0,
            "input:pending"
        );
    }

    /// Chordzy 2026-11-19: the first interrupt became the running turn's own prompt
    /// and stayed claimed by the live router; a later interrupt must still be steered.
    #[test]
    fn a_claimed_interrupt_does_not_shadow_a_later_one() {
        fn urgent(id: &str) -> planner_workflow::QueuedParentInput {
            let mut item = input(id, true);
            item.request =
                PromptRequest::new("s".to_string(), vec![ContentBlock::from(id.to_string())]).meta(
                    serde_json::from_value(json!({"router_acp": {
                        "agent_origin": true, "input_id": id, "interrupt": true
                    }}))
                    .ok(),
                );
            item
        }
        let queue = vec![urgent("first"), urgent("second")];
        let wakes = BTreeMap::from([(
            "input:first".into(),
            planner_workflow::Wake {
                claim_pid: std::process::id(),
                claim_started_at_ms: planner_workflow::process_identity().1,
                ..Default::default()
            },
        )]);
        assert_eq!(
            pending_steer(&queue, &wakes, &HashSet::new()).unwrap().0,
            "input:second"
        );
    }

    /// `send-input --interrupt`: steered ahead of an older queued correction,
    /// worded so the parent stops and acts, and skipped once steered.
    #[test]
    fn interrupting_input_is_steered_first_and_says_so() {
        let mut urgent = input("urgent", true);
        urgent.request = PromptRequest::new(
            "s".to_string(),
            vec![ContentBlock::from("stop the run".to_string())],
        )
        .meta(
            serde_json::from_value(json!({"router_acp": {
                "agent_origin": true, "input_id": "urgent", "interrupt": true, "sender": "repair agent"
            }}))
            .ok(),
        );
        let queue = vec![input("older", true), urgent];
        let (key, text) = pending_steer(&queue, &BTreeMap::new(), &HashSet::new()).unwrap();
        assert_eq!(key, "input:urgent");
        assert!(
            text.contains("interrupt") && text.contains("Stop, read it now"),
            "{text}"
        );
        assert!(text.contains("stop the run"));
        let steered = HashSet::from(["input:urgent".to_string()]);
        assert_eq!(
            pending_steer(&queue, &BTreeMap::new(), &steered).unwrap().0,
            "input:older"
        );
        assert_eq!(
            crate::external_message::sender_of(&queue[1].request).as_deref(),
            Some("repair agent")
        );
    }

    #[test]
    fn interrupt_preemption_delivers_the_interrupting_input_next() {
        // Chordzy 2026-12-10: two preemptions for `retire` each redelivered `older`.
        let mut queue = vec![input("older", true), input("retire", true)];
        assert!(promote_interrupting_input(&mut queue, "input:retire"));
        let ids: Vec<_> = queue.iter().map(|i| i.input_id.as_str()).collect();
        assert_eq!(ids, ["retire", "older"]);
        assert!(!promote_interrupting_input(&mut queue, "input:retire"));
        assert!(!promote_interrupting_input(&mut queue, "input:missing"));
        assert!(!promote_interrupting_input(&mut queue, "capacity"));
        // An operator prompt ahead of it keeps its place.
        let mut queue = vec![input("operator", false), input("retire", true)];
        assert!(!promote_interrupting_input(&mut queue, "input:retire"));
        assert_eq!(queue[0].input_id, "operator");
    }

    fn input(id: &str, agent: bool) -> planner_workflow::QueuedParentInput {
        let meta = if agent {
            json!({"router_acp": {"agent_origin": true, "input_id": id}})
        } else {
            json!({})
        };
        planner_workflow::QueuedParentInput {
            input_id: id.into(),
            request: PromptRequest::new(
                "s".to_string(),
                vec![ContentBlock::from(format!("body of {id}"))],
            )
            .meta(serde_json::from_value(meta).ok()),
        }
    }

    fn wake(reason: &str) -> planner_workflow::Wake {
        planner_workflow::Wake {
            reason: reason.into(),
            work_id: "w".into(),
            ..Default::default()
        }
    }

    #[test]
    fn unfinished_releases_select_integration_without_changing_worker_lifecycle() {
        use crate::config::PlannerPhase;
        use crate::planner_release::{Checkpoint, Release, Stage};
        for stage in [
            Stage::Selected,
            Stage::StagingDeployed,
            Stage::ProductionMerged,
            Stage::ProductionDeployed,
            Stage::Failed,
            Stage::ProductionPassed,
        ] {
            let mut release = Release {
                candidate: "a".repeat(40),
                works: BTreeMap::new(),
                superseded_by: None,
                checkpoints: vec![Checkpoint {
                    stage,
                    revision: "a".repeat(40),
                    works: BTreeMap::new(),
                    replaces: None,
                    evidence: BTreeMap::new(),
                }],
            };
            assert_eq!(
                wake_role(
                    PlannerPhase::Implementation,
                    false,
                    [&release].into_iter(),
                    false
                ),
                PlannerRole::IntegratePlan,
                "release stage {stage:?} was sent to routine review"
            );
            assert_eq!(
                wake_role(
                    PlannerPhase::Implementation,
                    true,
                    [&release].into_iter(),
                    false
                ),
                PlannerRole::IntegratePlan
            );
            assert_eq!(
                wake_role(PlannerPhase::Planning, false, [&release].into_iter(), false),
                PlannerRole::ReviewWork
            );
            release.superseded_by = Some("replacement".into());
            assert_eq!(
                wake_role(
                    PlannerPhase::Implementation,
                    false,
                    [&release].into_iter(),
                    false
                ),
                PlannerRole::ReviewWork
            );
            release.superseded_by = None;
            release.checkpoints[0].stage = Stage::Disposed;
            assert_eq!(
                wake_role(
                    PlannerPhase::Implementation,
                    false,
                    [&release].into_iter(),
                    false
                ),
                PlannerRole::ReviewWork
            );
            release.checkpoints[0].stage = Stage::Abandoned;
            assert_eq!(
                wake_role(
                    PlannerPhase::Implementation,
                    false,
                    [&release].into_iter(),
                    false
                ),
                PlannerRole::ReviewWork
            );
        }
    }

    #[test]
    fn acknowledged_environment_failure_keeps_repair_priority_on_later_wakes() {
        use crate::config::PlannerPhase;
        use crate::planner_guard::{Observation, ObservationState};
        // The failed deploy predates any release record. Its notification was
        // acknowledged; a stopped repair now asks the parent for ownership while
        // unrelated branch results keep arriving. Acknowledgment is not recovery.
        let ids = vec![
            "done:repair-needs-ownership".into(),
            "observation:ci:other-worker".into(),
        ];
        for environment in ["staging", "production"] {
            let mut observations = BTreeMap::from([(
                format!("ci:{environment}"),
                Observation {
                    revision: "a".repeat(40),
                    reference: environment.into(),
                    state: ObservationState::Failed,
                    evidence: "exact required build failed; repair handoff pending".into(),
                },
            )]);
            let role = |observations: &BTreeMap<String, Observation>| {
                wake_role(
                    PlannerPhase::Implementation,
                    false,
                    std::iter::empty(),
                    integration_pending(observations, std::iter::empty(), &ids),
                )
            };
            assert_eq!(
                role(&observations),
                PlannerRole::IntegratePlan,
                "acknowledged {environment} failure was demoted to unrelated packet review"
            );
            for state in [
                ObservationState::Passed,
                ObservationState::Pending,
                ObservationState::Unknown,
            ] {
                observations
                    .get_mut(&format!("ci:{environment}"))
                    .unwrap()
                    .state = state;
                assert_eq!(role(&observations), PlannerRole::ReviewWork);
            }
            observations
                .get_mut(&format!("ci:{environment}"))
                .unwrap()
                .state = ObservationState::Failed;
            assert_eq!(
                wake_role(
                    PlannerPhase::Implementation,
                    true,
                    std::iter::empty(),
                    integration_pending(&observations, std::iter::empty(), &ids)
                ),
                PlannerRole::IntegratePlan
            );
            assert_eq!(
                wake_role(
                    PlannerPhase::Planning,
                    false,
                    std::iter::empty(),
                    integration_pending(&observations, std::iter::empty(), &ids)
                ),
                PlannerRole::ReviewWork
            );
            observations
                .get_mut(&format!("ci:{environment}"))
                .unwrap()
                .reference = "wip/other-worker".into();
            assert_eq!(role(&observations), PlannerRole::ReviewWork);
        }
        for key in ["ci:other-worker", "ci-job-failures:staging"] {
            let observations = BTreeMap::from([(
                key.into(),
                Observation {
                    revision: "a".repeat(40),
                    reference: "staging".into(),
                    state: ObservationState::Failed,
                    evidence: "advisory or unrelated failure".into(),
                },
            )]);
            assert!(!integration_pending(
                &observations,
                std::iter::empty(),
                &ids
            ));
        }
    }

    #[test]
    fn finished_source_advances_the_pipeline_before_unrelated_reviews() {
        use crate::config::PlannerPhase;
        use planner_workflow::WorkStatus;
        let observations = BTreeMap::new();
        let ids = vec!["observation:ci:unrelated-worker".into()];
        let role = |state| {
            wake_role(
                PlannerPhase::Implementation,
                false,
                std::iter::empty(),
                integration_pending(&observations, [state].into_iter(), &ids),
            )
        };
        assert_eq!(
            role(WorkStatus::Finished),
            PlannerRole::IntegratePlan,
            "ready source was left behind routine review because no release had been selected yet"
        );
        for state in [
            WorkStatus::Running,
            WorkStatus::ReviewPending,
            WorkStatus::Accepted,
            WorkStatus::Interrupted,
            WorkStatus::Integrated,
            WorkStatus::Watching,
        ] {
            assert_eq!(role(state), PlannerRole::ReviewWork);
        }
    }

    #[test]
    fn environment_recovery_precedes_unrelated_branch_observations_and_refill() {
        use crate::config::PlannerPhase;
        // An environment can fail before its parent has recorded a release checkpoint.
        for id in [
            "observation:ci-job-failures:staging",
            "observation:ci-job-failures:production",
        ] {
            assert_eq!(
                wake_role(
                    PlannerPhase::Implementation,
                    false,
                    std::iter::empty(),
                    environment_wake(id)
                ),
                PlannerRole::IntegratePlan
            );
        }
        assert_eq!(
            wake_role(
                PlannerPhase::Implementation,
                false,
                std::iter::empty(),
                environment_wake("observation:ci:ordinary-worker")
            ),
            PlannerRole::ReviewWork
        );
        let mut ids = [
            "capacity:1",
            "observation:ci:a-worker",
            "done:worker",
            "observation:ci-job-failures:staging",
            "release:corrective",
            "input:operator",
        ];
        ids.sort_by_key(|id| wake_priority(id));
        assert_eq!(
            &ids[..3],
            &[
                "input:operator",
                "observation:ci-job-failures:staging",
                "release:corrective"
            ]
        );
    }

    #[test]
    fn dismissed_capacity_audit_and_gate_retry_ahead_of_branch_backlog() {
        let mut audit: AuditSnapshot = serde_json::from_value(json!({
            "at_ms": 1000, "ok": true, "defects": [
                {"code":"IDLE_UNDER_LIMIT","detail":"live=0/50","urgent":true},
                {"code":"RECONCILE_DUE","urgent":true,"blocks_acknowledgement":true}
            ]
        }))
        .unwrap();
        let gate = format!("{ACTIONABLE_GATE}1");
        for id in ["audit:release:1", gate.as_str()] {
            let mut reminder = wake("capacity");
            reminder.deliveries = 8;
            reminder.retry_after = 3700;
            reminder.claim_pid = std::process::id();
            reminder.claim_started_at_ms = planner_workflow::process_identity().1;
            finish_router_wake(id, &mut reminder, Some(&audit), 100);
            assert_eq!((reminder.claim_pid, reminder.claim_started_at_ms), (0, 0));
            assert!(!reminder.acknowledged);
            assert!(!due(&reminder, id, 129));
            assert!(due(&reminder, id, 130));
        }
        let mut batch: Vec<_> = (0..40)
            .map(|i| format!("observation:ci:branch-{i}"))
            .collect();
        batch.extend([
            gate.clone(),
            "gate:routine".into(),
            "release:1".into(),
            "input:1".into(),
        ]);
        batch.sort_by_key(|id| delivery_priority(id, None));
        assert_eq!(&batch[..3], &["input:1", "release:1", gate.as_str()]);
        assert!(!batch[..32].iter().any(|id| id == "gate:routine"));
        let mut ordinary = wake("refill");
        finish_router_wake("capacity:1", &mut ordinary, Some(&audit), 100);
        assert!(ordinary.acknowledged);
        audit.defects.pop();
        let mut advisory = wake("advisory");
        finish_router_wake("audit:release:2", &mut advisory, Some(&audit), 100);
        assert!(advisory.acknowledged);
    }

    #[test]
    fn ready_review_enters_the_batch_before_historical_finished_recovery() {
        use crate::planner_workflow::WorkStatus;
        let mut wakes = (0..40)
            .map(|n| (format!("recovery:old-{n:02}"), Some(WorkStatus::Finished)))
            .collect::<Vec<_>>();
        wakes.extend([
            (
                "qualified-repair:attempt".into(),
                Some(WorkStatus::ReviewPending),
            ),
            ("recovery:accepted".into(), Some(WorkStatus::Accepted)),
            (
                "recovery:active-repair".into(),
                Some(WorkStatus::Interrupted),
            ),
            ("observation:ci-job-failures:production".into(), None),
            ("input:operator".into(), None),
            ("capacity:refill".into(), None),
        ]);
        wakes.sort_by_key(|(id, status)| delivery_priority(id, *status));
        let batch = wakes
            .iter()
            .take(32)
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            &batch[..3],
            &[
                "input:operator",
                "observation:ci-job-failures:production",
                "recovery:active-repair"
            ]
        );
        assert_eq!(
            batch[3], "qualified-repair:attempt",
            "old finished acknowledgments hid a fresh artifact from the delivery batch"
        );
        assert_eq!(wakes.len(), 46, "priority must preserve every durable wake");
        assert_eq!(wakes.last().unwrap().0, "capacity:refill");
        assert_eq!(
            delivery_priority("recovery:unknown", None),
            delivery_priority("recovery:active-repair", Some(WorkStatus::Interrupted))
        );
    }

    #[test]
    fn agent_correction_steers_first_once_and_never_an_operator_prompt() {
        let mut wakes = BTreeMap::new();
        wakes.insert(
            "observation:ci-job-failures:staging".to_string(),
            wake("ci job failed"),
        );
        let queue = vec![input("fix-now", true)];
        let (key, text) =
            pending_steer(&queue, &wakes, &HashSet::new()).expect("steers the correction");
        assert_eq!(key, "input:fix-now");
        assert!(text.contains("body of fix-now") && text.contains("redelivered"));
        assert!(text.starts_with("[Router steer] This is router text, not operator input."));
        let steered = HashSet::from([key]);
        let (next, _) = pending_steer(&queue, &wakes, &steered).expect("then the observation");
        assert_eq!(next, "observation:ci-job-failures:staging");
        let operator = vec![input("typed", false)];
        let (key, _) =
            pending_steer(&operator, &wakes, &HashSet::new()).expect("skips the operator prompt");
        assert_eq!(
            key, "observation:ci-job-failures:staging",
            "an operator prompt is never steered by the router loop"
        );
        wakes.insert("input:typed".into(), wake("queued operator input"));
        assert_eq!(
            pending_steer_at_boundary(
                &operator,
                &wakes,
                &HashSet::new(),
                &BTreeMap::new(),
                Some(100)
            )
            .unwrap()
            .0,
            "observation:ci-job-failures:staging",
            "parking must not reinterpret human input as an ordinary wake"
        );
    }

    #[test]
    fn routine_wakes_wait_and_acknowledged_or_claimed_urgent_ones_do_not_steer() {
        let mut wakes = BTreeMap::new();
        wakes.insert("audit:2".to_string(), wake("defect"));
        wakes.insert(
            "observation:ci:dashboard-r1".to_string(),
            wake("branch build passed"),
        );
        assert!(
            pending_steer(&[], &wakes, &HashSet::new()).is_none(),
            "routine wakes, including a branch build observation, wait for the boundary"
        );
        let work = BTreeMap::new();
        let parked = |wakes: &BTreeMap<String, planner_workflow::Wake>, marks: &HashSet<String>| {
            pending_steer_at_boundary(&[], wakes, marks, &work, Some(100))
        };
        let (id, _) =
            parked(&wakes, &HashSet::new()).expect("parked model receives ordinary CI result");
        assert_eq!(id, "observation:ci:dashboard-r1");
        wakes.get_mut(&id).unwrap().retry_after = 101;
        assert_eq!(parked(&wakes, &HashSet::new()).unwrap().0, "audit:2");
        let marks = HashSet::from([steer_mark("audit:2", "defect")]);
        assert!(
            parked(&wakes, &marks).is_none(),
            "backoff and already-steered work stay pending"
        );
        wakes.get_mut(&id).unwrap().retry_after = 0;
        wakes.get_mut(&id).unwrap().claim_pid = std::process::id();
        wakes.get_mut(&id).unwrap().claim_started_at_ms = planner_workflow::process_identity().1;
        assert!(
            parked(&wakes, &marks).is_none(),
            "a live owner keeps ordinary wake custody"
        );
        let mut done = wake("round passed");
        done.acknowledged = true;
        wakes.insert("release:r".to_string(), done);
        assert!(pending_steer(&[], &wakes, &HashSet::new()).is_none());
        let mut live = wake("ci job failed");
        live.claim_pid = std::process::id();
        live.claim_started_at_ms = planner_workflow::process_identity().1;
        wakes.insert("observation:ci-job-failures:claimed".to_string(), live);
        assert!(
            pending_steer(&[], &wakes, &HashSet::new()).is_none(),
            "a wake a live delivery claims is its"
        );
        wakes.insert(
            "observation:ci-job-failures:open".to_string(),
            wake("ci job failed"),
        );
        let (id, text) = pending_steer(&[], &wakes, &HashSet::new()).expect("the open observation");
        assert_eq!(id, "observation:ci-job-failures:open");
        assert!(text.contains("ci job failed"));
        assert!(text.starts_with("[Router steer] This is router text, not operator input."));
    }

    /// A parent's router turn can last hours (its managed background watcher parks
    /// inside it). The same failed-jobs observation re-armed with new failures is
    /// steered again; unchanged, it is steered once.
    #[test]
    fn rearmed_job_failures_are_steered_again_in_the_same_turn() {
        let id = "observation:ci-job-failures:staging".to_string();
        let first = BTreeMap::from([(id.clone(), wake("job failures: web 01a1efee-6e43"))]);
        let (key, _) = pending_steer(&[], &first, &HashSet::new()).expect("first failures steer");
        let steered = HashSet::from([super::steer_mark(&key, "job failures: web 01a1efee-6e43")]);
        assert!(
            pending_steer(&[], &first, &steered).is_none(),
            "an unchanged wake steered twice"
        );
        let rearmed = BTreeMap::from([(
            id.clone(),
            wake("job failures: web 01a1efee-6e43; win 01a1efee-6e46"),
        )]);
        assert_eq!(
            pending_steer(&[], &rearmed, &steered).map(|(k, _)| k),
            Some(id),
            "new failures of the same build never reached the running parent"
        );
    }

    #[test]
    fn capacity_wake_reaches_busy_parent_once_without_steering_routine_observations() {
        let mut wakes = BTreeMap::from([
            (
                "capacity:1".to_string(),
                wake("admissible work with free slots"),
            ),
            (
                "observation:ci:work".to_string(),
                wake("branch build passed"),
            ),
        ]);
        let (id, text) =
            pending_steer(&[], &wakes, &HashSet::new()).expect("capacity must reach busy parent");
        assert_eq!(id, "capacity:1");
        assert!(text.starts_with("[Router steer] This is router text, not operator input."));
        assert!(
            pending_steer(
                &[],
                &wakes,
                &HashSet::from([super::steer_mark(&id, "admissible work with free slots")])
            )
            .is_none()
        );
        wakes.insert("release:ready".to_string(), wake("release transition"));
        assert_eq!(
            pending_steer(&[], &wakes, &HashSet::new()).unwrap().0,
            "release:ready"
        );
        wakes.remove("release:ready");
        wakes.get_mut("capacity:1").unwrap().acknowledged = true;
        assert!(pending_steer(&[], &wakes, &HashSet::new()).is_none());
    }

    #[test]
    fn release_audit_precedes_routine_work_without_steering_a_claimed_wake() {
        let mut wakes = BTreeMap::from([
            (
                "audit:release:1".to_string(),
                wake("missing release prerequisite"),
            ),
            ("capacity:1".to_string(), wake("refill")),
            ("observation:ci:work".to_string(), wake("branch build")),
        ]);
        assert!(wake_priority("audit:release:1") < wake_priority("observation:ci:work"));
        assert_eq!(
            pending_steer(&[], &wakes, &HashSet::new()).unwrap().0,
            "audit:release:1"
        );
        let urgent = wakes.get_mut("audit:release:1").unwrap();
        urgent.claim_pid = std::process::id();
        urgent.claim_started_at_ms = planner_workflow::process_identity().1;
        assert_eq!(
            pending_steer(&[], &wakes, &HashSet::new()).unwrap().0,
            "capacity:1"
        );
        let urgent = wakes.get_mut("audit:release:1").unwrap();
        urgent.claim_pid = 0;
        urgent.acknowledged = true;
        assert_eq!(
            pending_steer(&[], &wakes, &HashSet::new()).unwrap().0,
            "capacity:1"
        );
    }

    #[test]
    fn second_steer_waits_sixty_seconds_even_across_turns() {
        let mut rt = crate::planner_guard::SessionRuntime::default();
        let now = std::time::Instant::now();
        assert!(claim_steer(&mut rt, now));
        rt.steering = false;
        rt.steered.clear();
        assert!(!claim_steer(
            &mut rt,
            now + std::time::Duration::from_secs(59)
        ));
        assert!(claim_steer(
            &mut rt,
            now + std::time::Duration::from_secs(60)
        ));
        assert!(!claim_steer(
            &mut rt,
            now + std::time::Duration::from_secs(120)
        ));
        let mut other_session = crate::planner_guard::SessionRuntime::default();
        assert!(claim_steer(&mut other_session, now));
    }
}
