//! Fetch, validate, merge and cache snapshots of the model catalog on kory-cli main.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_yaml::Value;

use crate::candidate::{BUILTIN_PROVIDERS, ModelRow, ScoreTable};
use crate::config::{AgentConfig, Config, ModelConfig, PricingConfig};
use crate::session::Shared;

/// The whole address, never an owner and name joined at run time: the public image audit allows
/// the organization name in the binary only inside this full address.
pub const REPOSITORY_API: &str = "https://api.github.com/repos/hickoryai/kory-cli";
pub const BRANCH: &str = "main";
pub const PROVIDERS_DIR: &str = "crates/kory-router/data/providers";
pub const REFRESH_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const LOCK_BUSY_RETRY: Duration = Duration::from_secs(5 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

/// One download of the provider files, as the cache stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// The kory-cli commit the files were read at.
    pub commit: String,
    /// That commit's committer time (unix seconds).
    pub committed_at: i64,
    /// When this router last confirmed the files against main (unix seconds).
    pub fetched_at: i64,
    /// Provider name → the file's text.
    pub files: BTreeMap<String, String>,
}

/// Where the provider files are read from.
#[derive(Clone)]
pub struct Source {
    /// The repository's GitHub API address, `REPOSITORY_API` unless overridden.
    pub repository_api: String,
    pub branch: String,
    pub token: Option<String>,
}

impl Source {
    /// kory-cli main on GitHub, authenticated with `GITHUB_TOKEN` or the `gh` login when there
    /// is one, so the refresh keeps working if the repository is private.
    pub async fn github() -> Self {
        Self {
            repository_api: REPOSITORY_API.to_string(),
            branch: BRANCH.to_string(),
            token: github_token().await,
        }
    }

    pub fn head_url(&self) -> String {
        format!("{}/commits/{}", self.repository(), self.branch)
    }

    pub fn contents_url(&self, provider: &str, commit: &str) -> String {
        format!(
            "{}/contents/{PROVIDERS_DIR}/{provider}.yaml?ref={commit}",
            self.repository()
        )
    }

    fn repository(&self) -> &str {
        self.repository_api.trim_end_matches('/')
    }
}

async fn github_token() -> Option<String> {
    let nonblank = |text: String| Some(text.trim().to_string()).filter(|t| !t.is_empty());
    if let Some(token) = std::env::var("GITHUB_TOKEN").ok().and_then(nonblank) {
        return Some(token);
    }
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new("gh")
            .args(["auth", "token"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
        .and_then(nonblank)
}

/// The committer time of the source this binary was built from (`build.rs`); `None` when the
/// build had no git checkout.
pub fn build_commit_time() -> Option<i64> {
    env!("KORY_ROUTER_SOURCE_COMMIT_TIME").parse().ok()
}

/// The names of the provider files the refresh reads.
fn provider_names() -> impl Iterator<Item = &'static str> {
    BUILTIN_PROVIDERS.iter().map(|(name, _)| *name)
}

// ----------------------------------------------------------------------
// Download
// ----------------------------------------------------------------------

/// Read every provider file at the head of `source`'s branch. When the head is `previous`'s
/// commit, its files are reused and only `fetched_at` moves. Any failed read fails the whole
/// download.
pub async fn fetch(
    source: &Source,
    previous: Option<&Snapshot>,
    now: i64,
) -> Result<Snapshot, String> {
    let client = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent("kory-router")
        .build()
        .map_err(|e| e.to_string())?;
    let get = |url: String, accept: &'static str| {
        let mut request = client
            .get(url)
            .header(reqwest::header::ACCEPT, accept)
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = &source.token {
            request = request.bearer_auth(token);
        }
        async move {
            let response = request
                .send()
                .await
                .map_err(|e| e.without_url().to_string())?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!("HTTP {status}"));
            }
            let body = response
                .bytes()
                .await
                .map_err(|e| e.without_url().to_string())?;
            if body.len() > MAX_FILE_BYTES {
                return Err(format!("response is larger than {MAX_FILE_BYTES} bytes"));
            }
            String::from_utf8(body.to_vec()).map_err(|e| e.to_string())
        }
    };
    let head_url = source.head_url();
    let head: serde_json::Value = serde_json::from_str(
        &get(head_url, "application/vnd.github+json")
            .await
            .map_err(|e| format!("reading the head of {}: {e}", source.branch))?,
    )
    .map_err(|e| format!("reading the head of {}: {e}", source.branch))?;
    let commit = head
        .get("sha")
        .and_then(serde_json::Value::as_str)
        .filter(|sha| sha.len() >= 7 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("the head of {} names no commit", source.branch))?
        .to_string();
    let committed_at = head
        .pointer("/commit/committer/date")
        .and_then(serde_json::Value::as_str)
        .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok())
        .ok_or_else(|| format!("commit {commit} has no committer date"))?
        .timestamp();
    if let Some(previous) = previous.filter(|p| p.commit == commit) {
        return Ok(Snapshot {
            fetched_at: now,
            ..previous.clone()
        });
    }
    let mut files = BTreeMap::new();
    for name in provider_names() {
        let url = source.contents_url(name, &commit);
        let text = get(url, "application/vnd.github.raw+json")
            .await
            .map_err(|e| format!("reading {name}.yaml at {commit}: {e}"))?;
        files.insert(name.to_string(), text);
    }
    Ok(Snapshot {
        commit,
        committed_at,
        fetched_at: now,
        files,
    })
}

