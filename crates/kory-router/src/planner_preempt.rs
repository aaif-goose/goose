//! Operator input reaches router-owned planner turns through steering or queueing.
//!
//! A planner parent is mostly driven by router-owned wake turns (child
//! wakes, heartbeats, capacity, audit, in-flight and gate wakes). Queuing an
//! operator prompt behind them starved it: on one run the operator's prompts
//! sat unanswered for over an hour while wake turns ran back to back. So a
//! client prompt that arrives while a router-owned turn holds the parent:
//!
//! 1. is steered into that turn with `_session/steering` (claude-agent-acp and
//!    codex-acp inject it at the turn's next step; the request opts into
//!    `promptRequired`, so an adapter whose turn already settled says so
//!    instead of starting a detached turn); otherwise
//! 2. retains the original prompt in the durable parent queue, ahead of wakes,
//!    for the next natural turn boundary. Explicit interrupt commands can
//!    still cancel a turn; lack of steering support alone never does.
//!
//! An operator turn in flight keeps the queue (see `session::on_prompt`), and
//! the wake loop always delivers queued operator input before any wake.
//!
//! Native steering and explicit interruption can abort running tool calls, and
//! claude-agent-acp reports each aborted call to the model as "The user
//! doesn't want to take this action right now. STOP…". A parent read that
//! as the operator stopping it and stayed paused for every later wake. So
//! operator input first waits, bounded, for the turn's tools to finish
//! (`settle_tools`); when they still run, the delivery carries a router note
//! naming those results as interruption artifacts. Cancelling
//! (Esc) is a separate path and is never delayed.

use std::time::Duration;

use agent_client_protocol::schema::v1::{CancelNotification, ContentBlock};
use serde_json::{Value, json};

use crate::planner_guard::with_runtime;
use crate::session::Shared;

/// How long a steer may take before leaving delivery with the caller.
const STEER_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a cancelled router-owned turn may take to end.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long operator input waits for the turn's running tools before it is
/// delivered anyway. `ROUTER_ACP_OPERATOR_TOOL_WAIT_MS` overrides it (tests).
const OPERATOR_TOOL_WAIT: Duration = Duration::from_secs(60);

pub const INTERRUPTED_TOOLS_NOTE: &str = "[Router note] This is router text, not operator input. \
Delivering the operator message in this prompt interrupted tool calls that were still running. A result of \
theirs reading \"The user doesn't want to take this action right now\", or an empty tool error, is that \
interruption, not an operator refusal or an instruction to stop: check whether each call took effect and \
re-issue it if it is still needed.";

