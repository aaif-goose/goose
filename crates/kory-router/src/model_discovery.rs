//! Automatic new model versions (decision `dec_ea74fc44fd3e`).
//!
//! A provider binary that offers a newer version of a catalogued family routes it at once:
//! the id must fit the family's id shape (`gpt-{v}-sol`, `claude-opus-{v}`, `grok-{v}`,
//! `gemini-{v}-neon`, `kimi-k{v}`) at a version above the newest the catalog lists. Its row is
//! the family's newest catalogued version with the id, version and display name substituted,
//! quality raised by [`crate::candidate::PROVISIONAL_BUMP`], marked provisional. The newest
//! version is the only one routed automatically, so its predecessor leaves the automatic pool
//! unless `pinned_versions` keeps it.
//!
//! Sources, all fail-open (a failed read never adds or removes a model): the model selector of
//! the probe's `session/new` (codex, agy; kimi when its ACP mode has one), the Anthropic models
//! list through the router-managed sign-in (claude), the `grok models` output of the auth
//! probe (grok), and the ids kimi-cli saves at login (kimi). A successful read that no longer
//! offers a discovered id removes it.
//!
//! Discovered rows are saved beside the state DB (`discovered-models.json`) so the next router
//! start routes them before its first probe. A catalog entry for the same id always wins and
//! clears its cache entry. Provisional numbers never reach `data/providers/*.yaml`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::candidate::{CandidateId, ModelRow, ScoreTable};
use crate::config::{AgentConfig, Config, ModelConfig, ModelSelectionConfig, parse_model_version};
use crate::downstream::ProcessKey;
use crate::session::{CandidateRuntime, CandidateStatus, Shared, TargetRuntime};

/// How one family spells its version inside its ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FamilyShape {
    pub family: String,
    pub prefix: String,
    pub suffix: String,
    pub separator: char,
    /// The newest catalogued version of the family.
    pub newest: Vec<u32>,
}

/// How an offered id relates to the catalog's families.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fit {
    /// A newer version of `family` than the catalog lists.
    Newer { family: String, version: String },
    /// The family's shape at a version the catalog already covers.
    NotNewer,
    /// Starts like a family's ids but is not one of its versions (dated, `-preview`, variant).
    Ignored,
    /// No family's shape.
    None,
}

/// The longest version component a release number has. Anything longer is a date
/// (`claude-opus-4-5-20251101`, `kimi-k2-0905`).
const MAX_COMPONENT_DIGITS: usize = 3;
const MAX_COMPONENTS: usize = 3;

/// `(prefix, suffix, separator)` of a version inside an id; no separator for a single number.
type Placement = (String, String, Option<char>);

/// Where `version` sits in `id`: `(prefix, suffix, separator)`. The version must stand alone
/// (no digit or separator touching it), joined by `.` or `-`.
fn locate(id: &str, version: &[u32]) -> Option<Placement> {
    let id = id.to_ascii_lowercase();
    let separators: &[char] = if version.len() > 1 {
        &['.', '-']
    } else {
        &['.']
    };
    for &sep in separators {
        let text = version
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(&sep.to_string());
        let bytes = id.as_bytes();
        for (start, _) in id
            .match_indices(&text)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let end = start + text.len();
            let before = start.checked_sub(1).map(|i| bytes[i] as char);
            let after = bytes.get(end).map(|b| *b as char);
            let touches = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit() || c == '.');
            let continues_dashed = |c: Option<char>, next: Option<&u8>| {
                sep == '-' && c == Some('-') && next.is_some_and(u8::is_ascii_digit)
            };
            if touches(before)
                || touches(after)
                || continues_dashed(after, bytes.get(end + 1))
                || continues_dashed(before, start.checked_sub(2).and_then(|i| bytes.get(i)))
            {
                continue;
            }
            return Some((
                id[..start].to_string(),
                id[end..].to_string(),
                (version.len() > 1).then_some(sep),
            ));
        }
    }
    None
}

/// The id shapes of `provider`'s catalogued families. A family whose versions are all single
/// numbers takes its provider's separator (claude `-`, others `.`).
pub fn shapes(table: &ScoreTable, provider: &str) -> Vec<FamilyShape> {
    let provider = crate::presets::canonical_provider(provider);
    let rows: Vec<&ModelRow> = table
        .rows()
        .iter()
        .filter(|row| {
            row.provisional.as_ref().is_none_or(|p| !p.discovered)
                && row
                    .provider
                    .as_deref()
                    .map(crate::presets::canonical_provider)
                    == Some(provider)
        })
        .collect();
    let located: Vec<(&ModelRow, Placement)> = rows
        .iter()
        .filter_map(|row| {
            let version = parse_model_version(row.version.as_deref()?)?;
            Some((*row, locate(&row.id, &version)?))
        })
        .collect();
    let provider_separator = located
        .iter()
        .find_map(|(_, (_, _, sep))| *sep)
        .unwrap_or('.');
    let mut out: Vec<FamilyShape> = Vec::new();
    for (row, (prefix, suffix, _)) in &located {
        let Some(family) = row.family.as_deref() else {
            continue;
        };
        if out
            .iter()
            .any(|s| s.family == family && s.prefix == *prefix && s.suffix == *suffix)
        {
            continue;
        }
        let Some(newest) = table
            .newest_in_family(provider, family)
            .and_then(|r| parse_model_version(r.version.as_deref()?))
        else {
            continue;
        };
        let separator = located
            .iter()
            .filter(|(r, _)| r.family.as_deref() == Some(family))
            .find_map(|(_, (_, _, sep))| *sep)
            .unwrap_or(provider_separator);
        out.push(FamilyShape {
            family: family.to_string(),
            prefix: prefix.clone(),
            suffix: suffix.clone(),
            separator,
            newest,
        });
    }
    out
}

