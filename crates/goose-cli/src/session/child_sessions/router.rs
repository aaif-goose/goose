//! Children of a router-acp session. Its delegates are router sessions in router-acp's own
//! state, not goose sessions, so they are read through router-acp's versioned read-only
//! `state-query` boundary — off the render path, on a timer.

use super::super::tool_calls::{CallStatus, ToolCall};
use super::view::{ChildRow, ChildStatus, LineKind, TranscriptLine};
use chrono::{DateTime, Utc};
use goose::providers::router_acp::{
    DelegateLogs, RouterDelegate, RouterDelegateLog, RouterStateSource,
};
use goose::utils::safe_truncate;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
/// Newest log entries read per delegate.
const RECENT_LOG: usize = 24;
const TASK_LINES: usize = 12;
const ACTIVITY_CHARS: usize = 120;

#[derive(Debug, Clone)]
pub enum Fetched {
    Pending,
    Ready(Arc<Vec<RouterDelegate>>),
    Failed(String),
}

/// What the poller reads: the parents, and how much of their delegates' logs.
#[derive(Debug, Clone, PartialEq)]
struct Targets {
    parents: Vec<String>,
    /// Delegates on screen, whose whole log is read.
    open: Vec<String>,
    /// Nothing is listing ended delegates.
    live_only: bool,
}

impl Targets {
    fn closed(root: &str) -> Self {
        Self {
            parents: vec![root.to_string()],
            open: Vec::new(),
            live_only: true,
        }
    }
}

/// Polls `state-query v1 delegates` in the background for the root router session and
/// every router session the navigator has descended into.
pub struct RouterChildren {
    root: String,
    targets: watch::Sender<Targets>,
    latest: Arc<Mutex<Fetched>>,
    _poller: Option<AbortOnDropHandle<()>>,
}

