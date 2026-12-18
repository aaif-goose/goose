//! Router-owned login menus, account configuration, and ordered selection.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::Responder;
use agent_client_protocol::schema::v1::{
    AvailableCommand, AvailableCommandsUpdate, ContentBlock, ContentChunk,
    CreateElicitationRequest, ElicitationAction, ElicitationContentValue, ElicitationFormMode,
    ElicitationSchema, ElicitationSessionScope, EnumOption, Error as AcpError,
    IntegerPropertySchema, PromptRequest, PromptResponse, SessionNotification, SessionUpdate,
    StopReason, StringPropertySchema,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::account_scope::{Paths, Scope};
use crate::candidate::CandidateId;
use crate::config::{AgentConfig, Config, EnvVarConfig, UsageSourceConfig};
use crate::session::{CandidateRuntime, CandidateStatus, Shared, TargetRuntime};
use crate::strategies::CandidateView;

const PROVIDERS: [&str; 5] = ["claude", "codex", "grok", "kimi", "gemini"];
pub const SUPPORTED_PROVIDERS: [&str; 5] = PROVIDERS;

pub fn is_registered(agent: &AgentConfig) -> bool {
    registered(agent)
}

pub fn advertise(shared: &Arc<Shared>, sid: &str) {
    if let Some(cx) = shared.upstream() {
        let commands = vec![
            AvailableCommand::new("login", "Manage provider accounts"),
            AvailableCommand::new("usage", "Show cached usage for every account"),
            AvailableCommand::new("mcp", "Manage the router's MCP server sign-ins"),
            AvailableCommand::new("model", "Select or switch the session model"),
            AvailableCommand::new("effort", "Select reasoning effort for the session model"),
        ];
        let _ = cx.send_notification(SessionNotification::new(
            sid.to_string(),
            SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands)),
        ));
    }
}

pub(crate) fn merge_commands(
    message: agent_client_protocol::UntypedMessage,
) -> Result<agent_client_protocol::UntypedMessage, AcpError> {
    if message.method() != "session/update"
        || message
            .params()
            .pointer("/update/sessionUpdate")
            .and_then(Value::as_str)
            != Some("available_commands_update")
    {
        return Ok(message);
    }
    let mut params = message.params().clone();
    if let Some(commands) = params
        .pointer_mut("/update/availableCommands")
        .and_then(Value::as_array_mut)
    {
        commands.retain(|c| {
            !matches!(
                c.get("name").and_then(Value::as_str),
                Some("login" | "usage" | "mcp" | "model" | "effort")
            )
        });
        commands.extend([
            serde_json::json!({"name":"login", "description":"Manage provider accounts"}),
            serde_json::json!({"name":"usage", "description":"Show cached usage for every account"}),
            serde_json::json!({"name":"mcp", "description":"Manage the router's MCP server sign-ins"}),
            serde_json::json!({"name":"model", "description":"Select or switch the session model"}),
            serde_json::json!({"name":"effort", "description":"Select reasoning effort for the session model"}),
        ]);
    }
    agent_client_protocol::UntypedMessage::new(message.method(), params)
}

pub fn provider(agent: &AgentConfig) -> Option<&'static str> {
    match agent.usage_source {
        Some(UsageSourceConfig::AnthropicOauth) => Some("claude"),
        Some(UsageSourceConfig::CodexRollout) => Some("codex"),
        Some(UsageSourceConfig::AntigravityUsage) => Some("gemini"),
        Some(UsageSourceConfig::GrokBilling) => Some("grok"),
        _ => PROVIDERS
            .into_iter()
            .find(|p| {
                agent
                    .name
                    .split('@')
                    .next()
                    .map(crate::presets::canonical_provider)
                    == Some(p)
            })
            .or_else(
                || match Path::new(&agent.command.command).file_name()?.to_str()? {
                    "claude-agent-acp" | "claude-acp" => Some("claude"),
                    "codex-acp" => Some("codex"),
                    "grok" => Some("grok"),
                    "kimi" => Some("kimi"),
                    "agy" => Some("gemini"),
                    _ => None,
                },
            ),
    }
}