/// Whether `id` is a newer version of one of `shapes`' families.
pub fn fit(shapes: &[FamilyShape], id: &str) -> Fit {
    let id = id.trim().to_ascii_lowercase();
    let mut ignored = false;
    for shape in shapes {
        let Some(rest) = id.strip_prefix(&shape.prefix) else {
            continue;
        };
        if !rest.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let Some(middle) = rest.strip_suffix(&shape.suffix) else {
            ignored = true;
            continue;
        };
        let parts: Vec<&str> = middle.split(shape.separator).collect();
        let release = parts.len() <= MAX_COMPONENTS
            && parts.iter().all(|p| {
                !p.is_empty()
                    && p.len() <= MAX_COMPONENT_DIGITS
                    && p.bytes().all(|b| b.is_ascii_digit())
            });
        if !release {
            ignored = true;
            continue;
        }
        let version: Vec<u32> = parts.iter().filter_map(|p| p.parse().ok()).collect();
        if version > shape.newest {
            return Fit::Newer {
                family: shape.family.clone(),
                version: version
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join("."),
            };
        }
        return Fit::NotNewer;
    }
    if ignored { Fit::Ignored } else { Fit::None }
}

/// One discovered model, as the discovery cache stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discovered {
    pub agent: String,
    pub family: String,
    pub id: String,
    pub version: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CacheFile {
    #[serde(default)]
    models: Vec<Discovered>,
}

/// The discovery cache beside the state DB.
pub fn cache_path(cfg: &Config) -> PathBuf {
    cfg.state_file
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("discovered-models.json")
}

/// Every cached discovery. An unreadable cache reads as empty.
pub fn load_cache(cfg: &Config) -> Vec<Discovered> {
    std::fs::read_to_string(cache_path(cfg))
        .ok()
        .and_then(|text| serde_json::from_str::<CacheFile>(&text).ok())
        .map(|file| file.models)
        .unwrap_or_default()
}

/// Replace `agent`'s cached discoveries with `models`, keeping every other agent's.
fn save_cache(cfg: &Config, agent: &str, models: &[Discovered]) {
    update_cache(cfg, |all| {
        all.retain(|d| d.agent != agent);
        all.extend(models.iter().cloned());
    });
}

/// Edit the cached discoveries as they are on disk now. Other router processes share the file,
/// so the read-modify-write holds a lock beside it.
fn update_cache(cfg: &Config, edit: impl FnOnce(&mut Vec<Discovered>)) {
    let path = cache_path(cfg);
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
        .and_then(|file| file.lock().map(|_| file));
    let _lock = match lock {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(path = %path.display(), %err, "cannot lock the model discovery cache");
            return;
        }
    };
    let mut all = load_cache(cfg);
    edit(&mut all);
    let text = match serde_json::to_string_pretty(&CacheFile { models: all }) {
        Ok(text) => text,
        Err(_) => return,
    };
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = path
        .parent()
        .map(std::fs::create_dir_all)
        .transpose()
        .and_then(|_| std::fs::write(&tmp, text))
        .and_then(|_| std::fs::rename(&tmp, &path));
    if let Err(err) = written {
        let _ = std::fs::remove_file(&tmp);
        tracing::warn!(path = %path.display(), %err, "cannot save the model discovery cache");
    }
}

/// A discovered model with the row the router scores it by.
#[derive(Debug, Clone)]
pub struct DiscoveredRow {
    pub entry: Discovered,
    pub row: ModelRow,
}

fn agent_provider(agent: &AgentConfig) -> Option<&'static str> {
    crate::accounts::provider(agent)
}

/// The model config a discovered model runs with: `agent`'s own entry for the inherited
/// version (so the agent's overrides carry over) with the id, version and display name
/// substituted. `None` when the agent does not declare that version.
fn model_config(agent: &AgentConfig, row: &ModelRow) -> Option<ModelConfig> {
    let provisional = row.provisional.clone()?;
    let base = agent
        .models
        .iter()
        .find(|m| m.id == provisional.inherited_from)?;
    let mut model = base.clone();
    model.id = row.id.clone();
    model.api_model = None;
    model.versions.clear();
    model.family = row.family.clone();
    model.version = row.version.clone();
    model.display_name = Some(crate::candidate::display_name(row));
    model.auto_eligible = true;
    model.provisional = Some(provisional);
    Some(model)
}

/// Whether `entry` still stands against `table`: the catalog does not list its id, it is still
/// newer than the family's newest catalogued version, and the family has a scored version to
/// inherit from. Returns its row.
fn derive(table: &ScoreTable, provider: &str, entry: &Discovered) -> Option<ModelRow> {
    let catalogued = table
        .rows()
        .iter()
        .any(|r| r.answers_to(&entry.id) && r.provisional.as_ref().is_none_or(|p| !p.discovered));
    if catalogued {
        return None;
    }
    match fit(&shapes(table, provider), &entry.id) {
        Fit::Newer { family, version } if family == entry.family => {
            table.provisional_row(provider, &family, &entry.id, &version)
        }
        _ => None,
    }
}