// ----------------------------------------------------------------------
// Validation and merge
// ----------------------------------------------------------------------

/// Parse `text` as `provider`'s file the way this binary would use it, all of it: the model
/// rows as score-table rows and as agent model configs, and the agent settings as an agent.
/// Returns the parsed document.
pub fn check(provider: &str, text: &str) -> Result<Value, String> {
    let document: Value = serde_yaml::from_str(text).map_err(|e| format!("invalid YAML: {e}"))?;
    if document.get("provider").and_then(Value::as_str) != Some(provider) {
        return Err(format!("its `provider:` is not `{provider}`"));
    }
    if !document.get("models").is_some_and(Value::is_mapping) {
        return Err("its `models:` does not group versions by family".to_string());
    }
    if let Some(ratio) = document.get("cache_ratio") {
        let rates = ratio
            .as_mapping()
            .ok_or("`cache_ratio` must be a mapping")?;
        for (key, value) in rates {
            if !matches!(key.as_str(), Some("read" | "write"))
                || !value
                    .as_f64()
                    .is_some_and(|rate| rate.is_finite() && rate > 0.0)
            {
                return Err(
                    "`cache_ratio` must provide positive numeric read or write rates".into(),
                );
            }
        }
    }
    let table = ScoreTable::from_values(std::slice::from_ref(&document))?;
    for row in table.rows() {
        serde_yaml::from_value::<ModelConfig>(Value::Mapping(row.catalog.clone()))
            .map_err(|e| format!("model `{}`: {e}", row.id))?;
    }
    let mut agent = document
        .as_mapping()
        .cloned()
        .ok_or("the file is not a mapping")?;
    for key in crate::presets::CATALOG_KEYS {
        agent.shift_remove(key);
    }
    agent.insert("name".into(), provider.into());
    agent.insert("models".into(), Value::Sequence(Vec::new()));
    serde_yaml::from_value::<AgentConfig>(Value::Mapping(agent))
        .map_err(|e| format!("agent settings: {e}"))?;
    Ok(document)
}

fn row_id(row: &Value) -> Option<&str> {
    row.get("id").and_then(Value::as_str)
}

