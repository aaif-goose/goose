//! Cross-process shared cache of the provider plan-usage snapshots.
//!
//! Every Kory Code conversation spawns its own `router-acp serve`, and each
//! process used to poll `api.anthropic.com/api/oauth/usage` independently —
//! four-plus pollers (plus the relay's own poll) against one per-account
//! budget is exactly how that endpoint starts returning 429. This module makes
//! each provider's snapshot a box-wide resource: one JSON file per provider
//! under the state directory that every process reads, refreshed by whichever
//! process gets there first, at most once per `cordon.min_refresh_secs`
//! (default 60s) box-wide. The files are a published contract — the Kory Code
//! relay reads them instead of fetching upstream itself — so schema and
//! semantics must stay stable:
//!
//! ```json
//! {
//!   "source": "anthropic-oauth",
//!   "account": "<sha256 hex of the OAuth refresh (or access) token>",
//!   "access_generation": "<sha256 hex of the access token>",
//!   "fetched_at": 1753142400,
//!   "attempted_at": 1753142460,
//!   "consecutive_failures": 0,
//!   "last_error": null,
//!   "payload": {}
//! }
//! ```
//!
//! `fetched_at` is the unix time of the last SUCCESSFUL fetch (which produced
//! `payload`); `attempted_at` covers any outcome; `last_error` is e.g.
//! "HTTP 429" or a curl error, null on success; `payload` is the raw provider
//! response, null if never fetched.
//!
//! Two snapshots exist today. `anthropic-oauth.json`: `payload` is the raw
//! `oauth/usage` endpoint JSON, `account` fingerprints the Claude CLI OAuth
//! refresh (or access) token and `access_generation` fingerprints the access
//! token used for that fetch. `codex.json`: `payload` is the raw
//! `account/rateLimits/read` result from a `codex app-server` JSON-RPC
//! round-trip (`{rateLimits, rateLimitsByLimitId, rateLimitResetCredits}`,
//! camelCase), `account` fingerprints `~/.codex/auth.json`'s account id (or
//! refresh token / API key) — both recipes byte-match the Kory Code relay's.
//! `grok-billing.json`: `payload` is the raw Grok chat-proxy
//! `billing?format=credits` JSON, `account` fingerprints the xAI principal
//! (or refresh token) and `access_generation` the access token used.
//!
//! Coordination is deliberately primitive (no daemon, no IPC): atomic
//! write-temp-then-rename for the snapshot, an `O_EXCL` lockfile as the
//! stampede guard, and exponential failure backoff recorded *in* the file so
//! all processes observe the same state. Everything fails open — any
//! filesystem or fetch error degrades to "use whatever payload we last had",
//! and cordon computation is stale-safe because it keys off absolute
//! `resets_at` timestamps.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Floor between upstream fetch attempts, box-wide (the default for
/// `cordon.min_refresh_secs`).
pub const DEFAULT_MIN_REFRESH_SECS: u64 = 60;
/// Ceiling on failure backoff: never wait longer than this to retry.
const MAX_BACKOFF_SECS: u64 = 900;
/// A lockfile older than this is a leak from a dead process — break it.
const LOCK_STALE_SECS: u64 = 60;

const ANTHROPIC_SOURCE: &str = "anthropic-oauth";
const CODEX_SOURCE: &str = "codex";
const GEMINI_SOURCE: &str = "antigravity-usage";
const GROK_SOURCE: &str = "grok-billing";

/// The on-disk snapshot — see the module doc for field semantics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub source: String,
    pub account: String,
    /// Optional for backwards compatibility with older snapshots.
    #[serde(default)]
    pub access_generation: Option<String>,
    pub fetched_at: u64,
    pub attempted_at: u64,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    pub payload: Option<Value>,
}

#[derive(Debug, Clone)]
pub enum CachedUsage {
    Success(Value),
    SuccessWithGeneration {
        payload: Value,
        access_generation: String,
    },
    Unknown(Option<Value>),
}

impl CachedUsage {
    fn from_snapshot(snapshot: Option<Snapshot>) -> Self {
        let Some(snapshot) = snapshot else {
            return Self::Unknown(None);
        };
        match snapshot.payload {
            Some(payload) if snapshot.last_error.is_none() => Self::Success(payload),
            payload => Self::Unknown(payload),
        }
    }

    /// Interpret a snapshot against the current credential. A legacy or
    /// non-401 auth error is never authentication evidence for today's token.
    fn from_snapshot_for(snapshot: Option<Snapshot>, request: &CacheRequest) -> Self {
        let Some(snapshot) = snapshot else {
            return Self::Unknown(None);
        };
        let Some(payload) = snapshot.payload else {
            return Self::Unknown(None);
        };
        if snapshot.last_error.is_some()
            || snapshot.access_generation.as_deref() != request.access_generation.as_deref()
            || request.access_generation.is_none()
        {
            // A generation-less snapshot, or one produced by another access
            // credential, is still usable as stale quota data but cannot prove
            // that the current credential authenticates successfully.
            return Self::Unknown(Some(payload));
        }
        Self::SuccessWithGeneration {
            payload,
            access_generation: request.access_generation.clone().unwrap_or_default(),
        }
    }
}

// ----------------------------------------------------------------------
// Refresh policy (pure — the unit-tested core)
// ----------------------------------------------------------------------

/// Seconds after `attempted_at` before the next fetch is allowed:
/// `min_refresh * 2^consecutive_failures`, capped at [`MAX_BACKOFF_SECS`]
/// (the cap never cuts below `min_refresh` itself).
pub fn next_attempt_wait(min_refresh: u64, consecutive_failures: u32) -> u64 {
    let mult = 1u64
        .checked_shl(consecutive_failures.min(63))
        .unwrap_or(u64::MAX);
    min_refresh
        .saturating_mul(mult)
        .min(MAX_BACKOFF_SECS.max(min_refresh))
}

