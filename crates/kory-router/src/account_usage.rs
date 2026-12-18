//! Deterministic, read-only formatting for the native `/usage` command.
//!
//! This module deliberately knows only about published usage snapshots and
//! router state. It never starts a provider or refreshes credentials, or
//! prints a credential-shaped field.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::auth::AuthAvailability;
use crate::candidate::CandidateId;
use crate::config::AgentConfig;
use crate::session::Shared;
use crate::usage_cache::Snapshot;

const DEFAULT_CACHE_MAX_AGE_SECS: u64 = 5 * 60;
const BAR_WIDTH: usize = 10;

/// Passive machine-readable account metadata for a host's existing login UI.
/// No provider processes or refresh requests run on this read path.
pub fn status(config: &crate::config::Config) -> Value {
    let accounts = config.agents.iter().filter(|a| crate::accounts::registered(a)).map(|agent| {
        let (label, plan) = crate::accounts::identity(agent);
        let snapshot = crate::usage_cache::read_agent_snapshot(agent);
        let auth_availability = crate::credentials::availability(agent);
        let auth = match &auth_availability {
            AuthAvailability::Authenticated => "authenticated",
            AuthAvailability::Unauthenticated { .. } => "rejected",
            AuthAvailability::Unknown => "unknown",
        };
        let routing = routing_status(
            agent,
            snapshot.as_ref(),
            &auth_availability,
            config.cordon.enabled,
            SystemTime::now(),
        );
        let provider = crate::accounts::provider(agent);
        let capacity = crate::window_capacity::status_json(snapshot.as_ref()
            .and_then(|s| crate::window_capacity::read(agent, &s.account)).as_ref());
        // Still on the provider CLI's own directory, shared with that CLI.
        let shared_directory = match (crate::credentials::directory(agent), agent.env_var("HOME"), provider) {
            (Some(dir), Some(home), Some(p)) =>
                dir == std::path::Path::new(&home).join(format!(".{p}")),
            _ => false,
        };
        serde_json::json!({"id":agent.name,"provider":provider,
            "label":safe_text(&label),"plan":plan.map(|p| safe_text(&p)),"authState":auth,
            "credentialPresent":crate::credentials::present(agent),
            "priority":agent.account_priority,
            "reserveCapacity":{"weekly":agent.reserve_capacity.weekly,"session":agent.reserve_capacity.session},
            "sharedDirectory":shared_directory,
            "routing":routing,
            "usage":crate::usage_view::view(agent.usage_source.as_ref(), snapshot.as_ref(), &capacity),
            "windowCapacity":capacity,
            "snapshot":snapshot.map(|s| serde_json::json!({"account":s.account,"access_generation":s.access_generation,
                "updatedAt":chrono::DateTime::from_timestamp(s.fetched_at as i64, 0).map(|t| t.to_rfc3339()),
                "fetched_at":s.fetched_at,"known":s.payload.is_some()}))})
    }).collect::<Vec<_>>();
    // The configuration revision this membership was read from.
    let revision = config
        .source_path
        .as_ref()
        .and_then(|path| crate::project_config::read(path).ok().flatten())
        .map(|raw| crate::config_admin::revision(raw.as_bytes()));
    let mut status = serde_json::json!({
        "revision": revision,
        "accounts": accounts,
        "modelCatalog": crate::model_catalog::status_json(config),
    });
    // Models routed on borrowed numbers (absent when none).
    let provisional = provisional_models(config);
    if !provisional.is_empty() {
        status["provisionalModels"] = provisional.into();
    }
    // MCP servers the router has signed in to (absent until the first one).
    let mcp = crate::mcp_oauth::status_json(&crate::mcp_oauth::store_root());
    if !mcp.is_empty() {
        status["mcpServers"] = mcp.into();
    }
    status
}

/// Every model this configuration routes on an older version's numbers: catalogued models with
/// no evidence of their own, and models a provider binary offered that the catalog lacks (the
/// discovery cache a router wrote beside the state DB).
fn provisional_models(config: &crate::config::Config) -> Vec<Value> {
    let Ok(scores) = crate::candidate::ScoreTable::configured(config) else {
        return Vec::new();
    };
    let config = crate::model_discovery::cached_view(config.clone(), scores);
    config
        .agents
        .iter()
        .filter(|a| crate::accounts::registered(a))
        .flat_map(|agent| {
            agent.models.iter().filter_map(move |model| {
                let provisional = model.provisional.as_ref()?;
                Some(serde_json::json!({
                    "account": agent.name,
                    "model": model.id,
                    "displayName": model.display_name,
                    "inheritedFrom": provisional.inherited_from,
                    "source": if provisional.discovered { "discovered" } else { "catalog" },
                    "autoRouted": model.auto_eligible,
                }))
            })
        })
        .collect()
}

fn routing_status(
    agent: &AgentConfig,
    snapshot: Option<&Snapshot>,
    auth: &AuthAvailability,
    cordon_enabled: bool,
    now: SystemTime,
) -> Value {
    if crate::accounts::routing_disabled(agent) {
        return serde_json::json!({"available":false,"reason":"disabled","resetsAt":null});
    }
    if matches!(auth, AuthAvailability::Unauthenticated { .. }) {
        return serde_json::json!({"available":false,"reason":"authentication","resetsAt":null});
    }
    if cordon_enabled && let Some(saved) = crate::usage_cache::saved_cordon(agent, now) {
        let superseded = snapshot.is_some_and(|snap| {
            snap.last_error.is_none()
                && snap.payload.is_some()
                && snap.fetched_at > saved.recorded_at
        });
        if !superseded {
            return serde_json::json!({"available":false,"reason":"capacity",
                "resetsAt":epoch_to_timestamp(saved.resets_at)});
        }
    }
    if !cordon_enabled {
        return serde_json::json!({"available":true,"reason":null,"resetsAt":null});
    }
    let candidates = agent
        .models
        .iter()
        .map(|model| {
            (
                CandidateId::new(&agent.name, &model.id),
                model
                    .display_name
                    .clone()
                    .unwrap_or_else(|| model.id.clone()),
            )
        })
        .collect::<Vec<_>>();
    let cordons = match (
        agent.usage_source.as_ref(),
        snapshot.and_then(|value| value.payload.as_ref()),
    ) {
        (Some(crate::config::UsageSourceConfig::AnthropicOauth), Some(payload)) => {
            crate::usage::anthropic_cordons_with_reserve(
                payload,
                &candidates,
                &agent.reserve_capacity,
                now,
            )
        }
        (Some(crate::config::UsageSourceConfig::CodexRollout), Some(payload)) => {
            crate::usage::codex_cordons_with_reserve(
                &crate::usage::codex_pools_from_payload(payload),
                &candidates,
                &agent.reserve_capacity,
                now,
            )
        }
        (Some(crate::config::UsageSourceConfig::AntigravityUsage), Some(payload)) => {
            crate::usage::gemini_cordons_with_reserve(
                payload,
                &candidates,
                &agent.reserve_capacity,
                now,
            )
        }
        _ => Default::default(),
    };
    if candidates.is_empty()
        || candidates
            .iter()
            .any(|(candidate, _)| !cordons.contains_key(candidate))
    {
        return serde_json::json!({"available":true,"reason":null,"resetsAt":null});
    }
    let resets_at = candidates
        .iter()
        .filter_map(|(candidate, _)| cordons.get(candidate))
        .min_by_key(|cordon| cordon.resets_at)
        .map(|cordon| cordon.resets_at_rfc3339.clone());
    serde_json::json!({"available":false,"reason":"capacity","resetsAt":resets_at})
}