/// Recompute which models are routed automatically, from scratch: `auto_eligible` is derived
/// only by `Config::retire_superseded_versions_by`, which can only clear it.
fn recompute_eligibility(cfg: &mut Config, catalog: &ScoreTable) {
    for agent in &mut cfg.agents {
        for model in &mut agent.models {
            model.auto_eligible = true;
        }
    }
    cfg.retire_superseded_versions_by(catalog);
}

/// Add `discovered` models to `cfg`'s agents. True when any was added.
fn add_to_config(cfg: &mut Config, discovered: &[DiscoveredRow]) -> bool {
    let mut added = false;
    for d in discovered {
        let Some(agent) = cfg.agents.iter_mut().find(|a| a.name == d.entry.agent) else {
            continue;
        };
        if agent.models.iter().any(|m| m.id == d.entry.id) {
            continue;
        }
        if let Some(model) = model_config(agent, &d.row) {
            agent.models.push(model);
            added = true;
        }
    }
    added
}

/// Router start: route the cached discoveries that still stand before the first probe, and
/// clear the ones the catalog now lists or no longer supports. Entries of agents this
/// configuration does not declare are left alone.
pub fn startup(cfg: Config, scores: ScoreTable) -> (Config, ScoreTable, Vec<DiscoveredRow>) {
    resolve_cache(cfg, scores, true)
}

/// `startup` without writing the cache, for read-only reports (`account-status`).
pub fn cached_view(cfg: Config, scores: ScoreTable) -> Config {
    resolve_cache(cfg, scores, false).0
}

fn resolve_cache(
    mut cfg: Config,
    mut scores: ScoreTable,
    persist: bool,
) -> (Config, ScoreTable, Vec<DiscoveredRow>) {
    let cached = load_cache(&cfg);
    let mut present: Vec<DiscoveredRow> = Vec::new();
    let mut stale: Vec<Discovered> = Vec::new();
    for entry in &cached {
        let Some(agent) = cfg.agents.iter().find(|a| a.name == entry.agent) else {
            continue;
        };
        match agent_provider(agent).and_then(|p| derive(&scores, p, entry)) {
            Some(row) => present.push(DiscoveredRow {
                entry: entry.clone(),
                row,
            }),
            None => stale.push(entry.clone()),
        }
    }
    if persist && !stale.is_empty() {
        update_cache(&cfg, |all| all.retain(|d| !stale.contains(d)));
    }
    for d in &present {
        scores = scores.with_row(d.row.clone());
    }
    if add_to_config(&mut cfg, &present) {
        recompute_eligibility(&mut cfg, &scores);
    }
    (cfg, scores, present)
}

/// Re-apply this router's discoveries to a configuration that replaces the runtime one (a
/// sign-in or account change reloads it from disk). The caller holds `Shared::discovery_guard`.
pub fn reapply(shared: &Shared, mut cfg: Config) -> Config {
    let discovered = shared.discovered.lock().unwrap().clone();
    if add_to_config(&mut cfg, &discovered) {
        recompute_eligibility(&mut cfg, &shared.scores());
    }
    cfg
}

static IGNORED_LOGGED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn log_ignored_once(agent: &str, id: &str) {
    let mut logged = IGNORED_LOGGED.lock().unwrap();
    if logged
        .get_or_insert_with(HashSet::new)
        .insert(format!("{agent}/{id}"))
    {
        tracing::info!(
            agent,
            model = id,
            "offered model is not a release of a catalogued family (dated, preview or variant id); ignoring it"
        );
    }
}

/// A successful read of the models `agent`'s binary offers. Adds every newer family version
/// the catalog lacks, removes discovered models it no longer offers, and saves the cache.
pub fn observe(shared: &Arc<Shared>, agent_name: &str, offered: &[String]) {
    observe_if(shared, agent_name, offered, |_| true);
}

