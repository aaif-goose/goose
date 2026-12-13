//! `/model` and `/effort`: interactive and shorthand model/effort controls
//! owned by the router across all ACP clients.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agent_client_protocol::Error as AcpError;
use serde_json::Value;

use crate::accounts::{ask_described, emit};
use crate::candidate::{CandidateId, EffortLevel, RequiredCaps, TaskClass};
use crate::config::{AgentConfig, PlannerDifficulty, PlannerPhase};
use crate::session::{
    HandoffStyle, Shared, SwitchRequest, persist_runtime_context, refresh_pinned_effort,
    resolve_candidate_ref, select_planner_target, switch_pin,
};
use crate::strategies::{CandidateView, OverrideSource};

const AUTOMATIC: &str = "Automatic (let kory choose)";
const BACK: &str = "Back";
const CANCEL: &str = "Cancel";

#[derive(Clone, Debug)]
pub enum ModelMenu {
    Companies,
    Models { provider: String },
    Accounts { provider: String, family: String },
    Effort,
}

#[derive(Clone, Debug)]
enum MenuAction {
    Go(ModelMenu),
    Back,
    Cancel,
    Automatic,
    Apply {
        candidate: CandidateId,
        version_request: Option<String>,
    },
    Effort(EffortLevel),
}

#[derive(Clone, Debug)]
struct MenuItem {
    label: String,
    name: String,
    hint: String,
    enabled: bool,
    action: MenuAction,
}

impl MenuItem {
    fn new(name: String, hint: String, enabled: bool, action: MenuAction) -> Self {
        let label = if enabled {
            name.clone()
        } else {
            format!("⏸ {name}")
        };
        Self {
            label,
            name,
            hint,
            enabled,
            action,
        }
    }
}

pub type ModelMenus = Mutex<HashMap<String, ModelMenu>>;

#[derive(Clone, Debug)]
struct VersionChoice {
    label: String,
    candidate: CandidateId,
    version_request: Option<String>,
}

pub fn intercepts(shared: &Arc<Shared>, sid: &str, text: &str) -> bool {
    if text == "/model"
        || text.starts_with("/model ")
        || text == "/effort"
        || text.starts_with("/effort ")
    {
        return true;
    }
    let mut menus = shared.model_menus.lock().unwrap();
    if menus.contains_key(sid) {
        if text.parse::<usize>().is_ok() || text == "/back" || text == "/cancel" {
            return true;
        }
        menus.remove(sid);
    }
    false
}

pub fn cancel(shared: &Arc<Shared>, sid: &str) {
    shared.model_menus.lock().unwrap().remove(sid);
}

pub async fn handle(
    shared: &Arc<Shared>,
    sid: &str,
    command: &str,
    structured: bool,
) -> Result<(), AcpError> {
    let result = dispatch(shared, sid, command, structured).await;
    run_queued_switch(shared, sid).await;
    result
}

async fn run_queued_switch(shared: &Arc<Shared>, sid: &str) {
    let Some(sw) = shared
        .with_session(sid, |s| s.pending_switch.take())
        .flatten()
    else {
        return;
    };
    match switch_pin(
        shared,
        sid,
        &sw.target,
        &sw.reason,
        sw.handoff,
        sw.user_pick,
    )
    .await
    {
        Ok(lines) => {
            for line in lines {
                emit(shared, sid, &line);
            }
        }
        Err(e) => emit(shared, sid, &format!("Switch to {} failed: {e}", sw.target)),
    }
}