fn directory(agent: &AgentConfig) -> Option<PathBuf> {
    crate::credentials::directory(agent)
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub fn identity(agent: &AgentConfig) -> (String, Option<String>) {
    let fallback = agent.name.clone();
    let Some(dir) = directory(agent) else {
        return (fallback, None);
    };
    match provider(agent) {
        Some("claude") => {
            let meta = read_json(&dir.join(".claude.json")).or_else(|| {
                let home = agent.env_var("HOME")?;
                (dir == Path::new(&home).join(".claude"))
                    .then(|| read_json(&Path::new(&home).join(".claude.json")))
                    .flatten()
            });
            let creds = read_json(&dir.join(".credentials.json"));
            let label = meta
                .as_ref()
                .and_then(|v| v.pointer("/oauthAccount/emailAddress"))
                .and_then(Value::as_str)
                .unwrap_or(&fallback)
                .to_string();
            let plan = creds
                .as_ref()
                .and_then(|v| {
                    // Subscription ownership is the plan shown to the user.
                    // A Team account can still carry a Max-shaped rate tier.
                    v.pointer("/claudeAiOauth/subscriptionType")
                        .or_else(|| v.pointer("/claudeAiOauth/rateLimitTier"))
                })
                .and_then(Value::as_str)
                .map(|plan| plan_label("claude", plan));
            (label, plan)
        }
        Some("codex") => {
            let auth = read_json(&dir.join("auth.json"));
            // ID token claims are metadata only; they are never printed whole.
            let claims = auth
                .as_ref()
                .and_then(|v| v.pointer("/tokens/id_token"))
                .and_then(Value::as_str)
                .and_then(jwt_claims);
            let label = claims
                .as_ref()
                .and_then(|v| v.get("email"))
                .or_else(|| auth.as_ref().and_then(|v| v.get("email")))
                .and_then(Value::as_str)
                .unwrap_or(&fallback)
                .to_string();
            let plan = claims
                .as_ref()
                .and_then(|v| v.get("https://api.openai.com/auth"))
                .and_then(|v| v.get("chatgpt_plan_type"))
                .or_else(|| auth.as_ref().and_then(|v| v.get("plan_type")))
                .and_then(Value::as_str)
                .map(|plan| plan_label("codex", plan));
            (label, plan)
        }
        Some("grok") => {
            let auth = read_json(&dir.join("auth.json"));
            (
                auth.as_ref()
                    .and_then(crate::credentials::grok_auth)
                    .and_then(|v| v.get("email"))
                    .and_then(Value::as_str)
                    .unwrap_or(&fallback)
                    .to_string(),
                agent.account_plan.clone(),
            )
        }
        Some("gemini") => (
            read_json(&dir.join("antigravity-cli/antigravity-oauth-token"))
                .as_ref()
                .and_then(|v| v.get("id_token_email"))
                .and_then(Value::as_str)
                .unwrap_or(&fallback)
                .to_string(),
            agent.account_plan.clone(),
        ),
        _ => (fallback, agent.account_plan.clone()),
    }
}

/// The provider login an account is signed in as, as an opaque key: two
/// entries with the same key are one account, however many directories the
/// router keeps for it. The key is `<provider>:<sha256>` over the login's
/// stable metadata: its subject (the provider's user or principal id where
/// its metadata records one, else the email), plus the workspace or
/// organization where the provider has one (one email can hold a personal
/// and a Team seat). Only an account that names its own credential directory
/// has a key; a seat on the CLI's shared default, a provider without identity
/// metadata, or an unreadable login is `None` and never groups with another.
pub(crate) fn login_key(agent: &AgentConfig) -> Option<String> {
    let p = provider(agent)?;
    let variable = directory_variable(p);
    if !agent
        .command
        .env
        .iter()
        .any(|v| v.name == variable && !v.value.is_empty())
    {
        return None;
    }
    let dir = directory(agent)?;
    let parts: Vec<String> = match p {
        "claude" => {
            let meta = read_json(&dir.join(".claude.json"))?;
            let account = meta.get("oauthAccount")?;
            let subject = account
                .get("accountUuid")
                .or_else(|| account.get("emailAddress"))
                .and_then(Value::as_str)?;
            let org = account.get("organizationUuid").and_then(Value::as_str);
            vec![subject.into(), org.unwrap_or_default().into()]
        }
        "codex" => {
            let auth = read_json(&dir.join("auth.json"))?;
            let claims = auth
                .pointer("/tokens/id_token")
                .and_then(Value::as_str)
                .and_then(jwt_claims);
            let subject = claims
                .as_ref()
                .and_then(|v| v.get("sub").or_else(|| v.get("email")))
                .or_else(|| auth.get("email"))
                .and_then(Value::as_str)?;
            let workspace = claims
                .as_ref()
                .and_then(|v| v.get("https://api.openai.com/auth"))
                .and_then(|v| v.get("chatgpt_account_id"))
                .and_then(Value::as_str);
            vec![subject.into(), workspace.unwrap_or_default().into()]
        }
        "grok" => {
            let auth = read_json(&dir.join("auth.json"))?;
            // Grok keys a current login by issuer and principal id. A team
            // principal is shared by every member of the team, so the
            // signed-in user tells one member's login from another's.
            let login = crate::credentials::grok_auth(&auth);
            let subject = crate::credentials::grok_principal(&auth).or_else(|| {
                login?
                    .get("email")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })?;
            let user = login
                .and_then(|l| l.get("user_id"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            vec![subject, user.into()]
        }
        "gemini" => {
            let token = read_json(&dir.join("antigravity-cli/antigravity-oauth-token"))?;
            vec![token.get("id_token_email").and_then(Value::as_str)?.into()]
        }
        _ => return None,
    };
    let subject = parts[0].trim().to_ascii_lowercase();
    if subject.is_empty() {
        return None;
    }
    let mut material = subject;
    for part in &parts[1..] {
        material.push('\n');
        material.push_str(part.trim());
    }
    Some(format!(
        "{p}:{}",
        crate::usage_cache::fingerprint(&material)
    ))
}

/// Registered accounts that are the same provider login as `agent`, `agent`
/// excluded, in drain order.
fn same_login_accounts(shared: &Arc<Shared>, agent: &AgentConfig) -> Vec<AgentConfig> {
    let (Some(p), Some(key)) = (provider(agent), login_key(agent)) else {
        return Vec::new();
    };
    accounts(shared, p)
        .into_iter()
        .filter(|a| a.name != agent.name && login_key(a).as_deref() == Some(key.as_str()))
        .collect()
}

/// `(survivor, duplicate)` account names: registered accounts signed in as one
/// login (`key`) from distinct directories, serving the same models. The
/// survivor of each login is its first account in drain order
/// (`account_priority`, then configuration order). Entries that share one
/// directory are one seat already and are left alone.
fn same_login_duplicates(
    agents: &[AgentConfig],
    key: impl Fn(&AgentConfig) -> Option<String>,
) -> Vec<(String, String)> {
    let mut order: Vec<(usize, &AgentConfig, String)> = agents
        .iter()
        .enumerate()
        .filter(|(_, a)| registered(a))
        .filter_map(|(i, a)| Some((i, a, key(a)?)))
        .collect();
    order.sort_by_key(|(i, a, _)| (a.account_priority.unwrap_or(u32::MAX), *i));
    fn models(agent: &AgentConfig) -> Vec<&str> {
        let mut ids: Vec<&str> = agent.models.iter().map(|m| m.id.as_str()).collect();
        ids.sort_unstable();
        ids
    }
    let mut survivors: Vec<(&AgentConfig, &str)> = Vec::new();
    let mut duplicates = Vec::new();
    for (_, agent, login) in &order {
        let agent: &AgentConfig = agent;
        let survivor = survivors.iter().find(|(s, k)| {
            *k == login.as_str() && directory(s) != directory(agent) && models(s) == models(agent)
        });
        match survivor {
            Some((s, _)) => duplicates.push((s.name.clone(), agent.name.clone())),
            None => survivors.push((agent, login.as_str())),
        }
    }
    duplicates
}

/// One login is one account wherever accounts are listed, counted or routed:
/// drop every same-login duplicate (`same_login_duplicates`) from a loaded
/// configuration. The router's next start folds it into its survivor on disk
/// (`merge_same_login_accounts`).
pub(crate) fn collapse_same_logins(cfg: &mut Config) {
    let duplicates = same_login_duplicates(&cfg.agents, login_key);
    if duplicates.is_empty() {
        return;
    }
    cfg.agents
        .retain(|a| !duplicates.iter().any(|(_, dup)| dup == &a.name));
}

/// When `agent`'s login files last changed: a refresh rewrites them, so the
/// newest is the freshest credential of a login.
fn credential_modified(agent: &AgentConfig) -> Option<std::time::SystemTime> {
    let dir = directory(agent)?;
    credential_entries(provider(agent)?)
        .iter()
        .filter_map(|name| std::fs::metadata(dir.join(name)).ok()?.modified().ok())
        .max()
}

/// Replace the login files in `to` with those in `from`, each swapped in
/// whole (copied beside, then renamed), so `to` always holds a complete login.
fn replace_login(provider: &str, from: &Path, to: &Path) -> Result<(), String> {
    for name in credential_entries(provider) {
        let source = from.join(name);
        if std::fs::symlink_metadata(&source).is_err() {
            continue;
        }
        let target = to.join(name);
        if let Some(parent) = target.parent().filter(|p| *p != to) {
            crate::local_state::private_dir(parent)
                .map_err(|e| format!("cannot create the directory for {name}: {e}"))?;
        }
        let staged = target.with_file_name(format!(
            ".{}.login-{}",
            target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("login"),
            uuid::Uuid::new_v4().simple()
        ));
        if let Err(e) = copy_private(&source, &staged) {
            remove_entry(&staged);
            return Err(format!("cannot copy {name}: {e}"));
        }
        if let Err(e) = std::fs::rename(&staged, &target) {
            remove_entry(&staged);
            return Err(format!("cannot replace {name}: {e}"));
        }
    }
    Ok(())
}

/// A sign-in that turned out to be an account already connected updates that
/// account: its login files take the new sign-in's.
fn update_existing_login(added: &AgentConfig, existing: &AgentConfig) -> Result<(), String> {
    let p = provider(existing).ok_or("Unknown provider")?;
    let (Some(from), Some(to)) = (directory(added), directory(existing)) else {
        return Err(format!("{} has no login directory", existing.name));
    };
    replace_login(p, &from, &to)
}

/// When a just-completed Add Account sign-in is a login already connected for
/// its provider: that account, after it took the new sign-in's credential.
/// `None` when the sign-in is a new login.
fn fold_into_existing(
    shared: &Arc<Shared>,
    added: &AgentConfig,
) -> Option<Result<AgentConfig, String>> {
    let existing = same_login_accounts(shared, added).into_iter().next()?;
    Some(update_existing_login(added, &existing).map(|()| existing))
}

/// Fold same-login duplicates in the configuration file into one account
/// each: the survivor (`same_login_duplicates`) takes the newest credential
/// of the login, every exact `<duplicate>/<model>` reference points at it,
/// the duplicate entries are removed, and the configuration is saved under
/// the accounts lock. Only after the save are the duplicates' own router
/// account directories removed, so the surviving login is never lost.
///
/// A duplicate inherited from another file, or declared in an `accounts:`
/// list, stays in its file; it is still hidden when the configuration loads
/// (`collapse_same_logins`). Returns one line per merged account.
pub fn merge_same_login_accounts(config_path: &Path) -> Result<Vec<String>, String> {
    let Ok(_lock) = ConfigLock::acquire(config_path.to_path_buf()) else {
        return Ok(vec![
            "same-login accounts: configuration busy; retried at the next start".into(),
        ]);
    };
    let Some(raw) = crate::project_config::read(config_path)? else {
        if crate::project_config::is_default_user_path(config_path) {
            return Ok(Vec::new());
        }
        return Err("Missing router configuration".into());
    };
    let inherited = crate::project_config::inherited_names(config_path)?;
    let cfg = Config::from_yaml(&raw).map_err(|e| e.to_string())?;
    let mut document: Value = serde_yaml::from_str(&raw).map_err(|e| e.to_string())?;
    let mut report = Vec::new();
    let mut merged: Vec<(String, String)> = Vec::new();
    let mut retired: Vec<PathBuf> = Vec::new();
    let find = |name: &str| cfg.agents.iter().find(|a| a.name == name);
    for (survivor, duplicate) in same_login_duplicates(&cfg.agents, login_key) {
        let (Some(keep), Some(old)) = (find(&survivor), find(&duplicate)) else {
            continue;
        };
        if inherited.contains(&duplicate) {
            continue;
        }
        let Some(entries) = document.get_mut("agents").and_then(Value::as_array_mut) else {
            break;
        };
        let Some(index) = entries.iter().position(|e| {
            e.get("name").and_then(Value::as_str) == Some(duplicate.as_str())
                && e.get("accounts").is_none()
        }) else {
            continue;
        };
        let (Some(p), Some(from), Some(to)) = (provider(old), directory(old), directory(keep))
        else {
            continue;
        };
        if credential_modified(old) > credential_modified(keep)
            && let Err(why) = replace_login(p, &from, &to)
        {
            report.push(format!("{duplicate}: kept beside {survivor} ({why})"));
            continue;
        }
        entries.remove(index);
        // Only a directory the router created for this account is removed.
        if let Some(home) = old.env_var("HOME") {
            let home = PathBuf::from(&home);
            for candidate in [
                home.join(".config/kory/accounts").join(&duplicate),
                home.join(".config/router-acp/accounts").join(&duplicate),
            ] {
                if candidate.canonicalize().ok().as_ref() == Some(&from) {
                    retired.push(candidate);
                    break;
                }
            }
        }
        report.push(format!(
            "{duplicate}: same login as {survivor}; merged into {survivor}"
        ));
        merged.push((duplicate, survivor));
    }
    if merged.is_empty() {
        return Ok(report);
    }
    rename_candidate_references(&mut document, &merged);
    save_document(config_path, &document)
        .map_err(|e| format!("same-login accounts were not merged: {e}"))?;
    retired.iter().for_each(|dir| remove_entry(dir));
    Ok(report)
}

fn plan_label(provider: &str, plan: &str) -> String {
    let lower = plan.to_ascii_lowercase();
    if provider == "claude" && lower.contains("max") {
        return if lower.contains("20x") {
            "Personal 20x Max"
        } else if lower.contains("5x") {
            "Personal 5x Max"
        } else {
            "Personal Max"
        }
        .to_string();
    }
    match lower.as_str() {
        "pro" => {
            if provider == "claude" {
                "Personal Pro"
            } else {
                "Pro"
            }
        }
        "plus" => "Plus",
        "team" | "default_claude_team" => "Team",
        "enterprise" | "default_claude_enterprise" => "Enterprise",
        "business" => "Business",
        "free" => "Free",
        "edu" => "Edu",
        _ => plan,
    }
    .to_string()
}

pub(crate) fn jwt_claims(token: &str) -> Option<Value> {
    // JWT payloads use base64url. No validation is implied by this label read.
    let encoded = token.split('.').nth(1)?;
    let mut bits = 0u32;
    let mut count = 0;
    let mut bytes = Vec::new();
    for c in encoded.bytes().take_while(|c| *c != b'=') {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
        }
    }
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn registered(agent: &AgentConfig) -> bool {
    // Membership is configuration, never the presence of an OAuth token.
    // Provider logout can delete its credential file without deleting a login.
    !agent.account_disabled && provider(agent).is_some()
}

pub(crate) fn routing_disabled(agent: &AgentConfig) -> bool {
    agent.account_disabled
        || agent.reserve_capacity.weekly >= 100.0
        || agent.reserve_capacity.session >= 100.0
}

fn accounts(shared: &Arc<Shared>, group: &str) -> Vec<AgentConfig> {
    let mut agents: Vec<_> = shared
        .agent_configs()
        .into_iter()
        .filter(|a| provider(a) == Some(group) && registered(a))
        .collect();
    agents.sort_by_key(|a| a.account_priority.unwrap_or(u32::MAX));
    agents
}

/// Account order is an eligibility gate, before any strategy's utility math.
/// An explicit account pick may override order, while cordons still apply.
///
/// `collapse_priority` keeps only the lowest `account_priority` in each
/// provider group. First-match passes `false`: a process-id spread has to see
/// every healthy sibling. Included-plan seats still outrank paid overage
/// either way. Auto routing and best-quality routes pass `true`.
pub fn prioritize(
    views: &mut Vec<CandidateView>,
    agents: &[AgentConfig],
    admit: Option<&CandidateId>,
    collapse_priority: bool,
) {
    let group = |agent: &AgentConfig| {
        provider(agent)
            .unwrap_or_else(|| agent.name.split('@').next().unwrap())
            .to_string()
    };
    // Spend included capacity across accounts before using paid overage.
    let included: Vec<_> = views
        .iter()
        .filter(|v| v.plan_headroom.is_some_and(|p| p > 0.0))
        .filter_map(|v| agents.iter().find(|a| a.name == v.id.agent).map(group))
        .collect();
    views.retain(|v| {
        admit == Some(&v.id)
            || !v.on_overage
            || !agents
                .iter()
                .find(|a| a.name == v.id.agent)
                .is_some_and(|a| included.contains(&group(a)))
    });
    if !collapse_priority {
        return;
    }
    let mut first: HashMap<String, u32> = HashMap::new();
    for agent in agents {
        if let Some(priority) = agent.account_priority
            && views.iter().any(|v| v.id.agent == agent.name)
        {
            first
                .entry(group(agent))
                .and_modify(|p| *p = (*p).min(priority))
                .or_insert(priority);
        }
    }
    views.retain(|v| {
        if admit == Some(&v.id) {
            return true;
        }
        let Some(agent) = agents.iter().find(|a| a.name == v.id.agent) else {
            return true;
        };
        agent
            .account_priority
            .is_none_or(|p| first.get(&group(agent)) == Some(&p))
    });
}

#[derive(Clone, Debug)]
pub enum Menu {
    Providers,
    Provider(String, Vec<String>),
    Account(String),
    AddScope(String),
    Scope(String),
    Priority(String),
    Reserve(String, Scope),
    ReserveWindow(String, Scope, ReserveWindow),
    Delete(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReserveWindow {
    Weekly,
    Session,
}

impl ReserveWindow {
    pub(crate) fn label(self) -> &'static str {
        match self {
            ReserveWindow::Weekly => "weekly",
            ReserveWindow::Session => "session",
        }
    }
}

/// After a System-scope reserve write, the warning to show when this router
/// reads a project overlay that keeps its own value for that window, so the
/// write changed nothing the router uses. `None` when the edit took effect.
fn shadowed_system_reserve(
    shared: &Arc<Shared>,
    name: &str,
    scope: Scope,
    window: ReserveWindow,
    written: i64,
) -> Option<String> {
    if scope != Scope::System {
        return None;
    }
    let active = shared.runtime_config();
    let path = active.source_path.clone()?;
    if !crate::project_config::is_project(&path) {
        return None;
    }
    let reserve = &active
        .agents
        .iter()
        .find(|a| a.name == name)?
        .reserve_capacity;
    let effective = match window {
        ReserveWindow::Weekly => reserve.weekly,
        ReserveWindow::Session => reserve.session,
    };
    shadowed_note(effective, written, window, &path)
}

fn shadowed_note(
    effective: f64,
    written: i64,
    window: ReserveWindow,
    path: &Path,
) -> Option<String> {
    ((effective - written as f64).abs() > f64::EPSILON).then(|| {
        format!(
            "This router reads the project overlay {}, which keeps a {} reserve of {effective}%; \
             that value still governs here. Set it under {PROJECT_RESERVE}, or choose /system \
             there to drop the override.",
            path.display(),
            window.label()
        )
    })
}

const RELOGIN: &str = "Re-login";
const SET_PRIORITY: &str = "Set priority";
const SYSTEM_RESERVE: &str = "Reserve Capacity (System)";
const PROJECT_RESERVE: &str = "Reserve Capacity (Project)";
const SET_SCOPE: &str = "Change account scope";
const DELETE: &str = "Delete account";
const BACK: &str = "Back";

fn account_options(_agent: &AgentConfig) -> Vec<String> {
    // Re-login and Delete keep their original numbers (1 and 2).
    let mut options = vec![
        RELOGIN.to_string(),
        DELETE.to_string(),
        SET_PRIORITY.to_string(),
    ];
    // 100% disables even providers that do not report numeric usage.
    options.extend([
        SYSTEM_RESERVE.into(),
        PROJECT_RESERVE.into(),
        SET_SCOPE.into(),
    ]);
    options.push(BACK.to_string());
    options
}

pub(crate) fn account_label(agent: &AgentConfig) -> String {
    let (label, plan) = identity(agent);
    plan.map(|p| format!("{label} ({p})")).unwrap_or(label)
}

fn provider_menu(shared: &Arc<Shared>, p: &str) -> Menu {
    Menu::Provider(
        p.to_string(),
        accounts(shared, p).into_iter().map(|a| a.name).collect(),
    )
}

#[derive(Clone, Debug)]
enum LoginStatus {
    Pending,
    Browser(String),
    Success(String),
    Error(String),
}

#[derive(Clone)]
pub struct LoginFlow {
    provider: &'static str,
    input: tokio::sync::mpsc::Sender<String>,
    cancel: CancellationToken,
    status: Arc<Mutex<LoginStatus>>,
    changed: Arc<tokio::sync::Notify>,
}

impl LoginFlow {
    fn set(&self, status: LoginStatus) {
        *self.status.lock().unwrap() = status;
        self.changed.notify_one();
    }
}

/// The user's typed text when the prompt is text only. goose adds its
/// `<turn-context>…</turn-context>` preamble as a second text block (or inside
/// the first), so that span is dropped before a command is recognized.
fn text(prompt: &[ContentBlock]) -> Option<String> {
    let mut typed = String::new();
    for block in prompt {
        let ContentBlock::Text(t) = block else {
            return None;
        };
        typed.push_str(&without_turn_context(&t.text));
        typed.push('\n');
    }
    Some(typed.trim().to_string())
}

/// The opening of goose's history memo: the prior conversation, replayed as its
/// own block ahead of what was typed when a new provider session starts.
pub(crate) const GOOSE_HISTORY_MEMO: &str =
    "Conversation context from goose before this ACP provider session was created:";

pub(crate) fn without_turn_context(text: &str) -> String {
    // goose's history memo, sent as its own block ahead of what was typed.
    if text.starts_with(GOOSE_HISTORY_MEMO) {
        return String::new();
    }
    const OPEN: &str = "<turn-context>";
    const CLOSE: &str = "</turn-context>";
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        match rest[start..].find(CLOSE) {
            Some(end) => rest = &rest[start + end + CLOSE.len()..],
            None => return out,
        }
    }
    out.push_str(rest);
    out.replace(crate::planner_preempt::INTERRUPTED_TOOLS_NOTE, "")
}

pub fn intercepts(shared: &Arc<Shared>, sid: &str, prompt: &[ContentBlock]) -> bool {
    let Some(text) = text(prompt) else {
        return false;
    };
    if text == "/usage" || text == "/login" || text.starts_with("/login ") {
        shared.mcp_menus.lock().unwrap().remove(sid);
        crate::model_menu::cancel(shared, sid);
        return true;
    }
    if crate::model_menu::intercepts(shared, sid, &text) {
        shared.account_menus.lock().unwrap().remove(sid);
        shared.mcp_menus.lock().unwrap().remove(sid);
        return true;
    }
    if crate::mcp_menu::intercepts(shared, sid, &text) {
        shared.account_menus.lock().unwrap().remove(sid);
        crate::model_menu::cancel(shared, sid);
        return true;
    }
    let mut menus = shared.account_menus.lock().unwrap();
    if menus.contains_key(sid) {
        if text.parse::<usize>().is_ok()
            || text == "/back"
            || text == "/cancel"
            || text == "/system"
        {
            return true;
        }
        menus.remove(sid);
    }
    false
}

pub fn cancel_login(shared: &Arc<Shared>, sid: &str) {
    crate::mcp_menu::cancel(shared, sid);
    crate::model_menu::cancel(shared, sid);
    if let Some(cancel) = shared.account_cancellations.lock().unwrap().get(sid) {
        cancel.cancel();
    }
    if let Some(flow) = shared.account_flows.lock().unwrap().remove(sid) {
        flow.cancel.cancel();
    }
    shared.account_menus.lock().unwrap().remove(sid);
}

pub fn cancel_all(shared: &Arc<Shared>) {
    for cancel in shared.account_cancellations.lock().unwrap().values() {
        cancel.cancel();
    }
    for flow in shared
        .account_flows
        .lock()
        .unwrap()
        .drain()
        .map(|(_, flow)| flow)
    {
        flow.cancel.cancel();
    }
    shared.account_menus.lock().unwrap().clear();
    shared.mcp_menus.lock().unwrap().clear();
    shared.model_menus.lock().unwrap().clear();
    for (_, pending) in shared.mcp_logins.lock().unwrap().drain() {
        pending.cancel();
    }
}

pub(crate) fn emit(shared: &Arc<Shared>, sid: &str, message: &str) {
    if let Some(cx) = shared.upstream() {
        let _ = cx.send_notification(SessionNotification::new(
            sid.to_string(),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(
                message.to_string(),
            ))),
        ));
    }
}

fn menu(shared: &Arc<Shared>, sid: &str, state: &Menu) -> (String, Vec<String>) {
    match state {
        Menu::Providers => (
            "Manage logins".into(),
            PROVIDERS
                .iter()
                .map(|p| {
                    let count = accounts(shared, p).len();
                    format!(
                        "{p} ({count} {})",
                        if count == 1 { "account" } else { "accounts" }
                    )
                })
                .chain(std::iter::once("MCP accounts".into()))
                .collect(),
        ),
        Menu::Provider(p, names) => {
            let agents = shared.agent_configs();
            let mut labels: Vec<_> = names
                .iter()
                .map(|name| {
                    agents
                        .iter()
                        .find(|a| &a.name == name)
                        .map(account_label)
                        .unwrap_or_else(|| "Account removed".into())
                })
                .collect();
            labels.extend(["Add Account".into(), "Back".into()]);
            (format!("{p}: accounts in priority order"), labels)
        }
        Menu::Account(name) => match shared.agent_configs().iter().find(|a| &a.name == name) {
            Some(a) => (
                format!(
                    "{}\nAccount scope: {}",
                    crate::account_usage::summarize_account(shared, a),
                    Paths::for_session(shared, sid)
                        .map(|p| p.scope(name).label())
                        .unwrap_or("Unavailable")
                ),
                account_options(a),
            ),
            None => ("Account was removed".into(), vec![BACK.into()]),
        },
        Menu::AddScope(provider) => (
            format!("Where should the new {provider} account be available?"),
            vec![
                "System-level account (all projects)".into(),
                "Project-level account (this project only)".into(),
                BACK.into(),
            ],
        ),
        Menu::Scope(name) => (
            format!(
                "Move {name} to which scope? Project moves remove system membership. Credentials are retained; other running routers pick up the change when restarted."
            ),
            vec![
                "System-level account (all projects)".into(),
                "Project-level account (this project only)".into(),
                BACK.into(),
            ],
        ),
        Menu::Priority(name) => {
            let group = account_group(shared, name);
            let agents = shared.agent_configs();
            let label = |n: &String| {
                agents
                    .iter()
                    .find(|a| &a.name == n)
                    .map(account_label)
                    .unwrap_or_else(|| n.clone())
            };
            let mut options: Vec<String> = group
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    if n == name {
                        format!("Position {} (current)", i + 1)
                    } else {
                        format!("Position {} (now {})", i + 1, label(n))
                    }
                })
                .collect();
            options.push(BACK.into());
            (
                format!(
                    "Move {} to which position? Position 1 is used first.",
                    label(name)
                ),
                options,
            )
        }
        Menu::Reserve(name, scope) => {
            let agent = shared.agent_configs().into_iter().find(|a| &a.name == name);
            let label = agent.as_ref().map(account_label).unwrap_or(name.clone());
            let reserve = Paths::for_session(shared, sid)
                .and_then(|p| p.reserve(name, *scope))
                .unwrap_or_default();
            (
                format!(
                    "Reserve Capacity ({}) for {label}: the share of each included-plan window kept \
                     unused. The router moves to another account at {}% weekly or {}% session usage.",
                    scope.label(),
                    100.0 - reserve.weekly,
                    100.0 - reserve.session
                ),
                vec![
                    format!("Weekly reserve ({}%)", reserve.weekly),
                    format!("Session reserve ({}%)", reserve.session),
                    BACK.into(),
                ],
            )
        }
        Menu::ReserveWindow(name, scope, window) => {
            let agent = shared.agent_configs().into_iter().find(|a| &a.name == name);
            let label = agent.as_ref().map(account_label).unwrap_or(name.clone());
            let current = Paths::for_session(shared, sid)
                .and_then(|p| p.reserve(name, *scope))
                .ok()
                .map(|reserve| match window {
                    ReserveWindow::Weekly => reserve.weekly,
                    ReserveWindow::Session => reserve.session,
                })
                .unwrap_or_default();
            (
                format!(
                    "Keep how much of {label}'s {} window unused? Enter an integer from 0 to 100 (currently {}).",
                    window.label(),
                    current
                ),
                Vec::new(),
            )
        }
        Menu::Delete(name) => (
            format!("Delete {name} from the router? Existing logouts keep accounts registered."),
            vec!["Keep account".into(), "Delete account".into()],
        ),
    }
}

pub(crate) async fn ask(
    shared: &Arc<Shared>,
    sid: &str,
    title: &str,
    options: &[String],
) -> Result<Option<String>, AcpError> {
    ask_described(shared, sid, title, options, &[]).await
}

/// `ask` with a hint per option (matched by position, empty for none), shown beside its label.
pub(crate) async fn ask_described(
    shared: &Arc<Shared>,
    sid: &str,
    title: &str,
    options: &[String],
    hints: &[String],
) -> Result<Option<String>, AcpError> {
    let mut property = StringPropertySchema::new().title(title.to_string());
    if !options.is_empty() {
        property = property.one_of(
            options
                .iter()
                .enumerate()
                .map(|(i, label)| {
                    let option = EnumOption::new((i + 1).to_string(), label.clone());
                    match hints.get(i).filter(|hint| !hint.is_empty()) {
                        Some(hint) => option.description(hint.clone()),
                        None => option,
                    }
                })
                .collect::<Vec<_>>(),
        );
    }
    let schema = ElicitationSchema::new().property("choice", property, true);
    let request = CreateElicitationRequest::new(
        ElicitationFormMode::new(ElicitationSessionScope::new(sid.to_string()), schema),
        title.to_string(),
    );
    let response = shared
        .upstream()
        .ok_or_else(AcpError::internal_error)?
        .send_request(request)
        .block_task()
        .await?;
    match response.action {
        ElicitationAction::Accept(answer) => Ok(answer
            .content
            .and_then(|v| v.get("choice").cloned())
            .and_then(|v| match v {
                ElicitationContentValue::String(s) => Some(s),
                _ => None,
            })),
        _ => Ok(None),
    }
}