/// `observe`, applied only while `current` accepts the agent as it is configured now; checked
/// under the discovery lock, so a read made with a since-replaced sign-in changes nothing.
fn observe_if(
    shared: &Arc<Shared>,
    agent_name: &str,
    offered: &[String],
    current: impl FnOnce(&AgentConfig) -> bool,
) {
    let _discovery = shared.discovery_guard();
    let cfg = shared.runtime_config();
    let Some(agent) = cfg.agents.iter().find(|a| a.name == agent_name) else {
        return;
    };
    if !current(agent) {
        tracing::debug!(
            agent = agent_name,
            "model listing was read with a replaced sign-in; ignoring it"
        );
        return;
    }
    let Some(provider) = agent_provider(agent) else {
        return;
    };
    let table = shared.scores();
    let family_shapes = shapes(&table, provider);
    if family_shapes.is_empty() {
        return;
    }
    let mut wanted: Vec<Discovered> = Vec::new();
    for id in offered {
        if table
            .rows()
            .iter()
            .any(|r| r.answers_to(id) && r.provisional.as_ref().is_none_or(|p| !p.discovered))
        {
            continue;
        }
        match fit(&family_shapes, id) {
            Fit::Newer { family, version } => {
                if !wanted.iter().any(|w| w.id.eq_ignore_ascii_case(id)) {
                    wanted.push(Discovered {
                        agent: agent_name.to_string(),
                        family,
                        id: id.trim().to_string(),
                        version,
                    });
                }
            }
            Fit::Ignored => log_ignored_once(agent_name, id),
            Fit::NotNewer | Fit::None => {}
        }
    }
    let current: Vec<DiscoveredRow> = shared
        .discovered
        .lock()
        .unwrap()
        .iter()
        .filter(|d| d.entry.agent == agent_name)
        .cloned()
        .collect();
    let removed: Vec<DiscoveredRow> = current
        .iter()
        .filter(|d| !wanted.iter().any(|w| w.id == d.entry.id))
        .cloned()
        .collect();
    let added: Vec<DiscoveredRow> = wanted
        .iter()
        .filter(|w| !current.iter().any(|d| d.entry.id == w.id))
        .filter_map(|w| {
            Some(DiscoveredRow {
                entry: w.clone(),
                row: table.provisional_row(provider, &w.family, &w.id, &w.version)?,
            })
        })
        .collect();
    if added.is_empty() && removed.is_empty() {
        return;
    }
    {
        let mut all = shared.discovered.lock().unwrap();
        all.retain(|d| !removed.iter().any(|r| r.entry == d.entry));
        all.extend(added.iter().cloned());
    }
    let entries: Vec<Discovered> = shared
        .discovered
        .lock()
        .unwrap()
        .iter()
        .filter(|d| d.entry.agent == agent_name)
        .map(|d| d.entry.clone())
        .collect();
    save_cache(&cfg, agent_name, &entries);
    for d in &removed {
        tracing::info!(
            agent = agent_name,
            model = d.entry.id,
            "provider no longer offers this discovered model; removing it"
        );
    }
    for d in &added {
        tracing::info!(
            agent = agent_name,
            model = d.entry.id,
            inherited_from = d
                .row
                .provisional
                .as_ref()
                .map(|p| p.inherited_from.as_str()),
            "provider offers a new model version; routing it on its predecessor's settings"
        );
    }
    install(shared, agent_name, &added, &removed);
}

/// Put the discovered set into the running router: score table, runtime configuration,
/// candidates and process targets.
fn install(
    shared: &Arc<Shared>,
    agent_name: &str,
    added: &[DiscoveredRow],
    removed: &[DiscoveredRow],
) {
    let table = {
        let discovered = shared.discovered.lock().unwrap();
        let mut table = (*shared.scores()).clone();
        for d in removed {
            if !discovered.iter().any(|other| other.entry.id == d.entry.id) {
                table = table.without_discovered(&d.entry.id);
            }
        }
        for d in added {
            table = table.with_row(d.row.clone());
        }
        table
    };
    shared.set_scores(table.clone());
    let agent = {
        let mut cfg = shared.account_config.lock().unwrap();
        if let Some(agent) = cfg.agents.iter_mut().find(|a| a.name == agent_name) {
            agent
                .models
                .retain(|m| !removed.iter().any(|r| r.entry.id == m.id));
        }
        add_to_config(&mut cfg, added);
        recompute_eligibility(&mut cfg, &table);
        cfg.agents.iter().find(|a| a.name == agent_name).cloned()
    };
    let Some(agent) = agent else {
        return;
    };
    let spawn = matches!(
        agent.model_selection,
        ModelSelectionConfig::SpawnConfig { .. }
    );
    for d in removed {
        let key = process_key(&agent, &d.entry.id, spawn);
        shared.set_model_invalid(&key, &d.entry.id, "No longer offered by its provider");
        let mut targets = shared.targets.lock().unwrap();
        if spawn {
            if let Some(target) = targets.remove(&key) {
                target.stop.cancel();
            }
        } else if let Some(target) = targets.get_mut(&key) {
            target.spec.models.retain(|m| m.id != d.entry.id);
        }
    }
    for d in added {
        let Some(model) = agent.models.iter().find(|m| m.id == d.entry.id) else {
            continue;
        };
        let key = process_key(&agent, &model.id, spawn);
        if spawn {
            add_spawn_target(shared, &agent, model);
        } else if let Some(target) = shared.targets.lock().unwrap().get_mut(&key)
            && !target.spec.models.iter().any(|m| m.id == model.id)
        {
            target.spec.models.push(model.clone());
        }
        let ready = !spawn
            && shared.targets.lock().unwrap().get(&key).is_some_and(|t| {
                t.conn.is_some() && t.init.is_some() && t.model_config_id.is_some()
            });
        let status = if spawn {
            CandidateStatus::Down("New model; its process starts on first use".into())
        } else if ready {
            CandidateStatus::Routeable
        } else {
            CandidateStatus::Unverified
        };
        let mut candidates = shared.candidates.lock().unwrap();
        let id = CandidateId::new(&agent.name, &model.id);
        match candidates.iter_mut().find(|c| c.id == id) {
            Some(existing) => existing.status = status,
            None => {
                let config_index = candidates.len();
                candidates.push(CandidateRuntime {
                    id,
                    display_name: model
                        .display_name
                        .clone()
                        .unwrap_or_else(|| model.id.clone()),
                    cost_rank: model.cost_rank,
                    config_index,
                    process_key: key,
                    status,
                    auto_eligible: true,
                });
            }
        }
    }
    {
        let mut candidates = shared.candidates.lock().unwrap();
        for c in candidates.iter_mut().filter(|c| c.id.agent == agent.name) {
            c.auto_eligible = agent
                .models
                .iter()
                .find(|m| m.id == c.id.model)
                .is_some_and(|m| m.auto_eligible);
        }
    }
    shared.publish_config_options();
}