async fn dispatch(
    shared: &Arc<Shared>,
    sid: &str,
    command: &str,
    structured: bool,
) -> Result<(), AcpError> {
    if command == "/cancel" {
        cancel(shared, sid);
        emit(shared, sid, "Selection cancelled.");
        return Ok(());
    }

    if let Some(arg) = command.strip_prefix("/model ") {
        let arg = arg.trim();
        if !arg.is_empty() {
            cancel(shared, sid);
            return apply_direct_model(shared, sid, arg);
        }
    }

    if let Some(arg) = command.strip_prefix("/effort ") {
        let arg = arg.trim();
        if !arg.is_empty() {
            cancel(shared, sid);
            return apply_direct_effort(shared, sid, arg);
        }
    }

    let mut state = if command == "/model" || command.starts_with("/model ") {
        ModelMenu::Companies
    } else if command == "/effort" || command.starts_with("/effort ") {
        ModelMenu::Effort
    } else {
        shared
            .model_menus
            .lock()
            .unwrap()
            .get(sid)
            .cloned()
            .unwrap_or(ModelMenu::Companies)
    };

    let mut typed_choice = command.parse::<usize>().ok();
    if command == "/back" {
        state = match state {
            ModelMenu::Effort => {
                cancel(shared, sid);
                emit(shared, sid, "Selection cancelled.");
                return Ok(());
            }
            other => parent(&other),
        };
    }

    loop {
        let (title, items) = build_menu(shared, sid, &state);
        if items.is_empty() {
            cancel(shared, sid);
            emit(shared, sid, &title);
            return Ok(());
        }

        let choice = match typed_choice.take() {
            Some(c) => c,
            None if structured => {
                let labels: Vec<String> = items.iter().map(|item| item.label.clone()).collect();
                let hints: Vec<String> = items.iter().map(|item| item.hint.clone()).collect();
                let Some(value) = ask_described(shared, sid, &title, &labels, &hints).await? else {
                    cancel(shared, sid);
                    return Ok(());
                };
                value.parse().unwrap_or(0)
            }
            None => {
                let numbered = items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| match item.hint.as_str() {
                        "" => format!("{}. {}", i + 1, item.label),
                        hint => format!("{}. {} {hint}", i + 1, item.label),
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                emit(
                    shared,
                    sid,
                    &format!("{title}\n{numbered}\nReply with a number. /cancel closes this menu."),
                );
                shared
                    .model_menus
                    .lock()
                    .unwrap()
                    .insert(sid.to_string(), state);
                return Ok(());
            }
        };

        let Some(item) = choice
            .checked_sub(1)
            .and_then(|index| items.get(index))
            .cloned()
        else {
            cancel(shared, sid);
            return Ok(());
        };
        if !item.enabled {
            emit(
                shared,
                sid,
                &format!("{} is cordoned: no account has headroom for it.", item.name),
            );
            continue;
        }
        match item.action {
            MenuAction::Go(next) => state = next,
            MenuAction::Back => state = parent(&state),
            MenuAction::Cancel => {
                cancel(shared, sid);
                return Ok(());
            }
            MenuAction::Automatic => {
                cancel(shared, sid);
                return apply_automatic_model(shared, sid);
            }
            MenuAction::Apply {
                candidate,
                version_request,
            } => {
                cancel(shared, sid);
                return apply_candidate_selection(
                    shared,
                    sid,
                    candidate,
                    version_request,
                    "selected via /model",
                );
            }
            MenuAction::Effort(level) => {
                cancel(shared, sid);
                return apply_effort_level(shared, sid, level);
            }
        }
    }
}

/// The menu one level up: company → model → account.
fn parent(state: &ModelMenu) -> ModelMenu {
    match state {
        ModelMenu::Accounts { provider, .. } => ModelMenu::Models {
            provider: provider.clone(),
        },
        ModelMenu::Models { .. } | ModelMenu::Companies | ModelMenu::Effort => ModelMenu::Companies,
    }
}

/// The title and options of a `/model` or `/effort` step. A paused option is shown with the
/// pause icon and cannot be chosen: nothing beneath it has headroom.
fn build_menu(shared: &Arc<Shared>, sid: &str, state: &ModelMenu) -> (String, Vec<MenuItem>) {
    let (active_cand, active_ver, active_effort) = active_selection(shared, sid);
    let rows = account_rows(shared);
    let accounts = ordered_accounts(shared);
    let available = |agent: &AgentConfig| !rows.get(&agent.name).is_some_and(|row| row.unavailable);
    let mut items = Vec::new();
    match state {
        ModelMenu::Companies => {
            if accounts.is_empty() {
                return (
                    "No provider accounts configured yet. Run `/login` or `kory configure` to add one."
                        .to_string(),
                    Vec::new(),
                );
            }
            let current_company = active_cand.as_ref().and_then(|cand| {
                accounts
                    .iter()
                    .find(|a| a.name == cand.agent)
                    .map(company_of)
            });
            let mut companies: Vec<String> = Vec::new();
            for agent in &accounts {
                let company = company_of(agent);
                if !companies.contains(&company) {
                    companies.push(company);
                }
            }
            for company in companies {
                let members: Vec<&AgentConfig> = accounts
                    .iter()
                    .filter(|a| company_of(a) == company)
                    .collect();
                let enabled = members.iter().any(|a| available(a));
                let label = if current_company.as_deref() == Some(company.as_str()) {
                    format!("{company} (current)")
                } else {
                    company.clone()
                };
                items.push(MenuItem::new(
                    label,
                    String::new(),
                    enabled,
                    MenuAction::Go(ModelMenu::Models { provider: company }),
                ));
            }
            items.push(MenuItem::new(
                AUTOMATIC.to_string(),
                String::new(),
                true,
                MenuAction::Automatic,
            ));
            items.push(MenuItem::new(
                CANCEL.to_string(),
                String::new(),
                true,
                MenuAction::Cancel,
            ));
            ("Select a provider".to_string(), items)
        }
        ModelMenu::Models { provider } => {
            let members: Vec<&AgentConfig> = accounts
                .iter()
                .filter(|a| company_of(a) == *provider)
                .collect();
            let mut families: Vec<String> = Vec::new();
            for agent in &members {
                for family in families_for_agent(agent) {
                    if !families.iter().any(|f| f.eq_ignore_ascii_case(&family)) {
                        families.push(family);
                    }
                }
            }
            let current_family = active_cand.as_ref().and_then(|cand| {
                accounts
                    .iter()
                    .find(|a| a.name == cand.agent)
                    .and_then(|agent| {
                        agent
                            .models
                            .iter()
                            .find(|m| m.id == cand.model)
                            .map(|m| m.family.clone().unwrap_or_else(|| m.id.clone()))
                    })
            });
            for family in families {
                let serving: Vec<&&AgentConfig> = members
                    .iter()
                    .filter(|a| {
                        families_for_agent(a)
                            .iter()
                            .any(|f| f.eq_ignore_ascii_case(&family))
                    })
                    .collect();
                let enabled = serving.iter().any(|a| available(a));
                let label = if current_family
                    .as_deref()
                    .is_some_and(|cur| cur.eq_ignore_ascii_case(&family))
                {
                    format!("{family} (current)")
                } else {
                    family.clone()
                };
                items.push(MenuItem::new(
                    label,
                    String::new(),
                    enabled,
                    MenuAction::Go(ModelMenu::Accounts {
                        provider: provider.clone(),
                        family,
                    }),
                ));
            }
            items.push(MenuItem::new(
                BACK.to_string(),
                String::new(),
                true,
                MenuAction::Back,
            ));
            (format!("Select a {provider} model"), items)
        }
        ModelMenu::Accounts { provider, family } => {
            for agent in accounts.iter().filter(|a| company_of(a) == *provider) {
                if !families_for_agent(agent)
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case(family))
                {
                    continue;
                }
                let name = account_display(agent);
                let plan = rows
                    .get(&agent.name)
                    .and_then(|row| row.plan.as_deref())
                    .map(|plan| format!(" ({plan})"))
                    .unwrap_or_default();
                let hint = rows
                    .get(&agent.name)
                    .and_then(|row| row.usage.clone())
                    .unwrap_or_default();
                let versions = versions_for_family(agent, family);
                for version in &versions {
                    let base = if versions.len() > 1 {
                        format!("{name}{plan} · {}", version.label)
                    } else {
                        format!("{name}{plan}")
                    };
                    let current = active_cand.as_ref() == Some(&version.candidate)
                        && active_ver.as_deref() == version.version_request.as_deref();
                    let label = if current {
                        format!("{base} (current)")
                    } else {
                        base
                    };
                    items.push(MenuItem::new(
                        label,
                        hint.clone(),
                        available(agent),
                        MenuAction::Apply {
                            candidate: version.candidate.clone(),
                            version_request: version.version_request.clone(),
                        },
                    ));
                }
            }
            items.push(MenuItem::new(
                BACK.to_string(),
                String::new(),
                true,
                MenuAction::Back,
            ));
            (format!("Select a {provider} {family} account"), items)
        }
        ModelMenu::Effort => {
            let effective_model = effective_session_model(shared, sid);
            let model_label = match (&active_cand, &effective_model) {
                (Some(cand), _) => describe_candidate(shared, cand, active_ver.as_deref()),
                (None, Some(cand)) => {
                    format!("automatic ({})", describe_candidate(shared, cand, None))
                }
                (None, None) => "automatic".to_string(),
            };
            let current_level = active_effort.unwrap_or(EffortLevel::Auto);
            for level in effort_choices_for_session(shared, sid) {
                let base = match level {
                    EffortLevel::Auto => "auto (automatic)".to_string(),
                    other => other.as_str().to_string(),
                };
                let label = if level == current_level {
                    format!("{base} · current")
                } else {
                    base
                };
                items.push(MenuItem::new(
                    label,
                    String::new(),
                    true,
                    MenuAction::Effort(level),
                ));
            }
            items.push(MenuItem::new(
                CANCEL.to_string(),
                String::new(),
                true,
                MenuAction::Cancel,
            ));
            (
                format!(
                    "Select effort for {model_label} (current: {})",
                    current_level.as_str()
                ),
                items,
            )
        }
    }
}