/// Format all configured runtime accounts, grouped by provider.
pub fn summarize(shared: &Arc<Shared>) -> String {
    let mut accounts: Vec<(usize, AgentConfig, String)> = shared
        .agent_configs()
        .into_iter()
        .filter(crate::accounts::registered)
        .enumerate()
        .map(|(index, agent)| {
            let provider = crate::accounts::provider(&agent)
                .unwrap_or("unknown")
                .to_string();
            (index, agent, provider)
        })
        .collect();

    accounts.sort_by(
        |(left_index, left, left_provider), (right_index, right, right_provider)| {
            provider_order(left_provider)
                .cmp(&provider_order(right_provider))
                .then_with(|| left_provider.cmp(right_provider))
                .then_with(|| {
                    priority_key(left.account_priority).cmp(&priority_key(right.account_priority))
                })
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left_index.cmp(right_index))
        },
    );

    // One top-level section per account, so each login reads on its own.
    let sections: Vec<String> = accounts
        .iter()
        .map(|(_, agent, _)| {
            let mut section = format!("{}:", account_title(agent));
            for line in account_lines(shared, agent) {
                section.push_str("\n  ");
                section.push_str(&line);
            }
            section
        })
        .collect();
    format!("Usage\n\n{}", sections.join("\n\n"))
}

const PRETTY_BAR_WIDTH: usize = 16;

pub fn pretty_summarize(shared: &Arc<Shared>) -> String {
    let mut accounts: Vec<(usize, AgentConfig, String)> = shared
        .agent_configs()
        .into_iter()
        .filter(crate::accounts::registered)
        .enumerate()
        .map(|(index, agent)| {
            let provider = crate::accounts::provider(&agent)
                .unwrap_or("unknown")
                .to_string();
            (index, agent, provider)
        })
        .collect();

    if accounts.is_empty() {
        return "**Account Usage**\n\nNo provider accounts configured yet. Run `/login` or `kory configure` to add one.".to_string();
    }

    accounts.sort_by(
        |(left_index, left, left_provider), (right_index, right, right_provider)| {
            provider_order(left_provider)
                .cmp(&provider_order(right_provider))
                .then_with(|| left_provider.cmp(right_provider))
                .then_with(|| {
                    priority_key(left.account_priority).cmp(&priority_key(right.account_priority))
                })
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left_index.cmp(right_index))
        },
    );

    let sections: Vec<String> = accounts
        .iter()
        .map(|(_, agent, _)| pretty_account_section(shared, agent))
        .collect();
    format!("**Account Usage**\n\n{}", sections.join("\n\n"))
}

fn pretty_account_section(shared: &Arc<Shared>, agent: &AgentConfig) -> String {
    let provider = crate::accounts::provider(agent).unwrap_or("unknown");
    let (identity, plan) = crate::accounts::identity(agent);
    let identity = identity.trim();
    let label = if identity.is_empty() || identity == agent.name {
        safe_text(&agent.name)
    } else {
        safe_text(identity)
    };

    let auth = crate::credentials::availability(agent);
    let (reactive_cordon, model_cordons) = {
        let mut headroom = shared.headroom.lock().unwrap();
        let reactive_cordon = headroom.cordon_active(&agent.name);
        let model_cordons = agent
            .models
            .iter()
            .filter_map(|model| {
                let id = CandidateId::new(&agent.name, &model.id);
                headroom
                    .usage_cordon(&id)
                    .map(|cordon| (model.id.clone(), cordon.clone()))
            })
            .collect::<Vec<_>>();
        (reactive_cordon, model_cordons)
    };

    let disabled = crate::accounts::routing_disabled(agent);
    let badge = if disabled {
        "⚪"
    } else if matches!(auth, AuthAvailability::Unauthenticated { .. }) {
        "🔴"
    } else if reactive_cordon.is_some()
        || (!agent.models.is_empty() && model_cordons.len() >= agent.models.len())
    {
        "🟡"
    } else {
        "🟢"
    };

    let mut header = format!("{badge} **{provider}** · {label}");
    if let Some(plan) = plan.as_deref().filter(|p| !p.trim().is_empty()) {
        header.push_str(&format!(" `[{}]`", safe_text(plan)));
    }
    if agent.account_priority.is_some() {
        let group = crate::accounts::account_group(shared, &agent.name);
        if group.len() > 1
            && let Some(rank) = group.iter().position(|name| name == &agent.name)
        {
            header.push_str(&format!(" · #{}", rank + 1));
        }
    }
    if disabled {
        header.push_str(" · paused");
    }

    let mut rows = Vec::new();
    if let AuthAvailability::Unauthenticated { reason } = &auth {
        rows.push(format!(
            "Auth rejected ({}) — run `/login` to reconnect",
            safe_text(reason)
        ));
    }
    if let Some((_, reason)) = &reactive_cordon {
        rows.push(format!("Paused: {}", safe_text(reason)));
    }
    for (model, cordon) in &model_cordons {
        rows.push(format!(
            "Limit ({}) — {} · resets {}",
            safe_text(model),
            safe_text(&cordon.reason),
            reset_label(&cordon.resets_at_rfc3339)
        ));
    }
    if let Some(reserves) = pretty_reserves(agent) {
        rows.push(reserves);
    }

    if provider == "grok" && reactive_cordon.is_none() {
        rows.push("Access gate: available".to_string());
    }
    let snapshot = crate::usage_cache::read_agent_snapshot(agent);
    rows.extend(pretty_snapshot_lines(
        provider,
        snapshot.as_ref(),
        unix_now(),
    ));

    let mut out = format!("{header}  ");
    for row in rows {
        out.push_str("\n  ");
        out.push_str(&row);
        out.push_str("  ");
    }
    out
}