/// The Claude code prompt. The field is optional so a blank Enter is an answer: a
/// client such as Kory declines a blank *required* field, and the router read that
/// decline as a cancel, which ended a login the browser had already completed.
/// `None` only for a cancel or decline; an accepted blank is `Some("")`.
async fn ask_code(
    shared: &Arc<Shared>,
    sid: &str,
    title: &str,
) -> Result<Option<String>, AcpError> {
    let property = StringPropertySchema::new().title(title.to_string());
    let schema = ElicitationSchema::new().property("choice", property, false);
    let request = CreateElicitationRequest::new(
        ElicitationFormMode::new(ElicitationSessionScope::new(sid.to_string()), schema),
        title.to_string(),
    );
    let response = shared
        .upstream()
        .ok_or_else(AcpError::internal_error)?
        .send_request(request)
        .block_task()
        .await?;
    Ok(match response.action {
        ElicitationAction::Accept(answer) => Some(
            answer
                .content
                .and_then(|v| v.get("choice").cloned())
                .and_then(|v| match v {
                    ElicitationContentValue::String(s) => Some(s),
                    _ => None,
                })
                .unwrap_or_default(),
        ),
        _ => None,
    })
}

async fn ask_reserve(
    shared: &Arc<Shared>,
    sid: &str,
    title: &str,
    current: f64,
) -> Result<Option<i64>, AcpError> {
    let schema = ElicitationSchema::new().property(
        "value",
        IntegerPropertySchema::new()
            .title(title.to_string())
            .description("Enter a reserve percentage from 0 to 100.")
            .minimum(0)
            .maximum(100)
            .default_value(current.clamp(0.0, 100.0).round() as i64),
        true,
    );
    let request = CreateElicitationRequest::new(
        ElicitationFormMode::new(ElicitationSessionScope::new(sid.to_string()), schema),
        title.to_string(),
    );
    let response = shared
        .upstream()
        .ok_or_else(AcpError::internal_error)?
        .send_request(request)
        .block_task()
        .await?;
    match response.action {
        ElicitationAction::Accept(answer) => Ok(answer
            .content
            .and_then(|v| v.get("value").cloned())
            .and_then(|v| match v {
                ElicitationContentValue::Integer(value) => Some(value),
                ElicitationContentValue::Number(value)
                    if value.is_finite() && value.fract() == 0.0 =>
                {
                    Some(value as i64)
                }
                ElicitationContentValue::String(value) => value.parse().ok(),
                _ => None,
            })),
        _ => Ok(None),
    }
}

pub async fn handle_prompt(
    shared: Arc<Shared>,
    sid: String,
    req: PromptRequest,
    responder: Responder<PromptResponse>,
) -> Result<(), AcpError> {
    let command = text(&req.prompt).unwrap_or_default();
    let cancel = responder.cancellation();
    let menu_cancel = CancellationToken::new();
    shared
        .account_cancellations
        .lock()
        .unwrap()
        .insert(sid.clone(), menu_cancel.clone());
    let result = tokio::select! {
        result = handle(&shared, &sid, &command) => result,
        () = async { tokio::select! { () = cancel.cancelled() => {}, () = menu_cancel.cancelled() => {} } } => {
            if let Some(flow) = shared.account_flows.lock().unwrap().remove(&sid) { flow.cancel.cancel(); }
            shared.account_menus.lock().unwrap().remove(&sid);
            Ok(())
        }
    };
    shared.account_cancellations.lock().unwrap().remove(&sid);
    if let Err(err) = result {
        emit(&shared, &sid, &format!("kory: {err}"));
    }
    let _ = responder.respond(PromptResponse::new(
        if cancel.is_cancelled() || menu_cancel.is_cancelled() {
            StopReason::Cancelled
        } else {
            StopReason::EndTurn
        },
    ));
    Ok(())
}

async fn handle(shared: &Arc<Shared>, sid: &str, command: &str) -> Result<(), AcpError> {
    if command == "/model"
        || command.starts_with("/model ")
        || command == "/effort"
        || command.starts_with("/effort ")
        || shared.model_menus.lock().unwrap().contains_key(sid)
    {
        let structured = shared
            .upstream_client_capabilities()
            .elicitation
            .as_ref()
            .is_some_and(|c| c.form.is_some());
        return crate::model_menu::handle(shared, sid, command, structured).await;
    }
    // `/mcp`, or a reply to an open `/mcp` menu (intercepts routed it here).
    if command == "/mcp"
        || command.starts_with("/mcp ")
        || shared.mcp_menus.lock().unwrap().contains_key(sid)
    {
        let structured = shared
            .upstream_client_capabilities()
            .elicitation
            .as_ref()
            .is_some_and(|c| c.form.is_some());
        return crate::mcp_menu::handle(shared, sid, command, structured).await;
    }
    if command == "/usage" {
        emit(shared, sid, &crate::account_usage::pretty_summarize(shared));
        return Ok(());
    }
    if command == "/login cancel" || command == "/cancel" {
        if let Some(flow) = shared.account_flows.lock().unwrap().remove(sid) {
            flow.cancel.cancel();
        }
        shared.account_menus.lock().unwrap().remove(sid);
        emit(
            shared,
            sid,
            "Login management closed. Accounts remain registered.",
        );
        return Ok(());
    }
    if let Some(code) = command.strip_prefix("/login code ") {
        let flow = shared
            .account_flows
            .lock()
            .unwrap()
            .get(sid)
            .cloned()
            .ok_or_else(|| AcpError::invalid_params().data("No login awaiting a code"))?;
        if !valid_code(code, flow.provider) {
            return Err(AcpError::invalid_params().data("Invalid authorization code"));
        }
        flow.input
            .send(code.to_string())
            .await
            .map_err(|_| AcpError::internal_error().data("Login ended"))?;
        return finish_login(shared, sid, flow, false).await;
    }
    if command == "/login" {
        let flow = shared.account_flows.lock().unwrap().get(sid).cloned();
        if let Some(flow) = flow {
            return finish_login(shared, sid, flow, false).await;
        }
    }
    let structured = shared
        .upstream_client_capabilities()
        .elicitation
        .as_ref()
        .is_some_and(|c| c.form.is_some());
    let mut state = if command == "/login" {
        Menu::Providers
    } else {
        shared
            .account_menus
            .lock()
            .unwrap()
            .get(sid)
            .cloned()
            .unwrap_or(Menu::Providers)
    };
    let mut typed_choice = command.parse::<usize>().ok();
    if command == "/back" {
        state = Menu::Providers;
    }
    loop {
        let (body, options) = menu(shared, sid, &state);
        if let Menu::ReserveWindow(name, scope, window) = state.clone() {
            let current = Paths::for_session(shared, sid)
                .and_then(|p| p.reserve(&name, scope))
                .ok()
                .map(|reserve| match window {
                    ReserveWindow::Weekly => reserve.weekly,
                    ReserveWindow::Session => reserve.session,
                })
                .unwrap_or_default();
            if command == "/system" && scope == Scope::Project {
                crate::account_scope::set_reserve(shared, sid, &name, scope, window, None)
                    .await
                    .map_err(|e| AcpError::invalid_params().data(e))?;
                emit(
                    shared,
                    sid,
                    "Project override removed; using system reserve.",
                );
                state = Menu::Reserve(name, scope);
                continue;
            }
            let value = if let Some(value) = typed_choice.take() {
                Some(value as i64)
            } else if structured {
                ask_reserve(shared, sid, &body, current).await?
            } else {
                emit(
                    shared,
                    sid,
                    &format!(
                        "{body}\nReply with an integer from 0 to 100. /back returns to the reserve menu."
                    ),
                );
                shared
                    .account_menus
                    .lock()
                    .unwrap()
                    .insert(sid.to_string(), state);
                return Ok(());
            };
            let Some(value) = value.filter(|value| (0..=100).contains(value)) else {
                emit(shared, sid, "Reserve must be an integer from 0 to 100.");
                state = Menu::Reserve(name, scope);
                continue;
            };
            match crate::account_scope::set_reserve(
                shared,
                sid,
                &name,
                scope,
                window,
                Some(value as u32),
            )
            .await
            {
                Ok(()) => {
                    let mut message = format!("{} reserve set to {value}%.", window.label());
                    if let Some(note) = shadowed_system_reserve(shared, &name, scope, window, value)
                    {
                        message.push(' ');
                        message.push_str(&note);
                    }
                    emit(shared, sid, &message)
                }
                Err(e) => emit(shared, sid, &format!("kory: {e}")),
            }
            state = Menu::Reserve(name, scope);
            continue;
        }
        let choice = match typed_choice.take() {
            Some(c) => c,
            None if structured => {
                let Some(value) = ask(shared, sid, &body, &options).await? else {
                    shared.account_menus.lock().unwrap().remove(sid);
                    emit(
                        shared,
                        sid,
                        "Login management closed. Accounts remain registered.",
                    );
                    return Ok(());
                };
                value.parse().unwrap_or(0)
            }
            None => {
                let numbered = options
                    .iter()
                    .enumerate()
                    .map(|(i, s)| format!("{}. {s}", i + 1))
                    .collect::<Vec<_>>()
                    .join("\n");
                emit(
                    shared,
                    sid,
                    &format!("{body}\n{numbered}\nReply with a number. /cancel closes this menu."),
                );
                shared
                    .account_menus
                    .lock()
                    .unwrap()
                    .insert(sid.to_string(), state);
                return Ok(());
            }
        };
        match state.clone() {
            Menu::Providers if choice == PROVIDERS.len() + 1 => {
                shared.account_menus.lock().unwrap().remove(sid);
                return crate::mcp_menu::handle(shared, sid, "/mcp", structured).await;
            }
            Menu::Providers if (1..=PROVIDERS.len()).contains(&choice) => {
                state = provider_menu(shared, PROVIDERS[choice - 1])
            }
            Menu::Provider(p, names) => {
                if choice > 0 && choice <= names.len() {
                    state = Menu::Account(names[choice - 1].clone());
                } else if choice == names.len() + 1 {
                    state = Menu::AddScope(p);
                } else if choice == names.len() + 2 {
                    state = Menu::Providers;
                } else {
                    emit(shared, sid, "Choose a listed number.");
                }
            }
            Menu::AddScope(p) => {
                if choice == 1 || choice == 2 {
                    let scope = if choice == 1 {
                        Scope::System
                    } else {
                        Scope::Project
                    };
                    let paths = Paths::for_session(shared, sid)
                        .map_err(|e| AcpError::invalid_params().data(e))?;
                    if scope == Scope::Project {
                        paths
                            .prepare_project(shared)
                            .map_err(|e| AcpError::invalid_params().data(e))?;
                    }
                    let (agent, source) = new_account(shared, &p)?;
                    let flow = start_login(
                        shared,
                        sid,
                        agent,
                        Some((source, paths.path(scope).to_path_buf())),
                    )?;
                    shared.account_menus.lock().unwrap().remove(sid);
                    return finish_login(shared, sid, flow, structured).await;
                } else {
                    state = provider_menu(shared, &p);
                }
            }
            Menu::Scope(name) => {
                if choice == 1 || choice == 2 {
                    let scope = if choice == 1 {
                        Scope::System
                    } else {
                        Scope::Project
                    };
                    match crate::account_scope::move_account(shared, sid, &name, scope).await {
                        Ok(()) => emit(
                            shared,
                            sid,
                            &format!("Account moved to {} scope. Login retained.", scope.label()),
                        ),
                        Err(error) => emit(shared, sid, &format!("Scope change failed: {error}")),
                    }
                }
                state = Menu::Account(name);
            }
            Menu::Account(name) => {
                let agent = shared
                    .agent_configs()
                    .into_iter()
                    .find(|a| a.name == name)
                    .ok_or_else(|| AcpError::invalid_params().data("Account no longer exists"))?;
                let options = account_options(&agent);
                match choice.checked_sub(1).and_then(|i| options.get(i)) {
                    Some(o) if o == RELOGIN => {
                        let flow = start_login(shared, sid, agent, None)?;
                        shared.account_menus.lock().unwrap().remove(sid);
                        return finish_login(shared, sid, flow, structured).await;
                    }
                    Some(o) if o == SET_PRIORITY => state = Menu::Priority(name),
                    Some(o) if o == SYSTEM_RESERVE => state = Menu::Reserve(name, Scope::System),
                    Some(o) if o == PROJECT_RESERVE => state = Menu::Reserve(name, Scope::Project),
                    Some(o) if o == SET_SCOPE => state = Menu::Scope(name),
                    Some(o) if o == DELETE => state = Menu::Delete(name),
                    Some(_) => state = provider_menu(shared, provider(&agent).unwrap()),
                    None => emit(shared, sid, "Choose a listed number."),
                }
            }
            Menu::Priority(name) => {
                let group = account_group(shared, &name);
                if choice > 0 && choice <= group.len() {
                    match set_priority(shared, &name, choice - 1).await {
                        Ok(()) => {
                            emit(shared, sid, &format!("Account moved to position {choice}."))
                        }
                        Err(e) => emit(shared, sid, &format!("kory: {e}")),
                    }
                    state = Menu::Account(name);
                } else if choice == group.len() + 1 {
                    state = Menu::Account(name);
                } else {
                    emit(shared, sid, "Choose a listed number.");
                }
            }
            Menu::Reserve(name, scope) => match choice {
                1 => state = Menu::ReserveWindow(name, scope, ReserveWindow::Weekly),
                2 => state = Menu::ReserveWindow(name, scope, ReserveWindow::Session),
                3 => state = Menu::Account(name),
                _ => emit(shared, sid, "Choose a listed number."),
            },
            Menu::Delete(name) if choice == 2 => {
                let message = delete_account(shared, &name).await?;
                emit(shared, sid, &message);
                state = Menu::Providers;
            }
            Menu::Delete(name) => state = Menu::Account(name),
            _ => emit(shared, sid, "Choose a listed number."),
        }
    }
}

const CLAUDE_CODE_PROMPT: &str = "Paste the Claude authorization code, or press Enter if the browser \
     showed no code (\"return to the CLI\"); sign-in is then checked again.";
/// Hosts match `Paste the <Provider> authorization code`, so this keeps
/// Claude's wording. agy also accepts the full URL of the page the browser
/// lands on (`valid_code`); a blank answer is never sent to it.
const GEMINI_CODE_PROMPT: &str = "Paste the Gemini authorization code, or press Enter if the \
     browser showed no code (\"return to the CLI\"); sign-in is then checked again.";

fn code_prompt(p: &str) -> &'static str {
    if p == "gemini" {
        GEMINI_CODE_PROMPT
    } else {
        CLAUDE_CODE_PROMPT
    }
}
/// How long a blank answer waits for the CLI to report the sign-in it received from the browser.
const BLANK_CODE_SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

fn login_done(flow: &LoginFlow) -> bool {
    matches!(
        *flow.status.lock().unwrap(),
        LoginStatus::Success(_) | LoginStatus::Error(_)
    )
}

fn valid_code(code: &str, p: &str) -> bool {
    // Google's codes contain `/` (`4/0A…`), and agy also takes the whole URL
    // of the page the browser lands on.
    if p == "gemini" {
        return (4..=4096).contains(&code.len()) && code.bytes().all(|c| c.is_ascii_graphic());
    }
    (4..=256).contains(&code.len())
        && code
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"#_-".contains(&c))
}

fn new_account(shared: &Arc<Shared>, p: &str) -> Result<(AgentConfig, String), AcpError> {
    if shared.cfg.source_path.is_none() {
        return Err(AcpError::invalid_params()
            .data("Account management needs a file-backed router configuration"));
    }
    // A provider the configuration lists no entry for still has its preset:
    // its first login adds it, as `- name: <provider>` would.
    let mut agent = shared
        .agent_configs()
        .into_iter()
        .find(|a| provider(a) == Some(p))
        .or_else(|| preset_agent(shared, p))
        .ok_or_else(|| {
            AcpError::invalid_params().data(format!(
                "Configure the {p} ACP adapter before adding its login"
            ))
        })?;
    let source = agent.name.clone();
    let root =
        crate::presets::canonical_provider(agent.name.split('@').next().unwrap()).to_string();
    agent.name = format!("{root}@{}", uuid::Uuid::new_v4().simple());
    agent.account_disabled = false;
    agent.lineage = Some(agent.lineage.clone().unwrap_or(root));
    agent.account_priority = Some(
        shared
            .agent_configs()
            .iter()
            .filter(|a| provider(a) == Some(p))
            .filter_map(|a| a.account_priority)
            .max()
            // Priorities are 1-based; an unset original is given 1 on save.
            .unwrap_or(1)
            .saturating_add(1),
    );
    let home = agent
        .env_var("HOME")
        .ok_or_else(|| AcpError::invalid_params().data("HOME is unavailable"))?;
    let dir = crate::project_config::user_config_dir_for_home(Path::new(&home))
        .join("accounts")
        .join(&agent.name);
    std::fs::create_dir_all(&dir).map_err(|e| AcpError::internal_error().data(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| AcpError::internal_error().data(e.to_string()))?;
    }
    let variable = directory_variable(p);
    agent.command.env.retain(|e| {
        e.name != variable
            && !(p == "kimi" && e.name == "KIMI_CODE_HOME")
            && !AUTH_ENV.contains(&e.name.as_str())
    });
    agent.command.env.push(EnvVarConfig {
        name: variable.into(),
        value: dir.to_string_lossy().into_owned(),
    });
    if p == "kimi" {
        agent.command.env.push(EnvVarConfig {
            name: "KIMI_CODE_HOME".into(),
            value: dir.to_string_lossy().into_owned(),
        });
    }
    Ok((agent, source))
}