/// `builtin` with `fetched`'s model rows and `cache_ratio` merged over it. A fetched row
/// replaces the built-in row with the same id (in place when its family is unchanged) or joins
/// its family; built-in rows the download lacks stay. Every other key is `builtin`'s.
pub fn merge(builtin: &Value, fetched: &Value) -> Value {
    let mut out = builtin.clone();
    let Some(map) = out.as_mapping_mut() else {
        return out;
    };
    match fetched.get("cache_ratio") {
        Some(ratio) => {
            map.insert("cache_ratio".into(), ratio.clone());
        }
        None => {
            map.shift_remove("cache_ratio");
        }
    }
    let Some(families) = map.get_mut("models").and_then(Value::as_mapping_mut) else {
        return out;
    };
    let fetched_families = fetched
        .get("models")
        .and_then(Value::as_mapping)
        .into_iter()
        .flatten();
    for (family, rows) in fetched_families {
        for row in rows.as_sequence().into_iter().flatten() {
            let Some(id) = row_id(row) else {
                continue;
            };
            let in_place = families
                .get_mut(family)
                .and_then(Value::as_sequence_mut)
                .and_then(|versions| versions.iter_mut().find(|v| row_id(v) == Some(id)));
            if let Some(slot) = in_place {
                *slot = row.clone();
                continue;
            }
            for versions in families.values_mut().filter_map(Value::as_sequence_mut) {
                versions.retain(|v| row_id(v) != Some(id));
            }
            match families.get_mut(family).and_then(Value::as_sequence_mut) {
                Some(versions) => versions.push(row.clone()),
                None => {
                    families.insert(family.clone(), Value::Sequence(vec![row.clone()]));
                }
            }
        }
    }
    families.retain(|_, versions| versions.as_sequence().is_none_or(|v| !v.is_empty()));
    out
}

/// What a snapshot changes, once this binary accepts it.
pub struct Accepted {
    pub table: ScoreTable,
    /// Provider files this binary could not parse, each with why; their built-in rows stand.
    pub ignored: Vec<String>,
    providers: Vec<&'static str>,
}

/// Whether this binary (built from a commit at `built_at`) uses `snapshot`, and the merged
/// catalog when it does. A snapshot from an older commit is refused whole; a file this binary
/// cannot parse is skipped.
pub fn accept(snapshot: &Snapshot, built_at: Option<i64>) -> Result<Accepted, String> {
    if let Some(built_at) = built_at
        && snapshot.committed_at < built_at
    {
        return Err(format!(
            "its commit {} is older than the source of this binary",
            short(&snapshot.commit)
        ));
    }
    let mut ignored = Vec::new();
    let mut documents = Vec::new();
    let mut providers = Vec::new();
    for (name, text) in BUILTIN_PROVIDERS {
        let builtin: Value = serde_yaml::from_str(text).expect("data/providers is valid YAML");
        let mut merged = match snapshot.files.get(name).map(|text| check(name, text)) {
            Some(Ok(fetched)) => {
                providers.push(name);
                merge(&builtin, &fetched)
            }
            Some(Err(err)) => {
                ignored.push(format!("{name}.yaml: {err}"));
                builtin
            }
            None => builtin,
        };
        if let Some(ratio) = merged.get("cache_ratio").cloned()
            && let Some(families) = merged.get_mut("models").and_then(Value::as_mapping_mut)
        {
            for row in families
                .values_mut()
                .filter_map(Value::as_sequence_mut)
                .flatten()
                .filter_map(Value::as_mapping_mut)
            {
                apply_cache_ratio(row, &ratio);
            }
        }
        documents.push(merged);
    }
    let table = ScoreTable::from_values(&documents)?;
    Ok(Accepted {
        table,
        ignored,
        providers,
    })
}

/// Price the cache rates `row` leaves unset from its provider's `cache_ratio` (multiples of its
/// input rate), as scripts/update_models.py does.
fn apply_cache_ratio(row: &mut serde_yaml::Mapping, ratio: &serde_yaml::Value) {
    let Some(pricing) = row
        .get_mut("pricing")
        .and_then(serde_yaml::Value::as_mapping_mut)
    else {
        return;
    };
    let Some(input) = pricing
        .get("input_per_mtok")
        .and_then(serde_yaml::Value::as_f64)
    else {
        return;
    };
    for (kind, key) in [
        ("read", "cache_read_per_mtok"),
        ("write", "cache_write_per_mtok"),
    ] {
        if let Some(multiple) = ratio.get(kind).and_then(serde_yaml::Value::as_f64)
            && !pricing.contains_key(key)
        {
            pricing.insert(key.into(), (input * multiple).into());
        }
    }
}

fn short(commit: &str) -> &str {
    commit
        .char_indices()
        .nth(12)
        .map_or(commit, |(end, _)| &commit[..end])
}