/// Whether to hit the upstream endpoint now, given the cached state. A cache
/// for a different account is ignored entirely (payload AND backoff): the
/// credentials changed, so neither its data nor its failure history applies.
pub fn should_fetch(
    cache: Option<&Snapshot>,
    now: u64,
    fingerprint: &str,
    min_refresh: u64,
) -> bool {
    let Some(snap) = cache else {
        return true;
    };
    if snap.account != fingerprint {
        return true;
    }
    now >= snap
        .attempted_at
        .saturating_add(next_attempt_wait(min_refresh, snap.consecutive_failures))
}

/// Account replacement and access-token rotation both require a fresh read.
/// Backoff and quota payloads remain scoped to the account fingerprint.
pub fn should_fetch_with_access_generation(
    cache: Option<&Snapshot>,
    now: u64,
    account: &str,
    access_generation: Option<&str>,
    min_refresh: u64,
) -> bool {
    let Some(snap) = cache else {
        return true;
    };
    if snap.account != account || snap.access_generation.as_deref() != access_generation {
        return true;
    }
    now >= snap
        .attempted_at
        .saturating_add(next_attempt_wait(min_refresh, snap.consecutive_failures))
}

/// Snapshot after a successful fetch: fresh payload, failure state cleared.
pub fn on_success(source: &str, fingerprint: &str, now: u64, payload: Value) -> Snapshot {
    on_success_with_access_generation(source, fingerprint, None, now, payload)
}

pub fn on_success_with_access_generation(
    source: &str,
    account: &str,
    access_generation: Option<&str>,
    now: u64,
    payload: Value,
) -> Snapshot {
    Snapshot {
        source: source.to_string(),
        account: account.to_string(),
        access_generation: access_generation.map(str::to_string),
        fetched_at: now,
        attempted_at: now,
        consecutive_failures: 0,
        last_error: None,
        payload: Some(payload),
    }
}

/// Snapshot after a failed fetch: backoff advances and the error is recorded,
/// but the last-good `payload`/`fetched_at` are preserved (same account). A
/// failure right after an account swap starts a fresh record — the old
/// account's payload must not be served under the new fingerprint.
pub fn on_failure(
    source: &str,
    prev: Option<Snapshot>,
    fingerprint: &str,
    now: u64,
    error: String,
) -> Snapshot {
    on_failure_with_access_generation(source, prev, fingerprint, None, now, error)
}

pub fn on_failure_with_access_generation(
    source: &str,
    prev: Option<Snapshot>,
    account: &str,
    access_generation: Option<&str>,
    now: u64,
    error: String,
) -> Snapshot {
    match prev {
        Some(p) if p.account == account => Snapshot {
            attempted_at: now,
            consecutive_failures: p.consecutive_failures.saturating_add(1),
            last_error: Some(error),
            access_generation: access_generation
                .map(str::to_string)
                .or(p.access_generation),
            ..p
        },
        _ => Snapshot {
            source: source.to_string(),
            account: account.to_string(),
            access_generation: access_generation.map(str::to_string),
            fetched_at: 0,
            attempted_at: now,
            consecutive_failures: 1,
            last_error: Some(error),
            payload: None,
        },
    }
}

/// sha256 hex of an OAuth token — the account fingerprint. Byte-matches
/// Node's `createHash("sha256").update(s).digest("hex")` so the relay and the
/// router agree on account identity.
pub fn fingerprint(secret: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(secret.as_bytes());
    h.finalize()
        .iter()
        .fold(String::with_capacity(64), |mut out, b| {
            use std::fmt::Write;
            let _ = write!(out, "{b:02x}");
            out
        })
}

// ----------------------------------------------------------------------
// Snapshot file I/O
// ----------------------------------------------------------------------

/// The shared snapshot location, `~/.local/state/router-acp/usage/…`, for a
/// usage source with no account directory to hold it.
fn snapshot_path(file_name: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        crate::local_state::state_dir_for_home(Path::new(&home))
            .join("usage")
            .join(file_name),
    )
}

/// Account usage and poll locks are local state, keyed by canonical account
/// path. Hosts read them through `account-status`.
pub fn account_usage_dir(dir: &Path) -> Option<PathBuf> {
    Some(crate::local_state::account(dir).ok()?.join("usage"))
}

/// One account's local snapshot file, or
/// the shared location when no account directory resolves.
fn account_snapshot_path(
    file: &str,
    agent: Option<&crate::config::AgentConfig>,
    variable: &str,
    default: &str,
) -> Option<PathBuf> {
    match crate::usage::provider_config_dir(agent, variable, default) {
        Some(dir) => Some(account_usage_dir(&dir)?.join(file)),
        None => snapshot_path(file),
    }
}

pub fn read_snapshot(path: &Path) -> Option<Snapshot> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Passive published view. A sibling's credentials or old access generation
/// must never turn into this account's usage report.
pub fn read_agent_snapshot(agent: &crate::config::AgentConfig) -> Option<Snapshot> {
    use crate::config::UsageSourceConfig;
    let (path, account, generation) = match agent.usage_source.as_ref()? {
        UsageSourceConfig::AnthropicOauth => {
            let creds = crate::usage::anthropic_oauth_credentials(Some(agent))?;
            (
                account_snapshot_path(
                    "anthropic-oauth.json",
                    Some(agent),
                    "CLAUDE_CONFIG_DIR",
                    ".claude",
                )?,
                fingerprint(
                    creds
                        .refresh_token
                        .as_deref()
                        .unwrap_or(&creds.access_token),
                ),
                Some(fingerprint(&creds.access_token)),
            )
        }
        UsageSourceConfig::CodexRollout => (
            account_snapshot_path("codex.json", Some(agent), "CODEX_HOME", ".codex")?,
            crate::usage::codex_account_fingerprint(Some(agent))?,
            crate::credentials::access_generation(agent),
        ),
        UsageSourceConfig::AntigravityUsage => (
            account_snapshot_path(
                "antigravity.json",
                Some(agent),
                "ANTIGRAVITY_GEMINI_DIR",
                ".gemini",
            )?,
            crate::usage::gemini_account_fingerprint(Some(agent))?,
            crate::credentials::access_generation(agent),
        ),
        UsageSourceConfig::GrokBilling => {
            let (account, token) = crate::usage::grok_login(Some(agent))?;
            (
                account_snapshot_path("grok-billing.json", Some(agent), "GROK_HOME", ".grok")?,
                account,
                Some(fingerprint(&token)),
            )
        }
    };
    let snapshot = read_snapshot(&path)?;
    if snapshot.account != account
        || snapshot.fetched_at > unix_now()
        || (generation.is_some()
            && snapshot.access_generation.is_some()
            && generation != snapshot.access_generation)
    {
        return None;
    }
    Some(snapshot)
}