/// The agent a bare `- name: <provider>` entry loads as, with the active
/// file's `providers.<provider>` overrides applied: the template for the first
/// account of a provider the configuration does not list.
fn preset_agent(shared: &Arc<Shared>, p: &str) -> Option<AgentConfig> {
    let mut document = serde_json::json!({ "agents": [{ "name": p }] });
    if let Some(providers) = crate::account_scope::active_path(shared)
        .ok()
        .and_then(|path| crate::account_scope::document(&path).ok())
        .and_then(|doc| doc.get("providers").cloned())
    {
        document["providers"] = providers;
    }
    let mut document = serde_yaml::to_value(&document).ok()?;
    crate::presets::apply(&mut document);
    let entry = document.get("agents")?.get(0)?.clone();
    let agent: AgentConfig = serde_yaml::from_value(entry).ok()?;
    (provider(&agent) == Some(p)).then_some(agent)
}

pub(crate) const AUTH_ENV: [&str; 6] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "XAI_API_KEY",
    "KIMI_API_KEY",
];

/// Variables that point an adapter at a provider credential store.
/// `ANTIGRAVITY_GEMINI_DIR` is the router's own name: `agy` has no directory
/// variable, so every spawn passes it as `--gemini-dir` instead
/// (`credentials::gemini_dir_args`).
pub(crate) const PROVIDER_DIRECTORY_ENV: [&str; 7] = [
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "GROK_HOME",
    "GROK_AUTH_PROVIDER_COMMAND",
    "KIMI_SHARE_DIR",
    "KIMI_CODE_HOME",
    "ANTIGRAVITY_GEMINI_DIR",
];

pub(crate) fn isolated_environment(env: &[(String, String)]) -> bool {
    env.iter()
        .any(|(name, _)| PROVIDER_DIRECTORY_ENV.contains(&name.as_str()))
}

fn start_login(
    shared: &Arc<Shared>,
    sid: &str,
    agent: AgentConfig,
    source: Option<(String, PathBuf)>,
) -> Result<LoginFlow, AcpError> {
    start_login_with(shared, sid, agent, source, true)
}

fn start_login_with(
    shared: &Arc<Shared>,
    sid: &str,
    agent: AgentConfig,
    source: Option<(String, PathBuf)>,
    warm_targets: bool,
) -> Result<LoginFlow, AcpError> {
    let adding = source.is_some();
    let p = provider(&agent).ok_or_else(AcpError::invalid_params)?;
    if !shared
        .account_login
        .lock()
        .unwrap()
        .insert(agent.name.clone())
    {
        return Err(AcpError::invalid_params().data("This account already has a login in progress"));
    }
    // Retire only this account's processes. Sibling sessions can continue.
    let stopped: Vec<_> = shared
        .targets
        .lock()
        .unwrap()
        .values()
        .filter(|t| t.spec.agent_name == agent.name && t.conn.is_some())
        .map(|t| {
            t.stop.cancel();
            t.stopped.clone()
        })
        .collect();
    let (input, rx) = tokio::sync::mpsc::channel(1);
    let flow = LoginFlow {
        provider: p,
        input,
        cancel: CancellationToken::new(),
        status: Arc::new(Mutex::new(LoginStatus::Pending)),
        changed: Arc::default(),
    };
    shared
        .account_flows
        .lock()
        .unwrap()
        .insert(sid.to_string(), flow.clone());
    let shared = shared.clone();
    let runner = flow.clone();
    tokio::spawn(async move {
        let retire = futures::future::join_all(stopped.iter().map(|done| done.notified()));
        let result = match tokio::time::timeout(Duration::from_secs(5), retire).await {
            Ok(_) => run_login(&agent, &runner, rx).await,
            Err(_) => {
                Err("This account's previous adapter did not stop. Login was not started.".into())
            }
        };
        // The connected account this sign-in turned out to be, when it was one.
        let mut existing: Option<AgentConfig> = None;
        let result = match result {
            Ok(()) if runner.cancel.is_cancelled() => {
                Err("Login cancelled. Existing accounts remain registered.".into())
            }
            Ok(()) if crate::credentials::request_generation(&agent).is_none() => Err(format!(
                "{p} reported a successful sign-in, but did not publish a usable credential. Retry sign-in."
            )),
            Ok(()) if adding => match fold_into_existing(&shared, &agent) {
                Some(folded) => folded.map(|account| existing = Some(account)),
                None => {
                    let (source, path) = source.as_ref().unwrap();
                    publish_added_at(&shared, &agent, source, &runner.cancel, Some(path)).await
                }
            },
            other => other,
        };
        // Hold only adapter-start gates during restoration. Publish handoffs
        // before making this account available, so no prompt sees a stale pin
        // between the replacement adapter's probe and its handoff notification.
        let gates: Vec<_> = shared
            .targets
            .lock()
            .unwrap()
            .values()
            .filter(|t| t.spec.agent_name == agent.name)
            .map(|t| t.start_gate.clone())
            .collect();
        let permits = tokio::time::timeout(Duration::from_secs(5), async {
            let mut permits = Vec::new();
            for gate in gates {
                permits.push(gate.lock_owned().await);
            }
            permits
        })
        .await;
        if !adding {
            queue_relogin_handoffs(&shared, &agent.name);
        }
        shared.account_login.lock().unwrap().remove(&agent.name);
        let Ok(_permits) = permits else {
            runner.set(LoginStatus::Error(format!(
                "Timed out restoring {}: its adapter startup is still in progress. Retry the session.",
                agent.name
            )));
            return;
        };
        match (result, existing) {
            (Ok(()), Some(existing)) => {
                // No second account: the new directory was never registered.
                if let Some(dir) = directory(&agent) {
                    let _ = std::fs::remove_dir_all(dir);
                }
                crate::credentials::record_success(&existing);
                crate::auth::note_authenticated(&shared.auth, &existing.name);
                runner.set(LoginStatus::Success(format!(
                    "Signed in as {}, already connected as {}: that account now uses this sign-in. No second account was added.",
                    identity(&existing).0,
                    existing.name
                )));
            }
            (Ok(()), None) => {
                shared
                    .headroom
                    .lock()
                    .unwrap()
                    .set_login(&agent.name, login_key(&agent));
                crate::credentials::record_success(&agent);
                crate::auth::note_authenticated(&shared.auth, &agent.name);
                if warm_targets {
                    for key in shared.target_keys_for_agent(&agent.name) {
                        if crate::downstream::start_downstream(&shared, &key)
                            .await
                            .is_ok()
                        {
                            crate::downstream::probe_target(&shared, &key).await;
                        }
                    }
                }
                runner.set(LoginStatus::Success(format!(
                    "Signed in as {}. Account registration survives logout.",
                    identity(&agent).0
                )));
            }
            (Err(error), _) => {
                if adding && let Some(dir) = directory(&agent) {
                    let _ = std::fs::remove_dir_all(dir);
                }
                if !adding && warm_targets {
                    // A failed sign-in need not invalidate the old credentials.
                    // Restore availability and let stale pins reopen with handoff.
                    for key in shared.target_keys_for_agent(&agent.name) {
                        if crate::downstream::start_downstream(&shared, &key)
                            .await
                            .is_ok()
                        {
                            crate::downstream::probe_target(&shared, &key).await;
                        }
                    }
                }
                runner.set(LoginStatus::Error(error));
            }
        }
    });
    Ok(flow)
}

fn queue_relogin_handoffs(shared: &Arc<Shared>, agent: &str) {
    for session in shared.sessions.lock().unwrap().values_mut() {
        if let Some(pin) = &session.pin
            && pin.candidate.agent == agent
        {
            session
                .pending_switch
                .get_or_insert(crate::session::SwitchRequest {
                    target: pin.candidate.clone(),
                    reason: "Account authentication changed".into(),
                    handoff: crate::session::HandoffStyle::Full,
                    user_pick: false,
                });
        }
    }
}

async fn run_login(
    agent: &AgentConfig,
    flow: &LoginFlow,
    mut input: tokio::sync::mpsc::Receiver<String>,
) -> Result<(), String> {
    let _credential_lock = crate::credentials::lock(agent).await?;
    if flow.cancel.is_cancelled() {
        return Err("Login cancelled. Existing accounts remain registered.".into());
    }
    let canonical = agent;
    let (login, _runtime) = crate::credentials::login_runtime(agent)?;
    let agent = &login;
    let p = provider(agent).unwrap();
    let (command, args) = login_command_line(agent, p, directory(agent).as_deref());
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args)
        .envs(
            agent
                .login_command
                .iter()
                .flat_map(|c| c.env.iter().map(|v| (&v.name, &v.value))),
        )
        .envs(agent.command.env.iter().map(|v| (&v.name, &v.value)))
        .env("NO_BROWSER", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = directory(agent) {
        match p {
            "claude" => {
                cmd.env("CLAUDE_CONFIG_DIR", dir);
                // The login writes the manager's `.credentials.json` on every
                // platform, never a macOS Keychain item the manager cannot see.
                let base = agent
                    .login_command
                    .iter()
                    .flat_map(|c| c.env.iter())
                    .chain(agent.command.env.iter())
                    .find(|v| v.name == "PATH")
                    .map(|v| v.value.as_str());
                cmd.env(
                    "PATH",
                    crate::credentials::claude_file_store_path(agent, base)?,
                );
            }
            "codex" => {
                cmd.env("CODEX_HOME", dir);
            }
            "kimi" => {
                cmd.env("KIMI_SHARE_DIR", &dir).env("KIMI_CODE_HOME", dir);
            }
            "grok" => {
                cmd.env("GROK_HOME", dir)
                    .env_remove("GROK_AUTH_PROVIDER_COMMAND");
            }
            "gemini" => {
                cmd.env(
                    crate::credentials::AGY_NO_UPDATE.0,
                    crate::credentials::AGY_NO_UPDATE.1,
                );
                // The login writes the shared token file, never a Keychain
                // item no other machine (or account) can read.
                #[cfg(target_os = "macos")]
                cmd.env("HOME", crate::credentials::keychainless_home(&dir)?);
            }
            _ => {}
        }
    }
    #[cfg(unix)]
    cmd.process_group(0);
    for key in AUTH_ENV {
        cmd.env_remove(key);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Could not start {p} login: {e}"))?;
    let _process = crate::transport::DownstreamPidGuard::new(child.id());
    let mut stdin = child.stdin.take().unwrap();
    let (output, mut chunks) = tokio::sync::mpsc::channel::<String>(16);
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    for mut reader in [
        Box::new(out) as Box<dyn tokio::io::AsyncRead + Unpin + Send>,
        Box::new(err),
    ] {
        let output = output.clone();
        tokio::spawn(async move {
            let mut bytes = [0; 2048];
            while let Ok(n) = reader.read(&mut bytes).await {
                if n == 0
                    || output
                        .send(String::from_utf8_lossy(&bytes[..n]).into())
                        .await
                        .is_err()
                {
                    break;
                }
            }
        });
    }
    drop(output);
    let deadline = tokio::time::sleep(Duration::from_secs(600));
    tokio::pin!(deadline);
    let mut transcript = String::new();
    loop {
        tokio::select! {
            status = child.wait() => return match status {
                Ok(s) if s.success() => crate::credentials::publish_login(agent, canonical),
                Ok(s) => Err(format!("{p} login failed ({s}). Re-login keeps the account registered.")),
                Err(e) => Err(format!("{p} login failed: {e}")),
            },
            chunk = chunks.recv(), if !chunks.is_closed() || !chunks.is_empty() => if let Some(chunk) = chunk {
                if transcript.len() < 16 * 1024 { transcript.push_str(&chunk); }
                if let Some(browser) = browser_message(&transcript, p) {
                    flow.set(LoginStatus::Browser(browser));
                }
            },
            code = input.recv() => if let Some(code) = code {
                stdin.write_all(format!("{code}\n").as_bytes()).await.map_err(|e| e.to_string())?;
                stdin.flush().await.map_err(|e| e.to_string())?;
            },
            () = flow.cancel.cancelled() => { let _ = child.kill().await; return Err("Login cancelled. Existing accounts remain registered.".into()); },
            () = &mut deadline => { let _ = child.kill().await; return Err("Login timed out. Existing accounts remain registered.".into()); },
        }
    }
}

/// The login command and its arguments. Antigravity's runs `agy acp --login`
/// and always gets its directory as `--gemini-dir` (agy reads no variable).
fn login_command_line(agent: &AgentConfig, p: &str, dir: Option<&Path>) -> (String, Vec<String>) {
    let default_args: &[&str] = match p {
        "claude" => &["auth", "login", "--claudeai"],
        "codex" => &["login", "--device-auth"],
        "gemini" => &["acp", "--login"],
        _ => &["login"],
    };
    let default_command = if p == "gemini" { "agy" } else { p };
    let command = agent
        .login_command
        .as_ref()
        .map(|c| c.command.clone())
        .unwrap_or_else(|| default_command.into());
    let mut args: Vec<String> = agent
        .login_command
        .as_ref()
        .map(|c| c.args.clone())
        .unwrap_or_else(|| default_args.iter().map(|a| a.to_string()).collect());
    if p == "gemini"
        && let Some(dir) = dir
    {
        args.extend(["--gemini-dir".into(), dir.to_string_lossy().into_owned()]);
    }
    (command, args)
}

fn browser_message(output: &str, p: &str) -> Option<String> {
    // Claude prints its sign-in link as an OSC 8 hyperlink,
    // `ESC]8;;<url> BEL <url> ESC]8;; BEL`. Strip OSC sequences as well as CSI
    // styling, or the match runs through the BEL into the repeated URL and the
    // page echoes that corrupted `state` back inside the authorization code.
    let clean = regex::Regex::new(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]")
        .ok()?
        .replace_all(output, "");
    // Do not publish a URL while its final bytes are still arriving.
    let matched = regex::Regex::new(r#"https://[^\s\"'<>]+"#)
        .ok()?
        .find(&clean)?;
    if matched.end() == clean.len() {
        return None;
    }
    let url = matched.as_str().to_string();
    let code = if matches!(p, "claude" | "gemini") {
        None
    } else {
        regex::Regex::new(r"\b[A-Z0-9]{4,10}(?:-[A-Z0-9]{4,10})+\b")
            .ok()?
            .find(&clean)
            .filter(|m| m.end() < clean.len() && clean[m.end()..].starts_with(char::is_whitespace))
            .map(|m| m.as_str().to_string())
    };
    if !matches!(p, "claude" | "kimi" | "gemini") && code.is_none() {
        return None;
    }
    Some(
        code.map(|c| format!("Open {url}\nDevice code: {c}"))
            .unwrap_or_else(|| format!("Open {url}")),
    )
}

async fn finish_login(
    shared: &Arc<Shared>,
    sid: &str,
    flow: LoginFlow,
    structured: bool,
) -> Result<(), AcpError> {
    let mut code_sent = false;
    let mut shown: Option<String> = None;
    loop {
        let status = flow.status.lock().unwrap().clone();
        match status {
            LoginStatus::Success(message) | LoginStatus::Error(message) => {
                shared.account_flows.lock().unwrap().remove(sid);
                emit(shared, sid, &message);
                return Ok(());
            }
            LoginStatus::Browser(message) if shown.as_ref() != Some(&message) => {
                emit(
                    shared,
                    sid,
                    &format!(
                        // Ends its line: the outcome is the next chunk of the same message.
                        "{message}\nComplete sign-in in your browser. /login cancel stops this login.\n"
                    ),
                );
                shown = Some(message);
                if !structured {
                    emit(
                        shared,
                        sid,
                        "For a pasted authorization code, use /login code <code>. Type /login to check progress.",
                    );
                    return Ok(());
                }
                // Device-auth commands poll themselves; Claude waits for stdin.
                if matches!(flow.provider, "claude" | "gemini") && !code_sent {
                    // Claude's sign-in page may redirect to the CLI's own localhost
                    // listener and show no code at all ("return to the CLI"); the
                    // CLI then finishes by itself. Chordzy 2026-11-19: the router
                    // kept waiting for a paste nobody could make, and cancelling
                    // that empty prompt killed a login that had already worked.
                    // Operator, 2026-11-19: the prompt says Enter with no code is fine, a
                    // blank answer is accepted, and either way the sign-in state is checked
                    // again; while it is not signed in, the prompt comes back.
                    let finished = || async {
                        loop {
                            let changed = flow.changed.notified();
                            if login_done(&flow) {
                                break;
                            }
                            changed.await;
                        }
                    };
                    let base = code_prompt(flow.provider);
                    let mut prompt = base.to_string();
                    loop {
                        let answer = tokio::select! {
                            answer = ask_code(shared, sid, &prompt) => answer?,
                            () = finished() => break,
                        };
                        let Some(code) = answer else {
                            flow.cancel.cancel();
                            shared.account_flows.lock().unwrap().remove(sid);
                            return Ok(());
                        };
                        let code = code.trim().to_string();
                        if code.is_empty() {
                            // The browser may have handed the sign-in straight to the CLI.
                            let _ = tokio::time::timeout(BLANK_CODE_SETTLE, finished()).await;
                            if login_done(&flow) {
                                break;
                            }
                            prompt = format!("Not signed in yet. {base}");
                            continue;
                        }
                        if !valid_code(&code, flow.provider) {
                            prompt = format!("That is not an authorization code. {base}");
                            continue;
                        }
                        flow.input
                            .send(code)
                            .await
                            .map_err(|_| AcpError::internal_error().data("Login ended"))?;
                        code_sent = true;
                        break;
                    }
                }
            }
            _ => {}
        }
        // The code prompt can consume the only notification of browser completion.
        // Read that result immediately instead of waiting for a second status change.
        if !login_done(&flow) {
            flow.changed.notified().await;
        }
    }
}

async fn write_config(
    shared: &Arc<Shared>,
    edit: impl FnOnce(&mut Value) -> Result<(), String>,
) -> Result<Config, String> {
    let path = crate::account_scope::active_path(shared)?;
    write_config_at(shared, &path, edit).await
}

async fn write_config_at(
    shared: &Arc<Shared>,
    path: &Path,
    edit: impl FnOnce(&mut Value) -> Result<(), String>,
) -> Result<Config, String> {
    let _guard = shared.account_write.lock().await;
    let _file_lock = ConfigLock::acquire(path.to_path_buf())?;
    // Edit the uninterpolated document, so env secrets never become file values.
    let mut document = crate::account_scope::document(path)?;
    edit(&mut document)?;
    save_document(path, &document)
}

/// Validate `document` as a router configuration and replace the file at
/// `path` with it atomically (private temp file, fsync, rename). The caller
/// holds the accounts lock.
pub(crate) fn save_document(path: &Path, document: &Value) -> Result<Config, String> {
    let yaml = serde_yaml::to_string(document).map_err(|e| e.to_string())?;
    let mut cfg = Config::from_yaml(&yaml).map_err(|e| e.to_string())?;
    cfg.source_path = Some(path.to_path_buf());
    collapse_same_logins(&mut cfg);
    let stored = crate::project_config::for_write(path, document)?;
    let yaml = serde_yaml::to_string(&stored).map_err(|e| e.to_string())?;
    save_private(path, yaml.as_bytes())?;
    Ok(cfg)
}

pub(crate) fn save_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    // Resolve existing file symlinks before atomic replacement.
    let destination = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // An unchanged write keeps the file's identity. Hosts stat it to detect a
    // new configuration, and a same-content replace would restart them all.
    if std::fs::read(&destination).is_ok_and(|current| current == bytes) {
        return Ok(());
    }
    let tmp = destination.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        use std::io::Write;
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, &destination)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(tmp);
        return Err(e.to_string());
    }
    Ok(())
}