impl RouterChildren {
    pub fn start(source: anyhow::Result<RouterStateSource>, root: String) -> Self {
        let (targets, mut watched) = watch::channel(Targets::closed(&root));
        let source = match source {
            Ok(source) => source,
            Err(error) => {
                return Self {
                    root,
                    targets,
                    latest: Arc::new(Mutex::new(Fetched::Failed(error.to_string()))),
                    _poller: None,
                }
            }
        };
        let latest = Arc::new(Mutex::new(Fetched::Pending));
        let published = latest.clone();
        let poller = tokio::spawn(async move {
            loop {
                let targets = watched.borrow_and_update().clone();
                let logs = recent_logs(&targets.open, targets.live_only);
                let fetched = match source
                    .delegates(&targets.parents, &logs, QUERY_TIMEOUT)
                    .await
                {
                    Ok(delegates) => Fetched::Ready(Arc::new(delegates)),
                    Err(error) => Fetched::Failed(error.to_string()),
                };
                *published.lock().unwrap() = fetched;
                tokio::select! {
                    _ = tokio::time::sleep(POLL_INTERVAL) => {}
                    changed = watched.changed() => if changed.is_err() { break },
                }
            }
        });
        Self {
            root,
            targets,
            latest,
            _poller: Some(AbortOnDropHandle::new(poller)),
        }
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    /// Router sessions the navigator currently shows, below the root, and the child opened on
    /// its own; the poller queries them all and reads their whole logs.
    pub fn follow(&self, path: &[&str], child: Option<&str>) {
        let path = path.iter().map(|id| id.to_string());
        let mut open: Vec<String> = path.clone().collect();
        open.extend(child.map(str::to_string));
        open.dedup();
        self.retarget(Targets {
            parents: std::iter::once(self.root.clone()).chain(path).collect(),
            open,
            live_only: false,
        });
    }

    /// The navigator closed: back to the live rows.
    pub fn unfollow(&self) {
        self.retarget(Targets::closed(&self.root));
    }

    fn retarget(&self, targets: Targets) {
        self.targets.send_if_modified(|current| {
            let changed = *current != targets;
            if changed {
                *current = targets;
            }
            changed
        });
    }

    pub fn latest(&self) -> Fetched {
        self.latest.lock().unwrap().clone()
    }

    pub fn any_running(&self, now: DateTime<Utc>) -> bool {
        match self.latest() {
            Fetched::Ready(delegates) => delegates
                .iter()
                .any(|delegate| delegate_status(delegate, now) == ChildStatus::Running),
            _ => false,
        }
    }
}

/// Enough of each log to show what a delegate is doing, plus the whole log of `open` ones.
pub fn recent_logs(open: &[String], live_only: bool) -> DelegateLogs {
    DelegateLogs {
        recent: RECENT_LOG,
        whole: open.to_vec(),
        live_only,
    }
}

/// The rows the child dock shows under `root`: a planner work's latest session stands for it
/// and sessions a later one replaced (`ended`) are left out.
pub fn dock_rows(delegates: &[RouterDelegate], root: &str, now: DateTime<Utc>) -> Vec<ChildRow> {
    let mut rows: Vec<ChildRow> = Vec::new();
    for delegate in delegates.iter().filter(|d| d.parent_id() == Some(root)) {
        if delegate.state.as_deref() == Some("ended") {
            continue;
        }
        let label = delegate_label(delegate);
        rows.retain(|row| row.label != label);
        rows.push(delegate_row(delegate, label, now));
    }
    rows
}

pub fn rows_for(delegates: &[RouterDelegate], parent: &str, now: DateTime<Utc>) -> Vec<ChildRow> {
    delegates
        .iter()
        .filter(|delegate| delegate.parent_id() == Some(parent))
        .map(|delegate| delegate_row(delegate, delegate_label(delegate), now))
        .collect()
}

fn delegate_row(delegate: &RouterDelegate, label: String, now: DateTime<Utc>) -> ChildRow {
    let status = delegate_status(delegate, now);
    ChildRow {
        id: delegate.id.clone(),
        label,
        status,
        model: delegate
            .model
            .clone()
            .unwrap_or_else(|| "unknown model".to_string()),
        started_at: if status == ChildStatus::Running {
            delegate.turn_started_at.or(delegate.created_at)
        } else {
            None
        },
        activity: latest_activity(&delegate.log),
    }
}

pub fn delegate_label(delegate: &RouterDelegate) -> String {
    if let Some(work_id) = &delegate.work_id {
        return work_id.clone();
    }
    let work_id = delegate.log.iter().find_map(|entry| {
        (entry.kind == "delegate_task")
            .then(|| entry.detail.as_ref()?.get("work_id")?.as_str())
            .flatten()
    });
    match work_id {
        Some(work_id) => work_id.to_string(),
        None if delegate.title.is_empty() => "delegate".to_string(),
        None => delegate.title.clone(),
    }
}

pub fn delegate_status(delegate: &RouterDelegate, _now: DateTime<Utc>) -> ChildStatus {
    if let Some(state) = &delegate.state {
        return match state.as_str() {
            "running" => ChildStatus::Running,
            "admitted" => ChildStatus::Admitted,
            "paused" => ChildStatus::Paused,
            "allocating" | "interrupted" | "blocked" | "corrections" => ChildStatus::Stopped,
            "review-pending" | "accepted" | "finished" | "integrated" | "watching" | "retired"
            | "ended" => ChildStatus::Completed,
            _ => ChildStatus::Unknown,
        };
    }
    // Ordinary delegates expose their turn boundaries in the same read result.
    // A quiet turn remains running until the router records its response or failure.
    let last = delegate.log.iter().rev().find(|entry| {
        matches!(
            entry.kind.as_str(),
            "delegate_task" | "delegate_followup" | "agent_response" | "error"
        )
    });
    match last.map(|entry| entry.kind.as_str()) {
        Some("agent_response") => ChildStatus::Completed,
        Some("error") => ChildStatus::Failed,
        Some("delegate_task" | "delegate_followup") => ChildStatus::Running,
        _ if delegate.has_response => ChildStatus::Completed,
        _ => ChildStatus::Unknown,
    }
}

fn latest_activity(log: &[RouterDelegateLog]) -> String {
    let lines = transcript_lines(log);
    let latest = lines
        .iter()
        .rev()
        .find(|line| line.kind != LineKind::Heading && !line.text.trim().is_empty())
        .map(|line| {
            line.text
                .lines()
                .last()
                .unwrap_or_default()
                .trim()
                .to_string()
        })
        .unwrap_or_default();
    safe_truncate(&latest, ACTIVITY_CHARS)
}

/// The delegate's chronological log as a transcript: its task, its streamed text joined back
/// into paragraphs, its tool calls with their latest status, and its final response.
pub fn transcript_lines(log: &[RouterDelegateLog]) -> Vec<TranscriptLine> {
    transcript(log).0
}

/// `transcript_lines`, with the delegate's tool calls: one per tool-call line, in the order
/// those lines appear, so the n-th tool line is the n-th call.
pub fn transcript(log: &[RouterDelegateLog]) -> (Vec<TranscriptLine>, Vec<ToolCall>) {
    let mut calls: Vec<(usize, ToolCall)> = Vec::new();
    let mut lines: Vec<TranscriptLine> = Vec::new();
    let mut speaker: Option<&str> = None;
    let mut open_tool: Option<usize> = None;
    let mut heading = |lines: &mut Vec<TranscriptLine>, name: &'static str| {
        if speaker != Some(name) {
            if !lines.is_empty() {
                lines.push(line(LineKind::Body, String::new()));
            }
            lines.push(line(LineKind::Heading, name.to_string()));
            speaker = Some(name);
        }
    };
    for entry in log {
        match entry.kind.as_str() {
            "session_update" | "llm_request" | "llm_response" => {}
            // What the delegate was asked: its task, a parent's follow-up, or a message the
            // operator typed into it (`_router/delegate_message`).
            "delegate_task" | "delegate_followup" | "operator_message" => {
                open_tool = None;
                heading(&mut lines, "task");
                let text = detail_text(entry, "task")
                    .or_else(|| detail_text(entry, "message"))
                    .or_else(|| detail_text(entry, "text"))
                    .unwrap_or(&entry.summary);
                let task: Vec<&str> = text.lines().collect();
                for row in task.iter().take(TASK_LINES) {
                    lines.push(line(LineKind::Body, row.to_string()));
                }
                if task.len() > TASK_LINES {
                    lines.push(line(
                        LineKind::Tool,
                        format!("… {} more lines", task.len() - TASK_LINES),
                    ));
                }
            }
            "agent_progress" => {
                open_tool = None;
                heading(&mut lines, "assistant");
                match lines.last_mut() {
                    Some(last) if last.kind == LineKind::Body => last.text.push_str(&entry.summary),
                    _ => lines.push(line(LineKind::Body, entry.summary.clone())),
                }
            }
            "agent_response" => {
                open_tool = None;
                heading(&mut lines, "response");
                let text = detail_text(entry, "text").unwrap_or(&entry.summary);
                lines.push(line(LineKind::Body, text.to_string()));
            }
            "tool_call" => {
                heading(&mut lines, "assistant");
                let (title, status) = split_status(&entry.summary);
                match open_tool {
                    Some(index) if is_call_id(title) || tool_pending(&lines[index]) => {
                        let (previous, _) = split_tool_line(&lines[index].text);
                        let title = if is_call_id(title) {
                            previous.to_string()
                        } else {
                            title.to_string()
                        };
                        lines[index].text = tool_line(&title, status);
                        if let Some((_, call)) = calls.iter_mut().find(|(at, _)| *at == index) {
                            update_call(call, &title, status, entry);
                        }
                    }
                    _ => {
                        lines.push(line(LineKind::Tool, tool_line(title, status)));
                        open_tool = Some(lines.len() - 1);
                        let mut call = ToolCall {
                            id: format!("router-call-{}", calls.len()),
                            name: title.to_string(),
                            summary: title.to_string(),
                            kind: None,
                            arguments: None,
                            output: Vec::new(),
                            error: None,
                            status: CallStatus::Running,
                            notice: false,
                            group_kind: None,
                            children: Vec::new(),
                            match_ids: Vec::new(),
                        };
                        update_call(&mut call, title, status, entry);
                        calls.push((lines.len() - 1, call));
                    }
                }
                if matches!(status, Some("completed" | "failed")) {
                    open_tool = None;
                }
            }
            _ if !entry.summary.trim().is_empty() => {
                lines.push(line(
                    LineKind::Tool,
                    format!("· {}: {}", entry.kind, entry.summary),
                ));
            }
            _ => {}
        }
    }
    (lines, calls.into_iter().map(|(_, call)| call).collect())
}