/// Atomic write: temp file in the same directory, then rename over the
/// target — readers never observe a partial snapshot.
pub fn write_snapshot(path: &Path, snap: &Snapshot) -> std::io::Result<()> {
    let dir = path
        .parent()
        .ok_or(std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("snap"),
        std::process::id()
    ));
    std::fs::write(&tmp, serde_json::to_vec_pretty(snap)?)?;
    std::fs::rename(&tmp, path)
}

// ----------------------------------------------------------------------
// Saved usage-limit cordons
// ----------------------------------------------------------------------

/// A usage limit the provider reported with its reset time. Saved beside the
/// account's usage snapshot, so `account-status` and every later router process
/// honour it: a provider without a usage meter (Antigravity) otherwise looks
/// available to them until it is tried, and fails, again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCordon {
    /// The login the limit belongs to; a different sign-in in the directory clears it.
    pub login: String,
    pub resets_at: u64,
    pub reason: String,
    /// Unix seconds when this cordon was recorded; older files without it fall
    /// back to file mtime so a fresher authoritative usage poll can lift a
    /// stale cordon without lifting one recorded after the last poll.
    #[serde(default)]
    pub recorded_at: u64,
}

fn saved_cordon_path(agent: &crate::config::AgentConfig) -> Option<PathBuf> {
    Some(account_usage_dir(&crate::credentials::directory(agent)?)?.join("cordon.json"))
}

/// Saves `agent`'s limit until `resets_at`, never shortening one already saved.
/// An agent with no account directory or readable login has nowhere to keep it.
pub fn save_cordon(
    agent: &crate::config::AgentConfig,
    resets_at: SystemTime,
    reason: &str,
) -> std::io::Result<()> {
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    let (Some(path), Some(login)) = (saved_cordon_path(agent), crate::accounts::login_key(agent))
    else {
        return Ok(());
    };
    let resets_at = resets_at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| invalid())?
        .as_secs();
    if saved_cordon(agent, SystemTime::now()).is_some_and(|saved| saved.resets_at >= resets_at) {
        return Ok(());
    }
    let cordon = SavedCordon {
        login,
        resets_at,
        reason: reason.to_string(),
        recorded_at: unix_now(),
    };
    let dir = path.parent().ok_or_else(invalid)?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".cordon.json.tmp.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&cordon)?)?;
    std::fs::rename(&tmp, path)
}

/// Remove `agent`'s saved usage-limit cordon (e.g. when a newer authoritative
/// usage snapshot proves the account has capacity again).
pub fn clear_cordon(agent: &crate::config::AgentConfig) {
    let Some(path) = saved_cordon_path(agent) else {
        return;
    };
    if let Err(err) = std::fs::remove_file(&path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::debug!(agent = %agent.name, %err, "cannot remove saved usage-limit cordon");
    }
}

/// `agent`'s saved limit while it lasts and its login is still the one signed in.
pub fn saved_cordon(agent: &crate::config::AgentConfig, now: SystemTime) -> Option<SavedCordon> {
    let path = saved_cordon_path(agent)?;
    let text = std::fs::read_to_string(&path).ok()?;
    let mut cordon: SavedCordon = serde_json::from_str(&text).ok()?;
    if cordon.recorded_at == 0 {
        cordon.recorded_at = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|mtime| mtime.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
    }
    let now = now.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    (cordon.resets_at > now
        && crate::accounts::login_key(agent).as_deref() == Some(cordon.login.as_str()))
    .then_some(cordon)
}

// ----------------------------------------------------------------------
// Cross-process stampede guard
// ----------------------------------------------------------------------