fn pretty_reserves(agent: &AgentConfig) -> Option<String> {
    let weekly = agent.reserve_capacity.weekly;
    let session = agent.reserve_capacity.session;
    if weekly <= 0.0 && session <= 0.0 {
        return None;
    }
    let mut parts = Vec::new();
    if session > 0.0 {
        parts.push(format!("{}% session", compact_number(session)));
    }
    if weekly > 0.0 {
        parts.push(format!("{}% weekly", compact_number(weekly)));
    }
    Some(format!("Reserves: {}", parts.join(" · ")))
}

fn pretty_snapshot_lines(provider: &str, snapshot: Option<&Snapshot>, now: u64) -> Vec<String> {
    let Some(snapshot) = snapshot else {
        return vec!["Usage not yet sampled".to_string()];
    };
    let mut lines = Vec::new();
    if let Some(payload) = snapshot.payload.as_ref() {
        lines.extend(pretty_payload_lines(provider, payload));
    }
    if let Some(err) = snapshot.last_error.as_deref() {
        lines.push(format!("Last check failed: {}", safe_text(err)));
    } else if lines.is_empty() {
        lines.push("Usage not yet sampled".to_string());
    } else if snapshot.fetched_at > 0 && now >= snapshot.fetched_at {
        let age_mins = now.saturating_sub(snapshot.fetched_at) / 60;
        if age_mins >= 10 {
            lines.push(format!("Updated {age_mins}m ago"));
        }
    }
    lines
}

fn pretty_payload_lines(provider: &str, payload: &Value) -> Vec<String> {
    match provider {
        "claude" => pretty_claude_lines(payload),
        "codex" => pretty_codex_lines(payload),
        "gemini" => pretty_gemini_lines(payload),
        "grok" => pretty_grok_lines(payload),
        _ => Vec::new(),
    }
}

fn pretty_grok_lines(payload: &Value) -> Vec<String> {
    grok_windows(payload)
        .into_iter()
        .map(|(label, percent, resets_at)| pretty_window_line(&label, percent, resets_at))
        .collect()
}

/// `(label, percent, resetsAt)` from the normalized account-status view, so
/// the text and JSON forms never disagree.
fn grok_windows(payload: &Value) -> Vec<(String, f64, Option<String>)> {
    let view = crate::usage_view::view(
        Some(&crate::config::UsageSourceConfig::GrokBilling),
        Some(&crate::usage_cache::on_success(
            "grok-billing",
            "",
            1,
            payload.clone(),
        )),
        &Value::Null,
    );
    view["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            Some((
                w["label"].as_str()?.to_string(),
                w["percent"].as_f64()?,
                w["resetsAt"].as_str().map(str::to_string),
            ))
        })
        .collect()
}

fn pretty_gemini_lines(payload: &Value) -> Vec<String> {
    crate::usage::gemini_buckets(payload)
        .into_iter()
        .map(|bucket| pretty_window_line(bucket.label, bucket.used_percent, bucket.reset_time))
        .collect()
}

fn pretty_claude_lines(payload: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(limits) = object_array(payload, "limits") {
        for limit in limits {
            let Some(percent) = number(limit, &["percent"]) else {
                continue;
            };
            let kind = string(limit, &["kind"]).unwrap_or_else(|| "limit".to_string());
            let scope = nested_string(
                limit,
                &["scope"],
                &["model"],
                &["display_name", "displayName", "id"],
            );
            let label = claude_label(&kind, scope.as_deref());
            lines.push(pretty_window_line(
                &label,
                percent,
                value_string(limit, &["resets_at", "resetsAt"]),
            ));
        }
    }
    if lines.is_empty() {
        for (snake_key, camel_key, label) in [
            ("five_hour", "fiveHour", "Session (5h)"),
            ("seven_day", "sevenDay", "Weekly - all models"),
        ] {
            if let Some(window) = payload
                .get(snake_key)
                .or_else(|| payload.get(camel_key))
                .filter(|v| v.is_object())
                && let Some(percent) = number(window, &["utilization", "percent"])
            {
                lines.push(pretty_window_line(
                    label,
                    percent,
                    value_string(window, &["resets_at", "resetsAt"]),
                ));
            }
        }
    }
    if let Some(credits) = claude_credits(payload) {
        lines.push(
            credits
                .strip_prefix("extra usage: ")
                .unwrap_or(&credits)
                .to_string(),
        );
    }
    lines
}

fn pretty_codex_lines(payload: &Value) -> Vec<String> {
    let mut pools: Vec<(String, Value)> = Vec::new();
    if let Some(map) = object(payload, "rateLimitsByLimitId")
        .or_else(|| object(payload, "rate_limits_by_limit_id"))
    {
        pools.extend(map.iter().map(|(key, value)| (key.clone(), value.clone())));
        pools.sort_by(|left, right| left.0.cmp(&right.0));
    }
    if pools.is_empty()
        && let Some(rate_limits) =
            object(payload, "rateLimits").or_else(|| object(payload, "rate_limits"))
    {
        pools.push((
            map_string(rate_limits, &["limitId", "limit_id"]).unwrap_or_default(),
            Value::Object(rate_limits.clone()),
        ));
    }
    let multi = pools.len() > 1;
    let mut lines = Vec::new();
    for (pool_key, pool) in pools {
        let tag = if multi && !pool_key.is_empty() {
            format!(" · {}", safe_text(&pool_key))
        } else {
            String::new()
        };
        for (slot, fallback) in [("primary", "Usage"), ("secondary", "Secondary usage")] {
            let Some(window) = pool.get(slot).filter(|v| v.is_object()) else {
                continue;
            };
            let Some(percent) = number(window, &["usedPercent", "used_percent"]) else {
                continue;
            };
            let label = codex_label(window, fallback, &tag);
            lines.push(pretty_window_line(
                &label,
                percent,
                value_string(window, &["resetsAt", "resets_at"]),
            ));
        }
        if let Some(member) = codex_member_limit(&pool, &tag) {
            lines.push(member);
        }
        if let Some(credits) = codex_credits(&pool, &tag) {
            lines.push(credits);
        }
    }
    if let Some(credits) = object(payload, "rateLimitResetCredits")
        .or_else(|| object(payload, "rate_limit_reset_credits"))
        .and_then(|credits| map_number(credits, &["availableCount", "available_count"]))
    {
        lines.push(format!(
            "Reset credits: {} available",
            rounded_number(credits)
        ));
    }
    lines
}