/// One `tool_call` log entry's ACP update folded into its call: title, status, kind, input
/// and the text it returned.
fn update_call(call: &mut ToolCall, title: &str, status: Option<&str>, entry: &RouterDelegateLog) {
    call.name = title.to_string();
    call.summary = title.to_string();
    call.status = match status {
        Some("completed") => CallStatus::Done,
        Some("failed") => CallStatus::Failed,
        _ => CallStatus::Running,
    };
    let Some(update) = entry.detail.as_ref() else {
        return;
    };
    if let Some(kind) = update.get("kind").and_then(serde_json::Value::as_str) {
        call.kind = Some(kind.to_string());
    }
    if let Some(serde_json::Value::Object(input)) = update.get("rawInput") {
        call.arguments = Some(input.clone());
    }
    let text: Vec<String> = update
        .get("content")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|block| {
            block
                .pointer("/content/text")
                .or_else(|| block.get("text"))
                .and_then(serde_json::Value::as_str)
        })
        .flat_map(|text| text.lines().map(str::to_string).collect::<Vec<_>>())
        .collect();
    if !text.is_empty() {
        if call.status == CallStatus::Failed {
            call.error = Some(text.join("\n"));
        } else {
            call.output = text;
        }
    }
}

fn line(kind: LineKind, text: String) -> TranscriptLine {
    TranscriptLine { kind, text }
}

