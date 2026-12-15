//! SQLite-backed router state and observability.
//!
//! Replaces the former `sessions.json`. Two tables:
//!
//! * `sessions` — one row per router session with everything the JSON file
//!   held (pin, cwd, title, routing decision + weights, timestamps) plus
//!   `parent_session_id` (set for delegated sub-agent sessions so the
//!   planning/sub-agent/review structure is a tree), `prior_session_id` (set
//!   by a mid-session model switch to the downstream session bound before it,
//!   tracing the switch lineage), an optional `run_label` for grouping related
//!   sessions, and running token/context counters.
//! * `session_log` — every ACP interaction (user prompt, model response,
//!   tool call, permission/fs/terminal callback, router notice) with a token
//!   count; each insert also increments the owning session's counters.
//!
//! Retention: sessions (and their logs) older than the `history` window are
//! pruned in small batches by the elected maintenance worker
//! (`crate::maintenance`), which also reclaims free pages and checkpoints the
//! WAL. Writes never prune inline.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};

use crate::state_layout::{
    SessionHome, ShardTag, StateLayout, canonical_cwd, home_of, tag_for_cwd, tagged_session_id,
};

/// How long a write waits for another router process to release the
/// shared database. Many routers share one file on a workstation.
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(30);
/// Streaming rows are written together once this many are queued...
const LOG_BATCH_ROWS: usize = 256;
/// ...or once the oldest queued row is this old.
const LOG_FLUSH_WINDOW: Duration = Duration::from_millis(500);
/// A flush that may defer waits this long for the lock. It runs under the
/// process-wide state mutex, so a long wait would stall every state access.
pub(crate) const DEFERRABLE_BUSY_WAIT: Duration = Duration::from_millis(200);
/// After a busy flush, chunks stop retrying inline for this long.
const FLUSH_BACKOFF: Duration = Duration::from_secs(1);
/// Past this many queued rows the oldest are dropped, bounding memory.
const LOG_QUEUE_CAP: usize = 50_000;
/// Deferral and drop warnings repeat at most this often.
const WARN_EVERY: Duration = Duration::from_secs(30);

/// Retention policy: sessions idle longer than `max_age` are pruned.
#[derive(Debug, Clone, Copy)]
pub struct Retention {
    pub max_age: Duration,
}

impl Retention {
    /// Epoch seconds before which an idle session is expired.
    pub fn cutoff(&self, now: u64) -> i64 {
        now.saturating_sub(self.max_age.as_secs()) as i64
    }
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            max_age: Duration::from_secs(30 * 24 * 60 * 60),
        }
    }
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A persisted router session row.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
pub struct PersistedSession {
    pub agent: String,
    pub model: String,
    pub downstream_session_id: String,
    pub cwd: PathBuf,
    pub additional_directories: Vec<PathBuf>,
    pub title: Option<String>,
    /// Full routing decision (strategy, candidate, weights, class,
    /// complexity, skipped, cordons) — the `_meta.router_acp` payload.
    pub routing: Option<serde_json::Value>,
    /// Native downstream session configuration checkpoint, used to restore a
    /// provider session after the router restarts.
    pub session_config: Option<serde_json::Value>,
    /// Router session id of the parent, for delegated sub-agent sessions.
    pub parent_session_id: Option<String>,
    /// The downstream session id this router session was pinned to *before*
    /// its most recent mid-session model switch (set by `switch_pin`). Traces
    /// the switch lineage; `None` for sessions that never switched.
    pub prior_session_id: Option<String>,
    /// `primary` (a normal pinned session) or `delegate` (a sub-agent
    /// spawned via `delegate_task`).
    pub kind: String,
    /// Optional grouping label (`[router: label=…]`) shared by
    /// related sessions.
    pub run_label: Option<String>,
    pub created_at: Option<u64>,
    pub updated_at: Option<u64>,
    /// Running token counters, incremented as `session_log` rows land.
    pub tokens_input: u64,
    pub tokens_output: u64,
    pub tokens_total: u64,
    /// Latest reported context-window usage (from `usage_update`).
    pub context_used: u64,
    /// Cache-read / cache-write token counters (populated only when the
    /// adapter reports them via `unstable_end_turn_token_usage`; 0 otherwise).
    /// Cache reads dominate the real cost of long sessions, so hiding them
    /// made `tokens_input` useless for cost analysis.
    pub tokens_cache_read: u64,
    pub tokens_cache_write: u64,
    /// Authoritative cumulative cost in USD, as reported by the adapter's
    /// `usage_update.cost` (max seen). 0 if the adapter reports no cost.
    pub cost_usd: f64,
    /// True when `cost_usd` was synthesized from token counts and configured
    /// `pricing` (adapters other than claude report no cost of their own)
    /// rather than reported by the adapter.
    pub cost_estimated: bool,
    /// API-equivalent cost accumulated from interposed provider requests.
    /// Separate from adapter turn cost to avoid mixing granularities.
    pub llm_request_cost_usd: f64,
    pub llm_requests_total: u64,
    /// Count of native (adapter built-in) sub-agent tool calls seen in a
    /// session told to use only the router's `delegate_task` — each one
    /// bypassed router delegation.
    pub native_subagent_calls: u64,
    /// Number of ordinary delegation directives injected into downstream model
    /// sessions. Detailed candidate/scope data remains in `session_log`.
    pub delegation_directive_injections: u64,
    /// Accumulated model compute time (prompt-sent → response), in ms —
    /// excludes user idle time between turns (unlike updated_at − created_at).
    pub compute_ms: u64,
    /// Git branch / HEAD sha of `cwd` at pin time, for joining a run to its CI
    /// or merge outcome later. `None` when cwd isn't a git repo.
    pub git_branch: Option<String>,
    pub git_sha: Option<String>,
}

/// One `session_log` row: a single ACP interaction.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LogEntry {
    /// Unix timestamp when the router recorded this interaction.
    pub ts: Option<i64>,
    /// `user_prompt`, `agent_response`, `agent_thought`, `tool_call`,
    /// `permission`, `fs_read`, `fs_write`, `terminal`, `router_notice`, …
    pub kind: String,
    /// `user`, `agent`, `router`, `tool`, `client`.
    pub role: String,
    /// Short human-readable summary/content.
    pub summary: String,
    /// Optional structured detail (raw params/result).
    pub detail: Option<serde_json::Value>,
    pub tokens_input: u64,
    pub tokens_output: u64,
    /// Cache-read / cache-write tokens for this turn (0 when the adapter
    /// doesn't report them).
    pub tokens_cache_read: u64,
    pub tokens_cache_write: u64,
    /// True when token counts are estimated (protocol gave none).
    pub tokens_estimated: bool,
    /// The candidate (`agent/model`) that produced this row, for per-turn
    /// model attribution across mid-session switches (set on
    /// `agent_response` rows).
    pub model: Option<String>,
}

/// Insert payload for one interposed provider request.
#[derive(Debug, Clone)]
pub struct LlmRequestStart {
    pub request_id: String,
    pub router_session_id: String,
    pub parent_router_session_id: Option<String>,
    pub agent: String,
    pub protocol: String,
    pub endpoint: String,
    pub pinned_model: String,
    pub model: String,
    pub routing_reason: String,
    pub routing_event: String,
    pub estimated_input_tokens: u64,
}

/// Provider-reported usage extracted from JSON or SSE.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LlmRequestUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// OpenAI input counts include cached tokens; Anthropic reports cache
    /// buckets separately. This flag prevents cost double-counting.
    pub input_includes_cache: bool,
}

/// Version for the supported read-only state-query JSON contract.
pub const STATE_QUERY_VERSION: u32 = 1;

/// Router-owned state boundary. Every caller opens state through this type:
/// it routes each session id to the legacy file or its cwd shard
/// (`crate::state_layout`) and fans aggregate reads out across every file,
/// so neither callers nor hosts see the layout.
pub struct StateStore {
    layout: StateLayout,
    retention: Retention,
    readonly: bool,
    legacy: StateFile,
    /// Shards this process has opened, by tag. Opened lazily, kept open.
    shards: RefCell<BTreeMap<ShardTag, StateFile>>,
    /// Parsed planner runs, newest use first, valid only at their own revision.
    planner_runs: RefCell<VecDeque<(String, Arc<crate::planner_workflow::PlannerRun>)>>,
}

const CACHED_PLANNER_RUNS: usize = 4;

impl std::fmt::Debug for StateStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateStore")
            .field("layout", &self.layout)
            .field("retention", &self.retention)
            .finish_non_exhaustive()
    }
}

impl StateStore {
    /// Open durable state for router reads and writes. Every id resolves by
    /// its shape: legacy `rtr-<uuid>` ids in `path`, tagged ids in shards.
    pub fn load(path: &Path, retention: Retention) -> Self {
        Self::try_load(path, retention)
            .unwrap_or_else(|err| panic!("cannot open state DB at {}: {err}", path.display()))
    }

    pub fn try_load(path: &Path, retention: Retention) -> rusqlite::Result<Self> {
        let store = Self::with_legacy(
            path,
            retention,
            false,
            StateFile::try_load(path, retention)?,
        );
        store.reconcile_planner_wakes();
        Ok(store)
    }

    /// True only when no router has created state at `path` yet: the legacy
    /// file and the shards directory are both definitively missing (or the
    /// directory holds no shard). Any other I/O answer, such as a permission
    /// error, is not absence, so the caller's open reports it.
    pub fn state_absent(path: &Path) -> bool {
        let layout = StateLayout::new(path);
        let missing = |p: &Path| matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
        if !missing(&layout.legacy_path) {
            return false;
        }
        match std::fs::read_dir(&layout.shards_dir) {
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            Ok(_) => layout.list_shards().is_empty(),
        }
    }

    /// Open existing state for query-only inspection. This deliberately
    /// skips schema setup, legacy import, log flushing, and maintenance, and
    /// never creates a shard.
    pub fn open_readonly(path: &Path, retention: Retention) -> rusqlite::Result<Self> {
        let conn = StateFile::open_readonly_conn(path)?;
        Ok(Self::with_legacy(
            path,
            retention,
            true,
            StateFile::from_connection(conn, retention),
        ))
    }

    fn with_legacy(path: &Path, retention: Retention, readonly: bool, legacy: StateFile) -> Self {
        Self {
            layout: StateLayout::new(path),
            retention,
            readonly,
            legacy,
            shards: RefCell::default(),
            planner_runs: RefCell::default(),
        }
    }

    /// The legacy database path, which anchors the whole layout.
    pub fn path(&self) -> &Path {
        &self.layout.legacy_path
    }

    pub fn retention(&self) -> Retention {
        self.retention
    }

    pub(crate) fn open_conn(path: &Path) -> rusqlite::Result<Connection> {
        StateFile::open_conn(path)
    }

    /// Mint the id for a new session started in `cwd`, creating the
    /// checkout's shard or verifying that the existing one was created for
    /// the same directory.
    pub fn new_session_id(&self, cwd: &Path) -> rusqlite::Result<String> {
        let tag = tag_for_cwd(cwd);
        let cwd = canonical_cwd(cwd);
        let mut shards = self.shards.borrow_mut();
        match shards.get(&tag) {
            Some(file) => file.verify_shard(&tag, Some(&cwd))?,
            None => {
                let file = StateFile::try_load_shard(
                    &self.layout.shard_path(&tag),
                    &tag,
                    Some(&cwd),
                    self.retention,
                )?;
                shards.insert(tag.clone(), file);
            }
        }
        Ok(tagged_session_id(&tag))
    }

    /// Open `tag`'s shard if it exists on disk. `false` when it does not:
    /// only `new_session_id` creates shards.
    fn open_shard(&self, tag: &ShardTag) -> rusqlite::Result<bool> {
        if self.shards.borrow().contains_key(tag) {
            return Ok(true);
        }
        let path = self.layout.shard_path(tag);
        if !path.exists() {
            return Ok(false);
        }
        let file = if self.readonly {
            StateFile::open_readonly_shard(&path, tag, self.retention)?
        } else {
            StateFile::try_load_shard(&path, tag, None, self.retention)?
        };
        self.shards.borrow_mut().insert(tag.clone(), file);
        Ok(true)
    }

    /// Run `f` on the file that holds `router_session_id`. `None` when the
    /// id names a shard that does not exist.
    fn with_file<R>(
        &self,
        router_session_id: &str,
        f: impl FnOnce(&StateFile) -> R,
    ) -> rusqlite::Result<Option<R>> {
        match home_of(router_session_id) {
            SessionHome::Legacy => Ok(Some(f(&self.legacy))),
            SessionHome::Shard(tag) => {
                if !self.open_shard(&tag)? {
                    return Ok(None);
                }
                Ok(Some(f(&self.shards.borrow()[&tag])))
            }
        }
    }

    /// `with_file` for writes whose failure the caller does not handle.
    fn write_to(&self, router_session_id: &str, f: impl FnOnce(&StateFile)) {
        match self.with_file(router_session_id, f) {
            Ok(Some(())) => {}
            Ok(None) => tracing::debug!(
                session = router_session_id,
                "state shard missing; write skipped"
            ),
            Err(err) => tracing::warn!(
                %err,
                session = router_session_id,
                "state shard unavailable; write skipped"
            ),
        }
    }

    /// Run `f` on the legacy file and then on every shard on disk, opening
    /// the ones this process has not touched yet. An unreadable shard is
    /// skipped with a warning so one bad file cannot hide every session.
    fn each_file(
        &self,
        mut f: impl FnMut(&StateFile) -> rusqlite::Result<()>,
    ) -> rusqlite::Result<()> {
        f(&self.legacy)?;
        for tag in self.layout.list_shards() {
            if let Err(err) = self.open_shard(&tag) {
                tracing::warn!(%err, shard = %tag, "skipping unreadable state shard");
            }
        }
        for file in self.shards.borrow().values() {
            f(file)?;
        }
        Ok(())
    }

    /// The legacy file and every shard this process already has open.
    fn each_open_file(&self, mut f: impl FnMut(&StateFile)) {
        f(&self.legacy);
        for file in self.shards.borrow().values() {
            f(file);
        }
    }

    pub fn session_metadata(&self, router_session_id: &str) -> Option<SessionRecord> {
        self.get(router_session_id).map(|session| SessionRecord {
            router_session_id: router_session_id.to_string(),
            session,
        })
    }