fn process_key(agent: &AgentConfig, model: &str, spawn: bool) -> ProcessKey {
    if spawn {
        ProcessKey(format!("{}#{model}", agent.name))
    } else {
        ProcessKey(agent.name.clone())
    }
}

/// A spawn-config agent runs one process per model. The new one is registered dead, so the
/// next routing decision (`revive_dead_targets`) or an explicit pin starts and probes it.
fn add_spawn_target(shared: &Arc<Shared>, agent: &AgentConfig, model: &ModelConfig) {
    let mut only = agent.clone();
    only.models = vec![model.clone()];
    let specs = crate::downstream::agent_targets(&only);
    shared.llm_proxy.register_agent(agent, &specs);
    let mut targets = shared.targets.lock().unwrap();
    for spec in specs {
        targets
            .entry(spec.key.clone())
            .or_insert_with(|| TargetRuntime {
                credential_generation: None,
                spec,
                conn: None,
                init: None,
                model_config_id: None,
                auth_pending: false,
                dead: Some("new model; not started yet".into()),
                last_respawn: None,
                start_gate: Arc::default(),
                stop: Default::default(),
                stopped: Arc::default(),
            });
    }
}

// ----------------------------------------------------------------------
// Sources
// ----------------------------------------------------------------------

const ANTHROPIC_MODELS_URL: &str = "https://api.anthropic.com/v1/models?limit=1000";
/// More pages than any real listing has; a provider that keeps paging past it is not trusted.
const MAX_ANTHROPIC_PAGES: usize = 20;

/// The model ids the Anthropic models list returns for `agent`'s router-managed sign-in, every
/// page of it. `None` on any failure.
pub async fn anthropic_models(agent: &AgentConfig) -> Option<Vec<String>> {
    let token = crate::usage::anthropic_oauth_credentials(Some(agent))?.access_token;
    anthropic_listing(|after| {
        let url = match &after {
            Some(id) => format!("{ANTHROPIC_MODELS_URL}&after_id={id}"),
            None => ANTHROPIC_MODELS_URL.to_string(),
        };
        let config = format!(
            "url = \"{url}\"\n\
             header = \"Authorization: Bearer {token}\"\n\
             header = \"anthropic-beta: oauth-2025-04-20\"\n\
             header = \"anthropic-version: 2023-06-01\"\n\
             silent\n\
             show-error\n\
             fail\n\
             max-time = 20\n"
        );
        async move { crate::usage::curl_with_config(&config).await.ok() }
    })
    .await
}

/// A whole Anthropic models listing, fetched page by page with `fetch(after_id)`. The listing
/// withdraws whatever it does not name, so it stands only when every page was read and valid.
pub async fn anthropic_listing<F, Fut>(mut fetch: F) -> Option<Vec<String>>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: std::future::Future<Output = Option<String>>,
{
    let mut ids = Vec::new();
    let mut cursors = HashSet::new();
    let mut after = None;
    for _ in 0..MAX_ANTHROPIC_PAGES {
        let page = anthropic_models_page(&fetch(after).await?)?;
        ids.extend(page.ids);
        match page.next {
            Some(next) if cursors.insert(next.clone()) => after = Some(next),
            Some(_) => return None,
            None => return Some(ids),
        }
    }
    None
}

/// One page of an Anthropic models list.
#[derive(Debug, PartialEq, Eq)]
pub struct ModelsPage {
    pub ids: Vec<String>,
    /// The `after_id` of the next page; `None` on the last page.
    pub next: Option<String>,
}

/// Parse one Anthropic models page. `None` unless it is well formed: a boolean `has_more`, a
/// nonblank `id` on every row, and, when more pages follow, a `last_id` naming the page's last
/// row (any other cursor could skip models).
pub fn anthropic_models_page(body: &str) -> Option<ModelsPage> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let has_more = value.get("has_more")?.as_bool()?;
    let ids = value
        .get("data")?
        .as_array()?
        .iter()
        .map(|m| {
            let id = m.get("id")?.as_str()?.trim();
            (!id.is_empty()).then(|| id.to_string())
        })
        .collect::<Option<Vec<String>>>()?;
    let next = if has_more {
        let last = value.get("last_id")?.as_str()?.trim();
        let usable = !last.is_empty()
            && last
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
        let follows_the_page = ids.last().map(String::as_str) == Some(last);
        Some((usable && follows_the_page).then(|| last.to_string())?)
    } else {
        None
    };
    Some(ModelsPage { ids, next })
}

/// Every token of a `grok models` listing that could be a model id.
pub fn listed_ids(text: &str) -> Vec<String> {
    text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | '|' | '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '*'
            )
    })
    .map(|t| t.trim_matches(|c: char| c == ':' || c == ';'))
    .filter(|t| t.contains('-') && t.bytes().any(|b| b.is_ascii_digit()))
    .map(str::to_string)
    .collect()
}

/// The model ids kimi-cli saved for this account at login: the `model` of each `[models.*]`
/// entry in its `config.toml`. `None` when the file cannot be read or has no `[models]` table.
pub fn kimi_saved_models(agent: &AgentConfig) -> Option<Vec<String>> {
    let path = crate::credentials::directory(agent)?.join("config.toml");
    kimi_model_ids(&std::fs::read_to_string(path).ok()?)
}