fn apply_direct_model(shared: &Arc<Shared>, sid: &str, raw_arg: &str) -> Result<(), AcpError> {
    let arg = raw_arg.trim().trim_end_matches(':').trim();
    let lower = arg.to_ascii_lowercase();
    if matches!(lower.as_str(), "auto" | "automatic" | "default") {
        return apply_automatic_model(shared, sid);
    }
    if let Some(diff) = match lower.as_str() {
        "hard" => Some(PlannerDifficulty::Hard),
        "easy" => Some(PlannerDifficulty::Easy),
        _ => None,
    } {
        return apply_planner_difficulty(shared, sid, diff, &lower);
    }

    if let Some((candidate, version_request)) = resolve_model_query(shared, sid, arg) {
        return apply_candidate_selection(
            shared,
            sid,
            candidate,
            version_request,
            &format!("requested via `/model {arg}`"),
        );
    }

    emit(
        shared,
        sid,
        &format!(
            "Unknown model `{arg}`. Run `/model` to browse accounts and versions, `/model auto` for automatic routing, or a shorthand like `/model opus` or `/model fable 5.2`."
        ),
    );
    Ok(())
}

fn apply_automatic_model(shared: &Arc<Shared>, sid: &str) -> Result<(), AcpError> {
    shared.with_session(sid, |s| {
        s.candidate_override = None;
        s.candidate_override_source = None;
        s.pending_switch = None;
        s.pin_user_pick = false;
        s.version_request = None;
        s.planner_difficulty = None;
        refresh_pinned_effort(&shared.runtime_config(), &shared.scores(), s);
    });
    let _ = persist_runtime_context(shared, sid);
    crate::restoration::checkpoint(shared, sid)?;
    emit(shared, sid, "Model reset to automatic routing.");
    Ok(())
}