fn detail_text<'a>(entry: &'a RouterDelegateLog, field: &str) -> Option<&'a str> {
    entry.detail.as_ref()?.get(field)?.as_str()
}

/// router-acp logs a tool call as `<title or call id> [<status>]`.
fn split_status(summary: &str) -> (&str, Option<&str>) {
    match summary
        .trim_end()
        .strip_suffix(']')
        .and_then(|s| s.rsplit_once(" ["))
    {
        Some((title, status)) => (title.trim(), Some(status)),
        None => (summary.trim(), None),
    }
}

fn is_call_id(title: &str) -> bool {
    !title.contains(char::is_whitespace)
        && title.len() >= 12
        && title.contains(['_', '-'])
        && title.chars().any(|c| c.is_ascii_digit())
}

const TOOL_PREFIX: &str = "→ ";

fn tool_line(title: &str, status: Option<&str>) -> String {
    match status {
        Some(status) => format!("{TOOL_PREFIX}{title} · {status}"),
        None => format!("{TOOL_PREFIX}{title}"),
    }
}

fn split_tool_line(text: &str) -> (&str, Option<&str>) {
    let text = text.strip_prefix(TOOL_PREFIX).unwrap_or(text);
    match text.rsplit_once(" · ") {
        Some((title, status)) => (title, Some(status)),
        None => (text, None),
    }
}

fn tool_pending(line: &TranscriptLine) -> bool {
    split_tool_line(&line.text).1 == Some("pending")
}

#[cfg(test)]
mod tests {
    use super::*;
    use goose::providers::router_acp::parse_delegates;

    const ROOT: &str = "rtr-1577032920c1d25e7e70d2dee3929e87-d44e999c-0de3-4e9f-89be-48fb5eb668f4";