pub(crate) struct ConfigLock(Vec<std::fs::File>);
impl ConfigLock {
    pub(crate) fn acquire(path: PathBuf) -> Result<Self, String> {
        let mut locks = Vec::new();
        // Every project writer first locks the shared base, then its overlay.
        // Computing the overlay against a concurrently changed base could
        // otherwise persist stale inherited values as project overrides.
        for path in crate::project_config::lock_paths(&path)? {
            Self::acquire_one(path, &mut locks)?;
        }
        Ok(Self(locks))
    }

    fn acquire_one(path: PathBuf, locks: &mut Vec<std::fs::File>) -> Result<(), String> {
        let local = crate::local_state::lock_files("config-locks", &path, "write.lock")?;
        // Older routers still write this configuration under the in-place lock.
        let legacy_path = path.with_extension("accounts.lock");
        let legacy = crate::local_state::legacy_lock(&legacy_path, false)?;
        for (held, file) in local.into_iter().chain(legacy.map(|f| (legacy_path, f))) {
            file.try_lock().map_err(|e| {
                format!(
                    "Account configuration is locked at {}. Retry after the other write finishes: {e}",
                    held.display()
                )
            })?;
            locks.push(file);
        }
        Ok(())
    }
}
impl Drop for ConfigLock {
    fn drop(&mut self) {
        for file in &self.0 {
            let _ = file.unlock();
        }
    }
}

/// The environment variable that names a provider's config directory.
pub(crate) fn directory_variable(provider: &str) -> &'static str {
    match provider {
        "claude" => "CLAUDE_CONFIG_DIR",
        "codex" => "CODEX_HOME",
        "grok" => "GROK_HOME",
        "kimi" => "KIMI_SHARE_DIR",
        "gemini" => "ANTIGRAVITY_GEMINI_DIR",
        _ => "HOME",
    }
}

/// The entries of a provider's config directory that are the login itself.
/// Repair records and coordination belong in machine-local state.
fn credential_entries(provider: &str) -> &'static [&'static str] {
    match provider {
        "claude" => &[".credentials.json"],
        "codex" | "grok" => &["auth.json"],
        "kimi" => &["credentials"],
        "gemini" => &["antigravity-cli/antigravity-oauth-token"],
        _ => &[],
    }
}

/// Every seat is an account: `<agent>@<id>`, owning
/// `~/.config/router-acp/accounts/<agent>@<id>`, which holds only its login
/// and account identity. Usage caches live in local state. Skills, plugins and settings
/// stay the computer-wide CLI configuration its adapters read
/// (`credentials::configuration_directory`). A seat still on its CLI's default
/// directory (`~/.claude`, `~/.codex`, `~/.grok`, `~/.kimi`) becomes one once:
///
/// - it is renamed `<agent>@<id>`, as an added account is named; a plain
///   `<agent>/<model>` reference still resolves to it;
/// - its login is copied (private, `0600`); the CLI keeps its own and stays
///   signed in. From then on each side refreshes its own copy, so a provider
///   that rotates refresh tokens may later ask one of them to sign in again;
/// - the configuration is saved under the accounts lock, and a failed save
///   removes the new directory.
///
/// A seat with its own directory (an added account, a configured volume) is
/// left alone. Another router holding the lock defers this to a later start.
/// Returns one line per seat that became an account or could not.
pub fn adopt_seat_directories(config_path: &Path) -> Result<Vec<String>, String> {
    let Ok(_lock) = ConfigLock::acquire(config_path.to_path_buf()) else {
        return Ok(vec![
            "seat directories: configuration busy; retried at the next start".into(),
        ]);
    };
    let Some(raw) = crate::project_config::read(config_path)? else {
        if crate::project_config::is_default_user_path(config_path) {
            return Ok(Vec::new());
        }
        return Err("Missing router configuration".into());
    };
    let inherited = crate::project_config::inherited_names(config_path)?;
    let cfg = Config::from_yaml(&raw).map_err(|e| e.to_string())?;
    let mut document: Value = serde_yaml::from_str(&raw).map_err(|e| e.to_string())?;
    let mut report = Vec::new();
    // Directories this call created, removed again if the configuration is not saved.
    let mut created: Vec<PathBuf> = Vec::new();
    // (old seat name, new seat name), applied to the references below.
    let mut renamed: Vec<(String, String)> = Vec::new();
    let Some(entries) = document.get_mut("agents").and_then(Value::as_array_mut) else {
        return Ok(report);
    };
    for entry in entries.iter_mut() {
        // The expanded multi-account form names each account's directory itself.
        if entry.get("accounts").is_some() {
            continue;
        }
        let Some(name) = entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        let Some(agent) = cfg.agents.iter().find(|a| a.name == name) else {
            continue;
        };
        if inherited.contains(&name) {
            continue;
        }
        let Some(p) = provider(agent) else { continue };
        let variable = directory_variable(p);
        let configured = |v: &str| agent.env_var(v).is_some_and(|value| !value.is_empty());
        if configured(variable) || (p == "kimi" && configured("KIMI_CODE_HOME")) {
            continue;
        }
        let Some(shared_dir) = crate::credentials::directory(agent) else {
            continue;
        };
        // Under the HOME the seat itself runs with, as an added account's is,
        // so a seat and the directory it leaves always belong to one user.
        let Some(home) = agent.env_var("HOME") else {
            continue;
        };
        let account = format!("{name}@{}", uuid::Uuid::new_v4().simple());
        let seat = crate::project_config::user_config_dir_for_home(Path::new(&home))
            .join("accounts")
            .join(&account);
        match adopt_seat(p, &shared_dir, &seat) {
            Ok(()) => {
                created.push(seat.clone());
                let object = entry.as_object_mut().ok_or("Invalid agent entry")?;
                object.insert("name".into(), Value::String(account.clone()));
                object
                    .entry("lineage")
                    .or_insert_with(|| Value::String(name.clone()));
                let env = object
                    .entry("command")
                    .or_insert_with(|| serde_json::json!({}))
                    .as_object_mut()
                    .ok_or("Missing command")?
                    .entry("env")
                    .or_insert_with(|| serde_json::json!([]))
                    .as_array_mut()
                    .ok_or("Invalid command environment")?;
                env.push(serde_json::json!({"name": variable, "value": seat.to_string_lossy()}));
                // The renamed seat keeps only what its preset does not imply.
                if let Ok(serde_yaml::Value::Mapping(mut small)) = serde_yaml::to_value(&*entry) {
                    crate::presets::minimize_agent(&mut small, &crate::config::agent_defaults());
                    if let Ok(small) = serde_json::to_value(small) {
                        *entry = small;
                    }
                }
                report.push(format!(
                    "{name}: now account {account} in {}",
                    seat.display()
                ));
                renamed.push((name, account));
            }
            Err(why) => report.push(format!("{name}: kept {} ({why})", shared_dir.display())),
        }
    }
    if renamed.is_empty() {
        return Ok(report);
    }
    rename_candidate_references(&mut document, &renamed);
    if let Err(e) = save_document(config_path, &document) {
        created.iter().for_each(|dir| remove_entry(dir));
        return Err(format!(
            "seat accounts were not saved; seats keep their shared directories: {e}"
        ));
    }
    Ok(report)
}

/// Point the configuration's exact candidate references (`<seat>/<model>`) at
/// the renamed seats: version pins and the static router's candidate. Globs
/// and other references match the new names already.
fn rename_candidate_references(document: &mut Value, renamed: &[(String, String)]) {
    let rename = |id: &str| -> Option<String> {
        let (agent, model) = id.split_once('/')?;
        renamed
            .iter()
            .find(|(old, _)| old == agent)
            .map(|(_, new)| format!("{new}/{model}"))
    };
    if let Some(pins) = document
        .get_mut("pinned_versions")
        .and_then(Value::as_object_mut)
    {
        let entries: Vec<(String, Value)> = std::mem::take(pins).into_iter().collect();
        for (key, value) in entries {
            pins.insert(rename(&key).unwrap_or(key), value);
        }
    }
    if let Some(candidate) = document.pointer_mut("/routers/static/candidate")
        && let Some(new) = candidate.as_str().and_then(rename)
    {
        *candidate = Value::String(new);
    }
}

/// Create the account directory `seat` and copy only the login into it.
/// On failure the directory is removed again.
fn adopt_seat(provider: &str, shared: &Path, seat: &Path) -> Result<(), String> {
    std::fs::create_dir_all(seat).map_err(|e| format!("cannot create the seat directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(seat, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("cannot protect the seat directory: {e}"))?;
    }
    for name in credential_entries(provider) {
        let from = shared.join(name);
        if std::fs::symlink_metadata(&from).is_err() {
            continue;
        }
        // A login nested below the directory (Antigravity) needs its parent.
        if let Some(parent) = seat.join(name).parent().filter(|p| *p != seat)
            && let Err(e) = crate::local_state::private_dir(parent)
        {
            remove_entry(seat);
            return Err(format!("cannot create the directory for {name}: {e}"));
        }
        if let Err(e) = copy_private(&from, &seat.join(name)) {
            remove_entry(seat);
            return Err(format!("cannot copy {name}: {e}"));
        }
    }
    // Claude names the signed-in account in its client state (`.claude.json`
    // in the config directory, or `~/.claude.json` for the default one). The
    // account keeps that identity and nothing else of that state.
    if provider == "claude" {
        let identity =
            crate::credentials::claude_identity(&shared.join(".claude.json")).or_else(|| {
                (shared.file_name()? == ".claude")
                    .then(|| {
                        crate::credentials::claude_identity(&shared.parent()?.join(".claude.json"))
                    })
                    .flatten()
            });
        if let Some(identity) = identity
            && let Err(e) =
                crate::credentials::write_claude_identity(&seat.join(".claude.json"), identity)
        {
            remove_entry(seat);
            return Err(format!("cannot copy the account identity: {e}"));
        }
    }
    Ok(())
}

/// Copy a login file, or a directory of them, readable only by the owner.
fn copy_private(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::metadata(from)?.is_dir() {
        std::fs::create_dir(to)?;
        for item in std::fs::read_dir(from)? {
            let item = item?;
            copy_private(&item.path(), &to.join(item.file_name()))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o700))?;
        }
        return Ok(());
    }
    std::fs::copy(from, to)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn remove_entry(path: &Path) {
    let _ = std::fs::remove_dir_all(path).or_else(|_| std::fs::remove_file(path));
}

#[cfg(test)]
async fn publish_added(
    shared: &Arc<Shared>,
    agent: &AgentConfig,
    source: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    publish_added_at(shared, agent, source, cancel, None).await
}

async fn publish_added_at(
    shared: &Arc<Shared>,
    agent: &AgentConfig,
    source: &str,
    cancel: &CancellationToken,
    destination: Option<&Path>,
) -> Result<(), String> {
    let active = crate::account_scope::active_path(shared)?;
    let templates = crate::account_scope::document(&active)?;
    let path = destination.unwrap_or(&active);
    write_config_at(shared, path, |doc| {
        if cancel.is_cancelled() {
            return Err("Login cancelled. Existing accounts remain registered.".into());
        }
        let agents = doc
            .get_mut("agents")
            .and_then(Value::as_array_mut)
            .ok_or("Missing agents configuration")?;
        let listed = templates["agents"]
            .as_array()
            .ok_or("Missing provider templates")?;
        let template = listed
            .iter()
            .find(|a| a.get("name").and_then(Value::as_str) == Some(source))
            .or_else(|| {
                listed
                    .iter()
                    .find(|a| a.get("name").and_then(Value::as_str) == source.split('@').next())
            })
            .cloned()
            // The first account of an unlisted provider: its preset supplies
            // everything, so the template is only its name.
            .or_else(|| {
                (!source.contains('@') && crate::presets::preset(source).is_some())
                    .then(|| serde_json::json!({ "name": source }))
            })
            .ok_or("Provider template was removed during login")?;
        let mut added = template.clone();
        let account_env = source
            .split_once('@')
            .and_then(|(_, account)| {
                template
                    .get("accounts")
                    .and_then(Value::as_array)?
                    .iter()
                    .find(|a| a.get("name").and_then(Value::as_str) == Some(account))?
                    .get("env")
                    .and_then(Value::as_array)
            })
            .cloned()
            .unwrap_or_default();
        added["name"] = Value::String(agent.name.clone());
        added.as_object_mut().unwrap().remove("accounts");
        added.as_object_mut().unwrap().remove("account_disabled");
        if crate::project_config::is_project(path) {
            added["account_disabled"] = serde_json::json!(false);
        }
        added["account_priority"] = serde_json::json!(agent.account_priority);
        added["lineage"] = serde_json::json!(agent.lineage);
        added["reserve_capacity"] = serde_json::json!(agent.reserve_capacity);
        let variable = directory_variable(provider(agent).unwrap_or(""));
        // A template that inherits its command from the provider preset has
        // no `command` mapping of its own.
        if added.get("command").is_none() {
            added["command"] = serde_json::json!({});
        }
        let env = added["command"]
            .as_object_mut()
            .ok_or("Missing command")?
            .entry("env")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or("Invalid command environment")?;
        env.extend(account_env);
        env.retain(|v| {
            v.get("name").and_then(Value::as_str).is_none_or(|n| {
                n != variable
                    && !(provider(agent) == Some("kimi") && n == "KIMI_CODE_HOME")
                    && !AUTH_ENV.contains(&n)
            })
        });
        env.push(serde_json::json!({"name": variable, "value": agent.env_var(variable)}));
        if provider(agent) == Some("kimi") {
            env.push(
                serde_json::json!({"name": "KIMI_CODE_HOME", "value": agent.env_var(variable)}),
            );
        }
        // Keep the original account ahead of the newly added one by default.
        for a in agents.iter_mut().filter(|a| {
            a.get("name")
                .and_then(Value::as_str)
                .and_then(|n| n.split('@').next())
                .is_some_and(|base| {
                    crate::presets::same_agent_name(base, agent.name.split('@').next().unwrap())
                })
        }) {
            if a.get("account_priority").is_none() {
                a["account_priority"] = serde_json::json!(1);
            }
        }
        // Write only what the new seat changes; presets supply the rest.
        if let Ok(serde_yaml::Value::Mapping(mut entry)) = serde_yaml::to_value(&added) {
            crate::presets::minimize_agent(&mut entry, &crate::config::agent_defaults());
            if let Ok(small) = serde_json::to_value(entry) {
                added = small;
            }
        }
        if crate::project_config::is_project(path) {
            added["account_disabled"] = serde_json::json!(false);
        }
        agents.push(added);
        if let Some(pins) = doc
            .get_mut("pinned_versions")
            .and_then(Value::as_object_mut)
        {
            let prefix = format!("{source}/");
            let inherited: Vec<_> = pins
                .iter()
                .filter_map(|(key, value)| {
                    key.strip_prefix(&prefix)
                        .map(|model| (format!("{}/{model}", agent.name), value.clone()))
                })
                .collect();
            pins.extend(inherited);
        }
        Ok(())
    })
    .await?;
    let cfg = Config::load_or_default(&active).map_err(|e| e.to_string())?;
    let saved = cfg
        .agents
        .iter()
        .find(|a| a.name == agent.name)
        .ok_or("New account was not registered")?
        .clone();
    shared.install_runtime_config(cfg);
    register(shared, &saved);
    Ok(())
}