fn pretty_window_line(label: &str, percent: f64, reset: Option<String>) -> String {
    let clamped = percent.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * PRETTY_BAR_WIDTH as f64).round() as usize;
    let bar = format!(
        "{}{}",
        "━".repeat(filled.min(PRETTY_BAR_WIDTH)),
        "╌".repeat(PRETTY_BAR_WIDTH.saturating_sub(filled)),
    );
    let pct = format!("{}%", rounded_percent(percent));
    let label = safe_text(label);
    let mut line = format!("{label:<22} {bar}  {pct:>5}");
    if let Some(reset) = reset {
        line.push_str(&format!(" · resets {}", reset_label(&reset)));
    }
    line
}

/// Format one account for the `/login` account detail.
pub fn summarize_account(shared: &Arc<Shared>, agent: &AgentConfig) -> String {
    let mut lines = vec![account_title(agent)];
    lines.extend(account_lines(shared, agent));
    lines.join("\n")
}

/// `claude (zane@example.com)`: the provider and the signed-in identity, or
/// the configured name when no identity is known.
fn account_title(agent: &AgentConfig) -> String {
    let provider = crate::accounts::provider(agent).unwrap_or("unknown");
    let (identity, _) = crate::accounts::identity(agent);
    let identity = identity.trim();
    if identity.is_empty() || identity == agent.name {
        safe_text(&agent.name)
    } else {
        format!("{provider} ({})", safe_text(identity))
    }
}

fn account_lines(shared: &Arc<Shared>, agent: &AgentConfig) -> Vec<String> {
    let provider = crate::accounts::provider(agent).unwrap_or("unknown");
    let (_, plan) = crate::accounts::identity(agent);
    let mut lines = vec![format!("account id: {}", safe_text(&agent.name))];
    if let Some(plan) = plan.as_deref().filter(|plan| !plan.trim().is_empty()) {
        lines.push(format!("plan: {}", safe_text(plan)));
    }
    if agent.account_priority.is_some() {
        // Shown as the 1-based position in the provider's drain order, so an
        // older config that stored 0 still reads as 1.
        let group = crate::accounts::account_group(shared, &agent.name);
        if let Some(rank) = group.iter().position(|name| name == &agent.name) {
            lines.push(format!("account priority: {}", rank + 1));
        }
    }

    let auth = crate::credentials::availability(agent);
    match auth {
        AuthAvailability::Authenticated => lines.push("auth: authenticated".to_string()),
        AuthAvailability::Unknown => lines.push("auth: unknown".to_string()),
        AuthAvailability::Unauthenticated { reason } => {
            lines.push(format!("auth: rejected ({})", safe_text(&reason)))
        }
    }

    let (reactive_cordon, model_cordons) = {
        let mut headroom = shared.headroom.lock().unwrap();
        let reactive_cordon = headroom.cordon_active(&agent.name);
        let model_cordons = agent
            .models
            .iter()
            .filter_map(|model| {
                let id = CandidateId::new(&agent.name, &model.id);
                headroom
                    .usage_cordon(&id)
                    .map(|cordon| (model.id.clone(), cordon.clone()))
            })
            .collect::<Vec<_>>();
        (reactive_cordon, model_cordons)
    };

    if let Some((_, reason)) = &reactive_cordon {
        lines.push(format!("cordon: {}", safe_text(reason)));
    }
    for (model, cordon) in model_cordons {
        lines.push(format!(
            "model {} cordon: {} (resets {})",
            safe_text(&model),
            safe_text(&cordon.reason),
            reset_label(&cordon.resets_at_rfc3339)
        ));
    }

    if let Some(reserves) = format_reserves(agent) {
        lines.push(reserves);
    }

    if provider == "grok" && reactive_cordon.is_none() {
        lines.push("gate: available or not yet observed".to_string());
    }

    let snapshot = crate::usage_cache::read_agent_snapshot(agent);
    let usage = format_snapshot(
        provider,
        snapshot.as_ref(),
        unix_now(),
        shared.cfg.cordon.poll_secs.max(DEFAULT_CACHE_MAX_AGE_SECS),
    );
    lines.extend(usage.lines().map(str::to_string));
    lines
}

/// Format a provider payload without exposing arbitrary JSON fields.
///
/// The helper accepts both the provider's camelCase wire shape and the older
/// snake_case shape used by cached Claude responses.
pub fn format_payload(provider: &str, payload: &Value) -> String {
    match provider {
        "claude" => format_claude(payload),
        "codex" => format_codex(payload),
        "gemini" => format_gemini(payload),
        "grok" => format_grok(payload),
        _ => "numeric usage unavailable for this provider".to_string(),
    }
}

fn format_grok(payload: &Value) -> String {
    let lines: Vec<String> = grok_windows(payload)
        .into_iter()
        .map(|(label, percent, resets_at)| window_line(&label, percent, resets_at))
        .collect();
    if lines.is_empty() {
        "usage: unknown (payload has no credit percent)".to_string()
    } else {
        lines.join("\n")
    }
}

fn format_gemini(payload: &Value) -> String {
    let lines: Vec<String> = crate::usage::gemini_buckets(payload)
        .into_iter()
        .map(|bucket| window_line(bucket.label, bucket.used_percent, bucket.reset_time))
        .collect();
    if lines.is_empty() {
        "usage: unknown (payload has no numeric limits)".to_string()
    } else {
        lines.join("\n")
    }
}

/// Format cache metadata and its safe, selected usage fields.
pub fn format_snapshot(
    provider: &str,
    snapshot: Option<&Snapshot>,
    now: u64,
    max_age_secs: u64,
) -> String {
    let Some(snapshot) = snapshot else {
        return "cache: unknown (no account-matched snapshot)".to_string();
    };

    let fetched = if snapshot.fetched_at == 0 {
        "unknown".to_string()
    } else {
        epoch_to_timestamp(snapshot.fetched_at)
    };
    let age = now.saturating_sub(snapshot.fetched_at);
    let status = match snapshot.last_error.as_deref() {
        Some(error) => format!("error ({})", safe_text(error)),
        None if snapshot.payload.is_none() => "unknown (no payload)".to_string(),
        None if snapshot.fetched_at == 0 || snapshot.fetched_at > now => "unknown".to_string(),
        None if age > max_age_secs => "expired".to_string(),
        None => "ok".to_string(),
    };

    let mut out = format!("cache: {status}; fetched {fetched}");
    if snapshot.attempted_at > snapshot.fetched_at {
        out.push_str(&format!(
            "; attempted {}",
            epoch_to_timestamp(snapshot.attempted_at)
        ));
    }
    if let Some(payload) = snapshot.payload.as_ref() {
        let body = format_payload(provider, payload);
        if !body.is_empty() {
            out.push('\n');
            out.push_str(&body);
        }
    }
    out
}