fn apply_planner_difficulty(
    shared: &Arc<Shared>,
    sid: &str,
    diff: PlannerDifficulty,
    label: &str,
) -> Result<(), AcpError> {
    let (pinned, phase, class, excluded, current) = shared
        .with_session(sid, |s| {
            s.planner_difficulty = Some(diff);
            (
                s.pin.is_some() || s.pinning,
                s.planner_phase,
                s.task_class.unwrap_or(TaskClass::CodingGeneral),
                s.excluded.clone(),
                s.pin.as_ref().map(|p| p.candidate.clone()),
            )
        })
        .unwrap_or((false, None, TaskClass::CodingGeneral, Vec::new(), None));
    if pinned
        && phase != Some(PlannerPhase::Implementation)
        && let Some(target) =
            select_planner_target(shared, PlannerPhase::Planning, class, &excluded, Some(diff))
        && current.as_ref() != Some(&target)
    {
        shared.with_session(sid, |s| {
            s.pending_switch = Some(SwitchRequest {
                target,
                reason: format!("requested via `/model {label}`"),
                handoff: HandoffStyle::Full,
                user_pick: false,
            });
        });
    }
    let _ = persist_runtime_context(shared, sid);
    crate::restoration::checkpoint(shared, sid)?;
    let pool = match diff {
        PlannerDifficulty::Hard => "astra / fable",
        PlannerDifficulty::Easy => "opus / sol",
    };
    emit(
        shared,
        sid,
        &format!("Planner pool set to `{label}` ({pool})."),
    );
    Ok(())
}