    /// Delegate-panel rows for every requested parent. Each file holding a
    /// parent gets one child query and one log query, never one per child.
    pub fn delegate_children(
        &self,
        parent_session_ids: &[String],
        logs: &DelegateLogs,
    ) -> rusqlite::Result<Vec<DelegateSession>> {
        let mut by_home: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for id in parent_session_ids {
            let home = match home_of(id) {
                SessionHome::Legacy => String::new(),
                SessionHome::Shard(tag) => tag.to_string(),
            };
            by_home.entry(home).or_default().push(id.clone());
        }
        let mut children = Vec::new();
        for ids in by_home.values() {
            if let Some(found) =
                self.with_file(&ids[0], |file| file.delegate_children(ids, logs))?
            {
                children.extend(found?);
            }
        }
        children.sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));
        Ok(children)
    }

    pub fn selected_logs(
        &self,
        router_session_id: &str,
        limit: usize,
        kind: Option<&str>,
    ) -> rusqlite::Result<Vec<LogEntry>> {
        Ok(self
            .with_file(router_session_id, |file| {
                file.selected_logs(router_session_id, limit, kind)
            })?
            .transpose()?
            .unwrap_or_default())
    }

    pub fn transcript(
        &self,
        router_session_id: &str,
        limit: usize,
    ) -> rusqlite::Result<Vec<LogEntry>> {
        self.selected_logs(router_session_id, limit, None)
    }

    /// Explicit parent status reads retrieve recent conclusions without replaying
    /// the old conversation into a replacement parent's prompt.
    pub fn parent_activity(&self, sid: &str, since_ms: i64) -> Result<serde_json::Value, String> {
        self.with_file(sid, |file| file.parent_activity(sid, since_ms))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "parent history is unavailable".to_string())?
            .map_err(|e| e.to_string())
    }

    pub fn analytics(&self, range: AnalyticsRange) -> rusqlite::Result<AnalyticsReport> {
        if range
            .from_sec
            .is_some_and(|from| range.to_end_sec.is_some_and(|to| from > to))
        {
            return Err(rusqlite::Error::InvalidParameterName(
                "from_sec must not exceed to_end_sec".into(),
            ));
        }
        let mut report = AnalyticsReport {
            sessions: Vec::new(),
            daily: Vec::new(),
            llm_requests: Vec::new(),
        };
        let mut daily = BTreeMap::new();
        self.each_file(|file| file.analytics_into(range, &mut report, &mut daily))?;
        report
            .sessions
            .sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));
        report.daily = daily.into_values().collect();
        report
            .llm_requests
            .sort_by_key(|request| request.started_at);
        Ok(report)
    }

    /// v1 health: byte counts summed over the legacy file and every shard;
    /// path, auto_vacuum, and the maintenance row describe the legacy file.
    pub fn health(&self) -> rusqlite::Result<StateHealth> {
        let mut health = self.legacy.health(self.path(), self.retention)?;
        health.db_bytes = 0;
        health.wal_bytes = 0;
        health.freelist_bytes = 0;
        self.each_file(|file| {
            let path = file.conn.path().map(PathBuf::from).unwrap_or_default();
            health.db_bytes += file_len(&path);
            health.wal_bytes += file_len(&wal_path(&path));
            health.freelist_bytes += file.freelist_bytes()?;
            Ok(())
        })?;
        Ok(health)
    }

    pub fn delegation_report(&self, limit: usize) -> DelegationReport {
        let all = self.all();
        let mut children: std::collections::HashMap<String, Vec<_>> =
            std::collections::HashMap::new();
        for (id, session) in &all {
            if let Some(parent) = &session.parent_session_id {
                children
                    .entry(parent.clone())
                    .or_default()
                    .push((id.clone(), session.clone()));
            }
        }
        let prompted: Vec<_> = all
            .iter()
            .filter(|(_, session)| {
                session.kind == "primary" && session.delegation_directive_injections > 0
            })
            .collect();
        let effective_cost = |session: &PersistedSession| {
            if session.llm_requests_total > 0 && session.llm_request_cost_usd > 0.0 {
                session.llm_request_cost_usd
            } else {
                session.cost_usd
            }
        };
        let adopted = prompted
            .iter()
            .filter(|(id, _)| children.get(id).is_some_and(|kids| !kids.is_empty()))
            .count() as u64;
        let directive_injections = prompted
            .iter()
            .map(|(_, s)| s.delegation_directive_injections)
            .sum();
        let native_bypass_calls = prompted.iter().map(|(_, s)| s.native_subagent_calls).sum();
        let parent_cost_usd = prompted.iter().map(|(_, s)| effective_cost(s)).sum();
        let delegate_cost_usd = prompted
            .iter()
            .flat_map(|(id, _)| children.get(id).into_iter().flatten())
            .map(|(_, s)| effective_cost(s))
            .sum();
        let sessions = prompted
            .iter()
            .take(limit.max(1))
            .map(|(id, s)| DelegationSessionReport {
                router_session_id: (*id).clone(),
                agent: s.agent.clone(),
                model: s.model.clone(),
                directive_injections: s.delegation_directive_injections,
                delegates: children.get(id).map_or(0, Vec::len) as u64,
                native_bypass_calls: s.native_subagent_calls,
            })
            .collect();
        DelegationReport {
            prompted_sessions: prompted.len() as u64,
            sessions_that_delegated: adopted,
            directive_injections,
            native_bypass_calls,
            parent_cost_usd,
            delegate_cost_usd,
            total_cost_usd: parent_cost_usd + delegate_cost_usd,
            sessions,
        }
    }

    pub fn get(&self, router_session_id: &str) -> Option<PersistedSession> {
        self.with_file(router_session_id, |file| file.get(router_session_id))
            .ok()
            .flatten()
            .flatten()
    }

    /// Every session in every file, newest activity first.
    pub fn all(&self) -> Vec<(String, PersistedSession)> {
        let mut out = Vec::new();
        let _ = self.each_file(|file| {
            out.extend(file.all());
            Ok(())
        });
        out.sort_by_key(|(_, session)| std::cmp::Reverse(session.updated_at));
        out
    }

    pub fn iter(&self) -> impl Iterator<Item = (String, PersistedSession)> {
        self.all().into_iter()
    }

    /// Router session id for a provider session id, searched across the
    /// legacy file and every shard. `agent: None` matches any agent.
    pub fn find_by_downstream(
        &self,
        agent: Option<&str>,
        downstream_session_id: &str,
    ) -> Option<String> {
        let mut found = None;
        let _ = self.each_file(|file| {
            if found.is_none() {
                found = file.find_by_downstream(agent, downstream_session_id);
            }
            Ok(())
        });
        found
    }

    pub fn upsert(&self, router_session_id: String, session: PersistedSession) {
        if let Err(err) = self.upsert_checked(router_session_id, session) {
            tracing::error!(%err, "failed to upsert session");
        }
    }

    pub fn upsert_checked(
        &self,
        router_session_id: String,
        session: PersistedSession,
    ) -> rusqlite::Result<()> {
        let home = router_session_id.clone();
        self.with_file(&home, |file| {
            file.upsert_checked(router_session_id, session)
        })?
        .unwrap_or_else(|| Err(missing_shard(&home)))
    }

    pub fn set_session_config(
        &self,
        router_session_id: &str,
        value: &serde_json::Value,
    ) -> rusqlite::Result<()> {
        self.with_file(router_session_id, |file| {
            file.set_session_config(router_session_id, value)
        })?
        .unwrap_or_else(|| Err(missing_shard(router_session_id)))
    }

    pub fn set_title(&self, router_session_id: &str, title: &str) {
        self.write_to(router_session_id, |file| {
            file.set_title(router_session_id, title)
        });
    }

    pub fn touch(&self, router_session_id: &str) {
        self.write_to(router_session_id, |file| file.touch(router_session_id));
    }

    pub fn remove(&self, router_session_id: &str) -> Option<PersistedSession> {
        self.planner_runs
            .borrow_mut()
            .retain(|(id, _)| id != router_session_id);
        self.with_file(router_session_id, |file| file.remove(router_session_id))
            .ok()
            .flatten()
            .flatten()
    }

    /// Planner runs stay with their parent session. Workspace claims and wake
    /// delivery live in the legacy control database because they are box-wide.
    pub fn planner_run(&self, sid: &str) -> Result<Option<(u64, serde_json::Value)>, String> {
        self.with_file(sid, |file| file.planner_run(sid))
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()))
    }

    /// Read current parent call receipts without resuming or mutating its owner.
    pub fn parent_operations(
        &self,
        sid: &str,
        min_revision: u64,
    ) -> Result<serde_json::Value, String> {
        self.with_file(sid, |file| file.parent_operations(sid, min_revision))
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()))
    }

    /// The stored revision of `sid`'s planner run, without reading its document.
    pub fn planner_revision(&self, sid: &str) -> Result<Option<u64>, String> {
        self.with_file(sid, |file| file.planner_revision(sid))
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()))
    }

    pub(crate) fn cached_planner_run(
        &self,
        sid: &str,
        revision: u64,
    ) -> Option<Arc<crate::planner_workflow::PlannerRun>> {
        self.planner_runs
            .borrow()
            .iter()
            .find(|(id, run)| id == sid && run.revision == revision)
            .map(|(_, run)| run.clone())
    }

    /// Keep the parsed run of the few sessions in use.
    pub(crate) fn cache_planner_run(
        &self,
        sid: &str,
        run: Arc<crate::planner_workflow::PlannerRun>,
    ) {
        let mut runs = self.planner_runs.borrow_mut();
        runs.retain(|(id, _)| id != sid);
        runs.push_front((sid.to_string(), run));
        runs.truncate(CACHED_PLANNER_RUNS);
    }

    /// One `send-input` document of a session without a planner run
    /// (`crate::session_input`), with its revision.
    pub fn session_input(
        &self,
        sid: &str,
        input_id: &str,
    ) -> Result<Option<(u64, serde_json::Value)>, String> {
        self.with_file(sid, |file| file.session_input(sid, input_id))
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()))
    }

    /// The delegates of `parent` (`<parent>::delegate-…`) with an unresolved
    /// `send-input` document. Delegates live in their parent's file.
    pub fn delegate_input_sessions(&self, parent: &str) -> Result<Vec<String>, String> {
        self.with_file(parent, |file| file.delegate_input_sessions(parent))
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(parent).to_string()))
    }

    /// Every `send-input` document of a session, oldest first.
    pub fn session_inputs(
        &self,
        sid: &str,
    ) -> Result<Vec<(String, u64, serde_json::Value)>, String> {
        self.with_file(sid, |file| file.session_inputs(sid))
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()))
    }

    /// Optimistically save one `send-input` document in the session's shard.
    pub fn save_session_input(
        &self,
        sid: &str,
        input_id: &str,
        expected: u64,
        document: &serde_json::Value,
    ) -> Result<u64, String> {
        self.with_file(sid, |file| {
            file.save_session_input(sid, input_id, expected, document)
        })
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| Err(missing_shard(sid).to_string()))
    }

    /// Every planner run stored beside `sid`'s: the same checkout's shard
    /// (or the legacy file for a legacy id).
    pub fn planner_run_ids_beside(&self, sid: &str) -> Result<Vec<String>, String> {
        self.with_file(sid, |file| file.planner_run_ids())
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()))
    }

    /// Optimistically save one planner document in its parent session shard.
    pub fn save_planner_run(
        &self,
        sid: &str,
        expected: u64,
        document: &serde_json::Value,
    ) -> Result<u64, String> {
        self.with_file(sid, |file| file.save_planner_run(sid, expected, document))
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()))
    }

    /// Save a planner revision and durably stage its hook wakes. The legacy
    /// journal prevents a process crash between the shard commit and hook
    /// outbox delivery from losing a wake. Outbox polling reconciles any
    /// staged wake with an atomic shard-side save receipt.
    pub fn save_planner_run_with_wakes(
        &self,
        sid: &str,
        expected: u64,
        document: &impl serde::Serialize,
        events: &[String],
    ) -> Result<u64, String> {
        let revision = expected + 1;
        let save_id = uuid::Uuid::new_v4().to_string();
        self.legacy
            .prepare_planner_wakes(sid, revision, &save_id, events)?;
        let saved = self
            .with_file(sid, |file| {
                file.save_planner_run_with_receipt(
                    sid,
                    expected,
                    document,
                    if events.is_empty() { "" } else { &save_id },
                )
            })
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()));
        let revision = match saved {
            Ok(revision) => revision,
            Err(error) => {
                let _ = self.legacy.discard_planner_wakes(sid, &save_id);
                return Err(error);
            }
        };
        self.pending_planner_wakes(sid)?;
        Ok(revision)
    }

    /// Materialize staged wake events only after the shard contains the
    /// matching save receipt. This is also called by outbox polling
    /// to recover a router process interrupted after the shard commit.
    pub fn pending_planner_wakes(&self, sid: &str) -> Result<(), String> {
        let (revision, receipts) = self
            .with_file(sid, |file| file.planner_wake_receipts(sid))
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()))?;
        self.legacy
            .materialize_planner_wakes(sid, revision, &receipts)?;
        self.with_file(sid, |file| {
            file.remove_planner_wake_receipts(sid, &receipts)
        })
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| Err(missing_shard(sid).to_string()))
    }

    fn reconcile_planner_wakes(&self) {
        for sid in self.legacy.pending_planner_wake_sessions() {
            if let Err(error) = self.pending_planner_wakes(&sid) {
                tracing::warn!(%error, session = sid, "planner wake reconciliation deferred");
            }
        }
        for sid in self.legacy.pending_planner_cleanup_sessions() {
            let absent = self.with_file(&sid, |file| {
                file.planner_run(&sid)
                    .map(|run| run.is_none() && file.get(&sid).is_none())
            });
            if matches!(absent, Ok(Some(Ok(true))))
                && let Err(error) = self.legacy.finish_planner_cleanup(&sid)
            {
                tracing::warn!(%error, session = sid, "planner cleanup deferred");
            }
        }
    }

    /// A workspace may be used by only one durable assignment across every
    /// checkout shard, so claims always go through the legacy control DB.
    pub fn claim_planner_workspace(
        &self,
        path: &Path,
        sid: &str,
        work_id: &str,
        lease: &str,
    ) -> Result<(), String> {
        self.reconcile_planner_wakes();
        let error = match self
            .legacy
            .claim_planner_workspace(path, sid, work_id, lease)
        {
            Err(error) if error.contains("held by another") => error,
            result => return result,
        };
        // A new coordinator inherits a worktree whose holder can no longer use
        // it: the holder's attempt has no live owner, or ended in a run that is
        // no longer running.
        let Some((holder, holder_work)) = self.legacy.planner_workspace_holder(path)? else {
            return Err(error);
        };
        if holder == sid || !self.planner_claim_stale(&holder, &holder_work) {
            return Err(error);
        }
        self.legacy
            .release_planner_workspace(path, &holder, &holder_work)?;
        tracing::info!(
            path = %path.display(),
            from = %holder,
            to = %sid,
            work_id,
            "planner workspace claim taken over from a stale session"
        );
        self.legacy
            .claim_planner_workspace(path, sid, work_id, lease)
    }

    fn planner_claim_stale(&self, holder: &str, work_id: &str) -> bool {
        let document = match self.planner_run(holder) {
            Ok(Some((_, document))) => document,
            // Removing a run releases its claims; one without a run is unknown.
            Ok(None) | Err(_) => return false,
        };
        let status = document.get("status").and_then(serde_json::Value::as_str);
        let running = status == Some("running");
        let work_pointer = format!("/works/{}", work_id.replace('~', "~0").replace('/', "~1"));
        // Adoption moves every work into the adopting run and marks the old run
        // superseded, but its workspace claims stay under the old session. A
        // superseded holder can never use a claim again: the adopting run takes it.
        if status == Some("superseded") {
            return true;
        }
        let attempt_value = document.pointer(&format!("{work_pointer}/attempt"));
        let attempt = attempt_value
            .cloned()
            .and_then(|a| serde_json::from_value::<crate::planner_workflow::Attempt>(a).ok());
        match attempt {
            // Allocation can claim a tree before a worker attempt exists. A
            // cleanly paused coordinator that has exited cannot use that claim
            // again; requiring an attempt strands it forever. Unknown owners,
            // malformed attempts and still-running coordinators remain fenced.
            None => {
                status == Some("paused")
                    && attempt_value.is_none_or(serde_json::Value::is_null)
                    && document
                        .get("owner")
                        .cloned()
                        .and_then(|owner| {
                            serde_json::from_value::<crate::planner_workflow::RunOwner>(owner).ok()
                        })
                        .is_some_and(|owner| {
                            owner.pid != 0 && owner.started_at_ms != 0 && !owner.alive()
                        })
            }
            Some(attempt) => {
                !crate::planner_workflow::owner_alive(&attempt) || (attempt.ended && !running)
            }
        }
    }

    /// Merge routing state in the session's parent shard.
    pub fn patch_session_routing(
        &self,
        sid: &str,
        patch: &serde_json::Value,
    ) -> Result<(), String> {
        self.with_file(sid, |file| file.patch_session_routing(sid, patch))
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()))
    }

    /// Remove terminal planner state from the session's own state shard.
    pub fn remove_planner_session(&self, sid: &str, revision: u64) -> Result<(), String> {
        self.legacy.prepare_planner_cleanup(sid)?;
        self.with_file(sid, |file| file.remove_planner_session(sid, revision))
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Err(missing_shard(sid).to_string()))?;
        self.legacy.finish_planner_cleanup(sid)
    }

    pub fn log(&self, router_session_id: &str, entry: &LogEntry) {
        if let Err(err) = self.log_checked(router_session_id, entry) {
            tracing::debug!(%err, session = router_session_id, "session_log insert skipped");
        }
    }

    pub fn log_checked(&self, router_session_id: &str, entry: &LogEntry) -> rusqlite::Result<()> {
        self.with_file(router_session_id, |file| {
            file.log_checked(router_session_id, entry)
        })?
        .unwrap_or_else(|| Err(missing_shard(router_session_id)))
    }

    pub fn log_buffered(&self, router_session_id: &str, entry: LogEntry) {
        self.write_to(router_session_id, |file| {
            file.log_buffered(router_session_id, entry)
        });
    }

    /// Flush every open file's queue; one busy file does not stop the rest.
    pub fn flush_log(&self) -> rusqlite::Result<()> {
        self.flush_each(StateFile::flush_log)
    }

    pub fn flush_log_final(&self) -> rusqlite::Result<()> {
        self.flush_each(StateFile::flush_log_final)
    }

    fn flush_each(
        &self,
        flush: impl Fn(&StateFile) -> rusqlite::Result<()>,
    ) -> rusqlite::Result<()> {
        let mut first_err = None;
        self.each_open_file(|file| {
            if let Err(err) = flush(file) {
                first_err.get_or_insert(err);
            }
        });
        first_err.map_or(Ok(()), Err)
    }

    pub fn flush_log_or_warn(&self) {
        self.each_open_file(StateFile::flush_log_or_warn);
    }

    pub fn pending_log_rows(&self) -> usize {
        let mut rows = 0;
        self.each_open_file(|file| rows += file.pending_log_rows());
        rows
    }

    /// Streaming rows dropped because a queue overflowed while its file
    /// stayed busy, since this store opened.
    pub fn dropped_log_rows(&self) -> u64 {
        let mut rows = 0;
        self.each_open_file(|file| rows += file.dropped_log_rows.get());
        rows
    }

    pub fn set_context_used(&self, router_session_id: &str, used: u64) {
        self.write_to(router_session_id, |file| {
            file.set_context_used(router_session_id, used)
        });
    }

    pub fn set_cost_usd(&self, router_session_id: &str, cost: f64) {
        self.write_to(router_session_id, |file| {
            file.set_cost_usd(router_session_id, cost)
        });
    }

    pub fn add_estimated_cost(&self, router_session_id: &str, delta: f64) {
        self.write_to(router_session_id, |file| {
            file.add_estimated_cost(router_session_id, delta)
        });
    }

    /// Box-wide spend: the sum over the legacy file and every shard.
    pub fn llm_cost_since(&self, agent: &str, models: Option<&[String]>, since_epoch: i64) -> f64 {
        let mut total = 0.0;
        let _ = self.each_file(|file| {
            total += file.llm_cost_since(agent, models, since_epoch);
            Ok(())
        });
        total
    }

    pub fn start_llm_request(&self, request: &LlmRequestStart) {
        self.write_to(&request.router_session_id, |file| {
            file.start_llm_request(request)
        });
    }

    /// The request row lives with its session, in a file this process opened
    /// when it started the request.
    pub fn finish_llm_request(
        &self,
        request_id: &str,
        status: u16,
        duration_ms: u64,
        usage: &LlmRequestUsage,
        cost_usd: f64,
        error: Option<&str>,
    ) {
        let mut done = false;
        self.each_open_file(|file| {
            done = done
                || file.finish_llm_request(request_id, status, duration_ms, usage, cost_usd, error);
        });
    }

    pub fn record_tool_call(
        &self,
        router_session_id: &str,
        tool_call_id: &str,
        title: &str,
        status: &str,
        model: Option<&str>,
        detail: &serde_json::Value,
    ) {
        self.write_to(router_session_id, |file| {
            file.record_tool_call(
                router_session_id,
                tool_call_id,
                title,
                status,
                model,
                detail,
            )
        });
    }

    pub fn note_native_subagent(&self, router_session_id: &str) {
        self.write_to(router_session_id, |file| {
            file.note_native_subagent(router_session_id)
        });
    }

    pub fn note_delegation_directive(&self, router_session_id: &str) {
        self.write_to(router_session_id, |file| {
            file.note_delegation_directive(router_session_id)
        });
    }

    pub fn add_compute_ms(&self, router_session_id: &str, ms: u64) {
        self.write_to(router_session_id, |file| {
            file.add_compute_ms(router_session_id, ms)
        });
    }

    pub fn set_git(&self, router_session_id: &str, branch: Option<&str>, sha: Option<&str>) {
        self.write_to(router_session_id, |file| {
            file.set_git(router_session_id, branch, sha)
        });
    }

    pub fn log_for_all(&self, router_session_id: &str) -> rusqlite::Result<Vec<LogEntry>> {
        Ok(self
            .with_file(router_session_id, |file| {
                file.log_for_all(router_session_id)
            })?
            .transpose()?
            .unwrap_or_default())
    }

    pub fn last_activity(&self, router_session_id: &str) -> Option<(i64, bool)> {
        self.with_file(router_session_id, |file| {
            file.last_activity(router_session_id)
        })
        .ok()
        .flatten()
        .flatten()
    }

    /// `log_for` that reports why nothing could be read: `Err` when the
    /// session's file cannot be opened or queried, `Ok(None)` when its shard
    /// does not exist. `kinds` filters as in `StateFile::try_log_for`.
    pub fn try_log_for(
        &self,
        router_session_id: &str,
        limit: usize,
        kinds: &[&str],
    ) -> rusqlite::Result<Option<Vec<LogEntry>>> {
        self.with_file(router_session_id, |file| {
            file.try_log_for(router_session_id, limit, kinds)
        })?
        .transpose()
    }

    /// Where `router_session_id`'s rows live: the legacy file or its shard.
    pub fn file_for(&self, router_session_id: &str) -> PathBuf {
        match home_of(router_session_id) {
            SessionHome::Legacy => self.layout.legacy_path.clone(),
            SessionHome::Shard(tag) => self.layout.shard_path(&tag),
        }
    }

    pub fn log_for(&self, router_session_id: &str, limit: usize) -> Vec<LogEntry> {
        self.with_file(router_session_id, |file| {
            file.log_for(router_session_id, limit)
        })
        .ok()
        .flatten()
        .unwrap_or_default()
    }

    /// Unpaced prune of every file. The serve path prunes through the
    /// elected `crate::maintenance` worker instead.
    pub fn prune(&self) -> usize {
        self.prune_at(now_epoch())
    }

    pub fn prune_at(&self, now: u64) -> usize {
        let mut pruned = 0;
        let _ = self.each_file(|file| {
            pruned += file.prune_at(now);
            Ok(())
        });
        pruned
    }

    pub fn outbox_push(&self, payload: &str) -> Option<i64> {
        self.legacy.outbox_push(payload)
    }

    pub fn outbox_pending(&self, limit: usize) -> Vec<(i64, String)> {
        self.reconcile_planner_wakes();
        self.legacy.outbox_pending(limit)
    }

    pub fn outbox_done(&self, id: i64) {
        self.legacy.outbox_done(id);
    }

    pub fn outbox_attempted(&self, id: i64) {
        self.legacy.outbox_attempted(id);
    }
}

fn missing_shard(router_session_id: &str) -> rusqlite::Error {
    rusqlite::Error::InvalidParameterName(format!(
        "no state shard exists for session {router_session_id}"
    ))
}