/// Holds the lockfile together with the unique token this owner wrote into
/// it. Drop unlinks the file only while it still contains our token — after a
/// staleness break, the path may belong to a NEW owner, and deleting their
/// lock would admit extra concurrent fetchers.
struct LockGuard {
    path: PathBuf,
    token: String,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if std::fs::read_to_string(&self.path).is_ok_and(|t| t == self.token) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Try to take the fetch lock. `None` means another process is fetching right
/// now — use the cache as-is. A lockfile whose mtime is older than
/// `stale_after` was leaked by a dead process (a live fetch is bounded by
/// curl's 20s max-time, well under the 60s threshold). Breaking one is
/// ownership-safe: the breaker atomically RENAMES it to a unique scratch name
/// — once the source is gone every other contender's rename fails, so exactly
/// one breaker wins — deletes the renamed file, and retries the normal
/// `O_EXCL` create. A lock we didn't create is never bare-unlinked.
fn acquire_lock(path: &Path, now: SystemTime, stale_after: Duration) -> Option<LockGuard> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let token = uuid::Uuid::new_v4().to_string();
    for attempt in 0..2 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(mut f) => {
                use std::io::Write;
                // Best-effort: a lock whose token failed to write can't be
                // Drop-unlinked; the staleness break reaps it instead.
                let _ = f.write_all(token.as_bytes());
                return Some(LockGuard {
                    path: path.to_path_buf(),
                    token,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt == 0 => {
                let stale = std::fs::metadata(path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|mtime| now.duration_since(mtime).ok())
                    .is_some_and(|age| age > stale_after);
                if !stale {
                    return None;
                }
                // Rename-claim: a losing contender's rename fails (source
                // already gone) and it simply falls through to the create
                // retry — someone owns the lock either way.
                let scratch = path.with_file_name(format!(
                    "{}.broken.{token}",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("lock")
                ));
                if std::fs::rename(path, &scratch).is_ok() {
                    let _ = std::fs::remove_file(&scratch);
                }
                // retry the create_new once
            }
            Err(_) => return None,
        }
    }
    None
}

// ----------------------------------------------------------------------
// Cache-mediated fetch (the one entry point)
// ----------------------------------------------------------------------

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Curl's fail mode reports HTTP errors as e.g. "The requested URL returned
/// error: 429" on stderr (exit 22) — surface the interesting one distinctly.
fn classify_error(err: &str) -> String {
    if err.contains("429") {
        "HTTP 429".to_string()
    } else {
        err.to_string()
    }
}

/// The cache-mediated usage read — the box-wide rate limiter. Returns the
/// freshest payload available (possibly stale on failure or lock contention),
/// or `None` when there's nothing usable (fail open, as before).
pub async fn cached_anthropic_usage(min_refresh_secs: u64) -> CachedUsage {
    cached_anthropic_usage_for_agent(min_refresh_secs, None).await
}

pub(crate) async fn cached_anthropic_usage_for_agent(
    min_refresh_secs: u64,
    agent: Option<&crate::config::AgentConfig>,
) -> CachedUsage {
    let Some(initial) = anthropic_cache_request(agent) else {
        return CachedUsage::Unknown(None);
    };
    let observed = agent.and_then(crate::credentials::request_generation);
    let Some(path) = account_snapshot_path(
        "anthropic-oauth.json",
        agent,
        "CLAUDE_CONFIG_DIR",
        ".claude",
    ) else {
        return CachedUsage::Unknown(None);
    };
    cached_usage_at(
        path,
        ANTHROPIC_SOURCE,
        initial,
        min_refresh_secs,
        true,
        || anthropic_cache_request(agent),
        |token| {
            let observed = observed.clone();
            async move {
                let Some(token) = token else {
                    return Err("Claude access credential is unavailable".to_string());
                };
                let result = crate::usage::fetch_anthropic_usage(&token).await;
                if result
                    .as_ref()
                    .is_err_and(|e| crate::auth::error_is_auth_rejection(e))
                    && let Some(agent) = agent
                {
                    crate::credentials::repair(agent, observed.as_deref()).await;
                }
                result
            }
        },
    )
    .await
}

/// Codex counterpart of [`cached_anthropic_usage`]: the payload is the raw
/// `account/rateLimits/read` result from one `codex app-server` round-trip.
/// The RPC is local process spawn + one backend read, but it still deserves
/// the shared cache — every serve process polling it independently is wasted
/// work, and the snapshot is what the relay reads.
pub async fn cached_codex_usage(min_refresh_secs: u64) -> CachedUsage {
    cached_codex_usage_for_agent(min_refresh_secs, None).await
}

pub(crate) async fn cached_codex_usage_for_agent(
    min_refresh_secs: u64,
    agent: Option<&crate::config::AgentConfig>,
) -> CachedUsage {
    let Some(initial) = codex_cache_request(agent) else {
        return CachedUsage::Unknown(None);
    };
    let observed = agent.and_then(crate::credentials::request_generation);
    let Some(path) = account_snapshot_path("codex.json", agent, "CODEX_HOME", ".codex") else {
        return CachedUsage::Unknown(None);
    };
    cached_usage_at(
        path,
        CODEX_SOURCE,
        initial,
        min_refresh_secs,
        true,
        || codex_cache_request(agent),
        |_token| {
            let observed = observed.clone();
            async move {
                let result = crate::usage::fetch_codex_usage(agent).await;
                if result
                    .as_ref()
                    .is_err_and(|e| crate::auth::error_is_auth_rejection(e))
                    && let Some(agent) = agent
                {
                    crate::credentials::repair(agent, observed.as_deref()).await;
                }
                result
            }
        },
    )
    .await
}

pub(crate) async fn cached_gemini_usage_for_agent(
    min_refresh_secs: u64,
    agent: Option<&crate::config::AgentConfig>,
) -> CachedUsage {
    let Some(initial) = gemini_cache_request(agent) else {
        return CachedUsage::Unknown(None);
    };
    let Some(path) = account_snapshot_path(
        "antigravity.json",
        agent,
        "ANTIGRAVITY_GEMINI_DIR",
        ".gemini",
    ) else {
        return CachedUsage::Unknown(None);
    };
    cached_usage_at(
        path,
        GEMINI_SOURCE,
        initial,
        min_refresh_secs,
        true,
        || gemini_cache_request(agent),
        |_token| async move { crate::usage::fetch_gemini_usage(agent).await },
    )
    .await
}

/// Grok's credit allowance from the chat proxy's billing read, with the
/// router-stored browser login. A 401 repairs the login like a Claude read.
pub(crate) async fn cached_grok_usage_for_agent(
    min_refresh_secs: u64,
    agent: Option<&crate::config::AgentConfig>,
) -> CachedUsage {
    let Some(initial) = grok_cache_request(agent) else {
        return CachedUsage::Unknown(None);
    };
    let observed = agent.and_then(crate::credentials::request_generation);
    let Some(path) = account_snapshot_path("grok-billing.json", agent, "GROK_HOME", ".grok") else {
        return CachedUsage::Unknown(None);
    };
    cached_usage_at(
        path,
        GROK_SOURCE,
        initial,
        min_refresh_secs,
        true,
        || grok_cache_request(agent),
        |token| {
            let observed = observed.clone();
            async move {
                let Some(token) = token else {
                    return Err("Grok access credential is unavailable".to_string());
                };
                let result = crate::usage::fetch_grok_billing(&token).await;
                if result
                    .as_ref()
                    .is_err_and(|e| crate::auth::error_is_auth_rejection(e))
                    && let Some(agent) = agent
                {
                    crate::credentials::repair(agent, observed.as_deref()).await;
                }
                result
            }
        },
    )
    .await
}

fn grok_cache_request(agent: Option<&crate::config::AgentConfig>) -> Option<CacheRequest> {
    let (account, token) = crate::usage::grok_login(agent)?;
    Some(CacheRequest {
        account,
        access_generation: Some(fingerprint(&token)),
        access_token: Some(token),
    })
}

#[derive(Clone)]
struct CacheRequest {
    account: String,
    access_generation: Option<String>,