fn apply_candidate_selection(
    shared: &Arc<Shared>,
    sid: &str,
    target: CandidateId,
    version_request: Option<String>,
    reason: &str,
) -> Result<(), AcpError> {
    let reason = reason.to_string();
    let version_for_label = version_request.clone();
    shared.with_session(sid, |s| {
        s.version_request = version_request;
        s.usage_recovery_target = None;
        let pinned_same = s.pin.as_ref().map(|p| &p.candidate) == Some(&target);
        if pinned_same {
            s.pending_switch = None;
            s.pin_user_pick = true;
            refresh_pinned_effort(&shared.runtime_config(), &shared.scores(), s);
        } else if s.pin.is_some() || s.pinning {
            s.pending_switch = Some(SwitchRequest {
                target: target.clone(),
                reason,
                handoff: HandoffStyle::Full,
                user_pick: true,
            });
        } else {
            s.candidate_override = Some(target.clone());
            s.candidate_override_source = Some(OverrideSource::UserPick);
            s.pin_user_pick = true;
        }
    });
    let _ = persist_runtime_context(shared, sid);
    crate::restoration::checkpoint(shared, sid)?;
    let summary = describe_candidate(shared, &target, version_for_label.as_deref());
    emit(shared, sid, &format!("Model set to {summary}."));
    Ok(())
}