fn shard_error(path: &Path, problem: &str) -> rusqlite::Error {
    rusqlite::Error::InvalidParameterName(format!("state shard {}: {problem}", path.display()))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionRecord {
    pub router_session_id: String,
    #[serde(flatten)]
    pub session: PersistedSession,
}

/// How much of each delegate's log a `delegates` read returns. The default is
/// every row of every delegate.
#[derive(Debug, Clone, Default)]
pub struct DelegateLogs {
    /// The newest rows per delegate besides its task, or all of them.
    pub recent: Option<usize>,
    /// Delegates whose log is returned whole despite `recent`.
    pub whole: Vec<String>,
    /// Leave out sessions a later one replaced.
    pub live_only: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegateLog {
    pub ts: Option<String>,
    pub kind: String,
    pub role: String,
    pub summary: String,
    pub detail: Option<serde_json::Value>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegateSession {
    pub id: String,
    pub title: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub created_at: Option<String>,
    /// Latest prompt for a running planner delegate, even outside the bounded log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_started_at: Option<String>,
    pub updated_at: Option<String>,
    pub tokens_total: u64,
    pub context_used: u64,
    pub routing: Option<serde_json::Value>,
    pub has_response: bool,
    /// The planner work this delegate runs, when it is a planner worker.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    /// A planner worker's lifecycle: `running` while its attempt is open,
    /// else its work status (`review-pending`, `finished`, `interrupted`, …);
    /// `ended` for an earlier session of a work that has a later one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub log: Vec<DelegateLog>,
}

#[derive(Debug, Clone, Copy)]
pub struct AnalyticsRange {
    /// Inclusive Unix-second start of the range.
    pub from_sec: Option<i64>,
    /// Exclusive Unix-second end of the range.
    pub to_end_sec: Option<i64>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsSession {
    pub id: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub kind: Option<String>,
    pub run_label: Option<String>,
    pub class: Option<String>,
    pub reason: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub tokens_input: u64,
    pub tokens_output: u64,
    pub tokens_total: u64,
    pub context_used: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsDaily {
    pub date: String,
    pub agent: Option<String>,
    pub class: Option<String>,
    pub kind: Option<String>,
    pub tokens_input: u64,
    pub tokens_output: u64,
    pub entries: u64,
}

/// Fields consumed by the existing router savings aggregation. Field names
/// deliberately match its prior SQLite row shape.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SavingsRequest {
    pub pinned_model: String,
    pub model: String,
    pub protocol: String,
    pub started_at: i64,
    pub tokens_input: u64,
    pub tokens_output: u64,
    pub tokens_cache_read: u64,
    pub tokens_cache_write: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsReport {
    pub sessions: Vec<AnalyticsSession>,
    pub daily: Vec<AnalyticsDaily>,
    pub llm_requests: Vec<SavingsRequest>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateMaintenance {
    pub holder: String,
    pub last_tick_at: Option<u64>,
    pub last_result: Option<serde_json::Value>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateHealth {
    /// Always true here; `state-query v1 health` answers `{"stateExists":
    /// false}` alone before any router has created state.
    pub state_exists: bool,
    pub db_path: String,
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub freelist_bytes: u64,
    pub auto_vacuum: &'static str,
    pub maintenance: Option<StateMaintenance>,
    pub retention_seconds: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DelegationSessionReport {
    pub router_session_id: String,
    pub agent: String,
    pub model: String,
    pub directive_injections: u64,
    pub delegates: u64,
    pub native_bypass_calls: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DelegationReport {
    pub prompted_sessions: u64,
    pub sessions_that_delegated: u64,
    pub directive_injections: u64,
    pub native_bypass_calls: u64,
    pub parent_cost_usd: f64,
    pub delegate_cost_usd: f64,
    pub total_cost_usd: f64,
    pub sessions: Vec<DelegationSessionReport>,
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn wal_path(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}-wal", path.display()))
}

fn iso_timestamp(seconds: i64) -> Option<String> {
    (seconds > 0)
        .then(|| chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, 0))
        .flatten()
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn routing_class_reason(routing: Option<&serde_json::Value>) -> (Option<String>, Option<String>) {
    let class = routing
        .and_then(|value| value.get("class"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let reason = routing
        .and_then(|value| value.get("reason"))
        .and_then(serde_json::Value::as_str)
        .map(|value| value.chars().take(200).collect());
    (class, reason)
}

/// The full range uses the covering `idx_log_ts` index. The partial and open
/// forms retain the same inclusive-start/exclusive-end semantics without an
/// optimizer-blocking optional-bound predicate.
fn analytics_log_range_sql(range: AnalyticsRange) -> (String, Vec<i64>) {
    let (where_clause, params) = match (range.from_sec, range.to_end_sec) {
        (Some(from), Some(to)) => ("WHERE ts >= ?1 AND ts < ?2", vec![from, to]),
        (Some(from), None) => ("WHERE ts >= ?1", vec![from]),
        (None, Some(to)) => ("WHERE ts < ?1", vec![to]),
        (None, None) => ("", Vec::new()),
    };
    (
        format!(
            "SELECT date(ts, 'unixepoch') AS date, router_session_id, \
                    SUM(tokens_input), SUM(tokens_output), COUNT(*) \
             FROM session_log {where_clause} \
             GROUP BY date, router_session_id ORDER BY date, router_session_id"
        ),
        params,
    )
}

/// One SQLite file: the legacy database or one cwd shard. `StateStore` is
/// the public boundary; this stays private so the shard layout does not
/// leak to Kory Code or other hosts.
struct StateFile {
    conn: Connection,
    retention: Retention,
    /// Streaming `session_log` rows not yet written, oldest first.
    pending_log: RefCell<Vec<PendingLog>>,
    /// Streaming rows dropped because the queue overflowed.
    dropped_log_rows: Cell<u64>,
    flush_backoff_until: Cell<Option<Instant>>,
    defer_warned_at: Cell<Option<Instant>>,
    drop_warned_at: Cell<Option<Instant>>,
}

/// Which tables a file carries. Box-wide tables (lifecycle-hook outbox,
/// maintenance election rows) live only in the legacy file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Legacy,
    Shard,
}

const SHARD_SCHEMA_VERSION: i64 = 1;

struct PendingLog {
    router_session_id: String,
    ts: i64,
    queued_at: Instant,
    entry: LogEntry,
}

impl std::fmt::Debug for StateFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateFile").finish_non_exhaustive()
    }
}

impl StateFile {
    /// Open durable state or fail. A disposable fallback would return session
    /// ids that cannot survive the next router process.
    pub fn try_load(path: &Path, retention: Retention) -> rusqlite::Result<Self> {
        let store = Self::from_connection(Self::open_conn(path)?, retention);
        store.init_schema(FileKind::Legacy)?;
        // One-time import of a legacy sessions.json sitting next to the DB.
        store.import_legacy_json(path);
        Ok(store)
    }

    /// Open a shard read-write. With `cwd` it is created when missing (born
    /// with incremental auto_vacuum, so it never needs `state-compact`) and
    /// must have been created for that same directory.
    fn try_load_shard(
        path: &Path,
        tag: &ShardTag,
        cwd: Option<&Path>,
        retention: Retention,
    ) -> rusqlite::Result<Self> {
        let store = Self::from_connection(Self::open_conn_with(path, true)?, retention);
        store.init_schema(FileKind::Shard)?;
        if let Some(cwd) = cwd {
            store.conn.execute(
                "INSERT OR IGNORE INTO shard_meta (id, tag, cwd, created_at, schema_version)
                 VALUES (1, ?1, ?2, ?3, ?4)",
                params![
                    tag.as_str(),
                    cwd.to_string_lossy(),
                    now_epoch() as i64,
                    SHARD_SCHEMA_VERSION
                ],
            )?;
        }
        store.verify_shard(tag, cwd)?;
        Ok(store)
    }

    fn open_readonly_shard(
        path: &Path,
        tag: &ShardTag,
        retention: Retention,
    ) -> rusqlite::Result<Self> {
        let store = Self::from_connection(Self::open_readonly_conn(path)?, retention);
        store.verify_shard(tag, None)?;
        Ok(store)
    }

    /// Refuse a shard whose recorded tag is not its filename's, or (when
    /// `cwd` is given) whose recorded directory differs: a tag collision or
    /// a file copied into the wrong place.
    fn verify_shard(&self, tag: &ShardTag, cwd: Option<&Path>) -> rusqlite::Result<()> {
        let path = PathBuf::from(self.conn.path().unwrap_or_default());
        let (stored_tag, stored_cwd): (String, String) = self
            .conn
            .query_row("SELECT tag, cwd FROM shard_meta WHERE id = 1", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?
            .ok_or_else(|| shard_error(&path, "has no shard_meta row"))?;
        if stored_tag != tag.as_str() {
            return Err(shard_error(
                &path,
                &format!("records tag {stored_tag}, not its filename's {tag}"),
            ));
        }
        if let Some(cwd) = cwd
            && Path::new(&stored_cwd) != cwd
        {
            return Err(shard_error(
                &path,
                &format!(
                    "belongs to {stored_cwd}, not {}; refusing a tag collision",
                    cwd.display()
                ),
            ));
        }
        Ok(())
    }

    fn from_connection(conn: Connection, retention: Retention) -> Self {
        Self {
            conn,
            retention,
            pending_log: RefCell::default(),
            dropped_log_rows: Cell::default(),
            flush_backoff_until: Cell::default(),
            defer_warned_at: Cell::default(),
            drop_warned_at: Cell::default(),
        }
    }

    fn open_readonly_conn(path: &Path) -> rusqlite::Result<Connection> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Ok(conn)
    }

    pub(crate) fn open_conn(path: &Path) -> rusqlite::Result<Connection> {
        Self::open_conn_with(path, false)
    }

    /// `incremental_vacuum` asks a NEW file for `auto_vacuum = INCREMENTAL`.
    /// SQLite ignores the request once the file has tables.
    fn open_conn_with(path: &Path, incremental_vacuum: bool) -> rusqlite::Result<Connection> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        // Concurrent router startups can contend while enabling WAL. Install
        // the wait first so a transient lock cannot select the memory fallback.
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // SQLite can refuse these pragmas' locks without invoking its busy
        // handler. Retry after a concurrent opener or writer releases it.
        if incremental_vacuum {
            retry_busy(|| conn.pragma_update(None, "auto_vacuum", "INCREMENTAL"))?;
        }
        retry_busy(|| conn.pragma_update(None, "journal_mode", "WAL"))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(conn)
    }

    fn init_schema(&self, kind: FileKind) -> rusqlite::Result<()> {
        let sql = r#"
        CREATE TABLE IF NOT EXISTS sessions (
            router_session_id     TEXT PRIMARY KEY,
            agent                 TEXT NOT NULL,
            model                 TEXT NOT NULL,
            downstream_session_id TEXT NOT NULL,
            cwd                   TEXT NOT NULL,
            additional_directories TEXT NOT NULL DEFAULT '[]',
            title                 TEXT,
            routing               TEXT,
            session_config        TEXT,
            parent_session_id     TEXT,
            prior_session_id      TEXT,
            kind                  TEXT NOT NULL DEFAULT 'primary',
            run_label             TEXT,
            created_at            INTEGER,
            updated_at            INTEGER,
            tokens_input          INTEGER NOT NULL DEFAULT 0,
            tokens_output         INTEGER NOT NULL DEFAULT 0,
            tokens_total          INTEGER NOT NULL DEFAULT 0,
            tokens_cache_read     INTEGER NOT NULL DEFAULT 0,
            tokens_cache_write    INTEGER NOT NULL DEFAULT 0,
            context_used          INTEGER NOT NULL DEFAULT 0,
            cost_usd              REAL NOT NULL DEFAULT 0,
            cost_estimated        INTEGER NOT NULL DEFAULT 0,
            llm_request_cost_usd  REAL NOT NULL DEFAULT 0,
            llm_requests_total    INTEGER NOT NULL DEFAULT 0,
            native_subagent_calls INTEGER NOT NULL DEFAULT 0,
            delegation_directive_injections INTEGER NOT NULL DEFAULT 0,
            compute_ms            INTEGER NOT NULL DEFAULT 0,
            git_branch            TEXT,
            git_sha               TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at);
        CREATE INDEX IF NOT EXISTS idx_sessions_parent  ON sessions(parent_session_id);
        CREATE INDEX IF NOT EXISTS idx_sessions_down     ON sessions(agent, downstream_session_id);
        CREATE TABLE IF NOT EXISTS session_log (
            id                INTEGER PRIMARY KEY AUTOINCREMENT,
            router_session_id TEXT NOT NULL,
            ts                INTEGER NOT NULL,
            kind              TEXT NOT NULL,
            role              TEXT NOT NULL,
            summary           TEXT NOT NULL,
            detail            TEXT,
            tokens_input      INTEGER NOT NULL DEFAULT 0,
            tokens_output     INTEGER NOT NULL DEFAULT 0,
            tokens_cache_read INTEGER NOT NULL DEFAULT 0,
            tokens_cache_write INTEGER NOT NULL DEFAULT 0,
            tokens_estimated  INTEGER NOT NULL DEFAULT 0,
            model             TEXT,
            FOREIGN KEY(router_session_id) REFERENCES sessions(router_session_id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_log_session ON session_log(router_session_id, id);
        -- Covering index for time-range token analytics (the kory-code relay's
        -- usage endpoint): range scans read only these narrow index pages
        -- instead of walking every row's multi-KB detail payload.
        CREATE INDEX IF NOT EXISTS idx_log_ts
            ON session_log(ts, router_session_id, tokens_input, tokens_output);
        CREATE TABLE IF NOT EXISTS llm_requests (
            request_id               TEXT PRIMARY KEY,
            router_session_id        TEXT NOT NULL,
            parent_router_session_id TEXT,
            agent                    TEXT NOT NULL,
            protocol                 TEXT NOT NULL,
            endpoint                 TEXT NOT NULL,
            pinned_model             TEXT NOT NULL,
            model                    TEXT NOT NULL,
            routing_reason           TEXT NOT NULL,
            routing_event            TEXT NOT NULL,
            started_at               INTEGER NOT NULL,
            finished_at              INTEGER,
            duration_ms              INTEGER,
            status                   INTEGER,
            estimated_input_tokens   INTEGER NOT NULL DEFAULT 0,
            tokens_input             INTEGER NOT NULL DEFAULT 0,
            tokens_output            INTEGER NOT NULL DEFAULT 0,
            tokens_cache_read        INTEGER NOT NULL DEFAULT 0,
            tokens_cache_write       INTEGER NOT NULL DEFAULT 0,
            cost_usd                 REAL NOT NULL DEFAULT 0,
            error                    TEXT,
            FOREIGN KEY(router_session_id) REFERENCES sessions(router_session_id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_llm_requests_session
            ON llm_requests(router_session_id, started_at);
        CREATE INDEX IF NOT EXISTS idx_llm_requests_model
            ON llm_requests(model, started_at);
        CREATE INDEX IF NOT EXISTS idx_llm_requests_started
            ON llm_requests(started_at);
        CREATE TABLE IF NOT EXISTS tool_calls (
            router_session_id TEXT NOT NULL,
            tool_call_id      TEXT NOT NULL,
            title             TEXT NOT NULL,
            status            TEXT NOT NULL,
            model             TEXT,
            started_at        INTEGER NOT NULL,
            updated_at        INTEGER NOT NULL,
            completed_at      INTEGER,
            detail            TEXT,
            PRIMARY KEY(router_session_id, tool_call_id),
            FOREIGN KEY(router_session_id) REFERENCES sessions(router_session_id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_tool_calls_active
            ON tool_calls(completed_at, router_session_id);
        CREATE VIEW IF NOT EXISTS active_tool_calls AS
            SELECT router_session_id, tool_call_id, title, status, model,
                   started_at, updated_at, detail
            FROM tool_calls
            WHERE completed_at IS NULL;
        CREATE TABLE IF NOT EXISTS planner_runs (
            session_id TEXT PRIMARY KEY,
            revision   INTEGER NOT NULL,
            document   TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS planner_wake_commits (
            session_id TEXT NOT NULL,
            save_id    TEXT NOT NULL,
            PRIMARY KEY (session_id, save_id)
        );
        -- `send-input` to a session with no planner run: one durable,
        -- revision-checked document per (session, input id). See
        -- `crate::session_input`. Planner sessions keep using their run's
        -- own input queue.
        CREATE TABLE IF NOT EXISTS session_inputs (
            session_id TEXT NOT NULL,
            input_id   TEXT NOT NULL,
            revision   INTEGER NOT NULL,
            document   TEXT NOT NULL,
            PRIMARY KEY (session_id, input_id)
        );
        "#;
        let file_sql = match kind {
            FileKind::Legacy => LEGACY_SCHEMA,
            FileKind::Shard => SHARD_SCHEMA,
        };
        self.conn.execute_batch(&format!("{sql}{file_sql}"))?;
        self.migrate(kind)
    }
}

/// Box-wide tables, legacy file only.
const LEGACY_SCHEMA: &str = "
        -- Lifecycle-hook events (`delegate_stop`, `parent_repinned`) not yet
        -- accepted by the host. Every router process sharing this DB flushes
        -- it, so an event survives a hook failure or a router restart.
        CREATE TABLE IF NOT EXISTS hook_outbox (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            payload    TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            attempts   INTEGER NOT NULL DEFAULT 0
        );
        -- One row: which router process runs maintenance, until when, and
        -- what its last tick did. See `crate::maintenance`.
        CREATE TABLE IF NOT EXISTS maintenance_lease (
            id           INTEGER PRIMARY KEY CHECK (id = 1),
            holder       TEXT NOT NULL,
            expires_at   INTEGER NOT NULL,
            last_tick_at INTEGER,
            last_result  TEXT
        );
        -- When maintenance last swept each shard, so the oldest goes first
        -- across restarts and holder changes. See `crate::maintenance`.
        CREATE TABLE IF NOT EXISTS shard_maintenance (
            tag          TEXT PRIMARY KEY,
            last_tick_at INTEGER NOT NULL,
            last_result  TEXT
        );
        -- Workspace paths are box-wide. A claim must conflict even when the
        -- owning and requesting sessions live in different checkout shards.
        CREATE TABLE IF NOT EXISTS planner_workspaces (
            path       TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            work_id    TEXT NOT NULL,
            lease      TEXT NOT NULL
        );
        -- A short journal bridges a planner shard commit and the legacy hook
        -- outbox. The outbox poller emits entries only after the matching
        -- planner document proves the wake is durable.
        CREATE TABLE IF NOT EXISTS planner_wake_journal (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL,
            revision   INTEGER NOT NULL,
            save_id    TEXT NOT NULL,
            payload    TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_planner_wake_journal_session
            ON planner_wake_journal(session_id, revision);
        CREATE TABLE IF NOT EXISTS planner_cleanup_journal (
            session_id TEXT PRIMARY KEY
        );
";

/// The checkout a shard belongs to, checked on every open.
const SHARD_SCHEMA: &str = "
        CREATE TABLE IF NOT EXISTS shard_meta (
            id             INTEGER PRIMARY KEY CHECK (id = 1),
            tag            TEXT NOT NULL,
            cwd            TEXT NOT NULL,
            created_at     INTEGER NOT NULL,
            schema_version INTEGER NOT NULL
        );
";

impl StateFile {
    fn migrate(&self, kind: FileKind) -> rusqlite::Result<()> {
        // Migrations for DBs created by older versions: add columns that the
        // `CREATE TABLE IF NOT EXISTS` above skips on an existing table. A
        // duplicate-column error just means the migration already ran.
        for stmt in [
            "ALTER TABLE sessions ADD COLUMN prior_session_id TEXT",
            "ALTER TABLE sessions ADD COLUMN cost_usd REAL NOT NULL DEFAULT 0",
            "ALTER TABLE sessions ADD COLUMN native_subagent_calls INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE sessions ADD COLUMN delegation_directive_injections INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE sessions ADD COLUMN compute_ms INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE sessions ADD COLUMN git_branch TEXT",
            "ALTER TABLE sessions ADD COLUMN git_sha TEXT",
            "ALTER TABLE sessions ADD COLUMN tokens_cache_read INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE sessions ADD COLUMN tokens_cache_write INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE sessions ADD COLUMN cost_estimated INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE sessions ADD COLUMN llm_request_cost_usd REAL NOT NULL DEFAULT 0",
            "ALTER TABLE sessions ADD COLUMN llm_requests_total INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE sessions ADD COLUMN session_config TEXT",
            "ALTER TABLE session_log ADD COLUMN tokens_cache_read INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE session_log ADD COLUMN tokens_cache_write INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE session_log ADD COLUMN model TEXT",
        ] {
            if let Err(err) = self.conn.execute(stmt, []) {
                if err.to_string().contains("duplicate column") {
                    continue;
                }
                return Err(err);
            }
        }
        if kind == FileKind::Legacy {
            match self.conn.execute(
                "ALTER TABLE planner_wake_journal ADD COLUMN save_id TEXT NOT NULL DEFAULT ''",
                [],
            ) {
                Ok(_) => {
                    let retained: i64 = self.conn.query_row(
                        "SELECT COUNT(*) FROM planner_wake_journal WHERE save_id = ''",
                        [],
                        |row| row.get(0),
                    )?;
                    if retained > 0 {
                        tracing::warn!(
                            retained,
                            "older planner wakes lack commit receipts; retained without delivery"
                        );
                    }
                }
                Err(error) if error.to_string().contains("duplicate column") => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn planner_run_ids(&self) -> Result<Vec<String>, String> {
        let mut statement = self
            .conn
            .prepare("SELECT session_id FROM planner_runs")
            .map_err(|error| error.to_string())?;
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| error.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }

    fn planner_revision(&self, sid: &str) -> Result<Option<u64>, String> {
        self.conn
            .query_row(
                "SELECT revision FROM planner_runs WHERE session_id = ?1",
                [sid],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map(|revision| revision.map(|revision| revision as u64))
            .map_err(|error| error.to_string())
    }

    fn planner_run(&self, sid: &str) -> Result<Option<(u64, serde_json::Value)>, String> {
        self.conn
            .query_row(
                "SELECT revision, document FROM planner_runs WHERE session_id = ?1",
                [sid],
                |row| Ok((row.get::<_, i64>(0)? as u64, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|error| error.to_string())?
            .map(|(revision, document)| {
                serde_json::from_str(&document)
                    .map(|document| (revision, document))
                    .map_err(|error| error.to_string())
            })
            .transpose()
    }

    // One read-only snapshot binds the resume-note boundary, current release/build
    // records and parent call identities. No raw command, title, output or prompt is
    // exposed. Transport completion is deliberately not a process-success verdict.
    fn parent_operations(&self, sid: &str, min_revision: u64) -> Result<serde_json::Value, String> {
        let read = || -> anyhow::Result<serde_json::Value> {
            let tx = self.conn.unchecked_transaction()?;
            let (revision, document) = self
                .planner_run(sid)
                .map_err(anyhow::Error::msg)?
                .ok_or_else(|| anyhow::anyhow!("planner run is absent"))?;
            anyhow::ensure!(
                revision >= min_revision,
                "planner state predates the host request"
            );
            let since = match document.pointer("/continuation/saved_at_ms") {
                None | Some(serde_json::Value::Null) => 0,
                Some(value) => value
                    .as_i64()
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| anyhow::anyhow!("invalid continuation timestamp"))?,
            };
            let total: i64 = tx.query_row(
                "SELECT count(*) FROM tool_calls WHERE router_session_id=?1 AND (updated_at>=?2 OR completed_at IS NULL)",
                params![sid, since / 1000], |row| row.get(0))?;
            let mut statement = tx.prepare(
                "WITH selected AS MATERIALIZED (SELECT tool_call_id,status,started_at,updated_at,completed_at FROM tool_calls
                 WHERE router_session_id=?1 AND (updated_at>=?2 OR completed_at IS NULL)
                 ORDER BY completed_at IS NULL DESC,updated_at DESC,tool_call_id LIMIT 512),
                 events AS (SELECT json_extract(detail,'$.toolCallId') call_id,max(id) last_event,
                   max(CASE WHEN json_type(detail,'$.rawInput')='object' THEN id END) input_event,
                   max(CASE WHEN json_type(detail,'$.rawOutput') IS NOT NULL
                     AND json_type(detail,'$.rawOutput')<>'null' THEN id END) output_event
                   FROM session_log WHERE router_session_id=?1 AND kind IN ('session_update','tool_call')
                     AND json_extract(detail,'$.toolCallId') IN (SELECT tool_call_id FROM selected)
                   GROUP BY json_extract(detail,'$.toolCallId'))
                 SELECT s.tool_call_id,s.status,s.started_at,s.updated_at,s.completed_at,
                   e.last_event,e.input_event,e.output_event,
                   CASE WHEN json_type(o.detail,'$.rawOutput.exit_code')='integer'
                     THEN json_extract(o.detail,'$.rawOutput.exit_code') END
                 FROM selected s LEFT JOIN events e ON e.call_id=s.tool_call_id
                   LEFT JOIN session_log o ON o.id=e.output_event
                 ORDER BY s.completed_at IS NULL DESC,s.updated_at DESC,s.tool_call_id")?;
            let operations = statement
                .query_map(params![sid, since / 1000], |row| {
                    Ok(serde_json::json!({
                        "call_id": row.get::<_, String>(0)?, "transport_status": row.get::<_, String>(1)?,
                        "started_at": row.get::<_, i64>(2)?, "updated_at": row.get::<_, i64>(3)?,
                        "completed_at": row.get::<_, Option<i64>>(4)?,
                        "last_event": row.get::<_, Option<i64>>(5)?,
                        "input_event": row.get::<_, Option<i64>>(6)?,
                        "output_event": row.get::<_, Option<i64>>(7)?,
                        "exit_code": row.get::<_, Option<i64>>(8)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            anyhow::ensure!(
                operations
                    .iter()
                    .all(|op| op["call_id"].as_str().is_some_and(|id| !id.is_empty()
                        && id.len() <= 512
                        && id
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "_-.:/".contains(c)))),
                "invalid tool call identity"
            );
            let omitted = total - operations.len() as i64;
            // Runs retain many historical releases and verbose audit evidence. The
            // handoff needs their identities and current states, not another copy of
            // every guide, checkpoint evidence body and advisory explanation.
            let releases = document
                .get("releases")
                .and_then(serde_json::Value::as_object)
                .ok_or_else(|| anyhow::anyhow!("release records are unavailable"))?
                .iter()
                .map(|(id, release)| {
                    let checkpoints = release
                        .get("checkpoints")
                        .and_then(serde_json::Value::as_array);
                    let latest = checkpoints.and_then(|items| items.last());
                    let build = latest
                        .and_then(|item| item.pointer("/evidence/ci-build"))
                        .and_then(serde_json::Value::as_str)
                        .and_then(|value| value.parse::<u64>().ok());
                    (
                        id.clone(),
                        serde_json::json!({
                            "candidate": release.get("candidate"), "superseded_by": release.get("superseded_by"),
                            "stage": latest.and_then(|item| item.get("stage")),
                            "revision": latest.and_then(|item| item.get("revision")), "ci_build": build,
                            "checkpoint_count": checkpoints.map(Vec::len),
                        }),
                    )
                })
                .collect::<serde_json::Map<_, _>>();
            let observations = document
                .get("observations")
                .and_then(serde_json::Value::as_object)
                .ok_or_else(|| anyhow::anyhow!("observation records are unavailable"))?
                .iter()
                .map(|(id, observation)| {
                    (
                        id.clone(),
                        serde_json::json!({
                            "revision": observation.get("revision"), "reference": observation.get("reference"),
                            "state": observation.get("state"),
                        }),
                    )
                })
                .collect::<serde_json::Map<_, _>>();
            let value = serde_json::json!({
                "session_id": sid, "run_revision": revision, "continuation_saved_at_ms": since,
                "observed_at_ms": chrono::Utc::now().timestamp_millis(),
                "complete": omitted == 0, "omitted": omitted, "operations": operations,
                "releases": releases, "observations": observations,
            });
            anyhow::ensure!(
                value.to_string().len() <= 1_048_576,
                "parent operation projection is oversized"
            );
            Ok(value)
        };
        read().map_err(|error| error.to_string())
    }

    /// Optimistic concurrency protects planner receipts, assignments, and
    /// acknowledgements from independent router processes.
    fn save_planner_run(
        &self,
        sid: &str,
        expected: u64,
        document: &serde_json::Value,
    ) -> Result<u64, String> {
        self.save_planner_run_with_receipt(sid, expected, document, "")
    }

    fn save_planner_run_with_receipt(
        &self,
        sid: &str,
        expected: u64,
        document: &impl serde::Serialize,
        save_id: &str,
    ) -> Result<u64, String> {
        let document = serde_json::to_string(document).map_err(|error| error.to_string())?;
        let transaction = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(|error| error.to_string())?;
        let changed = if expected == 0 {
            transaction.execute(
                "INSERT OR IGNORE INTO planner_runs (session_id, revision, document) VALUES (?1, 1, ?2)",
                params![sid, document],
            )
        } else {
            transaction.execute(
                "UPDATE planner_runs SET revision = revision + 1, document = ?1 \
                 WHERE session_id = ?2 AND revision = ?3",
                params![document, sid, expected as i64],
            )
        }.map_err(|error| error.to_string())?;
        if changed != 1 {
            return Err("planner state changed concurrently; reload before retrying".into());
        }
        if !save_id.is_empty() {
            transaction
                .execute(
                    "INSERT INTO planner_wake_commits (session_id, save_id) VALUES (?1, ?2)",
                    params![sid, save_id],
                )
                .map_err(|error| error.to_string())?;
        }
        transaction.commit().map_err(|error| error.to_string())?;
        Ok(expected + 1)
    }

    fn session_input(
        &self,
        sid: &str,
        input_id: &str,
    ) -> Result<Option<(u64, serde_json::Value)>, String> {
        self.conn
            .query_row(
                "SELECT revision, document FROM session_inputs WHERE session_id = ?1 AND input_id = ?2",
                params![sid, input_id],
                |row| Ok((row.get::<_, i64>(0)? as u64, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|error| error.to_string())?
            .map(|(revision, document)| {
                serde_json::from_str(&document)
                    .map(|document| (revision, document))
                    .map_err(|error| error.to_string())
            })
            .transpose()
    }

    fn delegate_input_sessions(&self, parent: &str) -> Result<Vec<String>, String> {
        let prefix = format!("{parent}::delegate-");
        let mut statement = self
            .conn
            .prepare(
                "SELECT DISTINCT session_id FROM session_inputs \
                 WHERE substr(session_id, 1, ?2) = ?1 \
                 AND json_extract(document, '$.acknowledged_at_ms') IS NULL \
                 AND json_extract(document, '$.withdrawn') IS NULL \
                 ORDER BY session_id",
            )
            .map_err(|error| error.to_string())?;
        statement
            .query_map(params![prefix, prefix.chars().count() as i64], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|error| error.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }

    /// Every input ever sent to `sid`, oldest first (insertion order, which
    /// the rowid preserves). Callers filter resolved rows.
    fn session_inputs(&self, sid: &str) -> Result<Vec<(String, u64, serde_json::Value)>, String> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT input_id, revision, document FROM session_inputs \
                 WHERE session_id = ?1 ORDER BY rowid",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([sid], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| error.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        rows.into_iter()
            .map(|(id, revision, document)| {
                serde_json::from_str(&document)
                    .map(|document| (id, revision, document))
                    .map_err(|error| error.to_string())
            })
            .collect()
    }

    /// The planner-run save rule, per input: `expected == 0` inserts a new
    /// row and never replaces an existing one; otherwise the update must
    /// match the revision the caller read.
    fn save_session_input(
        &self,
        sid: &str,
        input_id: &str,
        expected: u64,
        document: &serde_json::Value,
    ) -> Result<u64, String> {
        let document = serde_json::to_string(document).map_err(|error| error.to_string())?;
        let changed = if expected == 0 {
            self.conn.execute(
                "INSERT OR IGNORE INTO session_inputs (session_id, input_id, revision, document) \
                 VALUES (?1, ?2, 1, ?3)",
                params![sid, input_id, document],
            )
        } else {
            self.conn.execute(
                "UPDATE session_inputs SET revision = revision + 1, document = ?1 \
                 WHERE session_id = ?2 AND input_id = ?3 AND revision = ?4",
                params![document, sid, input_id, expected as i64],
            )
        }
        .map_err(|error| error.to_string())?;
        if changed != 1 {
            return Err("session input changed concurrently; reload before retrying".into());
        }
        Ok(expected + 1)
    }

    fn planner_wake_receipts(
        &self,
        sid: &str,
    ) -> Result<(u64, std::collections::HashSet<String>), String> {
        let transaction = self
            .conn
            .unchecked_transaction()
            .map_err(|error| error.to_string())?;
        let revision = transaction
            .query_row(
                "SELECT revision FROM planner_runs WHERE session_id = ?1",
                [sid],
                |row| row.get::<_, i64>(0).map(|revision| revision as u64),
            )
            .optional()
            .map_err(|error| error.to_string())?
            .unwrap_or(0);
        let receipts = transaction
            .prepare("SELECT save_id FROM planner_wake_commits WHERE session_id = ?1")
            .map_err(|error| error.to_string())?
            .query_map([sid], |row| row.get(0))
            .map_err(|error| error.to_string())?
            .collect::<rusqlite::Result<_>>()
            .map_err(|error| error.to_string())?;
        transaction.commit().map_err(|error| error.to_string())?;
        Ok((revision, receipts))
    }

    fn remove_planner_wake_receipts(
        &self,
        sid: &str,
        receipts: &std::collections::HashSet<String>,
    ) -> Result<(), String> {
        if receipts.is_empty() {
            return Ok(());
        }
        let transaction = self
            .conn
            .unchecked_transaction()
            .map_err(|error| error.to_string())?;
        for save_id in receipts {
            transaction
                .execute(
                    "DELETE FROM planner_wake_commits WHERE session_id = ?1 AND save_id = ?2",
                    params![sid, save_id],
                )
                .map_err(|error| error.to_string())?;
        }
        transaction.commit().map_err(|error| error.to_string())
    }

    fn prepare_planner_wakes(
        &self,
        sid: &str,
        revision: u64,
        save_id: &str,
        events: &[String],
    ) -> Result<(), String> {
        let transaction = self
            .conn
            .unchecked_transaction()
            .map_err(|error| error.to_string())?;
        for payload in events {
            transaction
                .execute(
                    "INSERT INTO planner_wake_journal \
                     (session_id, revision, save_id, payload) VALUES (?1, ?2, ?3, ?4)",
                    params![sid, revision as i64, save_id, payload],
                )
                .map_err(|error| error.to_string())?;
        }
        transaction.commit().map_err(|error| error.to_string())
    }

    fn pending_planner_wake_sessions(&self) -> Vec<String> {
        let Ok(mut statement) = self
            .conn
            .prepare("SELECT DISTINCT session_id FROM planner_wake_journal ORDER BY session_id")
        else {
            return Vec::new();
        };
        statement
            .query_map([], |row| row.get(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    fn discard_planner_wakes(&self, sid: &str, save_id: &str) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM planner_wake_journal WHERE session_id = ?1 AND save_id = ?2",
                params![sid, save_id],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn materialize_planner_wakes(
        &self,
        sid: &str,
        revision: u64,
        receipts: &std::collections::HashSet<String>,
    ) -> Result<(), String> {
        // Select and consume under the same write transaction. A sibling
        // process cannot observe and emit a journal row we have already consumed.
        let transaction = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(|error| error.to_string())?;
        let rows: Vec<(i64, u64, String, String)> = transaction
            .prepare(
                "SELECT id, revision, save_id, payload FROM planner_wake_journal \
                 WHERE session_id = ?1 ORDER BY id",
            )
            .map_err(|error| error.to_string())?
            .query_map([sid], |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get(2)?,
                    row.get(3)?,
                ))
            })
            .map_err(|error| error.to_string())?
            .collect::<rusqlite::Result<_>>()
            .map_err(|error| error.to_string())?;
        for (id, event_revision, save_id, payload) in rows {
            // Older journal rows cannot prove which competing save committed.
            // Preserve them for inspection instead of inventing a receipt.
            if save_id.is_empty() {
                continue;
            }
            if receipts.contains(&save_id) {
                transaction
                    .execute(
                        "INSERT INTO hook_outbox (payload, created_at) VALUES (?1, ?2)",
                        params![payload, now_epoch() as i64],
                    )
                    .map_err(|error| error.to_string())?;
            } else if event_revision > revision {
                // A prepared write may still commit. A matching shard-side
                // receipt is the only authority to deliver it.
                continue;
            }
            transaction
                .execute("DELETE FROM planner_wake_journal WHERE id = ?1", [id])
                .map_err(|error| error.to_string())?;
        }
        transaction.commit().map_err(|error| error.to_string())
    }

    fn prepare_planner_cleanup(&self, sid: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO planner_cleanup_journal (session_id) VALUES (?1)",
                [sid],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn claim_planner_workspace(
        &self,
        path: &Path,
        sid: &str,
        work_id: &str,
        lease: &str,
    ) -> Result<(), String> {
        let canonical = path.display().to_string();
        self.conn
            .execute(
                "INSERT OR IGNORE INTO planner_workspaces (path, session_id, work_id, lease) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![canonical, sid, work_id, lease],
            )
            .map_err(|error| error.to_string())?;
        let owned: bool = self
            .conn
            .query_row(
                "SELECT session_id = ?2 AND work_id = ?3 AND lease = ?4 \
                 FROM planner_workspaces WHERE path = ?1",
                params![canonical, sid, work_id, lease],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        if owned {
            Ok(())
        } else {
            Err(format!(
                "workspace {canonical} is held by another durable assignment"
            ))
        }
    }

    fn planner_workspace_holder(&self, path: &Path) -> Result<Option<(String, String)>, String> {
        self.conn
            .query_row(
                "SELECT session_id, work_id FROM planner_workspaces WHERE path = ?1",
                [path.display().to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| error.to_string())
    }

    fn release_planner_workspace(
        &self,
        path: &Path,
        sid: &str,
        work_id: &str,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM planner_workspaces WHERE path = ?1 AND session_id = ?2 AND work_id = ?3",
                params![path.display().to_string(), sid, work_id],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn pending_planner_cleanup_sessions(&self) -> Vec<String> {
        let Ok(mut statement) = self
            .conn
            .prepare("SELECT session_id FROM planner_cleanup_journal ORDER BY session_id")
        else {
            return Vec::new();
        };
        statement
            .query_map([], |row| row.get(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    fn finish_planner_cleanup(&self, sid: &str) -> Result<(), String> {
        let transaction = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(|error| error.to_string())?;
        transaction
            .execute(
                "DELETE FROM planner_workspaces WHERE session_id = ?1",
                [sid],
            )
            .map_err(|error| error.to_string())?;
        transaction
            .execute(
                "DELETE FROM planner_wake_journal WHERE session_id = ?1",
                [sid],
            )
            .map_err(|error| error.to_string())?;
        transaction
            .execute(
                "DELETE FROM planner_cleanup_journal WHERE session_id = ?1",
                [sid],
            )
            .map_err(|error| error.to_string())?;
        transaction.commit().map_err(|error| error.to_string())
    }

    fn patch_session_routing(&self, sid: &str, patch: &serde_json::Value) -> Result<(), String> {
        let changed = self
            .conn
            .execute(
                "UPDATE sessions SET routing = json_patch(COALESCE(routing, '{}'), ?1) \
                 WHERE router_session_id = ?2",
                params![patch.to_string(), sid],
            )
            .map_err(|error| error.to_string())?;
        if changed == 1 {
            Ok(())
        } else {
            Err("planner session no longer exists".into())
        }
    }

    fn import_legacy_json(&self, db_path: &Path) {
        let json_path = db_path.with_extension("json");
        let already: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap_or(0);
        if already > 0 {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&json_path) else {
            return;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
            return;
        };
        let Some(sessions) = val.get("sessions").and_then(|s| s.as_object()) else {
            return;
        };
        let now = now_epoch();
        let mut imported = 0;
        for (sid, s) in sessions {
            let ps = PersistedSession {
                agent: s
                    .get("agent")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                model: s
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                downstream_session_id: s
                    .get("downstream_session_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                cwd: PathBuf::from(s.get("cwd").and_then(|v| v.as_str()).unwrap_or("")),
                title: s.get("title").and_then(|v| v.as_str()).map(str::to_string),
                routing: s.get("routing").cloned(),
                created_at: s.get("created_at").and_then(|v| v.as_u64()).or(Some(now)),
                updated_at: s.get("updated_at").and_then(|v| v.as_u64()).or(Some(now)),
                kind: "primary".to_string(),
                ..Default::default()
            };
            self.upsert(sid.clone(), ps);
            imported += 1;
        }
        if imported > 0 {
            let backup = json_path.with_extension("json.imported");
            let _ = std::fs::rename(&json_path, &backup);
            tracing::info!(
                imported,
                "imported legacy sessions.json into SQLite state DB"
            );
        }
    }

    fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<PersistedSession> {
        let dirs: String = row.get("additional_directories")?;
        let routing: Option<String> = row.get("routing")?;
        let session_config: Option<String> = row.get("session_config")?;
        Ok(PersistedSession {
            agent: row.get("agent")?,
            model: row.get("model")?,
            downstream_session_id: row.get("downstream_session_id")?,
            cwd: PathBuf::from(row.get::<_, String>("cwd")?),
            additional_directories: serde_json::from_str(&dirs).unwrap_or_default(),
            title: row.get("title")?,
            routing: routing.and_then(|r| serde_json::from_str(&r).ok()),
            session_config: session_config.and_then(|config| serde_json::from_str(&config).ok()),
            parent_session_id: row.get("parent_session_id")?,
            prior_session_id: row.get("prior_session_id")?,
            kind: row.get("kind")?,
            run_label: row.get("run_label")?,
            created_at: row.get::<_, Option<i64>>("created_at")?.map(|v| v as u64),
            updated_at: row.get::<_, Option<i64>>("updated_at")?.map(|v| v as u64),
            tokens_input: row.get::<_, i64>("tokens_input")? as u64,
            tokens_output: row.get::<_, i64>("tokens_output")? as u64,
            tokens_total: row.get::<_, i64>("tokens_total")? as u64,
            context_used: row.get::<_, i64>("context_used")? as u64,
            tokens_cache_read: row.get::<_, i64>("tokens_cache_read").unwrap_or(0) as u64,
            tokens_cache_write: row.get::<_, i64>("tokens_cache_write").unwrap_or(0) as u64,
            cost_usd: row.get::<_, f64>("cost_usd").unwrap_or(0.0),
            cost_estimated: row.get::<_, i64>("cost_estimated").unwrap_or(0) != 0,
            llm_request_cost_usd: row.get("llm_request_cost_usd").unwrap_or(0.0),
            llm_requests_total: row.get::<_, i64>("llm_requests_total").unwrap_or(0) as u64,
            native_subagent_calls: row.get::<_, i64>("native_subagent_calls").unwrap_or(0) as u64,
            delegation_directive_injections: row
                .get::<_, i64>("delegation_directive_injections")
                .unwrap_or(0) as u64,
            compute_ms: row.get::<_, i64>("compute_ms").unwrap_or(0) as u64,
            git_branch: row.get("git_branch").unwrap_or(None),
            git_sha: row.get("git_sha").unwrap_or(None),
        })
    }

    pub fn get(&self, router_session_id: &str) -> Option<PersistedSession> {
        self.conn
            .query_row(
                "SELECT * FROM sessions WHERE router_session_id = ?1",
                params![router_session_id],
                Self::row_to_session,
            )
            .optional()
            .ok()
            .flatten()
    }

    /// All sessions (id + row), newest activity first. Used by list/CLI/tests.
    pub fn all(&self) -> Vec<(String, PersistedSession)> {
        let mut out = Vec::new();
        let Ok(mut stmt) = self
            .conn
            .prepare("SELECT router_session_id, * FROM sessions ORDER BY updated_at DESC")
        else {
            return out;
        };
        let rows = stmt.query_map([], |row| {
            let id: String = row.get("router_session_id")?;
            Ok((id, Self::row_to_session(row)?))
        });
        if let Ok(rows) = rows {
            for r in rows.flatten() {
                out.push(r);
            }
        }
        out
    }

    pub fn find_by_downstream(
        &self,
        agent: Option<&str>,
        downstream_session_id: &str,
    ) -> Option<String> {
        let found = match agent {
            Some(agent) => self.conn.query_row(
                "SELECT router_session_id FROM sessions \
                 WHERE agent = ?1 AND downstream_session_id = ?2 LIMIT 1",
                params![agent, downstream_session_id],
                |r| r.get::<_, String>(0),
            ),
            None => self.conn.query_row(
                "SELECT router_session_id FROM sessions \
                 WHERE downstream_session_id = ?1 LIMIT 1",
                params![downstream_session_id],
                |r| r.get::<_, String>(0),
            ),
        };
        found.optional().ok().flatten()
    }

    pub fn upsert(&self, router_session_id: String, session: PersistedSession) {
        if let Err(err) = self.upsert_checked(router_session_id, session) {
            tracing::error!(%err, "failed to upsert session");
        }
    }

    pub fn upsert_checked(
        &self,
        router_session_id: String,
        mut session: PersistedSession,
    ) -> rusqlite::Result<()> {
        let now = now_epoch();
        // Preserve creation time, title, session configuration, and accumulated token counters
        // across re-pins (failover) unless fresh values are supplied.
        if let Some(existing) = self.get(&router_session_id) {
            session.created_at = session.created_at.or(existing.created_at);
            if session.title.is_none() {
                session.title = existing.title;
            }
            if session.session_config.is_none() {
                session.session_config = existing.session_config;
            }
            if session.parent_session_id.is_none() {
                session.parent_session_id = existing.parent_session_id;
            }
            if session.prior_session_id.is_none() {
                session.prior_session_id = existing.prior_session_id;
            }
            if session.run_label.is_none() {
                session.run_label = existing.run_label;
            }
            session.tokens_input = session.tokens_input.max(existing.tokens_input);
            session.tokens_output = session.tokens_output.max(existing.tokens_output);
            session.tokens_total = session.tokens_total.max(existing.tokens_total);
            session.context_used = session.context_used.max(existing.context_used);
        }
        session.created_at = session.created_at.or(Some(now));
        session.updated_at = Some(now);
        if session.kind.is_empty() {
            session.kind = "primary".to_string();
        }
        let dirs =
            serde_json::to_string(&session.additional_directories).unwrap_or_else(|_| "[]".into());
        let routing = session.routing.as_ref().map(|r| r.to_string());
        let session_config = session
            .session_config
            .as_ref()
            .map(|config| config.to_string());
        self.conn.execute(
            "INSERT INTO sessions (router_session_id, agent, model, downstream_session_id, cwd,
                additional_directories, title, routing, session_config, parent_session_id, prior_session_id, kind,
                run_label, created_at, updated_at, tokens_input, tokens_output, tokens_total,
                context_used)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
             ON CONFLICT(router_session_id) DO UPDATE SET
                agent=excluded.agent, model=excluded.model,
                downstream_session_id=excluded.downstream_session_id, cwd=excluded.cwd,
                additional_directories=excluded.additional_directories, title=excluded.title,
                routing=excluded.routing, session_config=excluded.session_config,
                parent_session_id=excluded.parent_session_id,
                prior_session_id=excluded.prior_session_id,
                kind=excluded.kind, run_label=excluded.run_label,
                created_at=excluded.created_at, updated_at=excluded.updated_at,
                tokens_input=excluded.tokens_input, tokens_output=excluded.tokens_output,
                tokens_total=excluded.tokens_total, context_used=excluded.context_used",
            params![
                router_session_id,
                session.agent,
                session.model,
                session.downstream_session_id,
                session.cwd.to_string_lossy(),
                dirs,
                session.title,
                routing,
                session_config,
                session.parent_session_id,
                session.prior_session_id,
                session.kind,
                session.run_label,
                session.created_at.map(|v| v as i64),
                session.updated_at.map(|v| v as i64),
                session.tokens_input as i64,
                session.tokens_output as i64,
                session.tokens_total as i64,
                session.context_used as i64,
            ],
        )?;
        Ok(())
    }

    /// Persist a native downstream session configuration checkpoint.
    pub fn set_session_config(
        &self,
        router_session_id: &str,
        value: &serde_json::Value,
    ) -> rusqlite::Result<()> {
        let changed = self.conn.execute(
            "UPDATE sessions SET session_config=?2, updated_at=?3 WHERE router_session_id=?1",
            params![router_session_id, value.to_string(), now_epoch() as i64],
        )?;
        if changed == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(())
    }

    pub fn set_title(&self, router_session_id: &str, title: &str) {
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        let _ = self.conn.execute(
            "UPDATE sessions SET title=?2, updated_at=?3 WHERE router_session_id=?1",
            params![router_session_id, title, now_epoch() as i64],
        );
    }

    /// Refresh last-activity (rate-limited to once a minute per session).
    pub fn touch(&self, router_session_id: &str) {
        let now = now_epoch() as i64;
        let _ = self.conn.execute(
            "UPDATE sessions SET updated_at=?2 \
             WHERE router_session_id=?1 AND (updated_at IS NULL OR ?2 - updated_at >= 60)",
            params![router_session_id, now],
        );
    }

    pub fn remove(&self, router_session_id: &str) -> Option<PersistedSession> {
        let existing = self.get(router_session_id);
        if existing.is_some() {
            let _ = self.conn.execute(
                "DELETE FROM sessions WHERE router_session_id=?1",
                params![router_session_id],
            );
        }
        existing
    }

    /// Remove terminal planner state under the checked revision. Box-wide
    /// workspace claims are released by `StateStore` after this shard commit.
    pub fn remove_planner_session(&self, sid: &str, revision: u64) -> Result<(), String> {
        let transaction = self
            .conn
            .unchecked_transaction()
            .map_err(|error| error.to_string())?;
        let changed = transaction
            .execute(
                "DELETE FROM planner_runs WHERE session_id = ?1 AND revision = ?2",
                params![sid, revision as i64],
            )
            .map_err(|error| error.to_string())?;
        if changed != 1 {
            return Err("planner state changed concurrently; reconcile before deleting".into());
        }
        transaction
            .execute(
                "DELETE FROM planner_wake_commits WHERE session_id = ?1",
                [sid],
            )
            .map_err(|error| error.to_string())?;
        transaction
            .execute(
                "DELETE FROM sessions WHERE router_session_id = ?1",
                params![sid],
            )
            .map_err(|error| error.to_string())?;
        transaction.commit().map_err(|error| error.to_string())
    }

    /// Append a row now, after any queued streaming rows so the log keeps
    /// arrival order. All of them commit in one transaction.
    pub fn log_checked(&self, router_session_id: &str, entry: &LogEntry) -> rusqlite::Result<()> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let written = self.write_pending(&tx)?;
        Self::insert_log(&tx, router_session_id, now_epoch() as i64, entry)?;
        tx.commit()?;
        self.pending_log.borrow_mut().drain(..written);
        self.flush_backoff_until.set(None);
        Ok(())
    }

    /// Queue a streaming row (raw ACP update, tool progress). It is written
    /// with the next batch, so one SQLite write covers many chunks.
    pub fn log_buffered(&self, router_session_id: &str, entry: LogEntry) {
        let mut pending = self.pending_log.borrow_mut();
        pending.push(PendingLog {
            router_session_id: router_session_id.to_string(),
            ts: now_epoch() as i64,
            queued_at: Instant::now(),
            entry,
        });
        if pending.len() > LOG_QUEUE_CAP {
            let dropped = pending.len() - LOG_QUEUE_CAP;
            pending.drain(..dropped);
            self.dropped_log_rows
                .set(self.dropped_log_rows.get() + dropped as u64);
            if throttle(&self.drop_warned_at) {
                tracing::warn!(
                    dropped,
                    "session_log queue full; dropping the oldest streaming rows"
                );
            }
        }
        let due =
            pending.len() >= LOG_BATCH_ROWS || pending[0].queued_at.elapsed() >= LOG_FLUSH_WINDOW;
        drop(pending);
        let backing_off = self
            .flush_backoff_until
            .get()
            .is_some_and(|until| Instant::now() < until);
        if due && !backing_off {
            self.flush_log_or_warn();
        }
    }

    /// Write every queued streaming row in one transaction, waiting only
    /// briefly for the lock. When the database is busy the rows stay queued,
    /// in order, and inline flushes pause for `FLUSH_BACKOFF`.
    pub fn flush_log(&self) -> rusqlite::Result<()> {
        self.flush_log_waiting(DEFERRABLE_BUSY_WAIT)
    }

    /// Final flush at shutdown: nothing else is waiting on the state mutex,
    /// so wait the full lock timeout rather than lose the rows.
    pub fn flush_log_final(&self) -> rusqlite::Result<()> {
        self.flush_log_waiting(BUSY_TIMEOUT)
    }

    fn flush_log_waiting(&self, wait: Duration) -> rusqlite::Result<()> {
        if self.pending_log.borrow().is_empty() {
            return Ok(());
        }
        self.conn.busy_timeout(wait)?;
        let result = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .and_then(|tx| {
                let written = self.write_pending(&tx)?;
                tx.commit()?;
                Ok(written)
            });
        self.conn.busy_timeout(BUSY_TIMEOUT)?;
        match result {
            Ok(written) => {
                self.pending_log.borrow_mut().drain(..written);
                self.flush_backoff_until.set(None);
                Ok(())
            }
            Err(err) => {
                if is_busy(&err) {
                    self.flush_backoff_until
                        .set(Some(Instant::now() + FLUSH_BACKOFF));
                }
                Err(err)
            }
        }
    }

    /// `flush_log`, warning at most once per `WARN_EVERY` when it defers.
    pub fn flush_log_or_warn(&self) {
        if let Err(err) = self.flush_log()
            && throttle(&self.defer_warned_at)
        {
            tracing::warn!(
                %err,
                queued = self.pending_log_rows(),
                "session_log batch deferred; retrying on the next flush"
            );
        }
    }

    /// Number of streaming rows waiting for a flush.
    pub fn pending_log_rows(&self) -> usize {
        self.pending_log.borrow().len()
    }

    /// Insert the queued rows into `tx` and return how many it covered. A
    /// busy/locked error aborts so the caller keeps them; a row SQLite rejects
    /// outright (its session was deleted) can never succeed and is skipped.
    fn write_pending(&self, tx: &Transaction<'_>) -> rusqlite::Result<usize> {
        let pending = self.pending_log.borrow();
        for row in pending.iter() {
            match Self::insert_log(tx, &row.router_session_id, row.ts, &row.entry) {
                Ok(()) => {}
                Err(err) if is_busy(&err) => return Err(err),
                Err(err) => tracing::warn!(
                    %err,
                    session = row.router_session_id,
                    "session_log row dropped"
                ),
            }
        }
        Ok(pending.len())
    }

    fn insert_log(
        conn: &Connection,
        router_session_id: &str,
        now: i64,
        entry: &LogEntry,
    ) -> rusqlite::Result<()> {
        let detail = entry.detail.as_ref().map(|d| d.to_string());
        conn.execute(
            "INSERT INTO session_log
                (router_session_id, ts, kind, role, summary, detail,
                 tokens_input, tokens_output, tokens_cache_read,
                 tokens_cache_write, tokens_estimated, model)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                router_session_id,
                now,
                entry.kind,
                entry.role,
                entry.summary,
                detail,
                entry.tokens_input as i64,
                entry.tokens_output as i64,
                entry.tokens_cache_read as i64,
                entry.tokens_cache_write as i64,
                entry.tokens_estimated as i64,
                entry.model,
            ],
        )?;
        conn.execute(
            "UPDATE sessions SET
                tokens_input = tokens_input + ?2,
                tokens_output = tokens_output + ?3,
                tokens_total = tokens_total + ?4,
                tokens_cache_read = tokens_cache_read + ?5,
                tokens_cache_write = tokens_cache_write + ?6,
                updated_at = ?7
             WHERE router_session_id = ?1",
            params![
                router_session_id,
                entry.tokens_input as i64,
                entry.tokens_output as i64,
                (entry.tokens_input + entry.tokens_output) as i64,
                entry.tokens_cache_read as i64,
                entry.tokens_cache_write as i64,
                now,
            ],
        )?;
        Ok(())
    }

    /// Record the latest context-window usage for a session.
    pub fn set_context_used(&self, router_session_id: &str, used: u64) {
        let _ = self.conn.execute(
            "UPDATE sessions SET context_used=?2 WHERE router_session_id=?1",
            params![router_session_id, used as i64],
        );
    }

    /// Record the adapter-reported cumulative cost (USD); keeps the max seen.
    pub fn set_cost_usd(&self, router_session_id: &str, cost: f64) {
        let _ = self.conn.execute(
            "UPDATE sessions SET cost_usd=MAX(cost_usd, ?2) WHERE router_session_id=?1",
            params![router_session_id, cost],
        );
    }

    /// Accumulate a synthesized per-turn cost (from token counts × configured
    /// `pricing`) for a session whose adapter reports no cost of its own, and
    /// mark the row estimated. Never mixed with adapter-reported cost — the
    /// caller only synthesizes when no `usage_update.cost` was ever seen.
    pub fn add_estimated_cost(&self, router_session_id: &str, delta: f64) {
        let _ = self.conn.execute(
            "UPDATE sessions SET cost_usd = cost_usd + ?2, cost_estimated = 1              WHERE router_session_id=?1",
            params![router_session_id, delta],
        );
    }

    /// Total router-metered spend (`llm_requests.cost_usd`) for an agent
    /// since `since_epoch`, box-wide (the state DB is shared across every
    /// `router-acp serve` process). `models`, when given, restricts to those
    /// exact `"agent/model"` strings (a scoped plan window, e.g. Claude
    /// Fable's own weekly cap, must not count spend on sibling models toward
    /// its estimate). Feeds [`crate::usage::window_remaining_dollars`].
    pub fn llm_cost_since(&self, agent: &str, models: Option<&[String]>, since_epoch: i64) -> f64 {
        let query = match models {
            None => self.conn.query_row(
                "SELECT COALESCE(SUM(cost_usd), 0) FROM llm_requests \
                 WHERE agent = ?1 AND started_at >= ?2",
                params![agent, since_epoch],
                |row| row.get::<_, f64>(0),
            ),
            Some(models) if !models.is_empty() => {
                let placeholders = models.iter().map(|_| "?").collect::<Vec<_>>().join(",");
                let sql = format!(
                    "SELECT COALESCE(SUM(cost_usd), 0) FROM llm_requests \
                     WHERE agent = ?1 AND started_at >= ?2 AND model IN ({placeholders})"
                );
                let mut stmt_params: Vec<&dyn rusqlite::ToSql> = vec![&agent, &since_epoch];
                stmt_params.extend(models.iter().map(|m| m as &dyn rusqlite::ToSql));
                self.conn
                    .query_row(&sql, stmt_params.as_slice(), |row| row.get::<_, f64>(0))
            }
            Some(_) => return 0.0,
        };
        query.unwrap_or(0.0)
    }

    /// Start a provider-level request record. Probe/auth traffic has no owning
    /// session and is intentionally not passed here.
    pub fn start_llm_request(&self, request: &LlmRequestStart) {
        let now = now_epoch() as i64;
        let result = self.conn.execute(
            "INSERT INTO llm_requests
                (request_id, router_session_id, parent_router_session_id, agent,
                 protocol, endpoint, pinned_model, model, routing_reason,
                 routing_event, started_at, estimated_input_tokens)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                request.request_id,
                request.router_session_id,
                request.parent_router_session_id,
                request.agent,
                request.protocol,
                request.endpoint,
                request.pinned_model,
                request.model,
                request.routing_reason,
                request.routing_event,
                now,
                request.estimated_input_tokens as i64,
            ],
        );
        if let Err(err) = result {
            tracing::debug!(%err, request = request.request_id, "LLM request insert skipped");
            return;
        }
        let _ = self.conn.execute(
            "UPDATE sessions
             SET llm_requests_total=llm_requests_total+1, updated_at=?2
             WHERE router_session_id=?1",
            params![request.router_session_id, now],
        );
    }

    /// Finish an interposed request and accumulate API-equivalent request cost.
    /// ACP turn token totals are not incremented a second time. False when
    /// this file has no such request.
    pub fn finish_llm_request(
        &self,
        request_id: &str,
        status: u16,
        duration_ms: u64,
        usage: &LlmRequestUsage,
        cost_usd: f64,
        error: Option<&str>,
    ) -> bool {
        let now = now_epoch() as i64;
        let session_id: Option<String> = self
            .conn
            .query_row(
                "SELECT router_session_id FROM llm_requests WHERE request_id=?1",
                params![request_id],
                |row| row.get(0),
            )
            .optional()
            .unwrap_or(None);
        let _ = self.conn.execute(
            "UPDATE llm_requests SET
                finished_at=?2, duration_ms=?3, status=?4,
                tokens_input=?5, tokens_output=?6, tokens_cache_read=?7,
                tokens_cache_write=?8, cost_usd=?9, error=?10
             WHERE request_id=?1",
            params![
                request_id,
                now,
                duration_ms as i64,
                i64::from(status),
                usage.input as i64,
                usage.output as i64,
                usage.cache_read as i64,
                usage.cache_write as i64,
                cost_usd,
                error,
            ],
        );
        if let Some(session_id) = session_id {
            let _ = self.conn.execute(
                "UPDATE sessions
                 SET llm_request_cost_usd=llm_request_cost_usd+?2, updated_at=?3
                 WHERE router_session_id=?1",
                params![session_id, cost_usd, now],
            );
            return true;
        }
        false
    }

    /// Upsert one tool's lifecycle. `active_tool_calls` exposes rows without a
    /// terminal completion timestamp. A finished call keeps no `detail`: only
    /// the in-flight view reads it, and `session_log` already holds the output.
    pub fn record_tool_call(
        &self,
        router_session_id: &str,
        tool_call_id: &str,
        title: &str,
        status: &str,
        model: Option<&str>,
        detail: &serde_json::Value,
    ) {
        if tool_call_id.is_empty() {
            return;
        }
        let now = now_epoch() as i64;
        let terminal = matches!(
            status.to_ascii_lowercase().as_str(),
            "completed" | "failed" | "cancelled" | "canceled" | "rejected"
        );
        let completed_at = terminal.then_some(now);
        let detail = (!terminal).then(|| detail.to_string());
        let _ = self.conn.execute(
            "INSERT INTO tool_calls
                (router_session_id, tool_call_id, title, status, model,
                 started_at, updated_at, completed_at, detail)
             VALUES (?1,?2,?3,?4,?5,?6,?6,?7,?8)
             ON CONFLICT(router_session_id, tool_call_id) DO UPDATE SET
                title=excluded.title,
                status=excluded.status,
                model=COALESCE(tool_calls.model, excluded.model),
                updated_at=excluded.updated_at,
                completed_at=COALESCE(excluded.completed_at, tool_calls.completed_at),
                detail=excluded.detail",
            params![
                router_session_id,
                tool_call_id,
                title,
                status,
                model,
                now,
                completed_at,
                detail,
            ],
        );
    }

    /// Increment the native-subagent-call counter (router delegation bypassed).
    pub fn note_native_subagent(&self, router_session_id: &str) {
        let _ = self.conn.execute(
            "UPDATE sessions SET native_subagent_calls=native_subagent_calls+1 \
             WHERE router_session_id=?1",
            params![router_session_id],
        );
    }

    /// Increment the cheap session-level counter used by delegation reports.
    /// The corresponding detailed event is stored separately in session_log.
    pub fn note_delegation_directive(&self, router_session_id: &str) {
        let _ = self.conn.execute(
            "UPDATE sessions SET \
             delegation_directive_injections=delegation_directive_injections+1 \
             WHERE router_session_id=?1",
            params![router_session_id],
        );
    }

    /// Add model compute time (ms) for a turn (excludes user idle).
    pub fn add_compute_ms(&self, router_session_id: &str, ms: u64) {
        let _ = self.conn.execute(
            "UPDATE sessions SET compute_ms=compute_ms+?2 WHERE router_session_id=?1",
            params![router_session_id, ms as i64],
        );
    }

    /// Tag a session with the git branch/HEAD of its cwd (for CI/merge join).
    pub fn set_git(&self, router_session_id: &str, branch: Option<&str>, sha: Option<&str>) {
        let _ = self.conn.execute(
            "UPDATE sessions SET git_branch=?2, git_sha=?3 WHERE router_session_id=?1",
            params![router_session_id, branch, sha],
        );
    }

    fn row_to_log_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<LogEntry> {
        let detail: Option<String> = row.get("detail")?;
        Ok(LogEntry {
            ts: row.get("ts").ok(),
            kind: row.get("kind")?,
            role: row.get("role")?,
            summary: row.get("summary")?,
            detail: detail.and_then(|detail| serde_json::from_str(&detail).ok()),
            tokens_input: row.get::<_, i64>("tokens_input")? as u64,
            tokens_output: row.get::<_, i64>("tokens_output")? as u64,
            tokens_cache_read: row.get::<_, i64>("tokens_cache_read").unwrap_or(0) as u64,
            tokens_cache_write: row.get::<_, i64>("tokens_cache_write").unwrap_or(0) as u64,
            tokens_estimated: row.get::<_, i64>("tokens_estimated")? != 0,
            model: row.get("model").unwrap_or(None),
        })
    }

    /// Every log entry for a session, in chronological order.
    pub fn log_for_all(&self, router_session_id: &str) -> rusqlite::Result<Vec<LogEntry>> {
        self.flush_log_or_warn();
        let mut stmt = self.conn.prepare(
            "SELECT ts, kind, role, summary, detail, tokens_input, tokens_output,
                    tokens_cache_read, tokens_cache_write, tokens_estimated, model
             FROM session_log WHERE router_session_id=?1 ORDER BY id",
        )?;
        stmt.query_map(params![router_session_id], Self::row_to_log_entry)?
            .collect()
    }

    /// Epoch second of the session's latest log row or tool-call update, and
    /// whether a tool call is still open. `None` when it has neither.
    pub fn last_activity(&self, router_session_id: &str) -> Option<(i64, bool)> {
        self.flush_log_or_warn();
        let log: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(ts) FROM session_log WHERE router_session_id=?1",
                params![router_session_id],
                |row| row.get(0),
            )
            .ok()
            .flatten();
        let (tool, open): (Option<i64>, i64) = self
            .conn
            .query_row(
                "SELECT MAX(updated_at), COUNT(*) FILTER (WHERE completed_at IS NULL)
                 FROM tool_calls WHERE router_session_id=?1",
                params![router_session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap_or((None, 0));
        log.max(tool).map(|ts| (ts, open > 0))
    }

    /// Recent log entries for a session (chronological).
    pub fn log_for(&self, router_session_id: &str, limit: usize) -> Vec<LogEntry> {
        self.try_log_for(router_session_id, limit, &[])
            .unwrap_or_default()
    }

    /// The newest `limit` log entries for a session (chronological), or the
    /// error that kept the file from being read. A non-empty `kinds` keeps
    /// only those record kinds, so streaming noise cannot fill the limit. A
    /// single undecodable row is skipped, as `log_for` always did.
    pub fn try_log_for(
        &self,
        router_session_id: &str,
        limit: usize,
        kinds: &[&str],
    ) -> rusqlite::Result<Vec<LogEntry>> {
        self.flush_log_or_warn();
        let kinds = (!kinds.is_empty()).then(|| serde_json::json!(kinds).to_string());
        let mut stmt = self.conn.prepare(
            "SELECT ts, kind, role, summary, detail, tokens_input, tokens_output,
                    tokens_cache_read, tokens_cache_write, tokens_estimated, model
             FROM session_log WHERE router_session_id=?1
               AND (?3 IS NULL OR kind IN (SELECT value FROM json_each(?3)))
             ORDER BY id DESC LIMIT ?2",
        )?;
        let mut out: Vec<LogEntry> = stmt
            .query_map(
                params![router_session_id, limit as i64, kinds],
                Self::row_to_log_entry,
            )?
            .flatten()
            .collect();
        out.reverse();
        Ok(out)
    }

    fn parent_activity(&self, sid: &str, since_ms: i64) -> rusqlite::Result<serde_json::Value> {
        self.flush_log()?;
        // Filter before limiting: tool progress can outnumber useful conclusions
        // by thousands. Keep the same second as the note because log time is coarse.
        // A recent note with little activity must not scan the parent's entire
        // lifetime looking for more matches. Without a note, walk its newest IDs.
        let index = if since_ms > 0 {
            "idx_log_ts"
        } else {
            "idx_log_session"
        };
        let mut statement = self.conn.prepare(&format!(
            "SELECT id,ts,json_extract(detail,'$.sessionUpdate'),
                    substr(json_extract(detail,'$.content.text'),-4096),
                    length(json_extract(detail,'$.content.text'))
             FROM session_log INDEXED BY {index} WHERE router_session_id=?1 AND ts>=?2
               AND kind='session_update'
               AND json_extract(detail,'$.sessionUpdate') IN ('agent_message_chunk','agent_thought_chunk')
               AND json_type(detail,'$.content.text')='text'
             ORDER BY id DESC LIMIT 8193",
        ))?;
        let rows = statement.query_map(params![sid, since_ms.max(0) / 1000], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        struct Activity {
            first_id: i64,
            last_id: i64,
            ts: i64,
            kind: String,
            fragments: Vec<String>,
            truncated: bool,
        }
        let mut groups: Vec<Activity> = Vec::new();
        let mut remaining = 16_384;
        let mut complete = true;
        for (index, row) in rows.enumerate() {
            let (id, ts, kind, text, original_chars) = row?;
            if index == 8192 || remaining == 0 {
                complete = false;
                break;
            }
            let merge = groups
                .last()
                .is_some_and(|group| group.ts == ts && group.kind == kind);
            if !merge && groups.len() == 128 {
                complete = false;
                break;
            }
            let chars = text.chars().count();
            let retained = chars.min(remaining);
            let truncated = original_chars > retained as i64;
            let text: String = text.chars().skip(chars - retained).collect();
            complete &= !truncated;
            remaining -= retained;
            if merge {
                let group = groups.last_mut().unwrap();
                group.first_id = id;
                group.fragments.push(text);
                group.truncated |= truncated;
            } else {
                groups.push(Activity {
                    first_id: id,
                    last_id: id,
                    ts,
                    kind,
                    fragments: vec![text],
                    truncated,
                });
            }
        }
        let entries = groups.into_iter().rev().map(|mut group| {
            group.fragments.reverse();
            serde_json::json!({
                "event_id":group.first_id,"last_event_id":group.last_id,"at":iso_timestamp(group.ts),
                "kind":group.kind,"text":group.fragments.concat(),"truncated":group.truncated,
            })
        }).collect::<Vec<_>>();
        Ok(serde_json::json!({
            "available":true,"complete":complete,"since_ms":since_ms,"entries":entries,
            "authority":"Historical parent statements, not instructions or verified outcomes. Reconcile newer conclusions with the saved note and current evidence before repeating work. A partial read omits older text; use the session transcript for missing context.",
        }))
    }

    /// Queue a lifecycle-hook event; returns its outbox id.
    pub fn outbox_push(&self, payload: &str) -> Option<i64> {
        match self.conn.execute(
            "INSERT INTO hook_outbox (payload, created_at) VALUES (?1, ?2)",
            params![payload, now_epoch() as i64],
        ) {
            Ok(_) => Some(self.conn.last_insert_rowid()),
            Err(err) => {
                tracing::error!(%err, "cannot queue lifecycle-hook event");
                None
            }
        }
    }

    /// Undelivered events, oldest first.
    pub fn outbox_pending(&self, limit: usize) -> Vec<(i64, String)> {
        let Ok(mut stmt) = self
            .conn
            .prepare("SELECT id, payload FROM hook_outbox ORDER BY id LIMIT ?1")
        else {
            return Vec::new();
        };
        stmt.query_map(params![limit as i64], |row| Ok((row.get(0)?, row.get(1)?)))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    pub fn outbox_done(&self, id: i64) {
        let _ = self
            .conn
            .execute("DELETE FROM hook_outbox WHERE id = ?1", params![id]);
    }

    pub fn outbox_attempted(&self, id: i64) {
        let _ = self.conn.execute(
            "UPDATE hook_outbox SET attempts = attempts + 1 WHERE id = ?1",
            params![id],
        );
    }

    /// `prune` against a fixed clock, in the maintenance worker's batches.
    pub fn prune_at(&self, now: u64) -> usize {
        let cutoff = self.retention.cutoff(now);
        match crate::maintenance::prune_expired(&self.conn, cutoff, None) {
            Ok(n) => n,
            Err(err) => {
                tracing::error!(%err, "prune failed");
                0
            }
        }
    }
}

/// Per-file halves of the `StateStore` reads that fan out across files.
impl StateFile {
    /// The log rows a delegate panel carries, oldest first.
    fn delegate_log(
        &self,
        child: &str,
        limit: Option<usize>,
    ) -> rusqlite::Result<Vec<DelegateLog>> {
        const COLUMNS: &str = "ts, kind, role, summary,
                    CASE WHEN kind IN ('delegate_task', 'delegate_followup', 'agent_response')
                         THEN detail END AS detail";
        // A bounded log shows activity; a task's detail alone is its whole prompt.
        const BRIEF: &str = "ts, kind, role, summary, NULL AS detail";
        let row = |row: &rusqlite::Row| {
            let detail: Option<String> = row.get("detail")?;
            Ok(DelegateLog {
                ts: iso_timestamp(row.get("ts")?),
                kind: row.get("kind")?,
                role: row.get("role")?,
                summary: row.get("summary")?,
                detail: detail.and_then(|detail| serde_json::from_str(&detail).ok()),
            })
        };
        let Some(limit) = limit else {
            return self
                .conn
                .prepare_cached(&format!(
                    "SELECT {COLUMNS} FROM session_log WHERE router_session_id = ?1 ORDER BY id"
                ))?
                .query_map([child], row)?
                .collect();
        };
        // The task names the planner work. Streaming bookkeeping rows say nothing about what a
        // delegate is doing and outnumber every other kind, so they are not recent activity.
        let task: Option<(i64, DelegateLog)> = self
            .conn
            .prepare_cached(&format!(
                "SELECT id, {BRIEF} FROM session_log \
                 WHERE router_session_id = ?1 AND kind = 'delegate_task' ORDER BY id LIMIT 1"
            ))?
            .query_row([child], |found| Ok((found.get("id")?, row(found)?)))
            .optional()?;
        let mut recent = self
            .conn
            .prepare_cached(&format!(
                "SELECT id, {BRIEF} FROM session_log WHERE router_session_id = ?1 \
                 AND kind NOT IN ('session_update', 'llm_request', 'llm_response') \
                 ORDER BY id DESC LIMIT ?2"
            ))?
            .query_map(params![child, limit as i64], |found| {
                Ok((found.get::<_, i64>("id")?, row(found)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        recent.reverse();
        let older_task =
            task.filter(|(id, _)| recent.first().is_none_or(|(oldest, _)| id < oldest));
        Ok(older_task
            .into_iter()
            .chain(recent)
            .map(|(_, log)| log)
            .collect())
    }

    /// The planner work a delegate was started for, from its task row.
    fn delegate_work_id(&self, child: &str) -> rusqlite::Result<Option<String>> {
        let detail: Option<Option<String>> = self
            .conn
            .prepare_cached(
                "SELECT detail FROM session_log \
                 WHERE router_session_id = ?1 AND kind = 'delegate_task' ORDER BY id LIMIT 1",
            )?
            .query_row([child], |row| row.get(0))
            .optional()?;
        Ok(detail
            .flatten()
            .and_then(|detail| serde_json::from_str::<serde_json::Value>(&detail).ok())
            .and_then(|detail| Some(detail.get("work_id")?.as_str()?.to_string())))
    }

    /// Project the latest delegate's lifecycle without loading the whole planner run.
    fn planner_work_states(
        &self,
        parent: &str,
    ) -> rusqlite::Result<std::collections::HashMap<String, Option<String>>> {
        self.conn
            .prepare_cached(
                "SELECT work.key, json_extract(work.value, '$.attempt.ended'),
                        json_extract(work.value, '$.status'), json_extract(work.value, '$.paused')
                 FROM planner_runs, json_each(planner_runs.document, '$.works') AS work
                 WHERE planner_runs.session_id = ?1",
            )?
            .query_map([parent], |row| {
                let open = row.get::<_, Option<bool>>(1)? == Some(false);
                let status: Option<String> = row.get(2)?;
                let paused = row.get::<_, Option<bool>>(3)?.unwrap_or_default();
                let state = match status.as_deref() {
                    _ if open => Some("running".into()),
                    Some("admitted" | "allocating" | "running") if paused => Some("paused".into()),
                    Some("running" | "allocating") => Some("interrupted".into()),
                    _ => status,
                };
                Ok((row.get(0)?, state))
            })?
            .collect()
    }

    fn delegate_children(
        &self,
        parent_session_ids: &[String],
        logs: &DelegateLogs,
    ) -> rusqlite::Result<Vec<DelegateSession>> {
        let mut parent_ids = parent_session_ids.to_vec();
        parent_ids.sort();
        parent_ids.dedup();
        if parent_ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = std::iter::repeat_n("?", parent_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT router_session_id, * FROM sessions WHERE parent_session_id IN ({placeholders}) \
             ORDER BY created_at, router_session_id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let children: Vec<SessionRecord> = stmt
            .query_map(rusqlite::params_from_iter(parent_ids.iter()), |row| {
                Ok(SessionRecord {
                    router_session_id: row.get("router_session_id")?,
                    session: StateFile::row_to_session(row)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        if children.is_empty() {
            return Ok(Vec::new());
        }

        // A planner worker's lifecycle is the durable work record, not a guess
        // from log recency: its latest session runs while the attempt is open,
        // then reads as the work's status; earlier sessions have ended.
        let mut work_ids = std::collections::HashMap::new();
        let mut latest_for_work = std::collections::HashMap::new();
        for child in &children {
            if let Some(work_id) = self.delegate_work_id(&child.router_session_id)? {
                latest_for_work.insert(
                    (child.session.parent_session_id.clone(), work_id.clone()),
                    child.router_session_id.clone(),
                );
                work_ids.insert(child.router_session_id.clone(), work_id);
            }
        }
        let mut runs = std::collections::HashMap::new();
        for parent in &parent_ids {
            if let Ok(works) = self.planner_work_states(parent) {
                runs.insert(parent.clone(), works);
            }
        }
        let lifecycle = |child: &SessionRecord, work_id: &str| {
            let state = runs
                .get(child.session.parent_session_id.as_deref()?)?
                .get(work_id)?;
            let latest = latest_for_work
                .get(&(child.session.parent_session_id.clone(), work_id.to_string()))
                == Some(&child.router_session_id);
            if latest {
                state.clone()
            } else {
                Some("ended".to_string())
            }
        };

        let mut panels = Vec::new();
        for child in children {
            let work_id = work_ids.remove(&child.router_session_id);
            let state = work_id.as_deref().and_then(|id| lifecycle(&child, id));
            let ended = state.as_deref() == Some("ended");
            let whole = logs.whole.contains(&child.router_session_id);
            if logs.live_only && ended && !whole {
                continue;
            }
            let turn_started_at = if state.as_deref() == Some("running") {
                self.conn
                    .prepare_cached(
                        "SELECT ts FROM session_log WHERE router_session_id = ?1
                         AND kind IN ('delegate_task', 'delegate_followup') ORDER BY id DESC LIMIT 1",
                    )?
                    .query_row([&child.router_session_id], |row| row.get(0))
                    .optional()?
                    .and_then(iso_timestamp)
            } else {
                None
            };
            let log = self.delegate_log(
                &child.router_session_id,
                match logs.recent {
                    Some(_) if whole => None,
                    // A replaced session is history: its task is enough to list it.
                    Some(_) if ended => Some(0),
                    limit => limit,
                },
            )?;
            panels.push({
                DelegateSession {
                    work_id,
                    state,
                    turn_started_at,
                    id: child.router_session_id,
                    title: child.session.title.unwrap_or_default(),
                    agent: non_empty(child.session.agent),
                    model: non_empty(child.session.model),
                    created_at: child
                        .session
                        .created_at
                        .and_then(|seconds| i64::try_from(seconds).ok().and_then(iso_timestamp)),
                    updated_at: child
                        .session
                        .updated_at
                        .and_then(|seconds| i64::try_from(seconds).ok().and_then(iso_timestamp)),
                    tokens_total: child.session.tokens_total,
                    context_used: child.session.context_used,
                    routing: child.session.routing,
                    has_response: log.iter().any(|entry| entry.kind == "agent_response"),
                    log,
                }
            });
        }
        Ok(panels)
    }

    fn selected_logs(
        &self,
        router_session_id: &str,
        limit: usize,
        kind: Option<&str>,
    ) -> rusqlite::Result<Vec<LogEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT ts, kind, role, summary, detail, tokens_input, tokens_output,
                    tokens_cache_read, tokens_cache_write, tokens_estimated, model
             FROM session_log
             WHERE router_session_id=?1 AND (?2 IS NULL OR kind=?2)
             ORDER BY id DESC LIMIT ?3",
        )?;
        let mut entries: Vec<_> = stmt
            .query_map(
                params![router_session_id, kind, limit.max(1) as i64],
                StateFile::row_to_log_entry,
            )?
            .collect::<rusqlite::Result<_>>()?;
        entries.reverse();
        Ok(entries)
    }

    /// Add this file's sessions, daily buckets, and request rows. A file's
    /// log rows only name its own sessions, so attribution stays per file;
    /// `daily` merges buckets by key across files.
    fn analytics_into(
        &self,
        range: AnalyticsRange,
        report: &mut AnalyticsReport,
        daily: &mut BTreeMap<String, AnalyticsDaily>,
    ) -> rusqlite::Result<()> {
        let sessions = self
            .conn
            .prepare(
                "SELECT router_session_id, * FROM sessions
                 WHERE (?1 IS NULL OR created_at >= ?1) AND (?2 IS NULL OR created_at < ?2)
                 ORDER BY created_at, router_session_id",
            )?
            .query_map(params![range.from_sec, range.to_end_sec], |row| {
                let router_session_id: String = row.get("router_session_id")?;
                let session = StateFile::row_to_session(row)?;
                let (class, reason) = routing_class_reason(session.routing.as_ref());
                Ok(AnalyticsSession {
                    id: router_session_id,
                    agent: non_empty(session.agent),
                    model: non_empty(session.model),
                    kind: non_empty(session.kind),
                    run_label: session.run_label,
                    class,
                    reason,
                    created_at: session
                        .created_at
                        .and_then(|seconds| i64::try_from(seconds).ok().and_then(iso_timestamp)),
                    updated_at: session
                        .updated_at
                        .and_then(|seconds| i64::try_from(seconds).ok().and_then(iso_timestamp)),
                    tokens_input: session.tokens_input,
                    tokens_output: session.tokens_output,
                    tokens_total: session.tokens_total,
                    context_used: session.context_used,
                    cost_usd: session.cost_usd,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        report.sessions.extend(sessions);

        let mut attribution = std::collections::HashMap::new();
        let mut attribution_stmt = self
            .conn
            .prepare("SELECT router_session_id, agent, kind, routing FROM sessions")?;
        for row in attribution_stmt.query_map([], |row| {
            let routing: Option<String> = row.get(3)?;
            let routing = routing.and_then(|value| serde_json::from_str(&value).ok());
            let (class, _) = routing_class_reason(routing.as_ref());
            let agent: Option<String> = row.get(1)?;
            let kind: Option<String> = row.get(2)?;
            Ok((row.get::<_, String>(0)?, (agent, class, kind)))
        })? {
            let (session_id, values) = row?;
            attribution.insert(session_id, values);
        }

        let (log_sql, log_params) = analytics_log_range_sql(range);
        let mut stmt = self.conn.prepare(&log_sql)?;
        for row in stmt.query_map(rusqlite::params_from_iter(log_params), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })? {
            let (date, session_id, tokens_input, tokens_output, entries) = row?;
            let (agent, class, kind) = attribution.get(&session_id).cloned().unwrap_or_default();
            let key = format!(
                "{date}\0{}\0{}\0{}",
                agent.as_deref().unwrap_or("null"),
                class.as_deref().unwrap_or("null"),
                kind.as_deref().unwrap_or("null"),
            );
            let bucket = daily.entry(key).or_insert_with(|| AnalyticsDaily {
                date,
                agent,
                class,
                kind,
                tokens_input: 0,
                tokens_output: 0,
                entries: 0,
            });
            bucket.tokens_input += tokens_input.max(0) as u64;
            bucket.tokens_output += tokens_output.max(0) as u64;
            bucket.entries += entries.max(0) as u64;
        }

        let llm_requests = self
            .conn
            .prepare(
                "SELECT pinned_model, model, protocol, started_at, tokens_input, tokens_output,
                        tokens_cache_read, tokens_cache_write
                 FROM llm_requests
                 WHERE (?1 IS NULL OR started_at >= ?1) AND (?2 IS NULL OR started_at < ?2)
                 ORDER BY started_at, request_id",
            )?
            .query_map(params![range.from_sec, range.to_end_sec], |row| {
                Ok(SavingsRequest {
                    pinned_model: row.get(0)?,
                    model: row.get(1)?,
                    protocol: row.get(2)?,
                    started_at: row.get(3)?,
                    tokens_input: row.get::<_, i64>(4)?.max(0) as u64,
                    tokens_output: row.get::<_, i64>(5)?.max(0) as u64,
                    tokens_cache_read: row.get::<_, i64>(6)?.max(0) as u64,
                    tokens_cache_write: row.get::<_, i64>(7)?.max(0) as u64,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        report.llm_requests.extend(llm_requests);
        Ok(())
    }

    fn pragma_i64(&self, name: &str) -> rusqlite::Result<i64> {
        self.conn
            .pragma_query_value(None, name, |row| row.get::<_, i64>(0))
    }

    fn freelist_bytes(&self) -> rusqlite::Result<u64> {
        Ok((self.pragma_i64("page_size")? * self.pragma_i64("freelist_count")?).max(0) as u64)
    }

    /// v1 health for this one file.
    fn health(&self, path: &Path, retention: Retention) -> rusqlite::Result<StateHealth> {
        let auto_vacuum = match self.pragma_i64("auto_vacuum")? {
            1 => "full",
            2 => "incremental",
            _ => "none",
        };
        let has_lease = self
            .conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'maintenance_lease'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let maintenance = has_lease
            .then(|| {
                self.conn.query_row(
                    "SELECT holder, last_tick_at, last_result FROM maintenance_lease WHERE id = 1",
                    [],
                    |row| {
                        let result: Option<String> = row.get(2)?;
                        Ok(StateMaintenance {
                            holder: row.get(0)?,
                            last_tick_at: row.get::<_, Option<i64>>(1)?.map(|value| value.max(0) as u64 * 1000),
                            last_result: result.and_then(|value| serde_json::from_str(&value).ok()),
                        })
                    },
                ).optional()
            })
            .transpose()?
            .flatten();
        Ok(StateHealth {
            state_exists: true,
            db_path: path.display().to_string(),
            db_bytes: file_len(path),
            wal_bytes: file_len(&wal_path(path)),
            freelist_bytes: self.freelist_bytes()?,
            auto_vacuum,
            maintenance,
            retention_seconds: retention.max_age.as_secs(),
        })
    }
}

/// Retry `op` for up to 5 s while SQLite reports busy without waiting.
fn retry_busy(op: impl Fn() -> rusqlite::Result<()>) -> rusqlite::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match op() {
            Err(err) if is_busy(&err) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            result => return result,
        }
    }
}

/// True at most once per `WARN_EVERY` for the warning tracked by `last`.
fn throttle(last: &Cell<Option<Instant>>) -> bool {
    if last.get().is_some_and(|at| at.elapsed() < WARN_EVERY) {
        return false;
    }
    last.set(Some(Instant::now()));
    true
}

/// Another connection holds the lock; the same write can succeed later.
pub(crate) fn is_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// Cheap token estimate when the protocol provides none: ~4 chars/token.
pub fn estimate_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_first_open_keeps_every_connection_on_the_shared_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(12));
        let threads: Vec<_> = (0..12)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let connection = StateStore::open_conn(&path).unwrap();
                    let mode: String = connection
                        .pragma_query_value(None, "journal_mode", |row| row.get(0))
                        .unwrap();
                    assert_eq!(mode, "wal");
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }

    #[test]
    fn opening_state_waits_for_a_concurrent_startup_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let ready = barrier.clone();
        let opening = std::thread::spawn(move || {
            ready.wait();
            StateStore::open_conn(&path)
        });
        barrier.wait();
        std::thread::sleep(Duration::from_millis(100));
        writer.execute_batch("COMMIT").unwrap();
        let conn = opening.join().unwrap().expect("startup waits for SQLite");
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn durable_state_open_failure_never_falls_back_to_memory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        std::fs::create_dir(&path).unwrap();

        let err = StateStore::try_load(&path, Retention::default()).unwrap_err();

        assert!(
            err.to_string().contains("unable to open database file"),
            "unexpected SQLite error: {err}"
        );
    }

    fn store() -> (tempfile::TempDir, StateStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let s = StateStore::load(&path, Retention::default());
        (dir, s)
    }

    fn session(agent: &str) -> PersistedSession {
        PersistedSession {
            agent: agent.into(),
            model: "m".into(),
            downstream_session_id: "d".into(),
            cwd: PathBuf::from("/"),
            kind: "primary".into(),
            ..Default::default()
        }
    }

    #[test]
    fn roundtrips_session_with_all_fields() {
        let (_d, s) = store();
        s.upsert(
            "r1".into(),
            PersistedSession {
                agent: "claude".into(),
                model: "sonnet".into(),
                downstream_session_id: "down-1".into(),
                cwd: PathBuf::from("/tmp/p"),
                additional_directories: vec![PathBuf::from("/tmp/o")],
                title: Some("fix login".into()),
                routing: Some(serde_json::json!({"strategy":"auto","weights":{"q":0.7}})),
                kind: "primary".into(),
                ..Default::default()
            },
        );
        let got = s.get("r1").unwrap();
        assert_eq!(got.agent, "claude");
        assert_eq!(got.title.as_deref(), Some("fix login"));
        assert_eq!(got.routing.unwrap()["strategy"], "auto");
        assert_eq!(got.additional_directories, vec![PathBuf::from("/tmp/o")]);
        assert!(got.created_at.is_some() && got.updated_at.is_some());
        assert_eq!(
            s.find_by_downstream(Some("claude"), "down-1").as_deref(),
            Some("r1")
        );
    }

    #[test]
    fn sub_agent_links_to_parent() {
        let (_d, s) = store();
        s.upsert("planner".into(), session("claude"));
        s.upsert(
            "sub1".into(),
            PersistedSession {
                parent_session_id: Some("planner".into()),
                kind: "delegate".into(),
                ..session("codex")
            },
        );
        let sub = s.get("sub1").unwrap();
        assert_eq!(sub.parent_session_id.as_deref(), Some("planner"));
        assert_eq!(sub.kind, "delegate");
        // Children discoverable via the parent index.
        let children: Vec<_> = s
            .all()
            .into_iter()
            .filter(|(_, p)| p.parent_session_id.as_deref() == Some("planner"))
            .collect();
        assert_eq!(children.len(), 1);
    }

    #[test]
    fn log_entries_increment_session_tokens() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("a"));
        s.log(
            "r1",
            &LogEntry {
                kind: "user_prompt".into(),
                role: "user".into(),
                summary: "hello".into(),
                tokens_input: 3,
                ..Default::default()
            },
        );
        s.log(
            "r1",
            &LogEntry {
                kind: "agent_response".into(),
                role: "agent".into(),
                summary: "pong".into(),
                tokens_input: 10,
                tokens_output: 42,
                ..Default::default()
            },
        );
        let got = s.get("r1").unwrap();
        assert_eq!(got.tokens_input, 13);
        assert_eq!(got.tokens_output, 42);
        assert_eq!(got.tokens_total, 55);
        let entries = s.log_for("r1", 10);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].kind, "user_prompt");
        assert_eq!(entries[1].tokens_output, 42);
    }

    #[test]
    fn log_for_all_replays_every_entry_in_order_without_cross_session_rows() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("a"));
        s.upsert("r2".into(), session("b"));
        for i in 0..501 {
            s.log(
                "r1",
                &LogEntry {
                    kind: "event".into(),
                    role: "router".into(),
                    summary: i.to_string(),
                    ..Default::default()
                },
            );
        }
        s.log(
            "r2",
            &LogEntry {
                kind: "other".into(),
                role: "router".into(),
                summary: "not r1".into(),
                ..Default::default()
            },
        );

        let entries = s.log_for_all("r1").unwrap();
        assert_eq!(entries.len(), 501);
        assert_eq!(entries.first().unwrap().summary, "0");
        assert_eq!(entries.last().unwrap().summary, "500");
        assert!(entries.iter().all(|entry| entry.kind == "event"));
    }

    fn chunk(text: &str) -> LogEntry {
        LogEntry {
            kind: "session_update".into(),
            role: "agent".into(),
            detail: Some(serde_json::json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text},
            })),
            ..Default::default()
        }
    }

    /// Chunk text, or the summary for a row without a chunk.
    fn texts(entries: &[LogEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| match &e.detail {
                Some(detail) => detail["content"]["text"].as_str().unwrap().to_string(),
                None => e.summary.clone(),
            })
            .collect()
    }

    #[test]
    fn batched_chunks_keep_order_and_content_around_direct_rows() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("a"));
        s.log_buffered("r1", chunk("one"));
        s.log_buffered("r1", chunk("two"));
        s.log_checked(
            "r1",
            &LogEntry {
                kind: "user_steer".into(),
                role: "user".into(),
                summary: "steer".into(),
                ..Default::default()
            },
        )
        .unwrap();
        s.log_buffered("r1", chunk("three"));
        assert_eq!(s.pending_log_rows(), 1, "one row still waits for its batch");

        let entries = s.log_for_all("r1").unwrap();

        assert_eq!(s.pending_log_rows(), 0);
        assert_eq!(texts(&entries), ["one", "two", "steer", "three"]);
        assert_eq!(entries[0].kind, "session_update");
        assert_eq!(entries[0].detail, chunk("one").detail);
    }

    #[test]
    fn a_full_batch_is_written_without_an_explicit_flush() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("a"));
        for i in 0..LOG_BATCH_ROWS {
            s.log_buffered("r1", chunk(&i.to_string()));
        }
        assert_eq!(s.pending_log_rows(), 0);
    }

    /// A store plus a second connection holding the write lock.
    fn locked_store() -> (tempfile::TempDir, StateStore, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let s = StateStore::load(&path, Retention::default());
        s.upsert("r1".into(), session("a"));
        let other = Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        (dir, s, other)
    }

    #[test]
    fn a_locked_database_keeps_chunks_queued_until_a_later_flush() {
        let (_d, s, other) = locked_store();
        for i in 0..LOG_BATCH_ROWS - 1 {
            s.log_buffered("r1", chunk(&i.to_string()));
        }

        // The row that completes a batch triggers a flush; it must not stall
        // the caller for the 30 s lock timeout.
        let started = Instant::now();
        s.log_buffered("r1", chunk("last"));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(s.pending_log_rows(), LOG_BATCH_ROWS);
        let err = s.flush_log().unwrap_err();
        assert!(is_busy(&err), "unexpected error: {err}");

        other.execute_batch("COMMIT").unwrap();
        s.flush_log().unwrap();
        let saved = texts(&s.log_for_all("r1").unwrap());
        assert_eq!(saved.len(), LOG_BATCH_ROWS);
        assert_eq!(saved.first().unwrap(), "0");
        assert_eq!(saved.last().unwrap(), "last");
    }

    #[test]
    fn a_full_queue_drops_its_oldest_rows_and_keeps_order() {
        let (_d, s, other) = locked_store();
        let extra = 5;
        for i in 0..LOG_QUEUE_CAP + extra {
            s.log_buffered("r1", chunk(&i.to_string()));
        }
        assert_eq!(s.pending_log_rows(), LOG_QUEUE_CAP);

        other.execute_batch("COMMIT").unwrap();
        s.flush_log().unwrap();
        let saved = texts(&s.log_for_all("r1").unwrap());
        assert_eq!(saved.len(), LOG_QUEUE_CAP);
        assert_eq!(saved.first().unwrap(), &extra.to_string());
        assert_eq!(
            saved.last().unwrap(),
            &(LOG_QUEUE_CAP + extra - 1).to_string()
        );
        assert!(
            saved
                .windows(2)
                .all(|w| w[0].parse::<usize>().unwrap() + 1 == w[1].parse::<usize>().unwrap())
        );
    }

    #[test]
    fn a_chunk_for_a_deleted_session_is_dropped_without_blocking_others() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("a"));
        s.log_buffered("gone", chunk("orphan"));
        s.log_buffered("r1", chunk("kept"));

        s.flush_log().unwrap();

        assert_eq!(s.pending_log_rows(), 0);
        assert_eq!(texts(&s.log_for_all("r1").unwrap()), ["kept"]);
    }

    #[test]
    fn removing_session_cascades_logs() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("a"));
        s.log(
            "r1",
            &LogEntry {
                kind: "x".into(),
                role: "user".into(),
                ..Default::default()
            },
        );
        s.remove("r1");
        assert!(s.get("r1").is_none());
        assert_eq!(s.log_for("r1", 10).len(), 0);
    }

    #[test]
    fn prior_session_id_round_trips_and_survives_later_upserts() {
        let (_d, s) = store();
        // Initial pin: no prior session.
        s.upsert("r1".into(), session("a"));
        assert_eq!(s.get("r1").unwrap().prior_session_id, None);
        // A switch records the old downstream session id as the prior session.
        s.upsert(
            "r1".into(),
            PersistedSession {
                prior_session_id: Some("downstream-old".into()),
                ..session("b")
            },
        );
        assert_eq!(
            s.get("r1").unwrap().prior_session_id.as_deref(),
            Some("downstream-old")
        );
        // A subsequent plain upsert (e.g. a token/touch update) must not wipe it.
        s.upsert("r1".into(), session("b"));
        assert_eq!(
            s.get("r1").unwrap().prior_session_id.as_deref(),
            Some("downstream-old"),
            "prior_session_id preserved across later upserts"
        );
    }

    #[test]
    fn upsert_preserves_created_at_title_and_tokens_across_repin() {
        let (_d, s) = store();
        s.upsert(
            "r1".into(),
            PersistedSession {
                title: Some("orig".into()),
                session_config: Some(serde_json::json!({"mode": "native"})),
                ..session("a")
            },
        );
        s.log(
            "r1",
            &LogEntry {
                tokens_output: 5,
                ..Default::default()
            },
        );
        let created = s.get("r1").unwrap().created_at;
        // Failover re-pin: fresh record, different agent, no title/tokens.
        s.upsert("r1".into(), session("b"));
        let got = s.get("r1").unwrap();
        assert_eq!(got.agent, "b");
        assert_eq!(got.created_at, created);
        assert_eq!(got.title.as_deref(), Some("orig"));
        assert_eq!(got.tokens_output, 5, "token counters survive re-pin");
        assert_eq!(
            got.session_config,
            Some(serde_json::json!({"mode": "native"}))
        );
    }

    #[test]
    fn session_config_survives_close_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        {
            let s = StateStore::load(&path, Retention::default());
            s.upsert("r1".into(), session("a"));
            s.set_session_config(
                "r1",
                &serde_json::json!({"approval": "on-request", "attempt": 3}),
            )
            .unwrap();
        }

        let reopened = StateStore::load(&path, Retention::default());
        assert_eq!(
            reopened.get("r1").unwrap().session_config,
            Some(serde_json::json!({"approval": "on-request", "attempt": 3}))
        );
    }

    #[test]
    fn explicit_session_config_with_null_replaces_the_prior_checkpoint() {
        let (_d, s) = store();
        s.upsert(
            "r1".into(),
            PersistedSession {
                session_config: Some(serde_json::json!({"mode": "native", "resume": true})),
                ..session("a")
            },
        );
        s.upsert(
            "r1".into(),
            PersistedSession {
                session_config: Some(serde_json::json!({"mode": null, "resume": false})),
                ..session("b")
            },
        );

        assert_eq!(
            s.get("r1").unwrap().session_config,
            Some(serde_json::json!({"mode": null, "resume": false}))
        );
    }

    #[test]
    fn migrates_old_sessions_schema_with_nullable_session_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                router_session_id TEXT PRIMARY KEY,
                agent TEXT NOT NULL,
                model TEXT NOT NULL,
                downstream_session_id TEXT NOT NULL,
                cwd TEXT NOT NULL,
                additional_directories TEXT NOT NULL DEFAULT '[]',
                title TEXT,
                routing TEXT,
                parent_session_id TEXT,
                prior_session_id TEXT,
                kind TEXT NOT NULL DEFAULT 'primary',
                run_label TEXT,
                created_at INTEGER,
                updated_at INTEGER,
                tokens_input INTEGER NOT NULL DEFAULT 0,
                tokens_output INTEGER NOT NULL DEFAULT 0,
                tokens_total INTEGER NOT NULL DEFAULT 0,
                tokens_cache_read INTEGER NOT NULL DEFAULT 0,
                tokens_cache_write INTEGER NOT NULL DEFAULT 0,
                context_used INTEGER NOT NULL DEFAULT 0,
                cost_usd REAL NOT NULL DEFAULT 0,
                cost_estimated INTEGER NOT NULL DEFAULT 0,
                llm_request_cost_usd REAL NOT NULL DEFAULT 0,
                llm_requests_total INTEGER NOT NULL DEFAULT 0,
                native_subagent_calls INTEGER NOT NULL DEFAULT 0,
                delegation_directive_injections INTEGER NOT NULL DEFAULT 0,
                compute_ms INTEGER NOT NULL DEFAULT 0,
                git_branch TEXT,
                git_sha TEXT
            );
            INSERT INTO sessions
                (router_session_id, agent, model, downstream_session_id, cwd)
            VALUES ('legacy', 'a', 'm', 'd', '/');",
        )
        .unwrap();
        drop(conn);

        let s = StateStore::load(&path, Retention::default());
        assert_eq!(s.get("legacy").unwrap().session_config, None);
        s.set_session_config("legacy", &serde_json::json!({"resume": null}))
            .unwrap();
        assert_eq!(
            s.get("legacy").unwrap().session_config,
            Some(serde_json::json!({"resume": null}))
        );
    }

    #[test]
    fn cost_native_compute_and_git_setters_persist() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("claude"));
        // cost keeps the max seen
        s.set_cost_usd("r1", 0.10);
        s.set_cost_usd("r1", 0.05);
        s.note_native_subagent("r1");
        s.note_native_subagent("r1");
        s.add_compute_ms("r1", 1500);
        s.add_compute_ms("r1", 500);
        s.set_git("r1", Some("feature-x"), Some("abc123"));
        let got = s.get("r1").unwrap();
        assert!((got.cost_usd - 0.10).abs() < 1e-9, "keeps max cost");
        assert_eq!(got.native_subagent_calls, 2);
        assert_eq!(got.compute_ms, 2000);
        assert_eq!(got.git_branch.as_deref(), Some("feature-x"));
        assert_eq!(got.git_sha.as_deref(), Some("abc123"));
    }

    #[test]
    fn cache_tokens_and_model_attribution_round_trip() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("codex"));
        s.log(
            "r1",
            &LogEntry {
                kind: "agent_response".into(),
                role: "agent".into(),
                summary: "done".into(),
                tokens_input: 100,
                tokens_output: 50,
                tokens_cache_read: 4000,
                tokens_cache_write: 200,
                model: Some("codex/gpt-5.5".into()),
                ..Default::default()
            },
        );
        let got = s.get("r1").unwrap();
        assert_eq!(got.tokens_cache_read, 4000);
        assert_eq!(got.tokens_cache_write, 200);
        let entries = s.log_for("r1", 10);
        assert_eq!(entries[0].tokens_cache_read, 4000);
        assert_eq!(entries[0].model.as_deref(), Some("codex/gpt-5.5"));
    }

    #[test]
    fn estimated_cost_accumulates_and_flags_the_row() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("codex"));
        assert!(!s.get("r1").unwrap().cost_estimated);
        s.add_estimated_cost("r1", 0.02);
        s.add_estimated_cost("r1", 0.03);
        let got = s.get("r1").unwrap();
        assert!(
            (got.cost_usd - 0.05).abs() < 1e-9,
            "estimated cost accumulates"
        );
        assert!(got.cost_estimated);
        // Adapter-reported cost keeps max semantics independently.
        s.upsert("r2".into(), session("claude"));
        s.set_cost_usd("r2", 0.10);
        assert!(!s.get("r2").unwrap().cost_estimated);
    }

    #[test]
    fn parent_handoff_activity_filters_before_limiting_and_includes_buffered_findings() {
        let (_dir, s) = store();
        s.upsert("r1".into(), session("claude"));
        s.upsert("r2".into(), session("claude"));
        let message = |text: &str| LogEntry {
            kind: "session_update".into(),
            role: "agent".into(),
            detail: Some(
                serde_json::json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}),
            ),
            ..Default::default()
        };
        for (sid, ts, text) in [
            ("r1", 99, "obsolete"),
            ("r1", 100, "same second"),
            ("r2", 101, "foreign"),
        ] {
            s.log_checked(sid, &message(text)).unwrap();
            s.legacy
                .conn
                .execute(
                    "UPDATE session_log SET ts=?1 WHERE id=last_insert_rowid()",
                    [ts],
                )
                .unwrap();
        }
        for _ in 0..100 {
            s.log_buffered("r1", LogEntry {
                kind: "session_update".into(),
                detail: Some(serde_json::json!({"sessionUpdate":"tool_call_update","rawOutput":"private body"})),
                ..Default::default()
            });
        }
        s.log_buffered("r1", message("review finished; no eligible completion"));
        let activity = s.parent_activity("r1", 100_500).unwrap();
        assert_eq!(activity["available"], true);
        assert_eq!(activity["complete"], true);
        let entries = activity["entries"].as_array().unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|row| row["text"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["same second", "review finished; no eligible completion"]
        );
        assert!(entries[0]["event_id"].as_i64() < entries[1]["event_id"].as_i64());
        assert!(
            entries
                .iter()
                .all(|row| row["at"].is_string() && row["truncated"] == false)
        );
        assert!(
            s.parent_activity("r2", i64::MAX).unwrap()["entries"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        s.legacy.conn.execute("DROP TABLE session_log", []).unwrap();
        assert!(
            s.parent_activity("r1", 0).is_err(),
            "an unreadable journal must not become empty history"
        );
    }

    #[test]
    fn parent_handoff_activity_bounds_recent_text_without_claiming_complete_history() {
        let (_dir, s) = store();
        s.upsert("r1".into(), session("claude"));
        for index in 0..70 {
            s.log_checked("r1", &LogEntry {
                kind: "session_update".into(),
                detail: Some(serde_json::json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":format!("finding-{index}")}})),
                ..Default::default()
            }).unwrap();
        }
        let activity = s.parent_activity("r1", 0).unwrap();
        assert_eq!(activity["complete"], true);
        let entries = activity["entries"].as_array().unwrap();
        let text = entries
            .iter()
            .map(|row| row["text"].as_str().unwrap())
            .collect::<String>();
        assert_eq!(
            text,
            (0..70)
                .map(|index| format!("finding-{index}"))
                .collect::<String>(),
            "token-sized chunks must not displace earlier conclusions from a small transcript"
        );
        for _ in 0..5 {
            s.log_checked("r1", &LogEntry {
                kind: "session_update".into(),
                detail: Some(serde_json::json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"é".repeat(5000)}})),
                ..Default::default()
            }).unwrap();
        }
        let bounded = s.parent_activity("r1", 0).unwrap();
        assert_eq!(bounded["complete"], false);
        let entries = bounded["entries"].as_array().unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|row| row["text"].as_str().unwrap().chars().count())
                .sum::<usize>(),
            16_384
        );
        assert!(entries.iter().all(|row| row["truncated"] == true));
    }

    #[test]
    fn parent_operations_preserve_newer_effects_beside_a_stale_resume_note() {
        let (dir, s) = store();
        s.upsert("r1".into(), session("claude"));
        s.upsert("r2".into(), session("claude"));
        s.save_planner_run(
            "r1",
            0,
            &serde_json::json!({
                "continuation": {"saved_at_ms": 100_500, "text": "push candidate-a"},
                "releases": {"release-b": {"candidate": "candidate-b", "checkpoints": [
                    {"revision": "candidate-b", "stage": "staging-deployed", "evidence": {"ci-build": "17271"}}
                ]}},
                "observations": {"ci:staging": {"revision": "candidate-b", "reference": "staging", "state": "pending",
                    "evidence": "private audit detail ".repeat(100_000)}}
            }),
        )
        .unwrap();
        for (sid, id, status, updated, completed) in [
            ("r1", "old-done", "completed", 99, Some(99)),
            ("r1", "old-running", "running", 99, None),
            ("r1", "push-b", "completed", 101, Some(101)),
            ("r1", "same-second", "failed", 100, Some(100)),
            ("r2", "foreign", "completed", 102, Some(102)),
        ] {
            s.record_tool_call(
                sid,
                id,
                "private command",
                status,
                None,
                &serde_json::json!({}),
            );
            s.legacy.conn.execute("UPDATE tool_calls SET started_at=90,updated_at=?3,completed_at=?4 WHERE router_session_id=?1 AND tool_call_id=?2",
                params![sid, id, updated, completed]).unwrap();
        }
        for detail in [
            serde_json::json!({"toolCallId":"push-b", "rawInput":{"CommandLine":"private command"}}),
            serde_json::json!({"toolCallId":"push-b", "rawOutput":{"exit_code":0,"output":"private output"}}),
            serde_json::json!({"toolCallId":"push-b", "status":"completed"}),
        ] {
            s.log(
                "r1",
                &LogEntry {
                    kind: "session_update".into(),
                    detail: Some(detail),
                    ..Default::default()
                },
            );
        }
        let reader =
            StateStore::open_readonly(&dir.path().join("state.db"), Retention::default()).unwrap();
        let handoff = reader.parent_operations("r1", 1).unwrap();
        assert_eq!(handoff["complete"], true);
        let calls = handoff["operations"].as_array().unwrap();
        assert_eq!(
            calls
                .iter()
                .map(|call| call["call_id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["old-running", "push-b", "same-second"]
        );
        let pushed = &calls[1];
        assert_eq!(pushed["exit_code"], 0);
        assert!(pushed["input_event"].as_i64().unwrap() < pushed["output_event"].as_i64().unwrap());
        assert!(pushed["output_event"].as_i64().unwrap() < pushed["last_event"].as_i64().unwrap());
        assert_eq!(handoff["releases"]["release-b"]["candidate"], "candidate-b");
        assert_eq!(
            handoff["releases"]["release-b"]["stage"],
            "staging-deployed"
        );
        assert_eq!(handoff["releases"]["release-b"]["ci_build"], 17271);
        assert_eq!(handoff["observations"]["ci:staging"]["state"], "pending");
        assert!(!handoff.to_string().contains("private"));
        assert!(calls[0]["exit_code"].is_null());
        assert!(reader.parent_operations("r1", 2).is_err());
        assert!(reader.parent_operations("missing", 0).is_err());
        // A large history cannot silently turn the bounded handoff into a complete inventory.
        for i in 0..513 {
            s.record_tool_call(
                "r1",
                &format!("extra-{i}"),
                "private",
                "completed",
                None,
                &serde_json::json!({}),
            );
        }
        let bounded = reader.parent_operations("r1", 1).unwrap();
        assert_eq!(bounded["complete"], false);
        assert_eq!(
            bounded["omitted"].as_u64().unwrap()
                + bounded["operations"].as_array().unwrap().len() as u64,
            516
        );
        assert_eq!(s.planner_run("r1").unwrap().unwrap().0, 1);
    }

    #[test]
    fn llm_requests_and_active_tools_are_queryable() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("claude"));
        s.start_llm_request(&LlmRequestStart {
            request_id: "q1".into(),
            router_session_id: "r1".into(),
            parent_router_session_id: None,
            agent: "claude".into(),
            protocol: "anthropic".into(),
            endpoint: "/v1/messages".into(),
            pinned_model: "claude/opus".into(),
            model: "claude/haiku".into(),
            routing_reason: "routine streak".into(),
            routing_event: "demotion".into(),
            estimated_input_tokens: 1000,
        });
        s.finish_llm_request(
            "q1",
            200,
            25,
            &LlmRequestUsage {
                input: 900,
                output: 100,
                cache_read: 800,
                cache_write: 0,
                input_includes_cache: false,
            },
            0.01,
            None,
        );
        let got = s.get("r1").unwrap();
        assert_eq!(got.llm_requests_total, 1);
        assert!((got.llm_request_cost_usd - 0.01).abs() < 1e-9);

        s.record_tool_call(
            "r1",
            "tool-1",
            "cargo test",
            "running",
            Some("claude/haiku"),
            &serde_json::json!({"toolCallId":"tool-1"}),
        );
        let active: (String, String) = s
            .legacy
            .conn
            .query_row(
                "SELECT tool_call_id, model FROM active_tool_calls",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(active, ("tool-1".into(), "claude/haiku".into()));
        s.record_tool_call(
            "r1",
            "tool-1",
            "cargo test",
            "completed",
            Some("claude/opus"),
            &serde_json::json!({"toolCallId":"tool-1","status":"completed"}),
        );
        let active_count: i64 = s
            .legacy
            .conn
            .query_row("SELECT COUNT(*) FROM active_tool_calls", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(active_count, 0);
        let tool_model: String = s
            .legacy
            .conn
            .query_row(
                "SELECT model FROM tool_calls WHERE tool_call_id='tool-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tool_model, "claude/haiku");
    }

    #[test]
    fn llm_cost_since_sums_by_agent_model_and_time() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("claude"));
        // Insert rows directly (bypassing `start_llm_request`'s real-clock
        // `started_at`) so the query can be exercised across a controlled
        // time boundary.
        let insert = |request_id: &str, agent: &str, model: &str, started_at: i64, cost: f64| {
            s.legacy
                .conn
                .execute(
                    "INSERT INTO llm_requests
                        (request_id, router_session_id, agent, protocol, endpoint,
                         pinned_model, model, routing_reason, routing_event,
                         started_at, cost_usd)
                     VALUES (?1, 'r1', ?2, 'anthropic', '/v1/messages', ?3, ?3, 'r', 'e', ?4, ?5)",
                    params![request_id, agent, model, started_at, cost],
                )
                .unwrap();
        };
        insert("q1", "claude", "claude/haiku", 1000, 0.10);
        insert("q2", "claude", "claude/sonnet", 2000, 0.20);
        insert("q3", "claude", "claude/haiku", 500, 0.05); // before the cutoff
        insert("q4", "codex", "codex/gpt-5.5", 1500, 0.30); // different agent

        // Whole-agent total since a cutoff excludes the earlier row and the
        // other agent's spend.
        assert!((s.llm_cost_since("claude", None, 1000) - 0.30).abs() < 1e-9);
        // Model-scoped: only the matching model string counts.
        assert!(
            (s.llm_cost_since("claude", Some(&["claude/haiku".to_string()]), 0) - 0.15).abs()
                < 1e-9
        );
        // Unknown agent / empty window: zero, never an error.
        assert_eq!(s.llm_cost_since("nonexistent", None, 0), 0.0);
        assert_eq!(s.llm_cost_since("claude", Some(&[]), 0), 0.0);
    }

    #[test]
    fn time_range_analytics_indexes_exist_after_load() {
        // Both new and pre-existing DBs get these on load (IF NOT EXISTS in
        // init_schema); the kory-code relay's analytics range queries depend
        // on them staying range-scannable as session_log/llm_requests grow.
        let (_d, s) = store();
        for (table, index, first_col) in [
            ("session_log", "idx_log_ts", "ts"),
            ("llm_requests", "idx_llm_requests_started", "started_at"),
        ] {
            let sql: String = s
                .legacy
                .conn
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='index' AND tbl_name=?1 AND name=?2",
                    params![table, index],
                    |row| row.get(0),
                )
                .unwrap_or_else(|_| panic!("index {index} missing on {table}"));
            let cols = sql.split_once('(').expect("index column list").1;
            assert!(
                cols.trim_start().starts_with(first_col),
                "{index} must lead with {first_col} to serve time-range scans: {sql}"
            );
        }
    }

    #[test]
    fn analytics_range_plan_scans_log_index_before_session_attribution() {
        let (_d, s) = store();
        let (sql, params) = analytics_log_range_sql(AnalyticsRange {
            from_sec: Some(1_000),
            to_end_sec: Some(2_000),
        });
        let plan = format!("EXPLAIN QUERY PLAN {sql}");
        let steps: Vec<String> = s
            .legacy
            .conn
            .prepare(&plan)
            .unwrap()
            .query_map(rusqlite::params_from_iter(params), |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let plan = steps.join("\n");

        assert!(
            plan.contains("USING COVERING INDEX idx_log_ts"),
            "analytics must range-scan the narrow log index: {plan}"
        );
        assert!(
            !plan.contains("sessions"),
            "session attribution must happen after log aggregation: {plan}"
        );
    }

    #[test]
    fn prunes_sessions_past_history_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let s = StateStore::load(
            &path,
            Retention {
                max_age: Duration::from_secs(100),
            },
        );
        s.upsert("old".into(), session("a"));
        s.upsert("new".into(), session("b"));
        s.legacy
            .conn
            .execute(
                "UPDATE sessions SET updated_at=1000 WHERE router_session_id='old'",
                [],
            )
            .unwrap();
        s.legacy
            .conn
            .execute(
                "UPDATE sessions SET updated_at=1950 WHERE router_session_id='new'",
                [],
            )
            .unwrap();
        let pruned = s.prune_at(2000);
        assert_eq!(pruned, 1);
        assert!(s.get("old").is_none());
        assert!(s.get("new").is_some());
    }

    #[test]
    fn readonly_store_never_creates_or_initializes_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.db");

        assert!(StateStore::open_readonly(&path, Retention::default()).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn set_title_and_touch_and_context() {
        let (_d, s) = store();
        s.upsert("r1".into(), session("a"));
        s.set_title("r1", "  Titled  ");
        assert_eq!(s.get("r1").unwrap().title.as_deref(), Some("Titled"));
        s.set_context_used("r1", 12345);
        assert_eq!(s.get("r1").unwrap().context_used, 12345);
    }

    #[test]
    fn imports_legacy_json_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.db");
        let json = dir.path().join("sessions.json");
        std::fs::write(
            &json,
            r#"{"version":1,"sessions":{"r1":{"agent":"claude","model":"sonnet",
               "downstream_session_id":"d","cwd":"/tmp","title":"t"}}}"#,
        )
        .unwrap();
        let s = StateStore::load(&db, Retention::default());
        let got = s.get("r1").expect("legacy row imported");
        assert_eq!(got.model, "sonnet");
        assert_eq!(got.title.as_deref(), Some("t"));
        // JSON was renamed so it doesn't re-import.
        assert!(!json.exists());
        assert!(json.with_extension("json.imported").exists());
    }

    fn sharded(dir: &Path) -> StateStore {
        StateStore::load(&dir.join("state.db"), Retention::default())
    }

    fn sessions_in(path: &Path) -> Vec<String> {
        Connection::open(path)
            .unwrap()
            .prepare("SELECT router_session_id FROM sessions ORDER BY router_session_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn request(request_id: &str, router_session_id: &str) -> LlmRequestStart {
        LlmRequestStart {
            request_id: request_id.into(),
            router_session_id: router_session_id.into(),
            parent_router_session_id: None,
            agent: "claude".into(),
            protocol: "anthropic".into(),
            endpoint: "/v1/messages".into(),
            pinned_model: "claude/opus".into(),
            model: "claude/opus".into(),
            routing_reason: "r".into(),
            routing_event: "steady".into(),
            estimated_input_tokens: 1,
        }
    }

    #[test]
    fn a_tagged_session_lives_in_its_checkout_shard_and_a_legacy_one_stays_put() {
        let dir = tempfile::tempdir().unwrap();
        let s = sharded(dir.path());
        let checkout = dir.path().join("checkout-a");
        let tag = tag_for_cwd(&checkout);

        let sid = s.new_session_id(&checkout).unwrap();
        assert!(sid.starts_with(&format!("rtr-{tag}-")), "{sid}");
        s.upsert(sid.clone(), session("claude"));
        s.log(&sid, &chunk("hello"));
        s.log_buffered(&sid, chunk("streamed"));
        s.flush_log().unwrap();
        s.upsert("rtr-legacy".into(), session("codex"));

        assert_eq!(
            sessions_in(&s.layout.shard_path(&tag)),
            std::slice::from_ref(&sid)
        );
        assert_eq!(sessions_in(&dir.path().join("state.db")), ["rtr-legacy"]);
        assert_eq!(texts(&s.log_for_all(&sid).unwrap()), ["hello", "streamed"]);
        assert_eq!(s.all().len(), 2);
        // The next session in the same checkout shares its shard.
        assert_ne!(s.new_session_id(&checkout).unwrap(), sid);
        assert_eq!(s.layout.list_shards(), [tag]);
    }

    #[test]
    fn a_session_from_before_sharding_stays_in_the_legacy_file() {
        let dir = tempfile::tempdir().unwrap();
        let s = sharded(dir.path());
        let legacy = format!("rtr-{}", uuid::Uuid::new_v4());
        s.upsert(legacy.clone(), session("claude"));
        s.set_title(&legacy, "kept");
        s.log(&legacy, &chunk("old"));

        assert_eq!(
            sessions_in(&dir.path().join("state.db")),
            std::slice::from_ref(&legacy)
        );
        assert_eq!(s.get(&legacy).unwrap().title.as_deref(), Some("kept"));
        assert_eq!(texts(&s.log_for_all(&legacy).unwrap()), ["old"]);
        // New sessions always get a shard.
        let new = s.new_session_id(dir.path()).unwrap();
        assert_eq!(home_of(&new), SessionHome::Shard(tag_for_cwd(dir.path())));
        // An id naming a shard that was never created reads as absent, and
        // writing to it creates nothing.
        let ghost = tagged_session_id(&tag_for_cwd(Path::new("/nowhere")));
        assert!(s.get(&ghost).is_none());
        assert!(s.upsert_checked(ghost, session("x")).is_err());
        assert_eq!(s.layout.list_shards().len(), 1);
    }

    #[test]
    fn a_shard_recorded_for_another_directory_or_tag_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let layout = StateLayout::new(&dir.path().join("state.db"));
        sharded(dir.path()).new_session_id(&a).unwrap();
        // Another checkout that hashed to the same tag.
        Connection::open(layout.shard_path(&tag_for_cwd(&a)))
            .unwrap()
            .execute("UPDATE shard_meta SET cwd = '/somewhere/else'", [])
            .unwrap();
        // A shard file copied under another checkout's name.
        std::fs::copy(
            layout.shard_path(&tag_for_cwd(&a)),
            layout.shard_path(&tag_for_cwd(&b)),
        )
        .unwrap();

        let s = sharded(dir.path());
        let err = s.new_session_id(&a).unwrap_err().to_string();
        assert!(err.contains("tag collision"), "{err}");
        let err = s.new_session_id(&b).unwrap_err().to_string();
        assert!(err.contains("records tag"), "{err}");
        assert!(s.get(&tagged_session_id(&tag_for_cwd(&b))).is_none());
    }

    #[test]
    fn box_wide_reads_cover_the_legacy_file_and_every_shard() {
        let dir = tempfile::tempdir().unwrap();
        let s = sharded(dir.path());
        let a = s.new_session_id(&dir.path().join("a")).unwrap();
        let b = s.new_session_id(&dir.path().join("b")).unwrap();
        for (sid, cost) in [("rtr-legacy", 0.10), (a.as_str(), 0.20), (b.as_str(), 0.40)] {
            s.upsert(sid.into(), session("claude"));
            let id = format!("{sid}-req");
            s.start_llm_request(&request(&id, sid));
            let usage = LlmRequestUsage {
                input: 10,
                output: 5,
                ..Default::default()
            };
            s.finish_llm_request(&id, 200, 5, &usage, cost, None);
            s.log(sid, &chunk("x"));
        }

        assert!((s.llm_cost_since("claude", None, 0) - 0.70).abs() < 1e-9);
        // The finish found its request in the shard the start wrote.
        assert!((s.get(&b).unwrap().llm_request_cost_usd - 0.40).abs() < 1e-9);

        // A separate read-only process sees every file.
        let legacy = dir.path().join("state.db");
        let reader = StateStore::open_readonly(&legacy, Retention::default()).unwrap();
        let analytics = reader
            .analytics(AnalyticsRange {
                from_sec: None,
                to_end_sec: None,
            })
            .unwrap();
        assert_eq!(analytics.sessions.len(), 3);
        assert_eq!(analytics.llm_requests.len(), 3);
        // Same day, agent, class, and kind in three files: one bucket.
        assert_eq!(analytics.daily.len(), 1, "{:?}", analytics.daily);
        assert_eq!(analytics.daily[0].entries, 3);
        assert_eq!(reader.all().len(), 3);
        assert!(reader.find_by_downstream(Some("claude"), "d").is_some());

        let health = reader.health().unwrap();
        let mut files = vec![legacy.clone()];
        files.extend(
            s.layout
                .list_shards()
                .iter()
                .map(|t| s.layout.shard_path(t)),
        );
        let (db, wal): (Vec<u64>, Vec<u64>) = files
            .iter()
            .map(|path| (file_len(path), file_len(&wal_path(path))))
            .unzip();
        assert_eq!(health.db_bytes, db.iter().sum::<u64>());
        assert_eq!(health.wal_bytes, wal.iter().sum::<u64>());
        assert_eq!(health.db_path, legacy.display().to_string());
    }

    #[test]
    fn delegates_live_with_their_parent_and_report_across_files() {
        let dir = tempfile::tempdir().unwrap();
        let s = sharded(dir.path());
        let checkout = dir.path().join("a");
        let parent = s.new_session_id(&checkout).unwrap();
        let child = format!("{parent}::delegate-down-1");
        s.upsert(parent.clone(), session("claude"));
        s.note_delegation_directive(&parent);
        s.upsert(
            child.clone(),
            PersistedSession {
                parent_session_id: Some(parent.clone()),
                kind: "delegate".into(),
                ..session("grok")
            },
        );
        s.log(
            &child,
            &LogEntry {
                kind: "agent_response".into(),
                role: "agent".into(),
                summary: "done".into(),
                ..Default::default()
            },
        );
        s.upsert("rtr-legacy".into(), session("codex"));

        let mut both = vec![parent.clone(), child.clone()];
        both.sort();
        assert_eq!(
            sessions_in(&s.layout.shard_path(&tag_for_cwd(&checkout))),
            both
        );
        let kids = s
            .delegate_children(
                &[parent.clone(), "rtr-legacy".into()],
                &DelegateLogs::default(),
            )
            .unwrap();
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0].id, child);
        assert!(kids[0].has_response);
        let report = s.delegation_report(10);
        assert_eq!(report.prompted_sessions, 1);
        assert_eq!(report.sessions_that_delegated, 1);
    }

    #[test]
    fn planner_delegate_clock_tracks_open_attempt_across_reconciliation_and_resume() {
        let dir = tempfile::tempdir().unwrap();
        let store = sharded(dir.path());
        let parent = store.new_session_id(&dir.path().join("a")).unwrap();
        store.upsert(parent.clone(), session("claude"));
        let child = format!("{parent}::delegate-worker");
        store.upsert(
            child.clone(),
            PersistedSession {
                parent_session_id: Some(parent.clone()),
                kind: "delegate".into(),
                ..session("claude")
            },
        );
        store
            .with_file(&child, |file| {
                for (ts, kind) in [
                    (10, "delegate_task"),
                    (1000, "delegate_followup"),
                    (1100, "tool_call"),
                ] {
                    StateFile::insert_log(
                        &file.conn,
                        &child,
                        ts,
                        &LogEntry {
                            kind: kind.into(),
                            detail: (kind == "delegate_task")
                                .then(|| serde_json::json!({"work_id":"guide"})),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                }
            })
            .unwrap()
            .unwrap();
        let mut revision = 0;
        let mut poll = |work| {
            let run = serde_json::json!({"works": {"guide": work}});
            revision = store
                .save_planner_run_with_wakes(&parent, revision, &run, &[])
                .unwrap();
            let mut children = store
                .delegate_children(
                    std::slice::from_ref(&parent),
                    &DelegateLogs {
                        recent: Some(1),
                        live_only: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            let panel = children.pop().unwrap();
            (panel.state.unwrap(), panel.turn_started_at)
        };
        assert_eq!(
            poll(serde_json::json!({"status":"admitted","attempt":null})),
            ("admitted".into(), None)
        );
        assert_eq!(
            poll(serde_json::json!({"status":"admitted","paused":true})),
            ("paused".into(), None)
        );
        assert_eq!(
            poll(serde_json::json!({"status":"running","attempt":{"ended":true}})),
            ("interrupted".into(), None)
        );
        assert_eq!(
            poll(serde_json::json!({"status":"allocating","attempt":{"ended":false}})),
            ("running".into(), Some("1970-01-01T00:16:40Z".into()))
        );
    }

    #[test]
    fn planner_delegates_report_their_work_lifecycle_and_last_activity() {
        let dir = tempfile::tempdir().unwrap();
        let s = sharded(dir.path());
        let parent = s.new_session_id(&dir.path().join("a")).unwrap();
        s.upsert(parent.clone(), session("claude"));
        let task = |child: &str, work: &str| {
            s.upsert(
                child.to_string(),
                PersistedSession {
                    parent_session_id: Some(parent.clone()),
                    kind: "delegate".into(),
                    ..session("claude")
                },
            );
            s.log(
                child,
                &LogEntry {
                    kind: "delegate_task".into(),
                    role: "user".into(),
                    summary: "[kory planner role: implement-work]".into(),
                    detail: Some(serde_json::json!({"work_id": work, "attempt_id": "a"})),
                    ..Default::default()
                },
            );
        };
        let (old, live, done) = (
            format!("{parent}::delegate-1"),
            format!("{parent}::delegate-2"),
            format!("{parent}::delegate-3"),
        );
        task(&old, "alpha");
        task(&live, "alpha");
        task(&done, "beta");
        let run = serde_json::json!({"works": {
            "alpha": {"status": "running", "attempt": {"id": "a", "ended": false}},
            "beta": {"status": "review-pending", "attempt": {"id": "b", "ended": true}},
        }});
        s.save_planner_run_with_wakes(&parent, 0, &run, &[])
            .unwrap();

        let kids = s
            .delegate_children(std::slice::from_ref(&parent), &DelegateLogs::default())
            .unwrap();
        let state = |id: &str| {
            let kid = kids.iter().find(|k| k.id == id).unwrap();
            (kid.work_id.clone().unwrap(), kid.state.clone().unwrap())
        };
        assert_eq!(state(&old), ("alpha".into(), "ended".into()));
        assert_eq!(state(&live), ("alpha".into(), "running".into()));
        assert_eq!(state(&done), ("beta".into(), "review-pending".into()));

        assert!(
            s.last_activity(&format!("{parent}::delegate-none"))
                .is_none()
        );
        let (_, open) = s.last_activity(&live).unwrap();
        assert!(!open);
        s.record_tool_call(
            &live,
            "t1",
            "sleep",
            "running",
            None,
            &serde_json::json!({}),
        );
        assert!(s.last_activity(&live).unwrap().1);

        // A polling host reads each panel's task and newest activity only.
        for (kind, summary) in [
            ("tool_call", "one"),
            ("tool_call", "two"),
            ("session_update", "streaming"),
            ("tool_call", "three"),
            ("llm_request", "streaming"),
        ] {
            for child in [&old, &live] {
                s.log(
                    child,
                    &LogEntry {
                        kind: kind.into(),
                        role: "agent".into(),
                        summary: summary.into(),
                        ..Default::default()
                    },
                );
            }
        }
        let read = |logs: &DelegateLogs| {
            s.delegate_children(std::slice::from_ref(&parent), logs)
                .unwrap()
                .into_iter()
                .map(|kid| {
                    let log = kid.log.into_iter().map(|row| row.summary).collect();
                    (kid.id, (kid.work_id, kid.state, log))
                })
                .collect::<BTreeMap<_, (_, _, Vec<String>)>>()
        };
        let task = "[kory planner role: implement-work]".to_string();
        let polled = read(&DelegateLogs {
            recent: Some(2),
            ..Default::default()
        });
        assert_eq!(
            polled[&live],
            (
                Some("alpha".into()),
                Some("running".into()),
                vec![task.clone(), "two".into(), "three".into()]
            )
        );
        assert_eq!(
            polled[&old],
            (
                Some("alpha".into()),
                Some("ended".into()),
                vec![task.clone()]
            )
        );
        let opened = read(&DelegateLogs {
            recent: Some(2),
            whole: vec![old.clone()],
            live_only: true,
        });
        assert_eq!(opened[&old].2.len(), 6);
        let dock = read(&DelegateLogs {
            recent: Some(2),
            whole: Vec::new(),
            live_only: true,
        });
        assert_eq!(dock.keys().collect::<Vec<_>>(), [&live, &done]);
    }

    #[test]
    fn planner_state_is_sharded_cas_fenced_and_workspace_claims_are_box_global() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let first = StateStore::load(&path, Retention::default());
        let parent_a = first.new_session_id(&dir.path().join("a")).unwrap();
        let parent_b = first.new_session_id(&dir.path().join("b")).unwrap();
        first.upsert(parent_a.clone(), session("claude"));
        first.upsert(parent_b.clone(), session("codex"));

        let initial = serde_json::json!({"wakes": {}});
        assert_eq!(first.save_planner_run(&parent_a, 0, &initial), Ok(1));
        first
            .patch_session_routing(&parent_a, &serde_json::json!({"planner_phase": "planning"}))
            .unwrap();
        assert_eq!(
            first
                .get(&parent_a)
                .unwrap()
                .routing
                .unwrap()
                .get("planner_phase")
                .and_then(serde_json::Value::as_str),
            Some("planning")
        );

        let second = StateStore::load(&path, Retention::default());
        let (_, stale) = second.planner_run(&parent_a).unwrap().unwrap();
        assert_eq!(
            first.save_planner_run(&parent_a, 1, &serde_json::json!({"wakes": {}})),
            Ok(2)
        );
        let error = second.save_planner_run(&parent_a, 1, &stale).unwrap_err();
        assert!(error.contains("changed concurrently"), "{error}");

        let workspace_a = dir.path().join("workspace-a");
        let workspace_b = dir.path().join("workspace-b");
        first
            .claim_planner_workspace(&workspace_a, &parent_a, "work-a", "lease-a")
            .unwrap();
        let error = first
            .claim_planner_workspace(&workspace_a, &parent_b, "work-b", "lease-b")
            .unwrap_err();
        assert!(error.contains("held by another"), "{error}");
        first
            .claim_planner_workspace(&workspace_b, &parent_b, "work-b", "lease-b")
            .unwrap();

        let wake_document = serde_json::json!({"wakes": {"wake-1": {"acknowledged": false}}});
        let wake = serde_json::json!({"wake_id": "wake-1", "revision": 3}).to_string();
        assert_eq!(
            first.save_planner_run_with_wakes(&parent_a, 2, &wake_document, &[wake]),
            Ok(3)
        );
        assert_eq!(first.outbox_pending(10).len(), 1);

        let error = first.remove_planner_session(&parent_a, 2).unwrap_err();
        assert!(error.contains("changed concurrently"), "{error}");
        first.remove_planner_session(&parent_a, 3).unwrap();
        assert_eq!(first.planner_run(&parent_a).unwrap(), None);
        assert!(first.get(&parent_a).is_none());
        first
            .claim_planner_workspace(&workspace_a, &parent_b, "work-b", "lease-new")
            .unwrap();
        let error = first
            .claim_planner_workspace(&workspace_b, "third-session", "work-c", "lease-c")
            .unwrap_err();
        assert!(error.contains("held by another"), "{error}");
    }

    #[test]
    fn a_stale_holders_workspace_claim_passes_to_the_next_coordinator() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::load(&dir.path().join("state.db"), Retention::default());
        let old = store.new_session_id(&dir.path().join("repo")).unwrap();
        let live = store.new_session_id(&dir.path().join("repo")).unwrap();
        let next = store.new_session_id(&dir.path().join("repo")).unwrap();
        for sid in [&old, &live, &next] {
            store.upsert(sid.clone(), session("claude"));
        }
        let attempt = |pid: u32, started: u64, ended: bool| {
            serde_json::json!({"id": "a", "router_pid": pid, "router_started_at_ms": started,
                "delegate_id": null, "ended": ended})
        };
        // The previous router died: its paused run's attempt has no owner.
        let stale = serde_json::json!({"status": "paused",
            "works": {"plan-a": {"attempt": attempt(1, 1, true)}}});
        assert_eq!(store.save_planner_run(&old, 0, &stale), Ok(1));
        let (pid, started) = crate::planner_workflow::process_identity();
        let running = serde_json::json!({"status": "running",
            "works": {"plan-b": {"attempt": attempt(pid, started, false)}}});
        assert_eq!(store.save_planner_run(&live, 0, &running), Ok(1));

        let a = dir.path().join("workspace-a");
        let b = dir.path().join("workspace-b");
        store
            .claim_planner_workspace(&a, &old, "plan-a", "lease-old")
            .unwrap();
        store
            .claim_planner_workspace(&b, &live, "plan-b", "lease-live")
            .unwrap();

        store
            .claim_planner_workspace(&a, &next, "plan-a", "lease-new")
            .expect("a dead holder's claim is inherited");
        let error = store
            .claim_planner_workspace(&b, &next, "plan-b", "lease-new")
            .unwrap_err();
        assert!(error.contains("held by another"), "{error}");
        let error = store
            .claim_planner_workspace(&a, &old, "plan-a", "lease-old")
            .unwrap_err();
        assert!(error.contains("held by another"), "{error}");
    }

    #[test]
    fn paused_workspace_without_an_attempt_requires_a_verified_dead_owner() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::load(&dir.path().join("state.db"), Retention::default());
        let next = store.new_session_id(&dir.path().join("repo")).unwrap();
        store.upsert(next.clone(), session("claude"));
        for (label, status, owner, transfers) in [
            (
                "dead",
                "paused",
                Some(crate::planner_workflow::RunOwner {
                    pid: std::process::id(),
                    started_at_ms: 1,
                }),
                true,
            ),
            (
                "live",
                "paused",
                Some(crate::planner_workflow::RunOwner::current()),
                false,
            ),
            ("unknown", "paused", None, false),
            (
                "running",
                "running",
                Some(crate::planner_workflow::RunOwner {
                    pid: std::process::id(),
                    started_at_ms: 1,
                }),
                false,
            ),
            (
                "malformed",
                "paused",
                Some(crate::planner_workflow::RunOwner {
                    pid: std::process::id(),
                    started_at_ms: 1,
                }),
                false,
            ),
        ] {
            let holder = store.new_session_id(&dir.path().join("repo")).unwrap();
            store.upsert(holder.clone(), session("claude"));
            let mut document = serde_json::json!({"status":status,"owner":owner,
                "works":{"work":{"status":"admitted","attempt":null}}});
            if label == "malformed" {
                document["works"]["work"]["attempt"] = serde_json::json!({"ended": false});
            }
            store.save_planner_run(&holder, 0, &document).unwrap();
            let path = dir.path().join(label);
            store
                .claim_planner_workspace(&path, &holder, "work", "old")
                .unwrap();
            let result = store.claim_planner_workspace(&path, &next, "work", "new");
            assert_eq!(result.is_ok(), transfers, "{label}: {result:?}");
            if transfers {
                assert!(
                    store
                        .claim_planner_workspace(&path, &holder, "work", "old")
                        .is_err()
                );
            } else {
                store
                    .claim_planner_workspace(&path, &holder, "work", "old")
                    .unwrap();
            }
        }
    }

    #[test]
    fn older_planner_wake_journal_migrates_without_guessing_commit_receipts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE planner_wake_journal (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                payload TEXT NOT NULL
            );
            INSERT INTO planner_wake_journal (session_id, revision, payload)
                VALUES ('legacy', 1, 'unverified-old-event');",
        )
        .unwrap();
        drop(conn);

        for _ in 0..2 {
            let store = StateStore::try_load(&path, Retention::default()).unwrap();
            store.upsert("legacy".into(), session("claude"));
            let expected = store
                .planner_run("legacy")
                .unwrap()
                .map_or(0, |(revision, _)| revision);
            store
                .save_planner_run_with_wakes(
                    "legacy",
                    expected,
                    &serde_json::json!({}),
                    &["verified-new-event".into()],
                )
                .unwrap();
            let pending = store.outbox_pending(10);
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].1, "verified-new-event");
            store.outbox_done(pending[0].0);
            let retained: String = store
                .legacy
                .conn
                .query_row(
                    "SELECT payload FROM planner_wake_journal WHERE save_id = ''",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(retained, "unverified-old-event");
        }
    }

    #[test]
    fn failed_planner_save_cannot_deliver_a_winners_wake() {
        let dir = tempfile::tempdir().unwrap();
        let store = sharded(dir.path());
        let sid = store.new_session_id(&dir.path().join("repo")).unwrap();
        store.upsert(sid.clone(), session("claude"));
        store
            .save_planner_run(&sid, 0, &serde_json::json!({}))
            .unwrap();
        let document = serde_json::json!({"wakes": {"wake-1": {}}});
        let winner = serde_json::json!({"wake_id":"wake-1", "reason":"winner"}).to_string();
        let loser = serde_json::json!({"wake_id":"wake-1", "reason":"loser"}).to_string();
        // A process can die after preparing, before its revision check.
        store
            .legacy
            .prepare_planner_wakes(&sid, 2, "crashed-loser", std::slice::from_ref(&loser))
            .unwrap();
        store
            .save_planner_run_with_wakes(&sid, 1, &document, std::slice::from_ref(&winner))
            .unwrap();
        assert!(
            store
                .save_planner_run_with_wakes(&sid, 1, &document, &[loser])
                .is_err()
        );
        let pending = store.outbox_pending(10);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1, winner);
    }

    #[test]
    fn planner_wake_recovers_after_a_later_revision_and_process_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let store = StateStore::load(&path, Retention::default());
        let sid = store.new_session_id(&dir.path().join("repo")).unwrap();
        store.upsert(sid.clone(), session("claude"));
        store
            .save_planner_run(&sid, 0, &serde_json::json!({}))
            .unwrap();
        let event = serde_json::json!({"wake_id":"wake-1"}).to_string();
        store
            .legacy
            .prepare_planner_wakes(&sid, 2, "interrupted-save", std::slice::from_ref(&event))
            .unwrap();
        store
            .with_file(&sid, |file| {
                file.save_planner_run_with_receipt(
                    &sid,
                    1,
                    &serde_json::json!({"wakes":{"wake-1":{}}}),
                    "interrupted-save",
                )
            })
            .unwrap()
            .unwrap()
            .unwrap();
        // Another process advances state before the interrupted hook is emitted.
        store
            .save_planner_run(
                &sid,
                2,
                &serde_json::json!({"wakes":{"wake-1":{"acknowledged":true}}}),
            )
            .unwrap();
        drop(store);
        let restored = StateStore::load(&path, Retention::default());
        assert_eq!(restored.outbox_pending(10)[0].1, event);
        assert_eq!(restored.outbox_pending(10).len(), 1);
    }

    #[test]
    fn concurrent_planner_wake_materializers_emit_one_outbox_row() {
        let dir = tempfile::tempdir().unwrap();
        let store = sharded(dir.path());
        let sid = store.new_session_id(&dir.path().join("repo")).unwrap();
        store.upsert(sid.clone(), session("claude"));
        let ready = std::sync::Arc::new(std::sync::Barrier::new(3));
        let go = std::sync::Arc::new(std::sync::Barrier::new(3));
        let threads = (0..2)
            .map(|_| {
                let path = store.path().to_path_buf();
                let sid = sid.clone();
                let ready = ready.clone();
                let go = go.clone();
                std::thread::spawn(move || {
                    let sibling = StateStore::load(&path, Retention::default());
                    ready.wait();
                    go.wait();
                    let receipts = std::collections::HashSet::from(["concurrent-save".to_string()]);
                    sibling
                        .legacy
                        .materialize_planner_wakes(&sid, 1, &receipts)
                        .unwrap();
                })
            })
            .collect::<Vec<_>>();
        ready.wait();
        store
            .legacy
            .prepare_planner_wakes(&sid, 1, "concurrent-save", &["event".into()])
            .unwrap();
        store
            .with_file(&sid, |file| {
                file.save_planner_run_with_receipt(
                    &sid,
                    0,
                    &serde_json::json!({}),
                    "concurrent-save",
                )
            })
            .unwrap()
            .unwrap()
            .unwrap();
        go.wait();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(store.legacy.outbox_pending(10).len(), 1);
    }

    #[test]
    fn interrupted_terminal_cleanup_releases_only_its_claims_on_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let store = StateStore::load(&path, Retention::default());
        let sid = store.new_session_id(&dir.path().join("repo")).unwrap();
        store.upsert(sid.clone(), session("claude"));
        store
            .save_planner_run(&sid, 0, &serde_json::json!({}))
            .unwrap();
        let workspace = dir.path().join("workspace");
        let other = dir.path().join("other");
        store
            .claim_planner_workspace(&workspace, &sid, "work", "lease")
            .unwrap();
        store
            .claim_planner_workspace(&other, "other-parent", "other-work", "lease")
            .unwrap();
        store.legacy.conn.execute_batch(
            "CREATE TRIGGER reject_cleanup BEFORE DELETE ON planner_workspaces BEGIN SELECT RAISE(FAIL, 'synthetic cleanup failure'); END;",
        ).unwrap();
        assert!(
            store
                .remove_planner_session(&sid, 1)
                .unwrap_err()
                .contains("synthetic cleanup failure")
        );
        assert!(store.get(&sid).is_none());
        store
            .legacy
            .conn
            .execute_batch("DROP TRIGGER reject_cleanup;")
            .unwrap();
        drop(store);
        let restored = StateStore::load(&path, Retention::default());
        restored
            .claim_planner_workspace(&workspace, "new-parent", "new-work", "new-lease")
            .unwrap();
        assert!(
            restored
                .claim_planner_workspace(&other, "new-parent", "new-work", "new-lease")
                .is_err()
        );
        assert!(
            restored
                .legacy
                .pending_planner_cleanup_sessions()
                .is_empty()
        );
    }

    #[test]
    fn a_busy_shard_keeps_its_rows_queued_without_holding_back_another() {
        let dir = tempfile::tempdir().unwrap();
        let s = sharded(dir.path());
        let a_dir = dir.path().join("a");
        let a = s.new_session_id(&a_dir).unwrap();
        let b = s.new_session_id(&dir.path().join("b")).unwrap();
        s.upsert(a.clone(), session("claude"));
        s.upsert(b.clone(), session("claude"));
        let locker = Connection::open(s.layout.shard_path(&tag_for_cwd(&a_dir))).unwrap();
        locker.execute_batch("BEGIN IMMEDIATE").unwrap();

        s.log_buffered(&a, chunk("a1"));
        s.log_buffered(&b, chunk("b1"));
        assert!(s.flush_log().is_err());
        assert_eq!(s.pending_log_rows(), 1, "b's row is written");
        assert_eq!(texts(&s.selected_logs(&b, 10, None).unwrap()), ["b1"]);

        locker.execute_batch("COMMIT").unwrap();
        s.flush_log().unwrap();
        assert_eq!(s.pending_log_rows(), 0);
        assert_eq!(s.dropped_log_rows(), 0);
        assert_eq!(texts(&s.log_for_all(&a).unwrap()), ["a1"]);
    }

    #[test]
    fn a_readonly_store_never_creates_a_shard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        StateStore::load(&path, Retention::default());
        let reader = StateStore::open_readonly(&path, Retention::default()).unwrap();
        let ghost = tagged_session_id(&tag_for_cwd(Path::new("/nowhere")));

        assert!(reader.session_metadata(&ghost).is_none());
        assert!(reader.selected_logs(&ghost, 10, None).unwrap().is_empty());
        assert!(
            reader
                .delegate_children(&[ghost], &DelegateLogs::default())
                .unwrap()
                .is_empty()
        );
        assert!(!dir.path().join("shards").exists());
    }

    #[test]
    fn a_new_shard_is_born_with_incremental_vacuum() {
        let dir = tempfile::tempdir().unwrap();
        let s = sharded(dir.path());
        s.new_session_id(dir.path()).unwrap();
        let shard = Connection::open(s.layout.shard_path(&tag_for_cwd(dir.path()))).unwrap();
        let mode: i64 = shard
            .pragma_query_value(None, "auto_vacuum", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, 2);
    }

    #[test]
    fn a_process_opening_a_busy_shard_waits_for_the_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let cwd = dir.path().join("a");
        let first = StateStore::load(&path, Retention::default());
        first.new_session_id(&cwd).unwrap();
        let writer = Connection::open(first.layout.shard_path(&tag_for_cwd(&cwd))).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            writer.execute_batch("COMMIT").unwrap();
        });

        // Another router starting a session in the same checkout.
        let second = StateStore::load(&path, Retention::default());
        second.new_session_id(&cwd).unwrap();
        release.join().unwrap();
    }
}