    fn captured() -> Vec<RouterDelegate> {
        parse_delegates(include_bytes!("testdata/router_delegates.json")).unwrap()
    }

    fn at(ts: &str) -> DateTime<Utc> {
        ts.parse().unwrap()
    }

    #[test]
    fn captured_delegates_become_rows_under_their_parent() {
        let delegates = captured();
        let rows = rows_for(&delegates, ROOT, at("2026-10-13T20:41:00Z"));

        let summary: Vec<(&str, ChildStatus)> = rows
            .iter()
            .map(|row| (row.label.as_str(), row.status))
            .collect();
        assert_eq!(
            summary,
            [
                ("admin-hub-counts-20261012", ChildStatus::Running),
                ("smokescreen-deterministic", ChildStatus::Running),
            ]
        );
        assert!(rows[1].activity.starts_with("→ P=/work/repo; for i in"));
        assert_eq!(rows[0].model, "opus[1m]");
        assert_eq!(rows[0].started_at, Some(at("2026-10-13T20:32:10Z")));
        let dock = dock_rows(&delegates, ROOT, at("2026-10-13T20:41:00Z"));
        assert_eq!(dock[0].model, rows[0].model);
        assert_eq!(dock[0].started_at, rows[0].started_at);
        assert!(rows_for(&delegates, &rows[0].id, at("2026-10-13T20:41:00Z")).is_empty());
    }

    #[test]
    fn silence_does_not_stop_a_delegate_without_a_response() {
        let delegates = captured();
        let rows = rows_for(&delegates, ROOT, at("2026-10-13T21:30:00Z"));
        assert!(rows.iter().all(|row| row.status == ChildStatus::Running));
    }

    #[test]
    fn captured_log_reads_as_a_transcript() {
        let delegates = captured();
        let lines: Vec<(LineKind, String)> = transcript_lines(&delegates[1].log)
            .into_iter()
            .map(|line| (line.kind, line.text))
            .collect();

        assert_eq!(lines[0], (LineKind::Heading, "task".to_string()));
        assert_eq!(
            lines[1],
            (
                LineKind::Body,
                "[router-acp planner role: implement-work]".to_string()
            )
        );
        let assistant = lines
            .iter()
            .position(|line| *line == (LineKind::Heading, "assistant".to_string()))
            .unwrap();
        assert_eq!(
            lines[assistant + 1..],
            [
                (
                    LineKind::Tool,
                    "→ toolu_01EbpFS2J6Rhzzzp2gLz1KXR · completed".to_string()
                ),
                (
                    LineKind::Body,
                    "Pushed `b4141188f`. Waiting for the Buildkite branch build.".to_string()
                ),
                (
                    LineKind::Tool,
                    format!(
                        "→ {} · running",
                        split_status(&delegates[1].log[18].summary).0
                    )
                ),
                (
                    LineKind::Tool,
                    format!(
                        "→ {} · in_progress",
                        split_status(&delegates[1].log[20].summary).0
                    )
                ),
            ]
        );
    }

    #[test]
    fn responses_complete_a_delegate_and_errors_fail_it() {
        let entry = |kind: &str, summary: &str| RouterDelegateLog {
            ts: Some(at("2026-10-13T20:00:00Z")),
            kind: kind.to_string(),
            role: "agent".to_string(),
            summary: summary.to_string(),
            detail: (kind == "agent_response")
                .then(|| serde_json::json!({"text": "All checks pass.\nReady for review."})),
        };
        let mut delegate = captured().remove(0);
        delegate.log = vec![
            entry("delegate_task", "Fix it"),
            entry("agent_response", ""),
        ];
        delegate.has_response = true;
        let now = at("2026-10-13T20:00:30Z");
        assert_eq!(delegate_status(&delegate, now), ChildStatus::Completed);
        assert_eq!(latest_activity(&delegate.log), "Ready for review.");

        delegate.log.push(entry("error", "delegated prompt failed"));
        assert_eq!(delegate_status(&delegate, now), ChildStatus::Failed);
        delegate.log.push(entry("delegate_followup", "Continue"));
        assert_eq!(delegate_status(&delegate, now), ChildStatus::Running);
        delegate.log.clear();
        delegate.has_response = false;
        assert_eq!(delegate_status(&delegate, now), ChildStatus::Unknown);
    }