fn apply_direct_effort(shared: &Arc<Shared>, sid: &str, raw_arg: &str) -> Result<(), AcpError> {
    let arg = raw_arg.trim();
    let Some(level) = EffortLevel::parse(arg) else {
        let valid = EffortLevel::ALL
            .iter()
            .map(|l| l.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        emit(
            shared,
            sid,
            &format!("Unknown effort level `{arg}`. Available levels: {valid}."),
        );
        return Ok(());
    };
    apply_effort_level(shared, sid, level)
}

fn apply_effort_level(shared: &Arc<Shared>, sid: &str, level: EffortLevel) -> Result<(), AcpError> {
    let supported = effort_choices_for_session(shared, sid);
    shared.with_session(sid, |s| {
        s.effort_request = (level != EffortLevel::Auto).then_some(level);
        refresh_pinned_effort(&shared.runtime_config(), &shared.scores(), s);
    });
    let _ = persist_runtime_context(shared, sid);
    crate::restoration::checkpoint(shared, sid)?;

    let (active_cand, active_ver, _) = active_selection(shared, sid);
    let effective = effective_session_model(shared, sid);
    let model_label = match (&active_cand, &effective) {
        (Some(cand), _) => describe_candidate(shared, cand, active_ver.as_deref()),
        (None, Some(cand)) => format!("automatic ({})", describe_candidate(shared, cand, None)),
        (None, None) => "automatic".to_string(),
    };
    if level != EffortLevel::Auto && !supported.contains(&level) {
        emit(
            shared,
            sid,
            &format!(
                "Effort preference saved as `{}` (note: {model_label} will clamp to its closest supported effort level).",
                level.as_str()
            ),
        );
    } else {
        emit(
            shared,
            sid,
            &format!("Effort set to `{}` for {model_label}.", level.as_str()),
        );
    }
    Ok(())
}

fn resolve_model_query(
    shared: &Arc<Shared>,
    sid: &str,
    query: &str,
) -> Option<(CandidateId, Option<String>)> {
    let (class, excluded) = shared
        .with_session(sid, |s| {
            (
                s.task_class.unwrap_or(TaskClass::CodingGeneral),
                s.excluded.clone(),
            )
        })
        .unwrap_or((TaskClass::CodingGeneral, Vec::new()));

    let parts: Vec<&str> = query.split_whitespace().collect();
    if parts.len() == 1 {
        return resolve_candidate_ref(shared, parts[0], class, &excluded).map(|id| (id, None));
    }

    if parts.len() == 2 {
        let (head, ver) = (parts[0], parts[1]);
        let (scope, fam) = match head.split_once('/') {
            Some((s, f)) => (Some(s), f),
            None => (None, head),
        };
        let dashed_ver = ver.to_ascii_lowercase().replace('.', "-");
        let agents = ordered_accounts(shared);
        let all_agents = if agents.is_empty() {
            shared.agent_configs()
        } else {
            agents
        };

        let mut matches: Vec<(CandidateId, Option<String>)> = Vec::new();
        for agent in &all_agents {
            if let Some(scope) = scope
                && !crate::presets::same_agent_name(scope, &agent.name)
                && Some(crate::presets::canonical_provider(scope))
                    != crate::accounts::provider(agent)
            {
                continue;
            }
            for model in &agent.models {
                let model_fam = model.family.as_deref().unwrap_or(model.id.as_str());
                if !model_fam.eq_ignore_ascii_case(fam) {
                    continue;
                }
                let direct_match = model
                    .version
                    .as_deref()
                    .is_some_and(|mv| mv.eq_ignore_ascii_case(ver))
                    || model.id.to_ascii_lowercase().ends_with(&dashed_ver);
                if direct_match {
                    matches.push((CandidateId::new(&agent.name, &model.id), None));
                } else if let Some(mv) = model.versions.iter().find(|mv| {
                    mv.api_model.eq_ignore_ascii_case(ver)
                        || mv.api_model.to_ascii_lowercase().ends_with(&dashed_ver)
                }) {
                    matches.push((
                        CandidateId::new(&agent.name, &model.id),
                        Some(mv.api_model.clone()),
                    ));
                }
            }
        }

        let views = shared.eligible_views_revivable(&RequiredCaps::default(), class);
        let seat_order = |v: &CandidateView| {
            let priority = all_agents
                .iter()
                .find(|a| a.name == v.id.agent)
                .and_then(|a| a.account_priority)
                .unwrap_or(u32::MAX);
            (priority, v.config_index)
        };
        if let Some(best_view) = views
            .iter()
            .filter(|v| matches.iter().any(|(cid, _)| cid == &v.id))
            .max_by(|a, b| {
                a.quality
                    .partial_cmp(&b.quality)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| seat_order(b).cmp(&seat_order(a)))
            })
            && let Some(found) = matches.iter().find(|(cid, _)| cid == &best_view.id)
        {
            return Some(found.clone());
        }
        return matches
            .into_iter()
            .find(|(cid, _)| shared.candidate_runtime(cid).is_some());
    }

    None
}