fn format_claude(payload: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(limits) = object_array(payload, "limits") {
        for limit in limits {
            let Some(percent) = number(limit, &["percent"]) else {
                continue;
            };
            let kind = string(limit, &["kind"]).unwrap_or_else(|| "limit".to_string());
            let scope = nested_string(
                limit,
                &["scope"],
                &["model"],
                &["display_name", "displayName", "id"],
            );
            let label = claude_label(&kind, scope.as_deref());
            lines.push(window_line(
                &label,
                percent,
                value_string(limit, &["resets_at", "resetsAt"]),
            ));
        }
    }
    if lines.is_empty() {
        for (snake_key, camel_key, label) in [
            ("five_hour", "fiveHour", "Session (5h)"),
            ("seven_day", "sevenDay", "Weekly - all models"),
        ] {
            if let Some(window) = payload
                .get(snake_key)
                .or_else(|| payload.get(camel_key))
                .filter(|v| v.is_object())
                && let Some(percent) = number(window, &["utilization", "percent"])
            {
                lines.push(window_line(
                    label,
                    percent,
                    value_string(window, &["resets_at", "resetsAt"]),
                ));
            }
        }
    }

    if let Some(credits) = claude_credits(payload) {
        lines.push(credits);
    }
    if lines.is_empty() {
        "usage: unknown (payload has no numeric limits)".to_string()
    } else {
        lines.join("\n")
    }
}

fn format_codex(payload: &Value) -> String {
    let mut pools: Vec<(String, Value)> = Vec::new();
    if let Some(map) = object(payload, "rateLimitsByLimitId")
        .or_else(|| object(payload, "rate_limits_by_limit_id"))
    {
        pools.extend(map.iter().map(|(key, value)| (key.clone(), value.clone())));
        pools.sort_by(|left, right| left.0.cmp(&right.0));
    }
    if pools.is_empty()
        && let Some(rate_limits) =
            object(payload, "rateLimits").or_else(|| object(payload, "rate_limits"))
    {
        pools.push((
            map_string(rate_limits, &["limitId", "limit_id"]).unwrap_or_default(),
            Value::Object(rate_limits.clone()),
        ));
    }

    let multi = pools.len() > 1;
    let mut lines = Vec::new();
    for (pool_key, pool) in pools {
        let tag = if multi && !pool_key.is_empty() {
            format!(" - {}", safe_text(&pool_key))
        } else {
            String::new()
        };
        for (slot, fallback) in [("primary", "Usage"), ("secondary", "Secondary usage")] {
            let Some(window) = pool.get(slot).filter(|v| v.is_object()) else {
                continue;
            };
            let Some(percent) = number(window, &["usedPercent", "used_percent"]) else {
                continue;
            };
            let label = codex_label(window, fallback, &tag);
            lines.push(window_line(
                &label,
                percent,
                value_string(window, &["resetsAt", "resets_at"]),
            ));
        }
        if let Some(member) = codex_member_limit(&pool, &tag) {
            lines.push(member);
        }
        if let Some(credits) = codex_credits(&pool, &tag) {
            lines.push(credits);
        }
    }

    if let Some(credits) = object(payload, "rateLimitResetCredits")
        .or_else(|| object(payload, "rate_limit_reset_credits"))
        .and_then(|credits| map_number(credits, &["availableCount", "available_count"]))
    {
        lines.push(format!("credits: {} available", rounded_number(credits)));
    }
    if lines.is_empty() {
        "usage: unknown (payload has no numeric limits)".to_string()
    } else {
        lines.join("\n")
    }
}

fn claude_credits(payload: &Value) -> Option<String> {
    let (credits, enabled) = if let Some(spend) = object(payload, "spend") {
        (spend, map_bool(spend, &["enabled"]) == Some(true))
    } else {
        let extra = object(payload, "extra_usage").or_else(|| object(payload, "extraUsage"))?;
        (
            extra,
            map_bool(extra, &["is_enabled", "isEnabled"]) == Some(true),
        )
    };
    if !enabled {
        return None;
    }

    let decimal_places = map_number(credits, &["decimal_places", "decimalPlaces"]).unwrap_or(2.0);
    let scale = 10f64.powf(decimal_places);
    let used = map_money_value(credits, "used").or_else(|| {
        map_number(credits, &["used_credits", "usedCredits"]).map(|value| value / scale)
    });
    let limit = map_money_value(credits, "limit").or_else(|| {
        map_number(credits, &["monthly_limit", "monthlyLimit"]).map(|value| value / scale)
    });
    let percent = map_number(credits, &["percent", "utilization"]);
    let currency = map_string(credits, &["currency"]).unwrap_or_else(|| "USD".to_string());
    let reset = map_value_string(credits, &["resets_at", "resetsAt"]);

    let mut label = String::from("Extra usage");
    if let (Some(used), Some(limit)) = (used, limit) {
        label.push_str(&format!(
            " - {} / {}",
            money(used, &currency),
            money(limit, &currency)
        ));
    } else if let Some(used) = used {
        label.push_str(&format!(" - {} used", money(used, &currency)));
    }
    let mut detail = label;
    if let Some(percent) = percent {
        detail.push_str(&format!(" {}", meter_suffix(percent, reset)));
    } else if let Some(reset) = reset {
        detail.push_str(&format!("; resets {}", reset_label(&reset)));
    }
    Some(format!("extra usage: {detail}"))
}

fn codex_member_limit(pool: &Value, tag: &str) -> Option<String> {
    let member = object(pool, "individualLimit").or_else(|| object(pool, "individual_limit"))?;
    let remaining = map_number(member, &["remainingPercent", "remaining_percent"])?;
    let percent = (100.0 - remaining).clamp(0.0, 100.0);
    let mut label = format!("Member limit{tag}");
    if let (Some(used), Some(limit)) = (
        string_or_number(member, "used"),
        string_or_number(member, "limit"),
    ) {
        label.push_str(&format!(
            " - ${} / ${}",
            compact_money(&used),
            compact_money(&limit)
        ));
    }
    Some(window_line(
        &label,
        percent,
        map_value_string(member, &["resetsAt", "resets_at"]),
    ))
}

fn codex_credits(pool: &Value, tag: &str) -> Option<String> {
    let credits = object(pool, "credits")?;
    if map_bool(credits, &["unlimited"]) == Some(true) {
        return Some(format!("credits{tag}: unlimited"));
    }
    if let Some(balance) = map_number(credits, &["balance"]) {
        return Some(format!("credits{tag}: ${}", compact_number(balance)));
    }
    if map_bool(credits, &["hasCredits", "has_credits"]) == Some(true) {
        return Some(format!("credits{tag}: available (balance unknown)"));
    }
    None
}