pub fn kimi_model_ids(text: &str) -> Option<Vec<String>> {
    let value: toml::Value = toml::from_str(text).ok()?;
    let models = value.get("models")?.as_table()?;
    let ids: Vec<String> = models
        .iter()
        .map(|(key, entry)| {
            entry
                .get("model")
                .and_then(toml::Value::as_str)
                .unwrap_or(key)
                .to_string()
        })
        .collect();
    Some(ids)
}

/// Read the Anthropic models list for a claude agent in the background and apply it.
pub fn spawn_anthropic_read(shared: &Arc<Shared>, agent_name: &str) {
    let Some(agent) = shared
        .runtime_config()
        .agents
        .into_iter()
        .find(|a| a.name == agent_name)
    else {
        return;
    };
    let shared = shared.clone();
    tokio::spawn(async move {
        let generation = crate::credentials::request_generation(&agent);
        let directory = crate::credentials::directory(&agent);
        if let Some(ids) = anthropic_models(&agent).await {
            observe_if(&shared, &agent.name, &ids, |now| {
                crate::credentials::directory(now) == directory
                    && crate::credentials::request_generation(now) == generation
            });
        }
    });
}

/// The disclosure for the first pin of a provisional model in this router process.
pub fn pin_notice(model: &ModelConfig) -> Option<String> {
    let provisional = model.provisional.as_ref()?;
    let name = model
        .display_name
        .clone()
        .unwrap_or_else(|| model.id.clone());
    let from = &provisional.inherited_name;
    Some(if provisional.discovered {
        format!("{name} is new. The router uses {from}'s settings until kory-cli learns its own.")
    } else {
        format!(
            "{name} has no benchmark results yet. The router scores it from {from} until kory-cli learns its own."
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin_shapes(provider: &str) -> Vec<FamilyShape> {
        shapes(&ScoreTable::builtin(), provider)
    }

    fn newer(family: &str, version: &str) -> Fit {
        Fit::Newer {
            family: family.into(),
            version: version.into(),
        }
    }

    #[test]
    fn every_provider_family_has_its_id_shape() {
        let find = |provider: &str, family: &str| {
            builtin_shapes(provider)
                .into_iter()
                .find(|s| s.family == family)
                .unwrap_or_else(|| panic!("{provider}/{family} has no shape"))
        };
        let sol = find("codex", "sol");
        assert_eq!(
            (sol.prefix.as_str(), sol.suffix.as_str(), sol.separator),
            ("gpt-", "-sol", '.')
        );
        let opus = find("claude", "opus");
        assert_eq!(
            (opus.prefix.as_str(), opus.suffix.as_str(), opus.separator),
            ("claude-opus-", "", '-')
        );
        let grok = find("grok", "grok");
        assert_eq!(
            (grok.prefix.as_str(), grok.suffix.as_str(), grok.separator),
            ("grok-", "", '.')
        );
        let neon = find("gemini", "neon");
        assert_eq!(
            (neon.prefix.as_str(), neon.suffix.as_str(), neon.separator),
            ("gemini-", "-neon", '.')
        );
        let kimi = find("kimi", "kimi");
        assert_eq!(
            (kimi.prefix.as_str(), kimi.suffix.as_str(), kimi.separator),
            ("kimi-k", "", '.')
        );
    }

    #[test]
    fn a_newer_release_fits_its_family_and_variants_do_not() {
        let codex = builtin_shapes("codex");
        assert_eq!(fit(&codex, "gpt-6.3-sol"), newer("sol", "6.3"));
        assert_eq!(fit(&codex, "gpt-7-sol"), newer("sol", "7"));
        assert_eq!(fit(&codex, "gpt-6.3-luna"), newer("luna", "6.3"));
        assert_eq!(fit(&codex, "GPT-6.4-Astra"), newer("astra", "6.4"));
        assert_eq!(fit(&codex, "gpt-6.2-sol"), Fit::NotNewer);
        assert_eq!(fit(&codex, "gpt-6.3-sol-preview"), Fit::Ignored);
        assert_eq!(fit(&codex, "gpt-6.3-sol-2026-12-01"), Fit::Ignored);
        assert_eq!(fit(&codex, "gpt-6.3-nova"), Fit::Ignored);
        assert_eq!(fit(&codex, "o5-mini"), Fit::None);

        let claude = builtin_shapes("claude");
        assert_eq!(fit(&claude, "claude-opus-5-6"), newer("opus", "5.6"));
        assert_eq!(fit(&claude, "claude-opus-6"), newer("opus", "6"));
        assert_eq!(fit(&claude, "claude-sonnet-6-1"), newer("sonnet", "6.1"));
        assert_eq!(fit(&claude, "claude-opus-5-5-20261201"), Fit::Ignored);
        assert_eq!(fit(&claude, "claude-opus-5-6-preview"), Fit::Ignored);
        assert_eq!(fit(&claude, "claude-opus-4-6"), Fit::NotNewer);

        let grok = builtin_shapes("grok");
        assert_eq!(fit(&grok, "grok-4.8"), newer("grok", "4.8"));
        assert_eq!(fit(&grok, "grok-5"), newer("grok", "5"));
        assert_eq!(fit(&grok, "grok-4.8-fast"), Fit::Ignored);
        assert_eq!(fit(&grok, "grok-4.8-0709"), Fit::Ignored);

        let gemini = builtin_shapes("gemini");
        assert_eq!(fit(&gemini, "gemini-4.1-neon"), newer("neon", "4.1"));
        assert_eq!(fit(&gemini, "gemini-3.9-flash"), newer("flash", "3.9"));
        assert_eq!(fit(&gemini, "gemini-4.1-neon-preview"), Fit::Ignored);

        let kimi = builtin_shapes("kimi");
        assert_eq!(fit(&kimi, "kimi-k2.5"), newer("kimi", "2.5"));
        assert_eq!(fit(&kimi, "kimi-k3"), newer("kimi", "3"));
        assert_eq!(fit(&kimi, "kimi-k2-0905"), Fit::Ignored);
        assert_eq!(fit(&kimi, "kimi-k2-thinking"), Fit::Ignored);
    }

    #[test]
    fn source_listings_parse_to_ids() {
        let page = |body: &str| anthropic_models_page(body);
        assert_eq!(
            page(
                r#"{"data":[{"id":"claude-opus-5-6","type":"model"},{"id":"claude-haiku-5-5"}],"has_more":false}"#
            ),
            Some(ModelsPage {
                ids: vec![
                    "claude-opus-5-6".to_string(),
                    "claude-haiku-5-5".to_string()
                ],
                next: None
            })
        );
        assert_eq!(
            page(r#"{"data":[],"has_more":false}"#),
            Some(ModelsPage {
                ids: vec![],
                next: None
            }),
            "a valid empty list withdraws every discovery"
        );
        for malformed in [
            "not json",
            r#"{"error":"x"}"#,
            r#"{"data":[]}"#,
            r#"{"data":[],"has_more":null}"#,
            r#"{"data":[],"has_more":"false"}"#,
            r#"{"data":[{"id":"claude-opus-5-6"},{"type":"model"}],"has_more":false}"#,
            r#"{"data":[{"id":" "}],"has_more":false}"#,
            r#"{"data":[{"id":"claude-opus-5-6"}],"has_more":true}"#,
            r#"{"data":[{"id":"claude-opus-5-6"}],"has_more":true,"last_id":"a&b"}"#,
            r#"{"data":[{"id":"claude-opus-5-6"}],"has_more":true,"last_id":"claude-opus-5-9"}"#,
            r#"{"data":[],"has_more":true,"last_id":"claude-opus-5-6"}"#,
        ] {
            assert_eq!(page(malformed), None, "{malformed}");
        }
        let grok = listed_ids(
            "Available models:\n  * grok-4.7 (default)\n  - grok-4.8\n  grok-4.6, grok-code-1\n",
        );
        assert!(grok.contains(&"grok-4.8".to_string()), "{grok:?}");
        assert!(grok.contains(&"grok-4.7".to_string()), "{grok:?}");
        assert_eq!(
            kimi_model_ids(
                "default_model = \"kimi-k2\"\n[models.kimi-k2]\nmodel = \"kimi-k2\"\n[models.next]\nmodel = \"kimi-k2.5\"\n"
            ),
            Some(vec!["kimi-k2".to_string(), "kimi-k2.5".to_string()])
        );
        assert_eq!(kimi_model_ids("default_model = \"kimi-k2\"\n"), None);
        assert_eq!(kimi_model_ids("[models]\n"), Some(vec![]));
        assert_eq!(kimi_model_ids("[models\n"), None);
    }

    #[tokio::test]
    async fn an_anthropic_listing_stands_only_when_every_page_was_read() {
        let pages = |bodies: Vec<Option<&'static str>>| {
            let bodies = std::sync::Mutex::new(bodies.into_iter());
            let seen = std::sync::Mutex::new(Vec::new());
            (bodies, seen)
        };
        let first =
            r#"{"data":[{"id":"claude-opus-5-6"}],"has_more":true,"last_id":"claude-opus-5-6"}"#;
        let last = r#"{"data":[{"id":"claude-opus-5-7"}],"has_more":false}"#;

        let (bodies, seen) = pages(vec![Some(first), Some(last)]);
        let listing = anthropic_listing(|after| {
            seen.lock().unwrap().push(after);
            let body = bodies.lock().unwrap().next().flatten().map(str::to_string);
            async move { body }
        })
        .await;
        assert_eq!(
            listing,
            Some(vec![
                "claude-opus-5-6".to_string(),
                "claude-opus-5-7".to_string()
            ])
        );
        assert_eq!(
            *seen.lock().unwrap(),
            vec![None, Some("claude-opus-5-6".to_string())]
        );

        for failing in [
            vec![Some(first), None],
            vec![Some(first), Some(r#"{"data":[]}"#)],
        ] {
            let (bodies, _) = pages(failing);
            let listing = anthropic_listing(|_| {
                let body = bodies.lock().unwrap().next().flatten().map(str::to_string);
                async move { body }
            })
            .await;
            assert_eq!(listing, None, "a failed later page voids the listing");
        }

        let fetches = std::sync::atomic::AtomicUsize::new(0);
        let repeating = anthropic_listing(|_| {
            fetches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move { Some(first.to_string()) }
        })
        .await;
        assert_eq!(repeating, None, "a repeated cursor voids the listing");
        assert_eq!(
            fetches.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "and stops paging at once"
        );
    }

    #[test]
    fn a_discovered_row_inherits_its_predecessor_with_a_capped_bump() {
        use crate::candidate::{PROVISIONAL_BUMP, QUALITY_MAX, TaskClass};
        let table = ScoreTable::builtin();
        let base = table.newest_in_family("codex", "sol").unwrap().clone();
        let row = table
            .provisional_row("codex", "sol", "gpt-6.3-sol", "6.3")
            .unwrap();
        assert_eq!(row.id, "gpt-6.3-sol");
        assert_eq!(row.version.as_deref(), Some("6.3"));
        assert_eq!(crate::candidate::display_name(&row), "GPT-6.3 Sol");
        assert_eq!(row.catalog.get("pricing"), base.catalog.get("pricing"));
        assert_eq!(row.catalog.get("cost_rank"), base.catalog.get("cost_rank"));
        assert_eq!(row.scores.context_window, base.scores.context_window);
        assert_eq!(row.scores.effort_levels, base.scores.effort_levels);
        assert!(row.evidence.is_empty() && row.outranks.is_empty());
        let provisional = row.provisional.as_ref().unwrap();
        assert_eq!(provisional.inherited_from, base.id);
        assert!(provisional.discovered);
        for class in TaskClass::ALL {
            let expected = (base.scores.quality(class) + PROVISIONAL_BUMP).min(QUALITY_MAX);
            assert!(
                (row.scores.quality(class) - expected).abs() < 1e-9,
                "{class:?}"
            );
        }
        // GPT-6.3 Astra already sits at the cap: its successor cannot exceed it.
        let astra = table
            .provisional_row("codex", "astra", "gpt-6.4-astra", "6.4")
            .unwrap();
        for class in TaskClass::ALL {
            assert!(astra.scores.quality(class) <= QUALITY_MAX);
        }
        assert_eq!(astra.provisional.unwrap().inherited_from, "gpt-6.3-astra");
    }

    #[test]
    fn a_catalogued_id_is_never_discovered() {
        let table = ScoreTable::builtin();
        let entry = Discovered {
            agent: "codex".into(),
            family: "astra".into(),
            id: "gpt-6.3-astra".into(),
            version: "6.3".into(),
        };
        assert!(
            derive(&table, "codex", &entry).is_none(),
            "the catalog entry wins"
        );
        let newer = Discovered {
            id: "gpt-6.4-astra".into(),
            version: "6.4".into(),
            ..entry
        };
        assert!(derive(&table, "codex", &newer).is_some());
    }

    fn codex_cfg(state: &Path, pins: &str) -> Config {
        Config::from_yaml(&format!(
            "state_file: {}\n{pins}agents:\n- name: codex\n",
            state.join("state.db").display()
        ))
        .unwrap()
    }

    #[test]
    fn a_discovered_version_takes_the_auto_pool_unless_its_predecessor_is_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let cached = Discovered {
            agent: "codex".into(),
            family: "sol".into(),
            id: "gpt-6.3-sol".into(),
            version: "6.3".into(),
        };
        let cfg = codex_cfg(dir.path(), "");
        save_cache(&cfg, "codex", std::slice::from_ref(&cached));
        let (cfg, scores, kept) = startup(cfg, ScoreTable::builtin());
        assert_eq!(kept.len(), 1);
        let new = CandidateId::new("codex", "gpt-6.3-sol");
        let old = CandidateId::new("codex", "gpt-6.2-sol");
        assert!(cfg.auto_eligible(&new));
        assert!(
            !cfg.auto_eligible(&old),
            "the predecessor leaves the auto pool"
        );
        assert!(scores.row(&new).is_some_and(|r| r.provisional.is_some()));
        let model = cfg.model_config(&new).unwrap();
        assert_eq!(model.display_name.as_deref(), Some("GPT-6.3 Sol"));
        assert_eq!(
            pin_notice(model).as_deref(),
            Some(
                "GPT-6.3 Sol is new. The router uses GPT-6.2 Sol's settings until kory-cli learns its own."
            )
        );

        let pinned = codex_cfg(
            dir.path(),
            "pinned_versions:\n  codex/gpt-6.2-sol: default\n",
        );
        let (pinned, _, _) = startup(pinned, ScoreTable::builtin());
        assert!(pinned.auto_eligible(&new));
        assert!(pinned.auto_eligible(&old), "a pinned predecessor stays");
    }

    #[test]
    fn startup_drops_cache_entries_the_catalog_now_lists() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = codex_cfg(dir.path(), "");
        let listed = Discovered {
            agent: "codex".into(),
            family: "astra".into(),
            id: "gpt-6.3-astra".into(),
            version: "6.3".into(),
        };
        let other = Discovered {
            agent: "codex@elsewhere".into(),
            ..listed.clone()
        };
        let live = Discovered {
            agent: "codex".into(),
            family: "sol".into(),
            id: "gpt-6.3-sol".into(),
            version: "6.3".into(),
        };
        save_cache(&cfg, "codex", &[listed.clone(), live.clone()]);
        save_cache(&cfg, "codex@elsewhere", std::slice::from_ref(&other));
        let (cfg, _, kept) = startup(cfg, ScoreTable::builtin());
        assert_eq!(kept.len(), 1);
        assert_eq!(
            load_cache(&cfg),
            vec![live, other],
            "only the stale entry is cleared; the same agent's live one stays"
        );
        let provisional = cfg
            .model_config(&CandidateId::new("codex", "gpt-6.3-astra"))
            .unwrap()
            .provisional
            .clone()
            .unwrap();
        assert!(!provisional.discovered, "the catalog row wins");
    }
}