fn active_selection(
    shared: &Arc<Shared>,
    sid: &str,
) -> (Option<CandidateId>, Option<String>, Option<EffortLevel>) {
    shared
        .with_session(sid, |s| {
            let cand = s
                .pending_switch
                .as_ref()
                .map(|sw| sw.target.clone())
                .or_else(|| s.pin.as_ref().map(|p| p.candidate.clone()))
                .or_else(|| s.candidate_override.clone());
            (cand, s.version_request.clone(), s.effort_request)
        })
        .unwrap_or((None, None, None))
}

fn effective_session_model(shared: &Arc<Shared>, sid: &str) -> Option<CandidateId> {
    let (active, _, _) = active_selection(shared, sid);
    if active.is_some() {
        return active;
    }
    let class = shared
        .with_session(sid, |s| s.task_class.unwrap_or(TaskClass::CodingGeneral))
        .unwrap_or(TaskClass::CodingGeneral);
    shared
        .eligible_views_revivable(&RequiredCaps::default(), class)
        .into_iter()
        .max_by(|a, b| {
            a.quality
                .partial_cmp(&b.quality)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|v| v.id)
}

fn effort_choices_for_session(shared: &Arc<Shared>, sid: &str) -> Vec<EffortLevel> {
    let mut out = vec![EffortLevel::Auto];
    if let Some(cand) = effective_session_model(shared, sid) {
        let scores = shared.scores_for(sid, &cand);
        for level in &scores.effort_levels {
            if *level != EffortLevel::Auto && !out.contains(level) {
                out.push(*level);
            }
        }
    }
    if out.len() == 1 {
        out.extend(
            EffortLevel::ALL
                .into_iter()
                .filter(|l| *l != EffortLevel::Auto),
        );
    }
    out
}

fn ordered_accounts(shared: &Arc<Shared>) -> Vec<AgentConfig> {
    let mut list: Vec<(usize, AgentConfig, String)> = shared
        .agent_configs()
        .into_iter()
        .filter(|a| !a.account_disabled && crate::accounts::is_registered(a))
        .enumerate()
        .map(|(idx, agent)| {
            let p = crate::accounts::provider(&agent)
                .unwrap_or("other")
                .to_string();
            (idx, agent, p)
        })
        .collect();
    list.sort_by(|(li, la, lp), (ri, ra, rp)| {
        provider_rank(lp)
            .cmp(&provider_rank(rp))
            .then_with(|| lp.cmp(rp))
            .then_with(|| {
                la.account_priority
                    .unwrap_or(u32::MAX)
                    .cmp(&ra.account_priority.unwrap_or(u32::MAX))
            })
            .then_with(|| la.name.cmp(&ra.name))
            .then_with(|| li.cmp(ri))
    });
    list.into_iter().map(|(_, a, _)| a).collect()
}

fn provider_rank(provider: &str) -> u8 {
    match provider {
        "claude" => 0,
        "codex" => 1,
        "grok" => 2,
        "kimi" => 3,
        "gemini" => 4,
        _ => 5,
    }
}

fn account_display(agent: &AgentConfig) -> String {
    let provider = crate::accounts::provider(agent).unwrap_or("account");
    let label = crate::accounts::account_label(agent);
    format!("{provider}: {label}")
}

/// An account's `/model` row, read from the same status the goose header draws: its plan, whether
/// routing has cordoned it, and its usage as `(29%/97%)`.
struct AccountRow {
    plan: Option<String>,
    unavailable: bool,
    usage: Option<String>,
}

fn account_rows(shared: &Arc<Shared>) -> HashMap<String, AccountRow> {
    let status = crate::account_usage::status(&shared.cfg);
    status["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry["id"].as_str()?.to_string();
            let routing = &entry["routing"];
            let unavailable = routing["available"] == false;
            let row = AccountRow {
                plan: entry["plan"].as_str().map(str::to_string),
                unavailable,
                usage: usage_figures(entry).map(|figures| format!("({figures})")),
            };
            Some((id, row))
        })
        .collect()
}