fn format_reserves(agent: &AgentConfig) -> Option<String> {
    let weekly = agent.reserve_capacity.weekly;
    let session = agent.reserve_capacity.session;
    if weekly <= 0.0 && session <= 0.0 {
        return None;
    }
    Some(format!(
        "reserves: weekly {}%, session {}%; effective ceilings: weekly {}%, session {}%",
        compact_number(weekly),
        compact_number(session),
        compact_number((100.0 - weekly).max(0.0)),
        compact_number((100.0 - session).max(0.0)),
    ))
}

fn window_line(label: &str, percent: f64, reset: Option<String>) -> String {
    format!("{}: {}", safe_text(label), meter_suffix(percent, reset))
}

fn meter_suffix(percent: f64, reset: Option<String>) -> String {
    let mut out = format!("{}% {}", rounded_percent(percent), usage_bar(percent));
    if let Some(reset) = reset {
        out.push_str(&format!("; resets {}", reset_label(&reset)));
    }
    out
}

/// A reset time as the reader's local weekday and hour plus how far away it
/// is: `Tue 12am (in 4 days 3 hours)`. Unparseable values print as given.
fn reset_label(raw: &str) -> String {
    friendly_reset(raw, chrono::Utc::now(), &chrono::Local)
}

fn friendly_reset<Tz: chrono::TimeZone>(
    raw: &str,
    now: chrono::DateTime<chrono::Utc>,
    tz: &Tz,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    use chrono::Timelike;
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(raw.trim()) else {
        return safe_text(raw);
    };
    let local = at.with_timezone(tz);
    let (pm, hour) = local.hour12();
    let suffix = if pm { "pm" } else { "am" };
    let clock = match local.minute() {
        0 => format!("{hour}{suffix}"),
        minute => format!("{hour}:{minute:02}{suffix}"),
    };
    let minutes = (at.with_timezone(&chrono::Utc) - now)
        .num_seconds()
        .saturating_add(30)
        / 60;
    let relative = if minutes <= 0 {
        "now".to_string()
    } else {
        let units = [
            (minutes / 1440, "day"),
            (minutes % 1440 / 60, "hour"),
            (minutes % 60, "minute"),
        ];
        let parts: Vec<String> = units
            .iter()
            .skip_while(|(n, _)| *n == 0)
            .take(2)
            .filter(|(n, _)| *n > 0)
            .map(|(n, unit)| format!("{n} {unit}{}", if *n == 1 { "" } else { "s" }))
            .collect();
        format!("in {}", parts.join(" "))
    };
    format!("{} {clock} ({relative})", local.format("%a"))
}

fn claude_label(kind: &str, scope: Option<&str>) -> String {
    let base = match kind {
        "session" => "Session (5h)",
        "weekly_scoped" => "Weekly - scoped",
        kind if kind.starts_with("weekly") => "Weekly - all models",
        _ => kind,
    };
    match scope.filter(|scope| !scope.is_empty()) {
        Some(scope) => format!("{base} - {scope}"),
        None => base.to_string(),
    }
}

fn codex_label(window: &Value, fallback: &str, tag: &str) -> String {
    let minutes = number(window, &["windowDurationMins", "window_duration_mins"]);
    let base = match minutes {
        Some(minutes) if (minutes - 300.0).abs() < f64::EPSILON => "Session (5h)".to_string(),
        Some(minutes) if (minutes - 10_080.0).abs() < f64::EPSILON => "Weekly".to_string(),
        Some(minutes) if minutes < 1_440.0 => {
            format!("Session ({}h)", rounded_number(minutes / 60.0))
        }
        Some(minutes) => format!("{}-day", rounded_number(minutes / 1_440.0)),
        None => fallback.to_string(),
    };
    format!("{base}{tag}")
}

fn object<'a>(value: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    value.get(key)?.as_object()
}

fn object_array<'a>(value: &'a Value, key: &str) -> Option<&'a [Value]> {
    value.get(key)?.as_array().map(Vec::as_slice)
}

fn nested_string(value: &Value, first: &[&str], second: &[&str], third: &[&str]) -> Option<String> {
    let mut current = value;
    for key in first.iter().chain(second) {
        current = current.get(*key)?;
    }
    string_from_keys(current, third)
}

fn string(value: &Value, keys: &[&str]) -> Option<String> {
    string_from_keys(value, keys)
}

fn map_string(value: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn string_from_keys(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn value_string(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        let value = value.get(*key)?;
        match value {
            Value::String(value) if !value.is_empty() => Some(value.clone()),
            Value::Number(_) => numeric_timestamp(value),
            _ => None,
        }
    })
}

fn map_value_string(value: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        let value = value.get(*key)?;
        match value {
            Value::String(value) if !value.is_empty() => Some(value.clone()),
            Value::Number(_) => numeric_timestamp(value),
            _ => None,
        }
    })
}

fn string_or_number(value: &Map<String, Value>, key: &str) -> Option<String> {
    let value = value.get(key)?;
    match value {
        Value::String(value) if !value.is_empty() => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

fn numeric_timestamp(value: &Value) -> Option<String> {
    value
        .as_u64()
        .or_else(|| {
            value
                .as_f64()
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map(|value| value as u64)
        })
        .map(epoch_to_timestamp)
}

fn number(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| {
        let value = value.get(*key)?;
        match value {
            Value::Number(value) => value.as_f64(),
            Value::String(value) => value.parse::<f64>().ok(),
            _ => None,
        }
        .filter(|value| value.is_finite())
    })
}

fn map_number(value: &Map<String, Value>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| {
        let value = value.get(*key)?;
        match value {
            Value::Number(value) => value.as_f64(),
            Value::String(value) => value.parse::<f64>().ok(),
            _ => None,
        }
        .filter(|value| value.is_finite())
    })
}

fn map_bool(value: &Map<String, Value>, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_bool))
}

fn map_money_value(value: &Map<String, Value>, key: &str) -> Option<f64> {
    let amount = value.get(key)?.as_object()?;
    let minor = map_number(amount, &["amount_minor", "amountMinor"])?;
    let exponent = map_number(amount, &["exponent"]).unwrap_or(2.0);
    Some(minor / 10f64.powf(exponent))
}

fn usage_bar(percent: f64) -> String {
    let filled = ((percent.clamp(0.0, 100.0) / 100.0) * BAR_WIDTH as f64).round() as usize;
    format!(
        "[{}{}]",
        "#".repeat(filled.min(BAR_WIDTH)),
        "-".repeat(BAR_WIDTH.saturating_sub(filled)),
    )
}