fn register(shared: &Arc<Shared>, agent: &AgentConfig) {
    {
        let mut headroom = shared.headroom.lock().unwrap();
        headroom.register_agent(&agent.name, agent.budget_prompts_5h);
        headroom.set_login(&agent.name, login_key(agent));
    }
    let specs = crate::downstream::agent_targets(agent);
    shared.llm_proxy.register_agent(agent, &specs);
    let mut targets = shared.targets.lock().unwrap();
    let mut candidates = shared.candidates.lock().unwrap();
    for spec in specs {
        for model in &spec.models {
            let index = candidates.len();
            candidates.push(CandidateRuntime {
                id: CandidateId::new(&agent.name, &model.id),
                display_name: model
                    .display_name
                    .clone()
                    .unwrap_or_else(|| model.id.clone()),
                cost_rank: model.cost_rank,
                config_index: index,
                process_key: spec.key.clone(),
                status: CandidateStatus::Unverified,
                auto_eligible: model.auto_eligible,
            });
        }
        targets.insert(
            spec.key.clone(),
            TargetRuntime {
                credential_generation: None,
                spec,
                conn: None,
                init: None,
                model_config_id: None,
                auth_pending: false,
                dead: None,
                last_respawn: None,
                start_gate: Arc::default(),
                stop: Default::default(),
                stopped: Arc::default(),
            },
        );
    }
}

/// The registered accounts sharing `name`'s provider, in priority order.
pub(crate) fn account_group(shared: &Arc<Shared>, name: &str) -> Vec<String> {
    shared
        .agent_configs()
        .iter()
        .find(|a| a.name == name)
        .and_then(provider)
        .map(|p| accounts(shared, p).into_iter().map(|a| a.name).collect())
        .unwrap_or_default()
}

/// Set fields on an account wherever the document declares it: a standalone
/// `agents[]` entry (what `/login` → Add Account writes) and/or an entry in
/// its base agent's `accounts:` list.
pub(crate) fn set_account_fields(
    doc: &mut Value,
    name: &str,
    standalone: &[(&str, Value)],
    listed: &[(&str, Value)],
) -> Result<(), String> {
    let agents = doc
        .get_mut("agents")
        .and_then(Value::as_array_mut)
        .ok_or("Missing agents configuration")?;
    let mut found = false;
    for a in agents
        .iter_mut()
        .filter(|a| a.get("name").and_then(Value::as_str) == Some(name))
    {
        for (key, value) in standalone {
            a[*key] = value.clone();
        }
        found = true;
    }
    if let Some((base, account)) = name.split_once('@') {
        for list in agents
            .iter_mut()
            .filter(|a| a.get("name").and_then(Value::as_str) == Some(base))
            .filter_map(|a| a.get_mut("accounts").and_then(Value::as_array_mut))
        {
            for a in list
                .iter_mut()
                .filter(|a| a.get("name").and_then(Value::as_str) == Some(account))
            {
                for (key, value) in listed {
                    a[*key] = value.clone();
                }
                found = true;
            }
        }
    }
    if found {
        Ok(())
    } else {
        Err(format!("{name} is not in the router configuration"))
    }
}

/// Move `name` to `position` (0 = drained first) and renumber its whole
/// provider group 1..=N, so every account gets an explicit, distinct priority.
async fn set_priority(shared: &Arc<Shared>, name: &str, position: usize) -> Result<(), String> {
    let mut order = account_group(shared, name);
    order.retain(|n| n != name);
    order.insert(position.min(order.len()), name.to_string());
    let cfg = write_config(shared, |doc| {
        for (index, account) in order.iter().enumerate() {
            let p = serde_json::json!(index + 1);
            set_account_fields(
                doc,
                account,
                &[("account_priority", p.clone())],
                &[("priority", p)],
            )?;
        }
        Ok(())
    })
    .await?;
    shared.install_runtime_config(cfg);
    Ok(())
}

async fn delete_account(shared: &Arc<Shared>, name: &str) -> Result<String, AcpError> {
    if shared.account_login.lock().unwrap().contains(name) {
        return Err(AcpError::invalid_params().data("Cancel this account's login first"));
    }
    let agents = shared.agent_configs();
    let agent = agents
        .iter()
        .find(|a| a.name == name)
        .ok_or_else(|| AcpError::invalid_params().data("Account no longer exists"))?
        .clone();
    // Removal uses the same authority lock as login and refresh.
    let _credential_lock = crate::credentials::lock(&agent)
        .await
        .map_err(|message| AcpError::internal_error().data(message))?;
    let shared_store = directory(&agent).is_some_and(|dir| {
        agents
            .iter()
            .any(|a| a.name != name && registered(a) && directory(a).as_ref() == Some(&dir))
    });
    let cfg = write_config(shared, |doc| {
        let agents = doc
            .get_mut("agents")
            .and_then(Value::as_array_mut)
            .ok_or("Missing agents configuration")?;
        for a in agents
            .iter_mut()
            .filter(|a| a.get("name").and_then(Value::as_str) == Some(name))
        {
            a["account_disabled"] = serde_json::json!(true);
        }
        if let Some((base, account)) = name.split_once('@') {
            for agent in agents
                .iter_mut()
                .filter(|a| a.get("name").and_then(Value::as_str) == Some(base))
            {
                if let Some(list) = agent.get_mut("accounts").and_then(Value::as_array_mut) {
                    for a in list
                        .iter_mut()
                        .filter(|a| a.get("name").and_then(Value::as_str) == Some(account))
                    {
                        a["disabled"] = serde_json::json!(true);
                    }
                }
            }
        }
        if let Some(pins) = doc
            .get_mut("pinned_versions")
            .and_then(Value::as_object_mut)
        {
            pins.retain(|key, _| key.split('/').next() != Some(name));
        }
        Ok(())
    })
    .await
    .map_err(|e| AcpError::invalid_params().data(e))?;
    shared.install_runtime_config(cfg);
    let mut stopped = Vec::new();
    for key in shared.target_keys_for_agent(name) {
        if let Some(target) = shared.targets.lock().unwrap().remove(&key) {
            target.stop.cancel();
            if target.conn.is_some() {
                stopped.push(target.stopped);
            }
        }
        shared.mark_target_dead(&key, "Account removed");
    }
    shared
        .candidates
        .lock()
        .unwrap()
        .retain(|c| c.id.agent != name);
    shared.llm_proxy.remove_agent(name);
    if shared
        .runtime_config()
        .source_path
        .as_deref()
        .is_some_and(crate::project_config::is_project)
    {
        return Ok(
            "Account removed from this project. Its shared login credentials were retained.".into(),
        );
    }
    if shared_store {
        return Ok("Account removed. Credentials were retained because another configured account shares that directory.".into());
    }
    tokio::time::timeout(
        Duration::from_secs(5),
        futures::future::join_all(stopped.iter().map(|done| done.notified())),
    )
    .await
    .map_err(|_| {
        AcpError::internal_error()
            .data("Account removed, but its adapter did not stop. Credentials were retained.")
    })?;
    remove_credentials(&agent).map_err(|e| {
        AcpError::internal_error().data(format!(
            "Account removed, but saved credentials could not be deleted: {e}"
        ))
    })?;
    Ok(
        "Account removed and its saved credentials deleted. Other accounts keep their credentials."
            .into(),
    )
}