fn usage_figures(entry: &Value) -> Option<String> {
    let window = entry["usage"]["windows"]
        .as_array()?
        .iter()
        .filter(|w| {
            w["scope"].is_null()
                && w["id"] != "weekly_scoped"
                && w["percent"].as_i64().is_some_and(|p| p >= 0)
                && matches!(w["reserveKind"].as_str(), Some("session" | "weekly"))
        })
        .max_by_key(|w| {
            (
                w["reserveKind"] == "session",
                w["percent"].as_i64().unwrap_or_default(),
            )
        })?;
    let percent = window["percent"].as_i64()?;
    let reserve = match window["reserveKind"].as_str() {
        Some("session") => entry["reserveCapacity"]["session"].as_f64(),
        _ => entry["reserveCapacity"]["weekly"].as_f64(),
    };
    Some(
        match reserve.filter(|r| r.is_finite() && *r > 0.0 && *r <= 100.0) {
            Some(reserve) => format!("{percent}%/{}%", 100.0 - reserve),
            None => format!("{percent}%"),
        },
    )
}

fn families_for_agent(agent: &AgentConfig) -> Vec<String> {
    let mut seen: Vec<(String, u32, usize)> = Vec::new();
    for (idx, model) in agent.models.iter().enumerate() {
        let fam = model.family.clone().unwrap_or_else(|| model.id.clone());
        if let Some(entry) = seen
            .iter_mut()
            .find(|(f, _, _)| f.eq_ignore_ascii_case(&fam))
        {
            entry.1 = entry.1.max(model.cost_rank);
        } else {
            seen.push((fam, model.cost_rank, idx));
        }
    }
    seen.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
    seen.into_iter().map(|(f, _, _)| f).collect()
}

fn versions_for_family(agent: &AgentConfig, family: &str) -> Vec<VersionChoice> {
    let mut choices = Vec::new();
    for model in &agent.models {
        let model_fam = model.family.as_deref().unwrap_or(model.id.as_str());
        if !model_fam.eq_ignore_ascii_case(family) {
            continue;
        }
        let mut label = match model.version.as_deref().filter(|v| !v.is_empty()) {
            Some(ver) => format!("{family} {ver}"),
            None => model
                .display_name
                .clone()
                .unwrap_or_else(|| model.id.clone()),
        };
        if model.provisional.is_some() {
            label.push_str(" (provisional)");
        }
        let candidate = CandidateId::new(&agent.name, &model.id);
        choices.push(VersionChoice {
            label,
            candidate: candidate.clone(),
            version_request: None,
        });
        for extra in &model.versions {
            if agent.models.iter().any(|m| m.id == extra.api_model) {
                continue;
            }
            choices.push(VersionChoice {
                label: format!("{family} ({})", extra.api_model),
                candidate: candidate.clone(),
                version_request: Some(extra.api_model.clone()),
            });
        }
    }
    choices
}

fn describe_candidate(
    shared: &Arc<Shared>,
    candidate: &CandidateId,
    version_request: Option<&str>,
) -> String {
    let agents = shared.agent_configs();
    let Some(agent) = agents.iter().find(|a| a.name == candidate.agent) else {
        return candidate.to_string();
    };
    let account = account_display(agent);
    let Some(model) = agent.models.iter().find(|m| m.id == candidate.model) else {
        return format!("{account} · {}", candidate.model);
    };
    let model_part = if let Some(req_ver) = version_request {
        let fam = model.family.as_deref().unwrap_or(model.id.as_str());
        format!("{fam} ({req_ver})")
    } else if let (Some(fam), Some(ver)) = (
        model.family.as_deref(),
        model.version.as_deref().filter(|v| !v.is_empty()),
    ) {
        format!("{fam} {ver}")
    } else {
        model
            .display_name
            .clone()
            .unwrap_or_else(|| model.id.clone())
    };
    format!("{account} · {model_part}")
}

/// The company an account belongs to, as `/model` groups it: claude, codex, gemini, and so on.
fn company_of(agent: &AgentConfig) -> String {
    crate::accounts::provider(agent)
        .unwrap_or("account")
        .to_string()
}