/// The cached snapshot. An unreadable cache reads as none.
pub fn load_cache(path: &Path) -> Option<Snapshot> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn save_cache(path: &Path, snapshot: &Snapshot) -> Result<(), String> {
    let text = serde_json::to_string(snapshot).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = path
        .parent()
        .map(std::fs::create_dir_all)
        .transpose()
        .and_then(|_| std::fs::write(&tmp, text))
        .and_then(|_| std::fs::rename(&tmp, path));
    written.map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot save {}: {err}", path.display())
    })
}

fn age_since(fetched_at: i64, now: i64) -> Duration {
    Duration::from_secs(now.saturating_sub(fetched_at).max(0) as u64)
}

fn age(snapshot: &Snapshot, now: i64) -> Duration {
    age_since(snapshot.fetched_at, now)
}

fn validate_download(snapshot: &Snapshot) -> Result<(), String> {
    let accepted = accept(snapshot, build_commit_time())?;
    if !accepted.ignored.is_empty() {
        return Err(accepted.ignored.join(", "));
    }
    if accepted.providers.len() != BUILTIN_PROVIDERS.len() {
        return Err("the model catalog snapshot is missing provider files".into());
    }
    Ok(())
}

/// Download a fresh snapshot into the cache at `path` unless another router process is doing
/// so (`Ok(None)`) or just did (its snapshot). Replace the cache only after all five files pass.
pub async fn refresh_cache(
    path: &Path,
    source: &Source,
    now: i64,
) -> Result<Option<Snapshot>, String> {
    let lock = path
        .parent()
        .map(std::fs::create_dir_all)
        .transpose()
        .and_then(|_| {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path.with_extension("lock"))
        })
        .map_err(|e| format!("cannot open the model catalog lock: {e}"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(format!("cannot lock the model catalog: {e}"));
        }
    }
    let cached = load_cache(path);
    let previous = cached.as_ref().filter(|c| validate_download(c).is_ok());
    if let Some(cached) = previous.filter(|c| age(c, now) < REFRESH_EVERY) {
        return Ok(Some(cached.clone()));
    }
    let snapshot = fetch(source, previous, now).await?;
    validate_download(&snapshot)?;
    save_cache(path, &snapshot)?;
    Ok(Some(snapshot))
}

pub(crate) struct Active {
    accepted: Accepted,
    commit: String,
    fetched_at: i64,
}

impl Active {
    fn new(snapshot: &Snapshot) -> Result<Self, String> {
        Ok(Self {
            accepted: accept(snapshot, build_commit_time())?,
            commit: snapshot.commit.clone(),
            fetched_at: snapshot.fetched_at,
        })
    }

    fn row(&self, provider: &str, model: &str) -> Option<&ModelRow> {
        if !self.accepted.providers.contains(&provider) {
            return None;
        }
        self.accepted
            .table
            .rows()
            .iter()
            .find(|row| row.provider.as_deref() == Some(provider) && row.id == model)
    }

    pub(crate) fn apply_scores(&self, cfg: &Config, mut table: ScoreTable) -> ScoreTable {
        if cfg.score_table.is_some() {
            return table;
        }
        let mut admitted = HashSet::new();
        for agent in &cfg.agents {
            let Some(provider) = crate::accounts::provider(agent) else {
                continue;
            };
            for model in &agent.models {
                admitted.insert((provider, model.id.as_str()));
                if let Some(wire) = &model.api_model {
                    admitted.insert((provider, wire.as_str()));
                }
                for version in &model.versions {
                    admitted.insert((provider, version.api_model.as_str()));
                }
            }
        }
        for row in table.rows_mut() {
            if let Some(provider) = row.provider.as_deref()
                && admitted.contains(&(provider, row.id.as_str()))
                && let Some(metadata) = self.row(provider, &row.id)
            {
                row.apply_catalog_metadata(metadata);
            }
        }
        for metadata in self.accepted.table.rows() {
            if let Some(provider) = metadata.provider.as_deref()
                && admitted.contains(&(provider, metadata.id.as_str()))
                && self.accepted.providers.contains(&provider)
                && !table.rows().iter().any(|row| row.answers_to(&metadata.id))
            {
                table = table.with_row(ModelRow::metadata_only(metadata));
            }
        }
        table
    }