fn rounded_percent(value: f64) -> String {
    rounded_number(value.clamp(0.0, 100.0))
}

fn rounded_number(value: f64) -> String {
    if (value.round() - value).abs() < 0.01 {
        format!("{:.0}", value)
    } else {
        format!("{:.1}", value)
    }
}

fn compact_number(value: f64) -> String {
    rounded_number(value)
}

fn money(value: f64, currency: &str) -> String {
    let prefix = if currency.eq_ignore_ascii_case("USD") {
        "$"
    } else {
        ""
    };
    format!("{prefix}{}", compact_money(&format!("{value:.2}")))
}

fn compact_money(value: &str) -> String {
    let parsed = value
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(|value| (value * 100.0).round() / 100.0);
    match parsed {
        Some(value) if value.fract().abs() < 0.005 => format!("{value:.0}"),
        Some(value) => format!("{value:.2}"),
        None => safe_text(value),
    }
}

fn priority_key(priority: Option<u32>) -> (u8, u32) {
    match priority {
        Some(priority) => (0, priority),
        None => (1, u32::MAX),
    }
}

fn provider_order(provider: &str) -> u8 {
    match provider {
        "claude" => 0,
        "codex" => 1,
        "grok" => 2,
        "kimi" => 3,
        "gemini" => 4,
        _ => 5,
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn epoch_to_timestamp(value: u64) -> String {
    crate::usage::epoch_to_rfc3339(value)
}

fn safe_text(value: &str) -> String {
    let mut output = String::new();
    let mut redact_next = false;
    for word in value.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        let secret_like = redact_next
            || lower == "bearer"
            || lower.starts_with("bearer=")
            || lower.starts_with("sk-")
            || lower.starts_with("rk-")
            || lower.starts_with("rt-")
            || lower.starts_with("eyj")
            || lower.contains("access_token")
            || lower.contains("refresh_token")
            || lower.starts_with("token=")
            || lower.starts_with("api_key=")
            || lower.starts_with("secret=");
        if !output.is_empty() {
            output.push(' ');
        }
        if secret_like {
            output.push_str("[redacted]");
        } else {
            output.push_str(
                &word
                    .chars()
                    .filter(|character| !character.is_control())
                    .collect::<String>(),
            );
        }
        redact_next = lower == "bearer";
    }
    output.chars().take(240).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resets_read_as_local_weekday_hour_and_distance() {
        // Wed 2026-10-07 14:41 UTC.
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-07T14:41:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mountain = chrono::FixedOffset::west_opt(6 * 3600).unwrap();
        let utc = chrono::Utc;
        assert_eq!(
            friendly_reset("2026-10-14T06:00:00.397593+00:00", now, &mountain),
            "Wed 12am (in 6 days 15 hours)"
        );
        assert_eq!(
            friendly_reset("2026-10-07T16:20:00.397566+00:00", now, &utc),
            "Wed 4:20pm (in 1 hour 39 minutes)"
        );
        assert_eq!(
            friendly_reset("2026-10-07T14:46:00Z", now, &utc),
            "Wed 2:46pm (in 5 minutes)"
        );
        assert_eq!(
            friendly_reset("2026-10-11T14:41:00Z", now, &utc),
            "Sun 2:41pm (in 4 days)"
        );
        assert_eq!(
            friendly_reset("2026-10-07T14:00:00Z", now, &utc),
            "Wed 2pm (now)"
        );
        assert_eq!(friendly_reset("soon", now, &utc), "soon");
    }

    #[test]
    fn formats_claude_limits_scopes_and_spend_in_snake_case() {
        let payload = json!({
            "limits": [{
                "kind": "session",
                "percent": 69.4,
                "resets_at": "2026-10-07T00:00:00Z"
            }, {
                "kind": "weekly_scoped",
                "percent": 100,
                "scope": {"model": {"display_name": "Fable"}},
                "resets_at": "2026-10-08T00:00:00Z"
            }],
            "spend": {
                "enabled": true,
                "percent": 42,
                "used": {"amount_minor": 1250, "currency": "USD", "exponent": 2},
                "limit": {"amount_minor": 5000, "currency": "USD", "exponent": 2}
            }
        });
        let output = format_payload("claude", &payload);
        assert!(output.contains("Session (5h): 69.4%"));
        assert!(output.contains("Weekly - scoped - Fable: 100%"));
        assert!(output.contains("Extra usage - $12.50 / $50"));
        assert!(output.contains("##########"));
    }

    #[test]
    fn formats_claude_fallback_and_camel_case_without_fabricated_zeroes() {
        let payload = json!({
            "fiveHour": {"utilization": 81.4, "resetsAt": 1784600000},
            "sevenDay": {"utilization": null},
            "extra_usage": {"is_enabled": true, "used_credits": 166380}
        });
        let output = format_payload("claude", &payload);
        assert!(output.contains("Session (5h): 81.4%"));
        assert!(!output.contains("Weekly - all models: 0%"));
        assert!(output.contains("Extra usage - $1663.80 used"));
    }

    #[test]
    fn formats_codex_pools_member_limit_credits_and_snake_case() {
        let payload = json!({
            "rate_limits_by_limit_id": {
                "premium": {"limit_id": "premium", "primary": {"used_percent": 20, "window_duration_mins": 10080}},
                "codex": {
                    "primary": {"usedPercent": 90, "windowDurationMins": 300, "resetsAt": 1784600000},
                    "individual_limit": {"remaining_percent": 0, "used": "1021.625", "limit": "1000"},
                    "credits": {"has_credits": true, "balance": null}
                }
            }
        });
        let output = format_payload("codex", &payload);
        assert!(output.contains("Session (5h) - codex: 90%"));
        assert!(output.contains("Weekly - premium: 20%"));
        assert!(output.contains("Member limit - codex - $1021.63 / $1000"));
        assert!(output.contains("credits - codex: available (balance unknown)"));
    }

    #[test]
    fn snapshot_errors_do_not_infer_account_rejection_or_dump_tokens() {
        let snapshot = Snapshot {
            source: "anthropic-oauth".to_string(),
            account: "fingerprint".to_string(),
            access_generation: None,
            fetched_at: 100,
            attempted_at: 110,
            consecutive_failures: 1,
            last_error: Some("HTTP 401 Unauthorized Bearer sk-secret-token".to_string()),
            payload: Some(
                json!({"five_hour": {"utilization": 12}, "access_token": "sk-secret-token"}),
            ),
        };
        let output = format_snapshot("claude", Some(&snapshot), 1_000, 300);
        assert!(output.contains("cache: error (HTTP 401"));
        assert!(!output.contains("rejected"));
        assert!(output.contains("fetched 1970-01-01T00:01:40Z"));
        assert!(!output.contains("sk-secret-token"));
        assert!(!output.contains("access_token"));
    }

    #[test]
    fn missing_snapshot_is_unknown_and_grok_needs_a_credit_percent() {
        assert_eq!(
            format_snapshot("claude", None, 0, 300),
            "cache: unknown (no account-matched snapshot)"
        );
        assert_eq!(
            format_payload("grok", &json!({"percent": 99})),
            "usage: unknown (payload has no credit percent)"
        );
        let grok_out = format_payload(
            "grok",
            &json!({"creditUsagePercent": 42,
                "currentPeriod": {"start": "2026-12-14T00:00:00Z", "end": "2026-12-21T00:00:00Z"}}),
        );
        assert!(grok_out.contains("Weekly credits"), "{grok_out}");
        assert!(grok_out.contains("42%"), "{grok_out}");
        assert_eq!(
            format_payload("gemini", &json!({})),
            "usage: unknown (payload has no numeric limits)"
        );
        let gemini_out = format_payload(
            "gemini",
            &json!({
                "groups": [
                    {
                        "name": "Gemini Models",
                        "buckets": [
                            { "id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.99, "reset_time": "2026-12-14T05:03:12Z" },
                            { "id": "gemini-5h", "window": "5h", "remaining_fraction": 0.75, "reset_time": "2026-12-07T10:03:12Z" }
                        ]
                    }
                ]
            }),
        );
        assert!(gemini_out.contains("Weekly — Gemini"), "{gemini_out}");
        assert!(gemini_out.contains("Session (5h)"), "{gemini_out}");
        assert!(gemini_out.contains("25%"), "{gemini_out}");
        assert!(provider_order("kimi") < provider_order("gemini"));
    }

    #[test]
    fn a_saved_usage_limit_pauses_a_meterless_account_until_it_resets() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("gemini");
        let login = |email: &str| {
            std::fs::create_dir_all(dir.join("antigravity-cli")).unwrap();
            std::fs::write(
                dir.join("antigravity-cli/antigravity-oauth-token"),
                format!(r#"{{"token":{{"access_token":"a","refresh_token":"r"}},"id_token_email":"{email}"}}"#),
            )
            .unwrap();
        };
        login("person@example.test");
        let agent: AgentConfig = serde_yaml::from_str(&format!(
            "name: antigravity@one\ncommand: {{type: stdio, command: /opt/bin/agy, env: [{{name: ANTIGRAVITY_GEMINI_DIR, value: {}}}]}}\nmodel_selection: {{type: config-option}}\nmodels: [{{id: gemini-4-neon, cost_rank: 3}}]\n",
            dir.display()
        ))
        .unwrap();
        let now = SystemTime::now();
        let status =
            |now| routing_status(&agent, None, &AuthAvailability::Authenticated, true, now);
        assert_eq!(status(now)["available"], true);

        let resets = now + std::time::Duration::from_secs(113 * 3600);
        crate::usage_cache::save_cordon(&agent, resets, "token/usage limit").unwrap();
        // A shorter reading never shortens it.
        crate::usage_cache::save_cordon(&agent, now + std::time::Duration::from_secs(60), "x")
            .unwrap();
        let paused = status(now);
        assert_eq!(paused["available"], false, "{paused}");
        assert_eq!(paused["reason"], "capacity");
        assert!(paused["resetsAt"].is_string(), "{paused}");

        assert_eq!(
            status(resets + std::time::Duration::from_secs(1))["available"],
            true
        );
        // A fresher clean usage snapshot showing remaining capacity supersedes
        // the stale saved cordon (e.g. when provider quota resets early).
        let now_secs = now.duration_since(UNIX_EPOCH).unwrap().as_secs();
        let fresh = Snapshot {
            source: "antigravity-usage".to_string(),
            account: "acct".to_string(),
            access_generation: None,
            fetched_at: now_secs + 60,
            attempted_at: now_secs + 60,
            consecutive_failures: 0,
            last_error: None,
            payload: Some(json!({
                "groups": [{
                    "name": "Gemini Models",
                    "buckets": [
                        { "id": "gemini-weekly", "window": "weekly", "remaining_fraction": 1.0, "reset_time": "2026-12-14T05:03:12Z" },
                        { "id": "gemini-5h", "window": "5h", "remaining_fraction": 0.99, "reset_time": "2026-12-07T10:03:12Z" }
                    ]
                }]
            })),
        };
        let mut metered_agent = agent.clone();
        metered_agent.usage_source = Some(crate::config::UsageSourceConfig::AntigravityUsage);
        assert_eq!(
            routing_status(
                &metered_agent,
                Some(&fresh),
                &AuthAvailability::Authenticated,
                true,
                now,
            )["available"],
            true
        );
        // Another sign-in in the same directory is another account's quota.
        login("someone-else@example.test");
        assert_eq!(status(now)["available"], true);
    }

    #[test]
    fn a_full_grok_allowance_never_cordons_the_seat() {
        let agent: AgentConfig = serde_yaml::from_str(
            "name: grok@one\ncommand: {type: stdio, command: /opt/bin/grok}\nmodel_selection: {type: config-option}\nusage_source: {type: grok-billing}\nmodels: [{id: grok-4.7, cost_rank: 5}]\n",
        )
        .unwrap();
        let now = SystemTime::now();
        let now_secs = now.duration_since(UNIX_EPOCH).unwrap().as_secs();
        let spent = Snapshot {
            source: "grok-billing".to_string(),
            account: "acct".to_string(),
            access_generation: None,
            fetched_at: now_secs,
            attempted_at: now_secs,
            consecutive_failures: 0,
            last_error: None,
            payload: Some(json!({"creditUsagePercent": 100,
                "currentPeriod": {"start": "2026-12-14T00:00:00Z", "end": "2026-12-21T00:00:00Z"}})),
        };
        let status = routing_status(
            &agent,
            Some(&spent),
            &AuthAvailability::Authenticated,
            true,
            now,
        );
        assert_eq!(status["available"], true, "{status}");
    }

    #[test]
    fn pretty_window_line_renders_unicode_bar_and_percentage() {
        let line = pretty_window_line("Session (5h)", 50.0, None);
        assert!(line.contains("Session (5h)"));
        assert!(line.contains("━━━━━━━━╌╌╌╌╌╌╌╌"));
        assert!(line.contains("50%"));
    }
}