    /// Held only in memory; snapshots contain fingerprints, never credentials.
    access_token: Option<String>,
}

fn gemini_cache_request(agent: Option<&crate::config::AgentConfig>) -> Option<CacheRequest> {
    Some(CacheRequest {
        account: crate::usage::gemini_account_fingerprint(agent)?,
        access_generation: agent.and_then(crate::credentials::access_generation),
        access_token: None,
    })
}

fn codex_cache_request(agent: Option<&crate::config::AgentConfig>) -> Option<CacheRequest> {
    Some(CacheRequest {
        account: crate::usage::codex_account_fingerprint(agent)?,
        access_generation: agent.and_then(crate::credentials::access_generation),
        access_token: None,
    })
}

fn anthropic_cache_request(agent: Option<&crate::config::AgentConfig>) -> Option<CacheRequest> {
    let creds = crate::usage::anthropic_oauth_credentials(agent)?;
    let account = fingerprint(
        creds
            .refresh_token
            .as_deref()
            .unwrap_or(&creds.access_token),
    );
    Some(CacheRequest {
        account,
        access_generation: Some(fingerprint(&creds.access_token)),

        access_token: Some(creds.access_token),
    })
}

/// Shared cache-mediated fetch. `fetch` runs only under the cross-process
/// lock, after the under-lock credential re-read still says a refresh is due.
async fn cached_usage_at<R, F, Fut>(
    path: PathBuf,
    source: &'static str,
    initial: CacheRequest,
    min_refresh_secs: u64,
    generation_aware: bool,
    reread: R,
    fetch: F,
) -> CachedUsage
where
    R: Fn() -> Option<CacheRequest>,
    F: Fn(Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let snap = read_snapshot(&path);
    if !should_fetch_with_access_generation(
        snap.as_ref(),
        unix_now(),
        &initial.account,
        initial.access_generation.as_deref(),
        min_refresh_secs,
    ) {
        return if generation_aware {
            CachedUsage::from_snapshot_for(snap, &initial)
        } else {
            CachedUsage::from_snapshot(snap)
        };
    }
    let lock_path = path.with_extension("json.lock");
    let Some(_lock) = acquire_lock(
        &lock_path,
        SystemTime::now(),
        Duration::from_secs(LOCK_STALE_SECS),
    ) else {
        // Someone else is fetching; whatever the cache holds (even stale)
        // beats a second concurrent hit on the shared budget. A cached
        // payload for a *different* account is never served, though.
        tracing::debug!(
            source,
            "usage fetch lock held by another process; using cached snapshot"
        );
        let snap = snap.filter(|s| s.account == initial.account);
        return if generation_aware {
            CachedUsage::from_snapshot_for(snap, &initial)
        } else {
            CachedUsage::from_snapshot(snap)
        };
    };
    // Re-read under the lock: another process may have completed its own
    // attempt between our first read and the lock acquisition. Its outcome —
    // not our pre-lock view — is what the fetch decision and any failure
    // merge must run against; otherwise we'd fetch redundantly, and a failure
    // here could overwrite a sibling's fresher success.
    let Some(request) = reread() else {
        return CachedUsage::Unknown(None);
    };
    let snap = read_snapshot(&path);
    if !should_fetch_with_access_generation(
        snap.as_ref(),
        unix_now(),
        &request.account,
        request.access_generation.as_deref(),
        min_refresh_secs,
    ) {
        return if generation_aware {
            CachedUsage::from_snapshot_for(snap, &request)
        } else {
            CachedUsage::from_snapshot(snap)
        };
    }

    let mut used = request;
    let mut outcome = fetch(used.access_token.clone()).await;
    // A 401 can be the delayed result of an access-token rotation. Re-read
    // only for that authoritative error and retry at most once with the new
    // credential. Transient, 429, and 5xx failures remain Unknown.
    if outcome
        .as_ref()
        .is_err_and(|err| crate::auth::error_is_http_401(err))
        && let Some(current) = reread()
        && (current.access_token != used.access_token
            || current.access_generation != used.access_generation)
        && current.access_generation.is_some()
    {
        used = current;
        outcome = fetch(used.access_token.clone()).await;
    }
    match outcome {
        Ok(payload) => {
            let s = on_success_with_access_generation(
                source,
                &used.account,
                used.access_generation.as_deref(),
                unix_now(),
                payload.clone(),
            );
            if let Err(e) = write_snapshot(&path, &s) {
                tracing::debug!(error = %e, "cannot persist usage snapshot");
            }
            if generation_aware {
                CachedUsage::SuccessWithGeneration {
                    payload,
                    access_generation: used.access_generation.unwrap_or_default(),
                }
            } else {
                CachedUsage::Success(payload)
            }
        }
        Err(err) => {
            tracing::debug!(source, %err, "usage fetch failed; keeping last-good snapshot");
            let s = on_failure_with_access_generation(
                source,
                snap,
                &used.account,
                used.access_generation.as_deref(),
                unix_now(),
                classify_error(&err),
            );
            if let Err(e) = write_snapshot(&path, &s) {
                tracing::debug!(error = %e, "cannot persist usage snapshot");
            }
            if generation_aware {
                CachedUsage::from_snapshot_for(Some(s), &used)
            } else {
                CachedUsage::from_snapshot(Some(s))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn account_snapshots_have_independent_paths_and_locks() {
        let cfg = crate::config::Config::from_yaml("agents:\n  - name: claude\n    command: {type: stdio, command: mock-agent}\n    model_selection: {type: config-option}\n    models: [{id: sonnet, cost_rank: 1}]\n    accounts:\n      - name: work\n        env: [{name: CLAUDE_CONFIG_DIR, value: /tmp/work}]\n      - name: personal\n        env: [{name: CLAUDE_CONFIG_DIR, value: /tmp/personal}]\n").unwrap();
        let path = |agent| {
            account_snapshot_path(
                "anthropic-oauth.json",
                Some(agent),
                "CLAUDE_CONFIG_DIR",
                ".claude",
            )
            .unwrap()
        };
        let (a, b) = (path(&cfg.agents[0]), path(&cfg.agents[1]));
        // Each account has its own local state directory.
        for (snapshot, dir) in [(&a, "/tmp/work"), (&b, "/tmp/personal")] {
            let dir = PathBuf::from(dir);
            let dir = dir.canonicalize().unwrap_or(dir);
            assert_eq!(
                snapshot,
                &account_usage_dir(&dir)
                    .unwrap()
                    .join("anthropic-oauth.json")
            );
        }
        let root = tempfile::tempdir().unwrap();
        let a = root
            .path()
            .join("a")
            .join(a.file_name().unwrap())
            .with_extension("json.lock");
        let b = root
            .path()
            .join("b")
            .join(b.file_name().unwrap())
            .with_extension("json.lock");
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        let _held = acquire_lock(&a, SystemTime::now(), Duration::from_secs(60)).unwrap();
        let _independent = acquire_lock(&b, SystemTime::now(), Duration::from_secs(60))
            .expect("a busy account must not prevent another account's usage read");
    }

    fn snap(account: &str, attempted_at: u64, failures: u32) -> Snapshot {
        Snapshot {
            source: ANTHROPIC_SOURCE.to_string(),
            account: account.to_string(),
            access_generation: None,
            fetched_at: attempted_at,
            attempted_at,
            consecutive_failures: failures,
            last_error: None,
            payload: Some(json!({"limits": []})),
        }
    }

    #[test]
    fn usage_evidence_requires_current_credential_metadata() {
        // A clean read is positive authentication evidence.
        assert!(matches!(
            CachedUsage::from_snapshot(Some(snap("acct", 10, 0))),
            CachedUsage::Success(_)
        ));
        // A cached credential rejection has no current expiry metadata, so it
        // remains unknown even though the stale payload survives for quota
        // purposes.
        let mut rejected = snap("acct", 10, 1);
        rejected.last_error = Some("usage fetch failed: HTTP 401 Unauthorized".to_string());
        assert!(matches!(
            CachedUsage::from_snapshot(Some(rejected)),
            CachedUsage::Unknown(Some(_))
        ));
        // Every other failure says nothing about authentication; the last-good
        // payload still comes back so cordoning keeps working.
        let mut errored = snap("acct", 10, 1);
        errored.last_error = Some("timed out after 5000ms".to_string());
        assert!(matches!(
            CachedUsage::from_snapshot(Some(errored)),
            CachedUsage::Unknown(Some(_))
        ));
        assert!(matches!(
            CachedUsage::from_snapshot(None),
            CachedUsage::Unknown(None)
        ));
    }

    #[test]
    fn fingerprint_matches_node_sha256_hex() {
        assert_eq!(
            fingerprint("test"),
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
        );
    }

    #[test]
    fn snapshot_round_trips_through_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage/anthropic-oauth.json");
        let s = Snapshot {
            last_error: Some("HTTP 429".into()),
            consecutive_failures: 2,
            ..snap("abc", 1_753_142_400, 0)
        };
        write_snapshot(&path, &s).unwrap();
        let r = read_snapshot(&path).unwrap();
        assert_eq!(r.source, "anthropic-oauth");
        assert_eq!(r.account, "abc");
        assert_eq!(r.fetched_at, 1_753_142_400);
        assert_eq!(r.consecutive_failures, 2);
        assert_eq!(r.last_error.as_deref(), Some("HTTP 429"));
        assert_eq!(r.payload, Some(json!({"limits": []})));
        // No temp file left behind after the rename.
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();
        assert_eq!(leftovers, ["anthropic-oauth.json"]);
    }

    #[test]
    fn missing_or_corrupt_file_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nope.json");
        assert!(read_snapshot(&path).is_none());
        std::fs::write(&path, "{not json").unwrap();
        assert!(read_snapshot(&path).is_none());
    }

    #[test]
    fn fresh_attempt_skips_fetch_stale_fetches() {
        let s = snap("fp", 1000, 0);
        assert!(!should_fetch(Some(&s), 1000 + 59, "fp", 60), "fresh");
        assert!(should_fetch(Some(&s), 1000 + 60, "fp", 60), "stale");
        assert!(should_fetch(None, 0, "fp", 60), "no cache");
    }

    #[test]
    fn failure_backoff_grows_exponentially_and_caps() {
        assert_eq!(next_attempt_wait(60, 0), 60);
        assert_eq!(next_attempt_wait(60, 1), 120);
        assert_eq!(next_attempt_wait(60, 2), 240);
        assert_eq!(next_attempt_wait(60, 3), 480);
        assert_eq!(next_attempt_wait(60, 4), 900, "960 capped to 900");
        assert_eq!(next_attempt_wait(60, 63), 900, "huge shift still capped");
        // The cap never cuts below the configured floor itself.
        assert_eq!(next_attempt_wait(1200, 0), 1200);

        let s = snap("fp", 1000, 3); // wait = 480
        assert!(!should_fetch(Some(&s), 1000 + 479, "fp", 60));
        assert!(should_fetch(Some(&s), 1000 + 480, "fp", 60));
    }

    #[test]
    fn failure_preserves_last_good_payload() {
        let good = on_success(ANTHROPIC_SOURCE, "fp", 1000, json!({"limits": [1]}));
        let failed = on_failure(ANTHROPIC_SOURCE, Some(good), "fp", 1060, "HTTP 429".into());
        assert_eq!(failed.payload, Some(json!({"limits": [1]})), "payload kept");
        assert_eq!(failed.fetched_at, 1000, "success time kept");
        assert_eq!(failed.attempted_at, 1060);
        assert_eq!(failed.consecutive_failures, 1);
        assert_eq!(failed.last_error.as_deref(), Some("HTTP 429"));

        let failed2 = on_failure(
            ANTHROPIC_SOURCE,
            Some(failed),
            "fp",
            1180,
            "curl: timeout".into(),
        );
        assert_eq!(failed2.consecutive_failures, 2);
        assert_eq!(failed2.payload, Some(json!({"limits": [1]})));

        let recovered = on_success(ANTHROPIC_SOURCE, "fp", 1300, json!({"limits": [2]}));
        assert_eq!(recovered.consecutive_failures, 0);
        assert!(recovered.last_error.is_none());
    }

    #[test]
    fn account_swap_busts_cache_and_backoff() {
        // Deep in backoff for the old account…
        let s = snap("old-account", u64::MAX - 1000, 10);
        // …but a new fingerprint fetches immediately.
        assert!(should_fetch(Some(&s), 1000, "new-account", 60));
        // And a failure under the new account does not inherit the old
        // payload or failure count.
        let f = on_failure(
            ANTHROPIC_SOURCE,
            Some(s),
            "new-account",
            1000,
            "boom".into(),
        );
        assert_eq!(f.account, "new-account");
        assert_eq!(f.consecutive_failures, 1);
        assert!(f.payload.is_none());
        assert_eq!(f.fetched_at, 0);
    }

    #[test]
    fn access_rotation_busts_cache_without_changing_account_scope() {
        let s = on_success_with_access_generation(
            ANTHROPIC_SOURCE,
            "account",
            Some("old-access"),
            1000,
            json!({"limits": []}),
        );
        assert!(should_fetch_with_access_generation(
            Some(&s),
            1001,
            "account",
            Some("new-access"),
            3600,
        ));
        assert!(should_fetch_with_access_generation(
            Some(&s),
            1001,
            "replacement-account",
            Some("new-access"),
            3600,
        ));
        assert!(!should_fetch_with_access_generation(
            Some(&s),
            1001,
            "account",
            Some("old-access"),
            3600,
        ));
    }

    #[test]
    fn legacy_snapshot_and_legacy_auth_failure_are_unknown() {
        let legacy: Snapshot = serde_json::from_value(json!({
            "source": "anthropic-oauth",
            "account": "account",
            "fetched_at": 1000,
            "attempted_at": 1000,
            "consecutive_failures": 1,
            "last_error": "HTTP 401 Unauthorized",
            "payload": {"limits": []}
        }))
        .unwrap();
        assert!(legacy.access_generation.is_none());
        assert!(matches!(
            CachedUsage::from_snapshot_for(
                Some(legacy),
                &CacheRequest {
                    account: "account".to_string(),
                    access_generation: Some("current-access".to_string()),

                    access_token: None,
                },
            ),
            CachedUsage::Unknown(Some(_))
        ));
        let legacy_success = snap("account", 1000, 0);
        assert!(matches!(
            CachedUsage::from_snapshot_for(
                Some(legacy_success),
                &CacheRequest {
                    account: "account".to_string(),
                    access_generation: Some("current-access".to_string()),

                    access_token: None,
                },
            ),
            CachedUsage::Unknown(Some(_))
        ));
        assert!(serde_json::from_str::<Snapshot>("not json").is_err());
    }

    #[tokio::test]
    async fn auth_rejection_retries_once_after_access_rotation() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        let calls = Arc::new(AtomicUsize::new(0));
        let reread_count = Arc::new(AtomicUsize::new(0));
        let reread_calls = reread_count.clone();
        let rereads = move || {
            let generation = if reread_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                "old-access"
            } else {
                "new-access"
            };
            let token = if generation == "old-access" {
                "old-token"
            } else {
                "new-token"
            };
            Some(CacheRequest {
                account: "account".to_string(),
                access_generation: Some(generation.to_string()),

                access_token: Some(token.to_string()),
            })
        };
        let fetch_calls = calls.clone();
        let result = cached_usage_at(
            path,
            ANTHROPIC_SOURCE,
            CacheRequest {
                account: "account".to_string(),
                access_generation: Some("old-access".to_string()),

                access_token: Some("old-token".to_string()),
            },
            0,
            true,
            rereads,
            move |_| {
                let call = fetch_calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    if call == 0 {
                        Err("HTTP 401 Unauthorized".to_string())
                    } else {
                        Ok(json!({"limits": []}))
                    }
                }
            },
        )
        .await;
        assert!(matches!(result, CachedUsage::SuccessWithGeneration { .. }));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn repeated_auth_rejection_is_bounded_to_one_retry() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        let calls = Arc::new(AtomicUsize::new(0));
        let reread_count = Arc::new(AtomicUsize::new(0));
        let reread_calls = reread_count.clone();
        let fetch_calls = calls.clone();
        let result = cached_usage_at(
            path,
            ANTHROPIC_SOURCE,
            CacheRequest {
                account: "account".to_string(),
                access_generation: Some("old-access".to_string()),

                access_token: Some("old-token".to_string()),
            },
            0,
            true,
            move || {
                let (generation, token) = if reread_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    ("old-access", "old-token")
                } else {
                    ("new-access", "new-token")
                };
                Some(CacheRequest {
                    account: "account".to_string(),
                    access_generation: Some(generation.to_string()),

                    access_token: Some(token.to_string()),
                })
            },
            move |_| {
                fetch_calls.fetch_add(1, Ordering::SeqCst);
                async { Err::<Value, _>("HTTP 401 Unauthorized".to_string()) }
            },
        )
        .await;
        assert!(matches!(result, CachedUsage::Unknown(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn non_401_auth_wording_does_not_retry_after_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fetch_calls = calls.clone();
        let result = cached_usage_at(
            path,
            ANTHROPIC_SOURCE,
            CacheRequest {
                account: "account".to_string(),
                access_generation: Some("old-access".to_string()),

                access_token: Some("old-token".to_string()),
            },
            0,
            true,
            || {
                Some(CacheRequest {
                    account: "account".to_string(),
                    access_generation: Some("new-access".to_string()),

                    access_token: Some("new-token".to_string()),
                })
            },
            move |_| {
                fetch_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Err::<Value, _>("authentication required".to_string()) }
            },
        )
        .await;
        assert!(matches!(result, CachedUsage::Unknown(None)));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn expired_access_with_refresh_401_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let result = cached_usage_at(
            dir.path().join("usage.json"),
            ANTHROPIC_SOURCE,
            CacheRequest {
                account: "account".to_string(),
                access_generation: Some("expired".to_string()),

                access_token: Some("expired-token".to_string()),
            },
            0,
            true,
            || {
                Some(CacheRequest {
                    account: "account".to_string(),
                    access_generation: Some("expired".to_string()),

                    access_token: Some("expired-token".to_string()),
                })
            },
            |_| async { Err::<Value, _>("HTTP 401 Unauthorized".to_string()) },
        )
        .await;
        assert!(matches!(result, CachedUsage::Unknown(None)));
    }

    #[tokio::test]
    async fn missing_expiry_401_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let result = cached_usage_at(
            dir.path().join("usage.json"),
            ANTHROPIC_SOURCE,
            CacheRequest {
                account: "account".to_string(),
                access_generation: Some("opaque".to_string()),

                access_token: Some("opaque-token".to_string()),
            },
            0,
            true,
            || {
                Some(CacheRequest {
                    account: "account".to_string(),
                    access_generation: Some("opaque".to_string()),

                    access_token: Some("opaque-token".to_string()),
                })
            },
            |_| async { Err::<Value, _>("HTTP 401 Unauthorized".to_string()) },
        )
        .await;
        assert!(matches!(result, CachedUsage::Unknown(None)));
    }

    #[tokio::test]
    async fn cache_contention_returns_without_fetching() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        write_snapshot(&path, &snap("account", 0, 0)).unwrap();
        std::fs::write(path.with_extension("json.lock"), b"another-owner").unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let fetch_calls = calls.clone();
        let result = cached_usage_at(
            path,
            ANTHROPIC_SOURCE,
            CacheRequest {
                account: "account".to_string(),
                access_generation: None,

                access_token: None,
            },
            0,
            false,
            || None,
            move |_| {
                fetch_calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!({"unexpected": true})) }
            },
        )
        .await;
        assert!(matches!(result, CachedUsage::Success(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn cache_contention_does_not_authenticate_from_old_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        let mut snapshot = snap("account", 0, 0);
        snapshot.access_generation = Some("old-access".to_string());
        write_snapshot(&path, &snapshot).unwrap();
        std::fs::write(path.with_extension("json.lock"), b"another-owner").unwrap();
        let result = cached_usage_at(
            path,
            ANTHROPIC_SOURCE,
            CacheRequest {
                account: "account".to_string(),
                access_generation: Some("new-access".to_string()),

                access_token: Some("new-token".to_string()),
            },
            0,
            true,
            || None,
            |_| async { Ok(json!({"unexpected": true})) },
        )
        .await;
        assert!(matches!(result, CachedUsage::Unknown(Some(_))));
    }

    #[test]
    fn recheck_under_lock_flips_to_no_fetch_and_merges_fresh_state() {
        // Pre-lock view says fetch…
        let stale = snap("fp", 1000, 0);
        assert!(should_fetch(Some(&stale), 2000, "fp", 60));
        // …but another process refreshed while we waited for the lock; the
        // decision recomputed against the re-read snapshot flips to no-fetch.
        let refreshed = on_success(ANTHROPIC_SOURCE, "fp", 1995, json!({"limits": [9]}));
        assert!(!should_fetch(Some(&refreshed), 2000, "fp", 60));
        // And a failure merged against the re-read state preserves the
        // sibling's fresh success, not the pre-lock stale view.
        let failed = on_failure(
            ANTHROPIC_SOURCE,
            Some(refreshed),
            "fp",
            2100,
            "HTTP 429".into(),
        );
        assert_eq!(failed.payload, Some(json!({"limits": [9]})));
        assert_eq!(failed.fetched_at, 1995, "sibling's success time kept");
    }

    fn set_mtime(path: &Path, t: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    #[test]
    fn stale_break_is_ownership_safe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json.lock");
        let now = SystemTime::now();
        let stale_after = Duration::from_secs(60);

        // A dead process's stale lock is claimed by the first contender via
        // rename; the re-created lock carries the claimer's own token.
        std::fs::write(&path, b"dead-owner-token").unwrap();
        set_mtime(&path, now - Duration::from_secs(120));
        let guard = acquire_lock(&path, now, stale_after).expect("stale lock claimed");
        let content = std::fs::read_to_string(&path).unwrap();
        assert_ne!(content, "dead-owner-token", "lock re-created by claimer");
        assert!(!content.is_empty(), "claimer's token written");
        // The second contender sees a FRESH lock and must not break it.
        assert!(acquire_lock(&path, now, stale_after).is_none());
        // The rename-claim loser: once the winner renamed the stale lock
        // away, a rename of the same source fails — no second breaker.
        let scratch = dir.path().join("usage.json.lock.broken.loser");
        assert!(std::fs::rename(dir.path().join("usage.json.lock.gone"), &scratch).is_err());
        drop(guard);
        assert!(!path.exists(), "own token → drop unlinks");
    }

    #[test]
    fn drop_with_foreign_token_leaves_lock_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json.lock");
        let guard = acquire_lock(&path, SystemTime::now(), Duration::from_secs(60)).unwrap();
        // Another process claimed the path out from under us (e.g. after
        // judging our lock stale); our Drop must not delete their lock.
        std::fs::write(&path, b"new-owner-token").unwrap();
        drop(guard);
        assert!(path.exists(), "foreign lock preserved");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new-owner-token");
    }

    #[test]
    fn held_lock_skips_stale_lock_breaks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json.lock");
        let now = SystemTime::now();
        let stale_after = Duration::from_secs(60);

        // Free → acquired; while held, a second acquire is refused.
        let guard = acquire_lock(&path, now, stale_after).expect("acquire free lock");
        assert!(acquire_lock(&path, now, stale_after).is_none(), "held");
        drop(guard);
        assert!(!path.exists(), "guard removed the lockfile");

        // A leaked lock with an old mtime is broken and re-acquired.
        std::fs::write(&path, b"").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(now - Duration::from_secs(120))
            .unwrap();
        assert!(
            acquire_lock(&path, now, stale_after).is_some(),
            "stale lock broken"
        );
    }

    #[test]
    fn classify_error_surfaces_429() {
        assert_eq!(
            classify_error(
                "curl failed (exit status: 22): curl: (22) The requested URL returned error: 429"
            ),
            "HTTP 429"
        );
        assert_eq!(classify_error("curl: (28) timeout"), "curl: (28) timeout");
    }
}