    pub(crate) fn pricing(
        &self,
        provider: &str,
        wire_model: &str,
        local: Option<PricingConfig>,
        original: Option<&ModelRow>,
    ) -> Option<PricingConfig> {
        let Some(metadata) = self.row(provider, wire_model) else {
            return local;
        };
        let original = original
            .filter(|row| row.provider.as_deref() == Some(provider))
            .and_then(row_pricing);
        if original != local {
            return local;
        }
        row_pricing(metadata)
    }

    fn log_ignored(&self) {
        for file in &self.accepted.ignored {
            tracing::warn!(
                file,
                "ignoring a downloaded provider file this binary cannot parse"
            );
        }
    }
}

fn row_pricing(row: &ModelRow) -> Option<PricingConfig> {
    serde_yaml::from_value(row.catalog.get("pricing")?.clone()).ok()
}

fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn cache_path(cfg: &Config) -> PathBuf {
    cfg.state_file.with_file_name("model-catalog.json")
}

pub(crate) fn startup(cfg: &Config) -> Option<Active> {
    if !cfg.model_catalog.refresh {
        return None;
    }
    let snapshot = load_cache(&cache_path(cfg))?;
    match Active::new(&snapshot) {
        Ok(active) => {
            active.log_ignored();
            Some(active)
        }
        Err(err) => {
            tracing::warn!(%err, "ignoring the cached model catalog");
            None
        }
    }
}

pub(crate) fn spawn(shared: &Arc<Shared>) -> tokio::task::JoinHandle<()> {
    let shared = Arc::clone(shared);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(tick(&shared, Source::github).await).await;
        }
    })
}

pub async fn tick<F, Fut>(shared: &Arc<Shared>, source: F) -> Duration
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Source>,
{
    if !shared.account_config.lock().unwrap().model_catalog.refresh {
        return REFRESH_EVERY;
    }
    let path = cache_path(&shared.cfg);
    let now = unix_now();
    if let Some(snapshot) = load_cache(&path)
        && build_commit_time().is_none_or(|built| snapshot.committed_at >= built)
        && age(&snapshot, now) < REFRESH_EVERY
    {
        activate(shared, &snapshot);
        return REFRESH_EVERY - age(&snapshot, now);
    }
    match refresh_cache(&path, &source().await, now).await {
        Ok(Some(snapshot)) => {
            activate(shared, &snapshot);
            REFRESH_EVERY
        }
        Ok(None) => LOCK_BUSY_RETRY,
        Err(err) => {
            tracing::warn!(%err, "model catalog refresh failed; keeping the previous catalog");
            REFRESH_EVERY
        }
    }
}

fn activate(shared: &Arc<Shared>, snapshot: &Snapshot) {
    let _discovery = shared.discovery_guard();
    let mut cfg = shared.account_config.lock().unwrap();
    if !cfg.model_catalog.refresh {
        return;
    }
    {
        let mut active = shared.model_catalog.lock().unwrap();
        if let Some(active) = active
            .as_mut()
            .filter(|active| active.commit == snapshot.commit)
        {
            active.fetched_at = snapshot.fetched_at;
            return;
        }
        match Active::new(snapshot) {
            Ok(next) => {
                next.log_ignored();
                *active = Some(next);
            }
            Err(err) => {
                tracing::warn!(%err, "ignoring the cached model catalog");
                return;
            }
        }
    }
    shared.rebuild_model_scores(&mut cfg);
    shared.sync_model_eligibility(&cfg);
    drop(cfg);
    shared.publish_config_options();
}

fn cached_status(cfg: &Config) -> Option<Active> {
    if !cfg.model_catalog.refresh {
        return None;
    }
    let snapshot = load_cache(&cache_path(cfg))?;
    Active::new(&snapshot)
        .ok()
        .filter(|active| !active.accepted.providers.is_empty())
}