    #[test]
    fn nested_delegates_are_found_by_their_parent() {
        let mut delegates = captured();
        let parent = delegates[0].id.clone();
        delegates[1].id = format!("{parent}::delegate-nested");
        delegates[1].routing = None;
        let now = at("2026-10-13T20:41:00Z");
        assert_eq!(rows_for(&delegates, ROOT, now).len(), 1);
        let nested = rows_for(&delegates, &parent, now);
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0].id, format!("{parent}::delegate-nested"));
    }

    fn worker(id: &str, work_id: &str, state: &str) -> RouterDelegate {
        parse_delegates(
            serde_json::json!({"version": 1, "command": "delegates", "data": {"children": [{
                "id": format!("{ROOT}::delegate-{id}"),
                "title": "[router-acp planner role: implement-work] Policy identity...",
                "workId": work_id,
                "state": state,
                "routing": {"parent": ROOT},
                "log": [],
            }]}})
            .to_string()
            .as_bytes(),
        )
        .unwrap()
        .remove(0)
    }

    #[test]
    fn router_lifecycle_state_and_work_id_win_over_log_recency() {
        let long_ago = at("2020-01-01T00:00:00Z");
        let running = worker("a", "lead-magnets", "running");
        assert_eq!(delegate_label(&running), "lead-magnets");
        assert_eq!(delegate_status(&running, long_ago), ChildStatus::Running);
        assert_eq!(
            delegate_status(&worker("b", "x", "review-pending"), long_ago),
            ChildStatus::Completed
        );
        assert_eq!(
            delegate_status(&worker("c", "x", "interrupted"), long_ago),
            ChildStatus::Stopped
        );
    }

    #[test]
    fn admission_does_not_run_a_clock_and_resume_uses_the_new_turn_in_both_views() {
        let now = at("2026-12-15T14:23:00Z");
        let mut guide = worker("old", "guide", "admitted");
        guide.created_at = Some(at("2026-12-13T00:08:34Z"));
        guide.log = captured().remove(0).log;
        let mut resumed = worker("other", "followup", "running");
        resumed.created_at = guide.created_at;
        let start = at("2026-12-15T14:20:00Z");
        resumed.turn_started_at = Some(start);
        let delegates = [guide, worker("paused", "waiting", "paused"), resumed];
        for rows in [
            dock_rows(&delegates, ROOT, now),
            rows_for(&delegates, ROOT, now),
        ] {
            assert_eq!(rows[0].status, ChildStatus::Admitted);
            assert_eq!(rows[0].started_at, None);
            assert_eq!(rows[1].status, ChildStatus::Paused);
            assert_eq!(rows[1].started_at, None);
            assert_eq!(rows[2].status, ChildStatus::Running);
            assert_eq!(rows[2].started_at, Some(start));
        }
    }

    #[test]
    fn dock_rows_keep_each_works_latest_session() {
        let delegates = vec![
            worker("1", "rhythm-training", "ended"),
            worker("2", "rhythm-training", "running"),
            worker("3", "lead-magnets", "review-pending"),
        ];
        let rows = dock_rows(&delegates, ROOT, at("2020-01-01T00:00:00Z"));
        let shown: Vec<_> = rows.iter().map(|r| (r.label.as_str(), r.status)).collect();
        assert_eq!(
            shown,
            [
                ("rhythm-training", ChildStatus::Running),
                ("lead-magnets", ChildStatus::Completed)
            ]
        );
        assert!(dock_rows(&delegates, "another-session", at("2020-01-01T00:00:00Z")).is_empty());
    }
}