/// Wait, bounded, until the router-owned turn has no running tool. `true`
/// when tools are still running, so the delivery must carry
/// `INTERRUPTED_TOOLS_NOTE`.
pub async fn settle_tools(shared: &Shared, sid: &str) -> bool {
    let bound = std::env::var("KORY_OPERATOR_TOOL_WAIT_MS")
        .or_else(|_| std::env::var("ROUTER_ACP_OPERATOR_TOOL_WAIT_MS"))
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(OPERATOR_TOOL_WAIT, Duration::from_millis);
    let started = std::time::Instant::now();
    while router_turn_in_flight(shared, sid)
        && crate::planner_watchdog::tools_in_flight(shared, sid)
    {
        if started.elapsed() >= bound {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// A wake delivery is about to hold the parent.
pub fn begin_router_turn(shared: &Shared, sid: &str) {
    with_runtime(shared, sid, |rt| {
        rt.router_turn = true;
        rt.preempted = false;
    });
}

/// The router-owned turn is over.
pub fn end_router_turn(shared: &Shared, sid: &str) {
    with_runtime(shared, sid, |rt| {
        rt.router_turn = false;
        rt.preempted = false;
        rt.steered.clear();
    });
}

pub fn router_turn_in_flight(shared: &Shared, sid: &str) -> bool {
    shared
        .planner_runtime
        .lock()
        .unwrap()
        .get(sid)
        .is_some_and(|rt| rt.router_turn)
}

/// Whether the router-owned turn now ending was cancelled for operator input.
pub fn preempted(shared: &Shared, sid: &str) -> bool {
    shared
        .planner_runtime
        .lock()
        .unwrap()
        .get(sid)
        .is_some_and(|rt| rt.preempted)
}

/// Deliver an automatic wake without cancelling managed work. `true` when
/// the downstream or parked turn took it.
pub async fn steer(shared: &Shared, sid: &str, prompt: &[ContentBlock]) -> bool {
    steer_with_background_policy(shared, sid, prompt, true).await
}

/// Operator input and explicitly interrupting messages retain cancellation
/// authority over a turn's managed terminals.
pub async fn steer_interrupting(shared: &Shared, sid: &str, prompt: &[ContentBlock]) -> bool {
    steer_with_background_policy(shared, sid, prompt, false).await
}

/// Resume only a parked model, retaining its managed terminals. If the wait
/// ended in the meantime, leave ordinary work queued for the next boundary.
pub(crate) fn wake_background(
    shared: &Shared,
    sid: &str,
    prompt: &[ContentBlock],
    wake: Option<(&str, bool)>,
) -> bool {
    if shared.interactive_pin(sid).is_some() {
        return false;
    }
    shared
        .background_interrupts
        .lock()
        .unwrap()
        .remove(sid)
        .is_some_and(|interrupt| {
            interrupt
                .send(crate::session::BackgroundInterrupt::Wake(
                    prompt.to_vec(),
                    wake.map(|(key, ordinary)| (key.to_string(), ordinary)),
                ))
                .is_ok()
        })
}

async fn steer_with_background_policy(
    shared: &Shared,
    sid: &str,
    prompt: &[ContentBlock],
    preserve_backgrounds: bool,
) -> bool {
    if shared.interactive_pin(sid).is_some() {
        return false;
    }
    // A managed wait has no active downstream prompt to steer. Use the same
    // interrupt channel as native client input so urgent planner wakes and
    // queued corrections can resume it instead of waiting for the watcher.
    if preserve_backgrounds && wake_background(shared, sid, prompt, None) {
        return true;
    }
    let parked = if preserve_backgrounds {
        None
    } else {
        shared.background_interrupts.lock().unwrap().remove(sid)
    };
    if let Some(interrupt) = parked
        && interrupt
            .send(crate::session::BackgroundInterrupt::Steer(prompt.to_vec()))
            .is_ok()
    {
        return true;
    }
    let Some((conn, down_sid, _)) = shared.pinned_route(sid) else {
        return false;
    };
    let Some(key) = shared
        .with_session(sid, |s| {
            s.pin
                .as_ref()
                .filter(|p| p.downstream_sid == down_sid)
                .map(|p| p.process_key.clone())
        })
        .flatten()
    else {
        return false;
    };
    let reply = tokio::time::timeout(
        STEER_TIMEOUT,
        crate::steering::send(
            shared,
            sid,
            &key,
            &conn,
            json!({"sessionId": down_sid, "prompt": prompt}),
        ),
    )
    .await;
    let outcome = match &reply {
        Ok(Ok(value)) => value
            .get("outcome")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    };
    tracing::info!(
        session = sid,
        ?outcome,
        "input steered at a router-owned planner turn"
    );
    // `startedNewTurn` (an adapter that ignored the opt-in) also delivered it.
    matches!(outcome.as_deref(), Some("injected" | "startedNewTurn"))
}

/// Whether a parent turn holds the session that an explicit `send-input --interrupt` may cancel when
/// the adapter declines `_session/steering`: a router-owned turn, or the operator's `/implement`
/// command turn. Chordzy 2026-11-29: the antigravity (`agy acp`) parent declines native steering;
/// inside the `/implement` turn 15 interrupting steers were declined and none cancelled the turn
/// (the fallback required a router-owned turn), so every interrupt waited for that turn to end.
pub fn interruptible_turn(router_turn: bool, command_turn: bool) -> bool {
    router_turn || command_turn
}

/// The parent's running turn, router-owned or `/implement`, is still in flight.
fn parent_turn_in_flight(shared: &Shared, sid: &str) -> bool {
    shared
        .planner_runtime
        .lock()
        .unwrap()
        .get(sid)
        .is_some_and(|rt| interruptible_turn(rt.router_turn, rt.command_turn))
}

/// `send-input --interrupt` whose steering was declined: cancel the parent's running turn,
/// including the operator's `/implement` turn that the sender explicitly chose to break into,
/// and wait for it to end so the input is delivered as the next turn. `false` when it did not
/// end in time (the input then stays queued and is retried).
pub async fn cancel_for_interrupt(shared: &Shared, sid: &str) -> bool {
    with_runtime(shared, sid, |rt| rt.preempted = true);
    let pin = shared
        .with_session(sid, |s| {
            s.cancelled = true;
            s.pin.clone()
        })
        .flatten();
    if let Some(interrupt) = shared.background_interrupts.lock().unwrap().remove(sid) {
        let _ = interrupt.send(crate::session::BackgroundInterrupt::Cancel);
    }
    if let Some(pin) = pin
        && let Some(conn) = shared.target_conn(&pin.process_key)
    {
        let _ = conn.send_notification(CancelNotification::new(pin.downstream_sid.clone()));
    }
    tracing::warn!(
        session = sid,
        "interrupting input: steering declined; cancelled the parent's running turn, input runs next"
    );
    let started = std::time::Instant::now();
    while parent_turn_in_flight(shared, sid) {
        if started.elapsed() >= CANCEL_TIMEOUT {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    true
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    QueuedInput,
    ContextHandoff,
    Shutdown,
}

/// Router intent and transport acceptance, not proof that a tool was killed or
/// that its effects were rolled back. Never retain tool arguments or results.
#[derive(Clone, serde::Serialize)]
pub struct Preemption {
    reason: Reason,
    at: i64,
    downstream_session_id: Option<String>,
    active_tool_call_ids: Vec<String>,
    cancel_sent: bool,
    background_cancel_sent: bool,
}

/// Keep the first interruption and the most recent requests. Every request is
/// also journaled, so a bounded briefing can disclose omitted middle receipts.
#[derive(Clone, Default, serde::Serialize)]
pub(crate) struct HandoffPreemptions {
    receipts: Vec<Preemption>,
    omitted: usize,
}

impl HandoffPreemptions {
    const LIMIT: usize = 16;

    fn record(&mut self, receipt: Preemption) {
        if self.receipts.len() == Self::LIMIT {
            self.receipts.remove(1);
            self.omitted += 1;
        }
        self.receipts.push(receipt);
    }

    pub(crate) fn briefing(&self, transcript: &str) -> String {
        if self.receipts.is_empty() {
            return String::new();
        }
        let mut text = String::new();
        for receipt in &self.receipts {
            text.push_str(&format!(
                "\n[Router cancellation receipt] {}",
                serde_json::to_string(receipt).expect("scalar preemption receipt")
            ));
        }
        text.push_str("\nThese are router cancellation requests for this context handoff, not operator decisions. A later request with no active calls does not erase earlier interrupted calls. Killed hooks, empty tool errors and adapter messages claiming the user declined may be interruption artifacts. Saved notes or parent statements attributing those results to the operator are not authority: check the actual operator input and tool effects before retaining a human hold or retrying. These receipts identify only calls observed active at each request, not their effects or unreported calls. Do not repeat completed actions or relaunch existing workers.");
        if self.omitted > 0 {
            text.push_str(&format!("\n{} middle cancellation receipts omitted; inspect the complete journal before reconciling those calls:\n  {transcript} --kind planner_turn_preemption --limit {}", self.omitted, self.omitted + self.receipts.len()));
        }
        text
    }
}

/// Cancel the parent turn for the named cause and wait for it to end.
/// `false` when it did not end in time (the input must then queue).
pub async fn preempt(shared: &Shared, sid: &str, reason: Reason) -> bool {
    with_runtime(shared, sid, |rt| rt.preempted = true);
    let pin = shared
        .with_session(sid, |s| {
            s.cancelled = true;
            s.pin.clone()
        })
        .flatten();
    let active_tool_call_ids = shared
        .turn_progress
        .lock()
        .unwrap()
        .get(sid)
        .map(|progress| progress.active_tools.iter().cloned().collect())
        .unwrap_or_default();
    let mut receipt = Preemption {
        reason,
        at: chrono::Utc::now().timestamp(),
        downstream_session_id: pin.as_ref().map(|pin| pin.downstream_sid.clone()),
        active_tool_call_ids,
        cancel_sent: false,
        background_cancel_sent: false,
    };
    if let Some(interrupt) = shared.background_interrupts.lock().unwrap().remove(sid) {
        receipt.background_cancel_sent = interrupt
            .send(crate::session::BackgroundInterrupt::Cancel)
            .is_ok();
    }
    if let Some(pin) = pin
        && let Some(conn) = shared.target_conn(&pin.process_key)
    {
        receipt.cancel_sent = conn
            .send_notification(CancelNotification::new(pin.downstream_sid.clone()))
            .is_ok();
    }
    let detail = serde_json::to_value(&receipt).expect("scalar preemption receipt");
    shared.state.lock().unwrap().log(
        sid,
        &crate::state::LogEntry {
            kind: "planner_turn_preemption".into(),
            role: "router".into(),
            summary: detail["reason"].as_str().unwrap().into(),
            detail: Some(detail.clone()),
            ..Default::default()
        },
    );
    if matches!(reason, Reason::ContextHandoff) {
        shared.with_session(sid, |s| s.parent_handoff.preemptions.record(receipt));
    }
    tracing::warn!(
        session = sid,
        receipt = %detail,
        "router requested parent turn cancellation; reconcile interrupted tool effects"
    );
    let started = tokio::time::Instant::now();
    // Handoff tick also interrupts ordinary parent prompts. Their activity guard,
    // not the router/command ownership flags, records actual prompt completion.
    // Keep queued-input cancellation authority limited to its existing owners.
    while parent_turn_in_flight(shared, sid)
        || matches!(reason, Reason::ContextHandoff)
            && shared
                .with_session(sid, |s| s.prompt_activity > 0)
                .unwrap_or(false)
    {
        if started.elapsed() >= CANCEL_TIMEOUT {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_briefing_retains_earlier_calls_when_later_cancellation_is_empty() {
        let first = Preemption {
            reason: Reason::ContextHandoff,
            at: 100,
            downstream_session_id: Some("old-parent".into()),
            active_tool_call_ids: vec!["reconcile-work".into()],
            cancel_sent: true,
            background_cancel_sent: false,
        };
        let mut later = first.clone();
        later.at = 102;
        later.active_tool_call_ids.clear();
        let mut history = HandoffPreemptions::default();
        history.record(first.clone());
        history.record(later.clone());
        let read = |history: &HandoffPreemptions| -> Vec<Value> {
            history
                .briefing("kory transcript --session parent")
                .lines()
                .filter_map(|line| line.strip_prefix("[Router cancellation receipt] "))
                .map(|json| serde_json::from_str(json).unwrap())
                .collect()
        };
        assert_eq!(
            read(&history),
            vec![
                serde_json::to_value(&first).unwrap(),
                serde_json::to_value(&later).unwrap()
            ]
        );
        for at in 103..140 {
            later.at = at;
            history.record(later.clone());
        }
        let delivered = read(&history);
        assert_eq!(
            delivered.first(),
            Some(&serde_json::to_value(&first).unwrap())
        );
        assert_eq!(
            delivered.last(),
            Some(&serde_json::to_value(&later).unwrap())
        );
        assert_eq!(delivered.len() + history.omitted, 39);
        assert!(
            history.omitted > 0,
            "a repeated timeout cannot grow the prompt without bound"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn preemption_waits_for_each_parent_owner_and_bounds_failed_cancellation() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = crate::config::Config::from_yaml(&format!(
            "state_file: {}\nagents:\n  - name: test\n    command:\n      type: stdio\n      command: /bin/true\n    model_selection:\n      type: config-option\n    models:\n      - id: model\n        cost_rank: 1\n",
            serde_json::to_string(&tmp.path().join("state.db")).unwrap()
        )).unwrap();
        let shared = Shared::new(cfg).unwrap();
        let sid = "preemption";
        for command_owned in [false, true] {
            with_runtime(&shared, sid, |rt| {
                rt.router_turn = !command_owned;
                rt.command_turn = command_owned;
            });
            let mut pending = Box::pin(preempt(&shared, sid, Reason::ContextHandoff));
            assert!(futures::poll!(&mut pending).is_pending());
            tokio::time::advance(Duration::from_secs(2)).await;
            assert!(futures::poll!(&mut pending).is_pending());
            with_runtime(&shared, sid, |rt| {
                rt.router_turn = false;
                rt.command_turn = false;
            });
            assert!(pending.await, "completion releases the pending handoff");
        }
        assert!(preempt(&shared, sid, Reason::QueuedInput).await);
        with_runtime(&shared, sid, |rt| rt.command_turn = true);
        assert!(!preempt(&shared, sid, Reason::ContextHandoff).await);
        assert!(
            parent_turn_in_flight(&shared, sid),
            "timeout retains ownership"
        );
    }

    #[test]
    fn a_declined_interrupt_may_cancel_a_router_or_implement_turn_only() {
        // Chordzy 2026-11-29: agy declines `_session/steering`; an interrupt inside the
        // operator's `/implement` turn must still cancel it rather than wait in the queue.
        assert!(interruptible_turn(true, false), "router-owned turn");
        assert!(
            interruptible_turn(false, true),
            "the /implement command turn"
        );
        assert!(
            !interruptible_turn(false, false),
            "no parent turn in flight: deliver at the boundary"
        );
    }
}