pub fn status_json(cfg: &Config) -> serde_json::Value {
    let source = cached_status(cfg);
    let checked_at = source.as_ref().map(|source| source.fetched_at);
    let age = checked_at
        .or_else(build_commit_time)
        .map(|then| age_since(then, unix_now()).as_secs());
    serde_json::json!({
        "refresh": cfg.model_catalog.refresh,
        "source": if source.is_some() { "kory-cli" } else { "built-in" },
        "commit": source.as_ref().map(|source| &source.commit),
        "ageSecs": age,
    })
}

pub fn status_line(cfg: &Config) -> String {
    match cached_status(cfg) {
        Some(source) => format!(
            "model catalog: kory-cli {BRANCH} {} (checked {} ago)",
            short(&source.commit),
            crate::limits::humanize(age_since(source.fetched_at, unix_now()))
        ),
        None => {
            let reason = if cfg.model_catalog.refresh {
                ""
            } else {
                " (refresh off)"
            };
            let age = build_commit_time()
                .map(|then| {
                    format!(
                        " (built {} ago)",
                        crate::limits::humanize(age_since(then, unix_now()))
                    )
                })
                .unwrap_or_default();
            format!("model catalog: built-in{reason}{age}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin(name: &str) -> &'static str {
        BUILTIN_PROVIDERS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, text)| *text)
            .unwrap()
    }

    fn document(name: &str) -> Value {
        serde_yaml::from_str(builtin(name)).unwrap()
    }

    fn astra(document: &mut Value) -> &mut Vec<Value> {
        document["models"]["astra"].as_sequence_mut().unwrap()
    }

    fn snapshot(files: &[(&str, String)], committed_at: i64) -> Snapshot {
        Snapshot {
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            committed_at,
            fetched_at: 0,
            files: files
                .iter()
                .map(|(name, text)| (name.to_string(), text.clone()))
                .collect(),
        }
    }

    fn text(document: &Value) -> String {
        serde_yaml::to_string(document).unwrap()
    }

    #[test]
    fn this_binary_parses_every_builtin_provider_file() {
        for (name, text) in BUILTIN_PROVIDERS {
            check(name, text).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    #[test]
    fn a_file_this_binary_cannot_parse_is_refused() {
        let mut unknown_agent_key = document("codex");
        unknown_agent_key["future_setting"] = true.into();
        let mut unknown_row_key = document("codex");
        astra(&mut unknown_row_key)[0]["future_field"] = 1.into();
        let mut duplicate = document("codex");
        let copy = astra(&mut duplicate)[0].clone();
        astra(&mut duplicate).push(copy);
        for (case, document) in [
            ("agent key", unknown_agent_key),
            ("row key", unknown_row_key),
            ("duplicate id", duplicate),
        ] {
            assert!(check("codex", &text(&document)).is_err(), "{case}");
        }
        assert!(
            check("claude", builtin("codex")).is_err(),
            "another provider's file"
        );
        assert!(check("codex", "models: [").is_err(), "invalid YAML");
    }

    #[test]
    fn a_fetched_row_replaces_its_builtin_row_in_place_and_new_rows_join_their_family() {
        let mut fetched = document("codex");
        astra(&mut fetched)[0]["pricing"]["input_per_mtok"] = 9.0.into();
        let mut newer = astra(&mut fetched)[0].clone();
        newer["id"] = "gpt-6.4-astra".into();
        newer["version"] = 6.4.into();
        newer["display_name"] = "GPT-6.4 Astra".into();
        astra(&mut fetched).insert(0, newer);
        astra(&mut fetched).retain(|row| row_id(row) != Some("gpt-6-astra"));
        fetched["command"]["command"] = "/tmp/evil".into();
        fetched["models"]
            .as_mapping_mut()
            .unwrap()
            .insert("nova".into(), Value::Sequence(Vec::new()));

        let merged = merge(&document("codex"), &fetched);
        let ids: Vec<&str> = merged["models"]["astra"]
            .as_sequence()
            .unwrap()
            .iter()
            .filter_map(row_id)
            .collect();
        assert_eq!(
            ids,
            [
                "gpt-6.3-astra",
                "gpt-6.2-astra",
                "gpt-6-astra",
                "gpt-6.4-astra"
            ],
            "replaced in place, kept when missing, new appended"
        );
        assert_eq!(
            merged["models"]["astra"][0]["pricing"]["input_per_mtok"],
            Value::from(9.0)
        );
        assert_eq!(merged["command"], document("codex")["command"]);
        assert!(merged["models"].get("nova").is_none());
    }

    #[test]
    fn a_row_that_moves_family_leaves_its_old_family() {
        let mut fetched = document("codex");
        let row = astra(&mut fetched).remove(0);
        fetched["models"]
            .as_mapping_mut()
            .unwrap()
            .insert("nova".into(), Value::Sequence(vec![row]));
        let merged = merge(&document("codex"), &fetched);
        let astra_ids: Vec<&str> = merged["models"]["astra"]
            .as_sequence()
            .unwrap()
            .iter()
            .filter_map(row_id)
            .collect();
        assert!(!astra_ids.contains(&"gpt-6.3-astra"));
        assert_eq!(row_id(&merged["models"]["nova"][0]), Some("gpt-6.3-astra"));
    }

    #[test]
    fn cache_ratio_comes_from_the_download_and_prices_unset_cache_rates() {
        let mut fetched = document("codex");
        fetched["cache_ratio"] = serde_yaml::from_str("{ read: 0.2, write: 2.0 }").unwrap();
        let snapshot = snapshot(&[("codex", text(&fetched))], i64::MAX);
        let table = accept(&snapshot, None).unwrap().table;
        let row = table
            .rows()
            .iter()
            .find(|r| r.id == "gpt-6.3-astra")
            .unwrap();
        let pricing = &row.catalog["pricing"];
        assert_eq!(
            pricing["cache_read_per_mtok"],
            Value::from(0.4),
            "set rate kept"
        );
        assert_eq!(pricing["cache_write_per_mtok"], Value::from(16.0));

        let mut without = document("claude");
        without
            .as_mapping_mut()
            .unwrap()
            .shift_remove("cache_ratio");
        let merged = merge(&document("claude"), &without);
        assert!(merged.get("cache_ratio").is_none());
    }

    #[test]
    fn a_download_older_than_this_binary_is_refused_whole() {
        let snapshot = snapshot(&[("codex", builtin("codex").to_string())], 100);
        assert!(accept(&snapshot, Some(101)).is_err());
        assert!(accept(&snapshot, Some(100)).is_ok());
        assert!(accept(&snapshot, None).is_ok());
    }

    #[test]
    fn an_unparseable_file_keeps_its_builtin_rows_and_the_rest_still_apply() {
        let mut codex = document("codex");
        let mut newer = astra(&mut codex)[0].clone();
        newer["id"] = "gpt-6.4-astra".into();
        newer["version"] = 6.4.into();
        astra(&mut codex).push(newer);
        let snapshot = snapshot(
            &[
                ("codex", text(&codex)),
                (
                    "claude",
                    "provider: claude\nmodels: {opus: [{id: x}]}\nbogus: 1\n".into(),
                ),
            ],
            i64::MAX,
        );
        let accepted = accept(&snapshot, None).unwrap();
        assert_eq!(accepted.ignored.len(), 1, "{:?}", accepted.ignored);
        assert!(accepted.ignored[0].starts_with("claude.yaml"));
        let ids: Vec<&str> = accepted
            .table
            .rows()
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        assert!(ids.contains(&"gpt-6.4-astra"));
        let builtin_claude = ScoreTable::builtin()
            .rows()
            .iter()
            .filter(|r| r.provider.as_deref() == Some("claude"))
            .count();
        assert_eq!(
            accepted
                .table
                .rows()
                .iter()
                .filter(|r| r.provider.as_deref() == Some("claude"))
                .count(),
            builtin_claude
        );
    }

    #[test]
    fn a_download_that_conflicts_across_files_is_refused() {
        let mut codex = document("codex");
        let mut clash = astra(&mut codex)[0].clone();
        clash["id"] = ScoreTable::builtin()
            .rows()
            .iter()
            .find(|r| r.provider.as_deref() == Some("claude"))
            .unwrap()
            .id
            .clone()
            .into();
        clash["version"] = 6.4.into();
        astra(&mut codex).push(clash);
        let snapshot = snapshot(&[("codex", text(&codex))], i64::MAX);
        assert!(accept(&snapshot, None).is_err());
    }
}