fn remove_credentials(agent: &AgentConfig) -> Result<(), String> {
    let Some(dir) = directory(agent) else {
        return Ok(());
    };
    if provider(agent) == Some("claude") {
        // Claude stores unrelated MCP credentials in the same JSON file.
        remove_json_field(&dir.join(".credentials.json"), "claudeAiOauth")?;
        remove_json_field(&dir.join(".claude.json"), "oauthAccount")?;
        if agent
            .env_var("HOME")
            .is_some_and(|home| dir == Path::new(&home).join(".claude"))
        {
            remove_json_field(
                &Path::new(&agent.env_var("HOME").unwrap()).join(".claude.json"),
                "oauthAccount",
            )?;
        }
    } else {
        let path = dir.join(match provider(agent) {
            Some("kimi") => "credentials/kimi-code.json",
            Some("gemini") => "antigravity-cli/antigravity-oauth-token",
            _ => "auth.json",
        });
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn remove_json_field(path: &Path, field: &str) -> Result<(), String> {
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let mut doc: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    if doc
        .as_object_mut()
        .is_none_or(|v| v.remove(field).is_none())
    {
        return Ok(());
    }
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        use std::io::Write;
        let mut file = options.open(&tmp)?;
        file.write_all(serde_json::to_string(&doc)?.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(tmp);
        return Err(e.to_string());
    }
    Ok(())
}

fn acp_error_message(error: AcpError) -> String {
    error
        .data
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or(&error.message)
        .to_string()
}

async fn finish_cli_login<B, C>(
    shared: &Arc<Shared>,
    sid: &str,
    flow: LoginFlow,
    mut on_browser: B,
    mut prompt_code: C,
) -> Result<String, String>
where
    B: FnMut(&str),
    C: FnMut(&str) -> Result<Option<String>, String>,
{
    let mut code_sent = false;
    let mut shown: Option<String> = None;
    loop {
        let status = flow.status.lock().unwrap().clone();
        match status {
            LoginStatus::Success(message) => {
                shared.account_flows.lock().unwrap().remove(sid);
                return Ok(message);
            }
            LoginStatus::Error(message) => {
                shared.account_flows.lock().unwrap().remove(sid);
                return Err(message);
            }
            LoginStatus::Browser(message) if shown.as_ref() != Some(&message) => {
                on_browser(&message);
                shown = Some(message);
                if matches!(flow.provider, "claude" | "gemini") && !code_sent {
                    let finished = || async {
                        loop {
                            let changed = flow.changed.notified();
                            if login_done(&flow) {
                                break;
                            }
                            changed.await;
                        }
                    };
                    let base = code_prompt(flow.provider);
                    let mut prompt = base.to_string();
                    loop {
                        let answer = prompt_code(&prompt)?;
                        let Some(code) = answer else {
                            flow.cancel.cancel();
                            shared.account_flows.lock().unwrap().remove(sid);
                            return Err("Login cancelled.".to_string());
                        };
                        let code = code.trim().to_string();
                        if code.is_empty() {
                            let _ = tokio::time::timeout(BLANK_CODE_SETTLE, finished()).await;
                            if login_done(&flow) {
                                break;
                            }
                            prompt = format!("Not signed in yet. {base}");
                            continue;
                        }
                        if !valid_code(&code, flow.provider) {
                            prompt = format!("That is not an authorization code. {base}");
                            continue;
                        }
                        flow.input
                            .send(code)
                            .await
                            .map_err(|_| "Login ended".to_string())?;
                        code_sent = true;
                        break;
                    }
                }
            }
            _ => {}
        }
        // The code prompt can consume the only notification of browser completion.
        // Read that result immediately instead of waiting for a second status change.
        if !login_done(&flow) {
            flow.changed.notified().await;
        }
    }
}

pub async fn cli_add_account<B, C>(
    shared: &Arc<Shared>,
    provider_name: &str,
    scope: Scope,
    on_browser: B,
    prompt_code: C,
) -> Result<String, String>
where
    B: FnMut(&str),
    C: FnMut(&str) -> Result<Option<String>, String>,
{
    let sid = "cli-configure";
    let paths = Paths::for_session(shared, sid)?;
    if scope == Scope::Project {
        paths.prepare_project(shared)?;
    }
    let (agent, source) = new_account(shared, provider_name).map_err(acp_error_message)?;
    let flow = start_login_with(
        shared,
        sid,
        agent,
        Some((source, paths.path(scope).to_path_buf())),
        false,
    )
    .map_err(acp_error_message)?;
    finish_cli_login(shared, sid, flow, on_browser, prompt_code).await
}

pub async fn cli_relogin_account<B, C>(
    shared: &Arc<Shared>,
    account_name: &str,
    on_browser: B,
    prompt_code: C,
) -> Result<String, String>
where
    B: FnMut(&str),
    C: FnMut(&str) -> Result<Option<String>, String>,
{
    let sid = "cli-configure";
    let agent = shared
        .agent_configs()
        .into_iter()
        .find(|a| a.name == account_name)
        .ok_or_else(|| format!("Account '{account_name}' no longer exists"))?;
    let flow = start_login_with(shared, sid, agent, None, false).map_err(acp_error_message)?;
    finish_cli_login(shared, sid, flow, on_browser, prompt_code).await
}

pub async fn cli_delete_account(
    shared: &Arc<Shared>,
    account_name: &str,
) -> Result<String, String> {
    delete_account(shared, account_name)
        .await
        .map_err(acp_error_message)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliReserveInput {
    Percent(u32),
    UseSystem,
    Cancel,
}

pub trait CliMenuUi {
    fn info(&mut self, message: &str);
    fn success(&mut self, message: &str);
    fn error(&mut self, message: &str);
    fn select(&mut self, title: &str, options: &[String]) -> Option<usize>;
    fn prompt_code(&mut self, prompt: &str) -> Result<Option<String>, String>;
    fn prompt_reserve(
        &mut self,
        title: &str,
        current: f64,
        allow_system_reset: bool,
    ) -> CliReserveInput;
}

pub async fn cli_run_login_menu<U: CliMenuUi>(
    shared: &Arc<Shared>,
    cwd: &Path,
    ui: &mut U,
) -> Result<(), String> {
    let sid = "cli-configure";
    let mut state = Menu::Providers;
    loop {
        let (body, mut options) = menu(shared, sid, &state);
        if matches!(state, Menu::Providers) {
            options.push("Close".into());
        }
        if let Menu::ReserveWindow(name, scope, window) = state.clone() {
            let current = Paths::for_session(shared, sid)
                .and_then(|p| p.reserve(&name, scope))
                .ok()
                .map(|reserve| match window {
                    ReserveWindow::Weekly => reserve.weekly,
                    ReserveWindow::Session => reserve.session,
                })
                .unwrap_or_default();
            match ui.prompt_reserve(&body, current, scope == Scope::Project) {
                CliReserveInput::Cancel => {}
                CliReserveInput::UseSystem if scope == Scope::Project => {
                    match crate::account_scope::set_reserve(shared, sid, &name, scope, window, None)
                        .await
                    {
                        Ok(()) => {
                            ui.success("Project override removed; using system reserve.");
                        }
                        Err(err) => ui.error(&err),
                    }
                }
                CliReserveInput::UseSystem => {}
                CliReserveInput::Percent(value) => {
                    match crate::account_scope::set_reserve(
                        shared,
                        sid,
                        &name,
                        scope,
                        window,
                        Some(value),
                    )
                    .await
                    {
                        Ok(()) => {
                            let mut message =
                                format!("{} reserve set to {value}%.", window.label());
                            if let Some(note) = shadowed_system_reserve(
                                shared,
                                &name,
                                scope,
                                window,
                                i64::from(value),
                            ) {
                                message.push(' ');
                                message.push_str(&note);
                            }
                            ui.success(&message);
                        }
                        Err(err) => ui.error(&err),
                    }
                }
            }
            state = Menu::Reserve(name, scope);
            continue;
        }

        let Some(choice) = ui.select(&body, &options) else {
            return Ok(());
        };
        match state.clone() {
            Menu::Providers if choice == PROVIDERS.len() + 1 => {
                crate::mcp_menu::cli_run_mcp_menu(shared, cwd, ui).await?;
            }
            Menu::Providers if (1..=PROVIDERS.len()).contains(&choice) => {
                state = provider_menu(shared, PROVIDERS[choice - 1]);
            }
            Menu::Providers => return Ok(()),
            Menu::Provider(p, names) => {
                if choice > 0 && choice <= names.len() {
                    state = Menu::Account(names[choice - 1].clone());
                } else if choice == names.len() + 1 {
                    state = Menu::AddScope(p);
                } else {
                    state = Menu::Providers;
                }
            }
            Menu::AddScope(p) => {
                if choice == 1 || choice == 2 {
                    let scope = if choice == 1 {
                        Scope::System
                    } else {
                        Scope::Project
                    };
                    let outcome = {
                        let ui_cell = std::cell::RefCell::new(&mut *ui);
                        cli_add_account(
                            shared,
                            &p,
                            scope,
                            |msg| {
                                ui_cell
                                    .borrow_mut()
                                    .info(&format!("{msg}\nComplete sign-in in your browser."));
                            },
                            |prompt| ui_cell.borrow_mut().prompt_code(prompt),
                        )
                        .await
                    };
                    match outcome {
                        Ok(msg) => ui.success(&msg),
                        Err(err) => ui.error(&err),
                    }
                }
                state = provider_menu(shared, &p);
            }
            Menu::Scope(name) => {
                if choice == 1 || choice == 2 {
                    let scope = if choice == 1 {
                        Scope::System
                    } else {
                        Scope::Project
                    };
                    match crate::account_scope::move_account(shared, sid, &name, scope).await {
                        Ok(()) => ui.success(&format!(
                            "Account moved to {} scope. Login retained.",
                            scope.label()
                        )),
                        Err(error) => ui.error(&format!("Scope change failed: {error}")),
                    }
                }
                state = Menu::Account(name);
            }
            Menu::Account(name) => {
                let Some(agent) = shared.agent_configs().into_iter().find(|a| a.name == name)
                else {
                    ui.error("Account no longer exists");
                    state = Menu::Providers;
                    continue;
                };
                let options = account_options(&agent);
                match choice.checked_sub(1).and_then(|i| options.get(i)) {
                    Some(o) if o == RELOGIN => {
                        let outcome = {
                            let ui_cell = std::cell::RefCell::new(&mut *ui);
                            cli_relogin_account(
                                shared,
                                &name,
                                |msg| {
                                    ui_cell
                                        .borrow_mut()
                                        .info(&format!("{msg}\nComplete sign-in in your browser."));
                                },
                                |prompt| ui_cell.borrow_mut().prompt_code(prompt),
                            )
                            .await
                        };
                        match outcome {
                            Ok(msg) => ui.success(&msg),
                            Err(err) => ui.error(&err),
                        }
                    }
                    Some(o) if o == SET_PRIORITY => state = Menu::Priority(name),
                    Some(o) if o == SYSTEM_RESERVE => state = Menu::Reserve(name, Scope::System),
                    Some(o) if o == PROJECT_RESERVE => state = Menu::Reserve(name, Scope::Project),
                    Some(o) if o == SET_SCOPE => state = Menu::Scope(name),
                    Some(o) if o == DELETE => state = Menu::Delete(name),
                    _ => {
                        state = match provider(&agent) {
                            Some(p) => provider_menu(shared, p),
                            None => Menu::Providers,
                        };
                    }
                }
            }
            Menu::Priority(name) => {
                let group = account_group(shared, &name);
                if choice > 0 && choice <= group.len() {
                    match set_priority(shared, &name, choice - 1).await {
                        Ok(()) => ui.success(&format!("Account moved to position {choice}.")),
                        Err(err) => ui.error(&err),
                    }
                }
                state = Menu::Account(name);
            }
            Menu::Reserve(name, scope) => match choice {
                1 => state = Menu::ReserveWindow(name, scope, ReserveWindow::Weekly),
                2 => state = Menu::ReserveWindow(name, scope, ReserveWindow::Session),
                _ => state = Menu::Account(name),
            },
            Menu::Delete(name) if choice == 2 => {
                match cli_delete_account(shared, &name).await {
                    Ok(msg) => ui.success(&msg),
                    Err(err) => ui.error(&err),
                }
                state = Menu::Providers;
            }
            Menu::Delete(name) => state = Menu::Account(name),
            Menu::ReserveWindow(..) => unreachable!(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_reserve_kept_by_the_project_overlay_is_called_out() {
        let overlay = Path::new("/repo/.router-acp/router.yaml");
        let note = shadowed_note(10.0, 3, ReserveWindow::Weekly, overlay)
            .expect("the overlay's 10% still governs");
        assert!(note.contains("/repo/.router-acp/router.yaml"), "{note}");
        assert!(note.contains("weekly reserve of 10%"), "{note}");
        assert!(note.contains(PROJECT_RESERVE), "{note}");
        assert!(shadowed_note(3.0, 3, ReserveWindow::Weekly, overlay).is_none());
    }

    /// A router config whose `claude` seat uses `<home>/.claude` (shared with
    /// the CLI) and whose `claude@work` seat already has its own directory.
    fn seat_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap();
        let shared = home.join(".claude");
        std::fs::create_dir_all(shared.join("plugins")).unwrap();
        std::fs::write(
            shared.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r"}}"#,
        )
        .unwrap();
        std::fs::write(shared.join("settings.json"), "{}").unwrap();
        std::fs::write(
            shared.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"base@example.test"},"projects":{"/repo":{}},"machineID":"m"}"#,
        )
        .unwrap();
        let work = home.join("work-claude");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join(".credentials.json"), "{}").unwrap();
        let config = home.join("router.yaml");
        std::fs::write(
            &config,
            format!(
                "routers:\n  static: {{candidate: claude/sonnet}}\npinned_versions:\n  claude/sonnet: default\nagents:\n  - name: claude\n    command: {{type: stdio, command: mock-agent, env: [{{name: HOME, value: {h}}}]}}\n    model_selection: {{type: config-option}}\n    models: [{{id: sonnet, cost_rank: 1}}]\n  - name: claude@work\n    command: {{type: stdio, command: mock-agent, env: [{{name: HOME, value: {h}}}, {{name: CLAUDE_CONFIG_DIR, value: {w}}}]}}\n    model_selection: {{type: config-option}}\n    models: [{{id: sonnet, cost_rank: 1}}]\n",
                h = home.display(),
                w = work.display()
            ),
        )
        .unwrap();
        // The seat's own HOME decides where its directory goes, never the
        // HOME of the process running the router.
        let accounts = home.join(".config/kory/accounts");
        (root, config, shared, accounts)
    }

    #[test]
    fn a_shared_default_seat_becomes_an_account_holding_only_its_login() {
        let (_root, config, shared, accounts) = seat_fixture();
        let original = std::fs::read(shared.join(".credentials.json")).unwrap();
        let report = adopt_seat_directories(&config).unwrap();
        let cfg = Config::from_file(&config).unwrap();
        let claude = cfg
            .agents
            .iter()
            .find(|a| a.name.starts_with("claude@") && a.name != "claude@work")
            .expect("the base seat is now an account");
        let id = claude.name.strip_prefix("claude@").unwrap();
        assert!(
            id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "{}",
            claude.name
        );
        let seat = accounts.join(&claude.name);
        assert_eq!(
            report,
            [format!(
                "claude: now account {} in {}",
                claude.name,
                seat.display()
            )]
        );
        assert!(cfg.agents.iter().all(|a| a.name != "claude"));
        assert_eq!(claude.lineage.as_deref(), Some("claude"));
        // Exact references follow the rename.
        let pins = std::fs::read_to_string(&config).unwrap();
        assert!(pins.contains(&format!("{}/sonnet", claude.name)), "{pins}");
        assert!(!pins.contains("claude/sonnet"), "{pins}");
        // The folder holds the login and nothing else.
        let mut entries: Vec<_> = std::fs::read_dir(&seat)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(entries, [".claude.json", ".credentials.json"]);
        // Of Claude's client state, the account keeps only who signed in.
        let state: Value =
            serde_json::from_slice(&std::fs::read(seat.join(".claude.json")).unwrap()).unwrap();
        assert_eq!(
            state,
            serde_json::json!({"oauthAccount": {"emailAddress": "base@example.test"}})
        );
        assert_eq!(identity(claude).0, "base@example.test");
        // Copied: the native CLI keeps its own login and stays signed in.
        assert_eq!(
            std::fs::read(shared.join(".credentials.json")).unwrap(),
            original
        );
        assert_eq!(
            std::fs::read(seat.join(".credentials.json")).unwrap(),
            original
        );
        assert!(
            std::fs::symlink_metadata(seat.join(".credentials.json"))
                .unwrap()
                .is_file()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(seat.join(".credentials.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(
            claude.env_var("CLAUDE_CONFIG_DIR").as_deref(),
            Some(seat.to_str().unwrap())
        );
        assert_eq!(crate::credentials::directory(claude), Some(seat.clone()));
        // Its adapters still read the computer-wide configuration.
        assert_eq!(
            crate::credentials::configuration_directory(claude, &seat),
            shared
        );
        // A seat that already had its own directory is untouched.
        let work = cfg.agents.iter().find(|a| a.name == "claude@work").unwrap();
        assert!(
            work.env_var("CLAUDE_CONFIG_DIR")
                .unwrap()
                .ends_with("work-claude")
        );
        assert!(!accounts.join("claude@work").exists());
        // Idempotent: the next start finds nothing to move.
        let before = std::fs::read_to_string(&config).unwrap();
        assert!(adopt_seat_directories(&config).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
    }

    #[cfg(unix)]
    #[test]
    fn an_unsaved_configuration_removes_the_copied_login() {
        use std::os::unix::fs::PermissionsExt;
        let (_root, original, shared, accounts) = seat_fixture();
        // The atomic save writes a temp file beside the config; forbid only
        // that. Its lock lives outside the configuration directory.
        let dir = original.parent().unwrap().join("conf");
        std::fs::create_dir(&dir).unwrap();
        let config = dir.join("router.yaml");
        std::fs::rename(&original, &config).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = adopt_seat_directories(&config);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err(), "{result:?}");
        assert!(
            shared.join(".credentials.json").is_file(),
            "the CLI's own login is untouched"
        );
        assert!(
            no_accounts(&accounts),
            "the new account directory was removed"
        );
    }

    fn no_accounts(accounts: &Path) -> bool {
        std::fs::read_dir(accounts).map_or(true, |mut entries| entries.next().is_none())
    }

    #[test]
    fn a_busy_configuration_defers_the_move() {
        let (_root, config, shared, accounts) = seat_fixture();
        let _held = ConfigLock::acquire(config.clone()).unwrap();
        let report = adopt_seat_directories(&config).unwrap();
        assert!(report[0].contains("busy"), "{report:?}");
        assert!(shared.join(".credentials.json").is_file());
        assert!(
            no_accounts(&accounts),
            "nothing changes while another router holds the lock"
        );
    }

    #[cfg(unix)]
    #[test]
    fn configuration_aliases_share_a_lock_outside_config() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("router.yaml");
        let alias = root.path().join("alias.yaml");
        std::fs::write(&config, "agents: []").unwrap();
        std::os::unix::fs::symlink(&config, &alias).unwrap();
        let held = ConfigLock::acquire(config.clone()).unwrap();
        assert!(ConfigLock::acquire(alias.clone()).is_err());
        assert!(!config.with_extension("accounts.lock").exists());
        assert!(!alias.with_extension("accounts.lock").exists());
        drop(held);
        assert!(ConfigLock::acquire(alias).is_ok());
    }

    #[test]
    fn commands_ignore_goose_turn_context_in_any_block() {
        let ctx = "<turn-context>\n<t>2026</t>\n</turn-context>";
        let blocks = |parts: &[&str]| -> Vec<ContentBlock> {
            parts
                .iter()
                .map(|p| ContentBlock::from(p.to_string()))
                .collect()
        };
        assert_eq!(text(&blocks(&["/usage"])).as_deref(), Some("/usage"));
        assert_eq!(text(&blocks(&["/usage", ctx])).as_deref(), Some("/usage"));
        assert_eq!(text(&blocks(&[ctx, "/login"])).as_deref(), Some("/login"));
        assert_eq!(
            text(&blocks(&[&format!("{ctx}\n\n/login code abc")])).as_deref(),
            Some("/login code abc")
        );
        assert_eq!(text(&blocks(&[&format!("2\n{ctx}")])).as_deref(), Some("2"));
        let memo = "Conversation context from goose before this ACP provider session was created:\n\n[user]: /login\n\nCurrent user request follows.";
        assert_eq!(text(&blocks(&[memo, "/login"])).as_deref(), Some("/login"));
        assert_eq!(
            text(&blocks(&["/usage", "and explain it"])).as_deref(),
            Some("/usage\nand explain it")
        );
    }

    #[test]
    fn browser_output_waits_for_complete_urls_and_device_codes() {
        assert!(browser_message("https://example.test/de", "claude").is_none());
        assert_eq!(
            browser_message("https://example.test/device\n", "claude").as_deref(),
            Some("Open https://example.test/device")
        );
        assert!(browser_message("https://example.test/device\nABCD-EFGH", "codex").is_none());
        assert_eq!(
            browser_message("https://example.test/device\nABCD-EFGH-4242\n", "codex").as_deref(),
            Some("Open https://example.test/device\nDevice code: ABCD-EFGH-4242")
        );
        assert_eq!(
            browser_message(
                "\x1b[94mhttps://auth.openai.com/codex/device\x1b[0m\n\x1b[94mLWD3-2FXYY\x1b[0m\n",
                "codex",
            )
            .as_deref(),
            Some("Open https://auth.openai.com/codex/device\nDevice code: LWD3-2FXYY")
        );
        // Claude 2.1 prints the manual sign-in link as an OSC 8 hyperlink.
        let url = "https://claude.com/cai/oauth/authorize?code=true&client_id=c&state=s1";
        assert_eq!(
            browser_message(
                &format!("Opening browser to sign in\nIf the browser didn't open, visit: \x1b]8;;{url}\x07{url}\x1b]8;;\x07\nPaste code here if prompted >"),
                "claude",
            )
            .as_deref(),
            Some(format!("Open {url}").as_str())
        );
        assert_eq!(
            browser_message(
                &format!("visit: \x1b]8;;{url}\x1b\\{url}\x1b]8;;\x1b\\\n"),
                "claude"
            )
            .as_deref(),
            Some(format!("Open {url}").as_str()),
            "the ST terminator form strips too"
        );
        assert_eq!(
            plan_label("claude", "default_claude_max_20x"),
            "Personal 20x Max"
        );
    }

    #[test]
    fn claude_subscription_ownership_precedes_its_rate_tier() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("claude");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join(".credentials.json"),
            r#"{"claudeAiOauth":{"subscriptionType":"team","rateLimitTier":"default_claude_max_5x"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"team@example.test"}}"#,
        )
        .unwrap();
        let agent: AgentConfig = serde_yaml::from_str(&format!(
            "name: claude@team\ncommand: {{type: stdio, command: mock, env: [{{name: CLAUDE_CONFIG_DIR, value: {}}}]}}\nmodel_selection: {{type: config-option}}\nmodels: [{{id: opus, cost_rank: 3}}]\n",
            dir.display()
        ))
        .unwrap();
        assert_eq!(
            identity(&agent),
            ("team@example.test".into(), Some("Team".into()))
        );
    }

    #[test]
    fn gemini_account_is_its_agy_login() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("gemini");
        std::fs::create_dir_all(dir.join("antigravity-cli")).unwrap();
        std::fs::write(
            dir.join("antigravity-cli/antigravity-oauth-token"),
            r#"{"token":{"access_token":"a","refresh_token":"r"},"id_token_email":"person@example.test"}"#,
        )
        .unwrap();
        let agent: AgentConfig = serde_yaml::from_str(&format!(
            "name: work\ncommand: {{type: stdio, command: /opt/bin/agy, env: [{{name: ANTIGRAVITY_GEMINI_DIR, value: {}}}]}}\nmodel_selection: {{type: config-option}}\nmodels: [{{id: gemini-4-neon, cost_rank: 3}}]\n",
            dir.display()
        ))
        .unwrap();
        assert_eq!(provider(&agent), Some("gemini"));
        assert_eq!(identity(&agent), ("person@example.test".into(), None));
        assert_eq!(
            login_command_line(&agent, "gemini", Some(&dir)),
            (
                "agy".to_string(),
                ["acp", "--login", "--gemini-dir", &dir.to_string_lossy()]
                    .map(String::from)
                    .to_vec()
            )
        );
        assert_eq!(login_command_line(&agent, "grok", Some(&dir)).1, ["login"]);
    }

    #[test]
    fn google_authorization_codes_are_accepted_only_for_gemini() {
        for code in [
            "4/0Abc-_x",
            "http://localhost:8085/?state=s&code=4/0AUn6Hd-ZR7G_x&scope=https://www.googleapis.com/auth/x",
        ] {
            assert!(valid_code(code, "gemini"), "{code}");
            assert!(!valid_code(code, "claude"), "{code}");
        }
        assert!(!valid_code("4/0A b", "gemini"));
        assert!(valid_code("abcd#ef_g-h", "claude"));
        assert!(code_prompt("gemini").starts_with("Paste the Gemini authorization code"));
        assert_eq!(
            code_prompt("gemini").strip_prefix("Paste the Gemini"),
            CLAUDE_CODE_PROMPT.strip_prefix("Paste the Claude")
        );
        assert_eq!(
            browser_message("Open this link in a browser to log in with Google:\n\n  https://accounts.google.com/o/oauth2/auth?x=1\n\nThen paste", "gemini").as_deref(),
            Some("Open https://accounts.google.com/o/oauth2/auth?x=1")
        );
    }

    #[test]
    fn native_commands_survive_downstream_command_updates() {
        let frame = agent_client_protocol::UntypedMessage::new("session/update", serde_json::json!({"sessionId":"s", "update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"help","description":"Provider help"},{"name":"login","description":"Provider login"},{"name":"mcp","description":"Provider MCP"}]}})).unwrap();
        let merged = merge_commands(frame).unwrap();
        let commands = merged
            .params()
            .pointer("/update/availableCommands")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(
            commands
                .iter()
                .map(|c| c["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["help", "login", "usage", "mcp", "model", "effort"]
        );
        assert_eq!(commands[1]["description"], "Manage provider accounts");
        assert_eq!(
            commands[3]["description"],
            "Manage the router's MCP server sign-ins"
        );
    }

    #[tokio::test]
    async fn set_priority_moves_an_added_account_first_and_saves_it() {
        // The shape `/login` → Add Account leaves: the original standalone
        // agent plus a standalone `claude@<id>` copy.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("router.yaml");
        let agent = |name: &str, priority: u32| {
            format!(
                "  - name: {name}\n    account_priority: {priority}\n    command: {{type: stdio, command: mock, env: [{{name: CLAUDE_CONFIG_DIR, value: {}}}]}}\n    model_selection: {{type: config-option}}\n    models: [{{id: opus, cost_rank: 3}}]\n",
                dir.path().join(name).display()
            )
        };
        let yaml = format!(
            "state_file: {}\nagents:\n{}{}",
            dir.path().join("state.db").display(),
            agent("claude", 0),
            agent("claude@added", 1),
        );
        std::fs::write(&path, &yaml).unwrap();
        let shared = Shared::new(Config::from_file(&path).unwrap()).unwrap();
        assert_eq!(account_group(&shared, "claude"), ["claude", "claude@added"]);
        set_priority(&shared, "claude@added", 0).await.unwrap();
        assert_eq!(account_group(&shared, "claude"), ["claude@added", "claude"]);
        let saved = Config::from_file(&path).unwrap();
        let priority = |name: &str| {
            saved
                .agents
                .iter()
                .find(|a| a.name == name)
                .unwrap()
                .account_priority
        };
        assert_eq!(priority("claude@added"), Some(1));
        assert_eq!(priority("claude"), Some(2));
    }

    #[test]
    fn reserve_edit_targets_standalone_and_listed_accounts() {
        let mut doc: Value = serde_yaml::from_str(
            "agents:\n  - name: claude\n  - name: claude@added\n  - name: codex\n    accounts: [{name: work}, {name: home}]\n",
        )
        .unwrap();
        let reserve = serde_json::json!({"weekly": 10.0, "session": 20.0});
        set_account_fields(
            &mut doc,
            "claude@added",
            &[("reserve_capacity", reserve.clone())],
            &[("reserve_capacity", reserve.clone())],
        )
        .unwrap();
        set_account_fields(
            &mut doc,
            "codex@home",
            &[("account_priority", serde_json::json!(0))],
            &[("priority", serde_json::json!(0))],
        )
        .unwrap();
        assert_eq!(doc["agents"][1]["reserve_capacity"], reserve);
        assert!(doc["agents"][0].get("reserve_capacity").is_none());
        assert_eq!(doc["agents"][2]["accounts"][1]["priority"], 0);
        assert!(doc["agents"][2].get("account_priority").is_none());
        assert!(set_account_fields(&mut doc, "codex@gone", &[], &[]).is_err());
    }

    #[tokio::test]
    async fn added_account_inherits_runtime_pins_scores_pricing_and_lineage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("router.yaml");
        let yaml = format!(
            r#"
state_file: {}
pinned_versions: {{claude/opus: claude-opus-4-6}}
agents:
  - name: claude
    lineage: anthropic
    command: {{type: stdio, command: mock, env: [{{name: HOME, value: {}}}]}}
    model_selection: {{type: config-option}}
    models:
      - id: opus
        cost_rank: 3
        versions: [{{api_model: claude-opus-4-6, pricing: {{input_per_mtok: 5, output_per_mtok: 25}}}}]
"#,
            dir.path().join("state.db").display(),
            dir.path().display()
        );
        std::fs::write(&path, yaml).unwrap();
        let shared = Shared::new(Config::from_file(&path).unwrap()).unwrap();
        let (agent, source) = new_account(&shared, "claude").unwrap();
        publish_added(&shared, &agent, &source, &CancellationToken::new())
            .await
            .unwrap();
        let candidate = CandidateId::new(&agent.name, "opus");
        let cfg = shared.runtime_config();
        assert_eq!(cfg.wire_api_model(&candidate), "claude-opus-4-6");
        assert!(
            cfg.declared_version(&candidate, "claude-opus-4-6")
                .is_some()
        );
        assert_eq!(
            shared
                .pricing_for("new", &candidate)
                .unwrap()
                .input_per_mtok,
            5.0
        );
        assert_eq!(
            shared.scores_for("new", &candidate).context_window,
            shared
                .scores()
                .lookup_exact(&CandidateId::new(&agent.name, "claude-opus-4-6"))
                .context_window
        );
        assert_eq!(
            crate::session::agent_lineage(&cfg, &agent.name),
            "anthropic"
        );
        assert!(shared.candidate_runtime(&candidate).is_some());
        assert_eq!(
            Config::from_file(&path).unwrap().wire_api_model(&candidate),
            "claude-opus-4-6"
        );
    }

    #[tokio::test]
    async fn first_login_of_an_unlisted_provider_adds_it_from_its_preset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("router.yaml");
        // `providers:` points the preset's HOME at the temp dir, so the new
        // account directory stays inside it.
        let yaml = format!(
            r#"
state_file: {}
providers:
  gemini:
    command: {{env: [{{name: HOME, value: {home}}}]}}
agents:
  - name: claude
    command: {{type: stdio, command: mock, env: [{{name: HOME, value: {home}}}]}}
    model_selection: {{type: config-option}}
    models: [{{id: opus, cost_rank: 3}}]
"#,
            dir.path().join("state.db").display(),
            home = dir.path().display()
        );
        std::fs::write(&path, yaml).unwrap();
        let shared = Shared::new(Config::from_file(&path).unwrap()).unwrap();
        let (agent, source) = new_account(&shared, "gemini").unwrap();
        assert_eq!(source, "gemini");
        assert!(agent.name.starts_with("gemini@"));
        assert_eq!(provider(&agent), Some("gemini"));
        let account_dir = dir.path().join(".config/kory/accounts").join(&agent.name);
        assert!(account_dir.is_dir());
        assert_eq!(
            agent.env_var("ANTIGRAVITY_GEMINI_DIR").as_deref(),
            Some(account_dir.to_str().unwrap())
        );
        publish_added(&shared, &agent, &source, &CancellationToken::new())
            .await
            .unwrap();
        let saved = Config::from_file(&path).unwrap();
        let added = saved
            .agents
            .iter()
            .find(|a| a.name == agent.name)
            .expect("the new account is saved");
        assert_eq!(provider(added), Some("gemini"));
        assert!(!added.models.is_empty(), "the preset supplies its models");
        assert_eq!(
            added.env_var("ANTIGRAVITY_GEMINI_DIR").as_deref(),
            Some(account_dir.to_str().unwrap())
        );
        assert_eq!(saved.agents.len(), 2, "claude stays as it was");
        assert!(shared.agent_configs().iter().any(|a| a.name == agent.name));
    }

    /// A Grok login in `dir`, keyed the way Grok 1.0.46 keys it: by issuer
    /// and principal id. Token values are synthetic.
    fn grok_login(dir: &Path, principal: &str, email: &str, refresh: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let mut auth = serde_json::Map::new();
        auth.insert(
            format!("https://auth.x.ai::{principal}"),
            serde_json::json!({
                "key": "synthetic-access",
                "refresh_token": refresh,
                "create_time": "2026-11-01T00:00:00Z",
                "email": email
            }),
        );
        std::fs::write(dir.join("auth.json"), Value::Object(auth).to_string()).unwrap();
    }

    /// The `agents:` entry of a Grok account with its own directory.
    fn grok_entry(name: &str, home: &Path, dir: &Path, priority: u32) -> String {
        format!(
            "  - name: {name}\n    account_priority: {priority}\n    command: {{type: stdio, command: grok, env: [{{name: HOME, value: {}}}, {{name: GROK_HOME, value: {}}}]}}\n    model_selection: {{type: config-option}}\n    models: [{{id: grok-4.7, cost_rank: 1}}]\n",
            home.display(),
            dir.display()
        )
    }

    fn grok_agent(name: &str, home: &Path, dir: &Path) -> AgentConfig {
        serde_yaml::from_str(
            grok_entry(name, home, dir, 1)
                .trim_start()
                .trim_start_matches("- ")
                .replace("\n    ", "\n")
                .as_str(),
        )
        .unwrap()
    }

    #[test]
    fn one_xai_principal_is_one_login_whatever_its_directory() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let (a, b, c) = (home.join("a"), home.join("b"), home.join("c"));
        grok_login(&a, "principal-1", "person@example.test", "r1");
        grok_login(&b, "principal-1", "Person@Example.test", "r2");
        grok_login(&c, "principal-2", "person@example.test", "r3");
        let key = |name: &str, dir: &Path| login_key(&grok_agent(name, home, dir));
        let first = key("grok@a", &a).expect("a signed-in Grok account has a login");
        assert!(first.starts_with("grok:"), "{first}");
        assert!(!first.contains("principal-1"), "the key is a fingerprint");
        assert_eq!(key("grok@b", &b).as_deref(), Some(first.as_str()));
        assert_ne!(
            key("grok@c", &c).as_deref(),
            Some(first.as_str()),
            "another xAI user with the same email is another account"
        );

        // One team principal is shared by its members: each user is a login.
        let team = |dir: &Path, user: &str| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(
                dir.join("auth.json"),
                serde_json::json!({"https://auth.x.ai::team-1": {
                    "key": "synthetic-access", "refresh_token": "r",
                    "create_time": "2026-11-01T00:00:00Z",
                    "principal_type": "Team", "user_id": user,
                    "email": format!("{user}@example.test")
                }})
                .to_string(),
            )
            .unwrap();
        };
        let (t1, t2, t3) = (home.join("t1"), home.join("t2"), home.join("t3"));
        team(&t1, "user-1");
        team(&t2, "user-2");
        team(&t3, "user-1");
        let member = key("grok@t1", &t1).unwrap();
        assert_ne!(
            key("grok@t2", &t2).as_deref(),
            Some(member.as_str()),
            "two members of one xAI team are two accounts"
        );
        assert_eq!(key("grok@t3", &t3).as_deref(), Some(member.as_str()));

        // A legacy login carries no principal: its email is the identity.
        let legacy = home.join("legacy");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(
            legacy.join("auth.json"),
            r#"{"https://accounts.x.ai/sign-in":{"key":"synthetic-access","email":"old@example.test"}}"#,
        )
        .unwrap();
        assert!(key("grok@legacy", &legacy).is_some());

        // A seat on the CLI's shared default directory groups with nothing.
        grok_login(
            &home.join(".grok"),
            "principal-1",
            "person@example.test",
            "r4",
        );
        let default: AgentConfig = serde_yaml::from_str(&format!(
            "name: grok\ncommand: {{type: stdio, command: grok, env: [{{name: HOME, value: {}}}]}}\nmodel_selection: {{type: config-option}}\nmodels: [{{id: grok-4.7, cost_rank: 1}}]\n",
            home.display()
        ))
        .unwrap();
        assert_eq!(login_key(&default), None);
        // Neither does an account whose login cannot be read.
        assert_eq!(key("grok@empty", &home.join("empty")), None);
    }

    #[test]
    fn duplicates_are_distinct_directories_of_one_login_with_the_same_models() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let (x, y) = (home.join("x"), home.join("y"));
        let mut other_models = grok_agent("grok@models", home, &y);
        other_models.models.clear();
        let mut agents = vec![
            grok_agent("grok@second", home, &y),
            grok_agent("grok@shared", home, &x),
            grok_agent("grok@first", home, &x),
            other_models,
        ];
        agents[0].account_priority = Some(2);
        agents[1].account_priority = Some(1);
        agents[2].account_priority = Some(1);
        agents[3].account_priority = Some(3);
        let same = |_: &AgentConfig| Some("grok:same".to_string());
        // `grok@shared` and `grok@first` share one directory: one seat already.
        // `grok@models` serves other models. Only `grok@second` is a duplicate,
        // of the first account in drain order.
        assert_eq!(
            same_login_duplicates(&agents, same),
            [("grok@shared".to_string(), "grok@second".to_string())]
        );
        assert!(same_login_duplicates(&agents, |_| None).is_empty());
    }

    /// Two Grok entries signed in as one xAI login (the operator's case: one
    /// login added twice), and a third, different login.
    fn same_login_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().to_path_buf();
        let accounts = home.join(".config/kory/accounts");
        let (keep, dup, other) = (
            accounts.join("grok@752d"),
            accounts.join("grok@7cc4"),
            accounts.join("grok@3d9b"),
        );
        grok_login(&keep, "principal-1", "person@example.test", "older");
        grok_login(&dup, "principal-1", "person@example.test", "newer");
        grok_login(&other, "principal-2", "other@example.test", "other");
        // The duplicate holds the login's newest credential.
        std::fs::File::options()
            .write(true)
            .open(keep.join("auth.json"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        let config = home.join("router.yaml");
        std::fs::write(
            &config,
            format!(
                "state_file: {}\nrouters:\n  static: {{candidate: grok@7cc4/grok-4.7}}\nagents:\n{}{}{}",
                home.join("state.db").display(),
                grok_entry("grok@752d", &home, &keep, 1),
                grok_entry("grok@7cc4", &home, &dup, 2),
                grok_entry("grok@3d9b", &home, &other, 3),
            ),
        )
        .unwrap();
        (root, config, keep, dup)
    }

    #[test]
    fn one_login_loads_as_one_account() {
        let (_root, config, _, _) = same_login_fixture();
        let names: Vec<_> = Config::from_file(&config)
            .unwrap()
            .agents
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(names, ["grok@752d", "grok@3d9b"]);
    }

    #[test]
    fn duplicates_merge_into_one_account_holding_the_newest_credential() {
        let (_root, config, keep, dup) = same_login_fixture();
        let newest = std::fs::read(dup.join("auth.json")).unwrap();
        let report = merge_same_login_accounts(&config).unwrap();
        assert_eq!(
            report,
            ["grok@7cc4: same login as grok@752d; merged into grok@752d"]
        );
        let saved = std::fs::read_to_string(&config).unwrap();
        assert!(!saved.contains("grok@7cc4"), "{saved}");
        assert!(saved.contains("grok@752d/grok-4.7"), "{saved}");
        assert!(saved.contains("grok@3d9b"), "{saved}");
        assert_eq!(std::fs::read(keep.join("auth.json")).unwrap(), newest);
        assert!(!dup.exists(), "the duplicate's own directory is retired");
        let names: Vec<_> = Config::from_file(&config)
            .unwrap()
            .agents
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(names, ["grok@752d", "grok@3d9b"]);
        assert!(merge_same_login_accounts(&config).unwrap().is_empty());
    }

    #[test]
    fn a_survivor_with_the_newer_credential_keeps_it() {
        let (_root, config, keep, dup) = same_login_fixture();
        std::fs::File::options()
            .write(true)
            .open(dup.join("auth.json"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(7200))
            .unwrap();
        let own = std::fs::read(keep.join("auth.json")).unwrap();
        merge_same_login_accounts(&config).unwrap();
        assert_eq!(std::fs::read(keep.join("auth.json")).unwrap(), own);
    }

    #[tokio::test(start_paused = true)]
    async fn browser_completion_during_blank_code_wait_needs_no_second_notification() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let config = home.join("router.yaml");
        std::fs::write(
            &config,
            format!(
                "state_file: {}\nagents:\n{}",
                home.join("state.db").display(),
                grok_entry("grok@752d", home, &home.join("account"), 1)
            ),
        )
        .unwrap();
        let shared = Shared::new(Config::from_file(&config).unwrap()).unwrap();
        for success in [true, false] {
            let (input, _rx) = tokio::sync::mpsc::channel(1);
            let flow = LoginFlow {
                provider: "claude",
                input,
                cancel: CancellationToken::new(),
                status: Arc::new(Mutex::new(LoginStatus::Browser("open browser".into()))),
                changed: Arc::default(),
            };
            shared
                .account_flows
                .lock()
                .unwrap()
                .insert("parent".into(), flow.clone());
            let browser = flow.clone();
            let mut asked = false;
            let login = finish_cli_login(
                &shared,
                "parent",
                flow,
                |_| {},
                |_| {
                    assert!(!asked, "completion must not prompt again");
                    asked = true;
                    let browser = browser.clone();
                    tokio::spawn(async move {
                        browser.set(if success {
                            LoginStatus::Success("done".into())
                        } else {
                            LoginStatus::Error("failed".into())
                        });
                    });
                    Ok(Some(String::new()))
                },
            );
            let result = tokio::time::timeout(std::time::Duration::from_secs(10), login)
                .await
                .expect("login waited after completion");
            assert_eq!(
                result,
                if success {
                    Ok("done".into())
                } else {
                    Err("failed".into())
                }
            );
            assert!(!shared.account_flows.lock().unwrap().contains_key("parent"));
        }
    }

    #[tokio::test]
    async fn signing_in_to_a_connected_login_updates_that_account() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let accounts = home.join(".config/kory/accounts");
        let connected = accounts.join("grok@752d");
        grok_login(&connected, "principal-1", "person@example.test", "old");
        let config = home.join("router.yaml");
        std::fs::write(
            &config,
            format!(
                "state_file: {}\nagents:\n{}",
                home.join("state.db").display(),
                grok_entry("grok@752d", home, &connected, 1)
            ),
        )
        .unwrap();
        let shared = Shared::new(Config::from_file(&config).unwrap()).unwrap();

        let again = accounts.join("grok@again");
        grok_login(&again, "principal-1", "person@example.test", "fresh");
        let fresh = std::fs::read(again.join("auth.json")).unwrap();
        let existing = fold_into_existing(&shared, &grok_agent("grok@again", home, &again))
            .expect("the login is already connected")
            .unwrap();
        assert_eq!(existing.name, "grok@752d");
        assert_eq!(std::fs::read(connected.join("auth.json")).unwrap(), fresh);

        let other = accounts.join("grok@other");
        grok_login(&other, "principal-2", "other@example.test", "other");
        assert!(fold_into_existing(&shared, &grok_agent("grok@other", home, &other)).is_none());
        assert_eq!(shared.agent_configs().len(), 1, "no second account");
    }
}
