//! Router session state, pin map, id remapping, callback forwarding, and the
//! upstream ACP agent surface.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};

use agent_client_protocol::schema::ProtocolVersion;

use agent_client_protocol::schema::v1::{
    AgentCapabilities, AuthMethod, AuthMethodAgent, AuthenticateRequest, AuthenticateResponse,
    CancelNotification, ClientCapabilities, CloseSessionRequest, CloseSessionResponse,
    ConfigOptionUpdate, ContentBlock, ContentChunk, DeleteSessionRequest, Error as AcpError,
    Implementation, InitializeRequest, InitializeResponse, KillTerminalRequest,
    ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, McpCapabilities, McpServer,
    NewSessionRequest, NewSessionResponse, PromptCapabilities, PromptRequest, PromptResponse,
    ReleaseTerminalRequest, ResumeSessionRequest, SessionCapabilities, SessionConfigId,
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelectGroup, SessionConfigSelectOption, SessionInfoUpdate, SessionNotification,
    SessionUpdate, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse,
    SetSessionModeRequest, StopReason, TerminalOutputRequest, WaitForTerminalExitRequest,
};
use agent_client_protocol::{
    Agent as AgentPeer, Client as ClientPeer, ConnectTo, ConnectionTo, Dispatch, Handled,
    RequestCancellation, Responder, on_receive_dispatch, on_receive_notification,
    on_receive_request,
};

use crate::candidate::{
    CandidateId, EffortLevel, EffortResolution, RequiredCaps, ScoreTable, TaskClass,
};
use crate::classifier::{
    ClassifierRules, ClassifyInput, automatic_effort, classify, cwd_language_fingerprint,
};
use crate::config::{
    Config, DisclosureMode, EscalationPath, RouteSelection, SkillRoute, StrategyKind,
};
use crate::downstream::{
    MISSING_FROM_BINARY, ProcessKey, ProcessTargetSpec, SelectionKind, build_targets,
    find_model_option, is_auth_required, probe_target, select_values, selector_row,
    selector_value_to_send, start_downstream, verify_model_selected,
};
use crate::headroom::HeadroomTracker;
use crate::relay;
use crate::state::{PersistedSession, StateStore};
use crate::strategies::{
    CandidateView, OverrideSource, RankedCandidate, RouteContext, make_strategy,
};

/// Status of one `(agent, model)` candidate.
#[derive(Debug, Clone, PartialEq)]
pub enum CandidateStatus {
    Unverified,
    Routeable,
    AuthPending,
    Invalid(String),
    /// The owning downstream process died (outage). Unlike `Invalid`, this
    /// is recoverable: the router respawns and re-probes the target on the
    /// next routing decision (subject to `failover.respawn_cooldown_secs`).
    Down(String),
}

#[derive(Debug, Clone)]
pub struct CandidateRuntime {
    pub id: CandidateId,
    pub display_name: String,
    pub cost_rank: u32,
    pub config_index: usize,
    pub process_key: ProcessKey,
    pub status: CandidateStatus,
    /// Mirrors `models[].auto_eligible`: false keeps the candidate out of
    /// every automatic selection pool while leaving it explicitly selectable.
    pub auto_eligible: bool,
}

/// Runtime state for one downstream process target.
pub struct TargetRuntime {
    pub spec: ProcessTargetSpec,
    pub conn: Option<ConnectionTo<AgentPeer>>,
    pub init: Option<InitializeResponse>,
    pub model_config_id: Option<SessionConfigId>,
    pub auth_pending: bool,
    pub credential_generation: Option<String>,
    pub dead: Option<String>,
    /// Last respawn attempt for a dead target (cooldown bookkeeping).
    pub last_respawn: Option<std::time::Instant>,
    /// Held only across a cold start + probe, so two sessions opening the
    /// same missing process start it once.
    pub start_gate: Arc<tokio::sync::Mutex<()>>,
    pub stop: tokio_util::sync::CancellationToken,
    pub stopped: Arc<tokio::sync::Notify>,
}

/// Where messages from a downstream session should be routed.
#[derive(Clone)]
pub enum DownstreamRoute {
    /// A pinned (or loading) primary session: relay to the client under the
    /// router session id.
    Primary { router_sid: String },
    /// A delegated sub-session: capture agent output, forward
    /// permission/fs/terminal callbacks under the parent's session id.
    Delegate {
        parent_router_sid: String,
        capture: Arc<Mutex<String>>,
        diagnostics: Arc<Mutex<crate::codex_diagnostics::Diagnostics>>,
    },
    /// A tool-free pre-classification session. Any attempted tool use or
    /// downstream callback is a safety violation, never a parent callback.
    PreClass {
        capture: Arc<Mutex<String>>,
        violation: Arc<AtomicBool>,
    },
}

#[derive(Debug, Clone)]
pub struct PinInfo {
    pub candidate: CandidateId,
    pub process_key: ProcessKey,
    pub downstream_sid: String,
    /// Mode ids the pinned downstream session advertised at creation.
    pub available_modes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DelegateHandle {
    pub process_key: ProcessKey,
    pub downstream_sid: String,
}

/// A delegate sub-session kept open across multiple turns so the parent
/// can send follow-up instructions to the same sub-agent (preserving its
/// context) rather than re-briefing a fresh session each time.
pub struct LiveDelegate {
    /// Original routing/workspace inputs for an account handoff. Synthetic
    /// lifecycle-only delegates may omit these.
    pub resume_args: Option<crate::delegate_mcp::DelegateTaskArgs>,
    pub parent_sid: String,
    pub process_key: ProcessKey,
    pub downstream_sid: String,
    pub candidate: CandidateId,
    /// The sub-agent's captured output buffer (cleared before each follow-up).
    pub capture: Arc<Mutex<String>>,
    /// State-DB row id for this delegate, for follow-up logging.
    pub sub_sid: String,
    /// The start event sent to `delegation.lifecycle_hook`, if one is
    /// configured; its stop event is sent when the delegate is closed.
    pub lifecycle: Option<crate::delegate_hook::DelegateEvent>,
    /// Router worker id (`b-…`/`w-…`), also the `worker_handoffs` key.
    pub worker_id: String,
    pub planner: Option<crate::planner_workflow::WorkerIdentity>,
    /// This delegate's `router-worker` token, revoked when it finishes.
    pub worker_token: Option<String>,
    /// Turns completed so far, for `delegate_turn_end` events.
    pub turns: u32,
}

impl LiveDelegate {
    /// Release transport-owned state without ending the logical worker.
    pub(crate) fn release(&self, shared: &Arc<Shared>) {
        shared.delegate_effort.lock().unwrap().remove(&self.sub_sid);
        shared
            .worker_handoffs
            .lock()
            .unwrap()
            .remove(&self.worker_id);
        crate::delegate_mcp::drop_delegate_token(shared, self.worker_token.as_deref());
    }

    /// Release per-delegate state and report the stop to the lifecycle hook.
    pub fn finish(&self, shared: &Arc<Shared>, outcome: &str) {
        self.release(shared);
        if let Some(event) = &self.lifecycle {
            crate::delegate_hook::deliver(shared, &event.stopped(outcome, None));
        }
    }
}

/// The planner attempt a background job claimed before its child session
/// row exists. A pending job id is not evidence that startup has no owner.
#[derive(Clone)]
pub struct PlannerJobClaim {
    pub work_id: String,
    pub attempt_id: String,
    pub child_id: String,
}

/// A `delegate_task background: true` job. The subtask runs on its own tokio
/// task; the parent collects the outcome later via `delegate_await`.
/// `result` stays `None` while running and is consumed (entry removed) when an
/// await returns it.
pub struct BackgroundDelegate {
    pub parent_sid: String,
    /// First line of the task, for status lines while the job runs.
    pub summary: String,
    pub started: std::time::Instant,
    pub result: Option<Result<String, String>>,
    /// A planner work delegate. It reports through router wakes, so
    /// `delegate_await` never blocks the parent's turn on it.
    pub planner: bool,
    /// Set when this job claimed a planner attempt. Empty for an ordinary
    /// delegate and for a job registered before the claim existed.
    pub claim: Option<PlannerJobClaim>,
    /// A follow-up job's original `d-…` delegate. Its session row keeps the
    /// first job's id, so a result read must follow this link.
    pub resume_of: Option<String>,
}

pub struct RouterSession {
    pub cwd: PathBuf,
    pub additional_directories: Vec<PathBuf>,
    pub mcp_servers: Vec<McpServer>,
    /// Host-registered MCP bundles available only to explicitly opted-in
    /// delegate sessions. They never reach the primary downstream session.
    pub delegate_mcp_catalogs: HashMap<String, Vec<McpServer>>,
    /// Opaque capability requirements returned by the first-prompt
    /// pre-classifier. Used only to resolve host-configured MCP catalogs.
    pub required_mcp_capabilities: Vec<String>,
    pub required_prompt_caps: RequiredCaps,
    pub strategy: StrategyKind,
    pub candidate_override: Option<CandidateId>,
    /// Who set `candidate_override` (user or a skill route). Not persisted:
    /// the pin happens on the turn that sets it.
    pub candidate_override_source: Option<OverrideSource>,
    /// Explicit user effort (`auto` clears it); it takes precedence over a
    /// classifier recommendation and is retained across failover.
    pub effort_request: Option<EffortLevel>,
    /// Candidate-specific result, recomputed whenever the pin changes.
    pub resolved_effort: Option<EffortResolution>,
    pub native_effort_options: Vec<SessionConfigOption>,
    /// `[router: version=…]`: the provider version this session runs (see
    /// `Config::resolve_version`). Takes effect on the next request.
    pub version_request: Option<String>,
    /// Soft preference from `[router: prefer=...]`: tried first at pin time,
    /// but falls through to the normal strategy ranking if unavailable.
    pub preferred_candidate: Option<CandidateId>,
    named_skill_preference: Option<NamedSkillPreference>,
    pub pin: Option<PinInfo>,
    pub pinning: bool,
    /// Per-session activity fence. Idle planner wakes never race a client turn.
    pub prompt_activity: usize,
    pub planner_wake_active: bool,
    pub cancelled: bool,
    pub delegate_token: Option<String>,
    /// Route details to attach under `_meta.router_acp` on the first
    /// forwarded update.
    pub pending_meta_disclosure: Option<serde_json::Value>,
    /// Router notice lines queued to ride the model's next response chunk
    /// (routing disclosure, failover/cordon notices). See `notify_user`.
    pub pending_disclosure: Vec<String>,
    /// Typed notices (`notice::Notice::to_json`) for the queued lines; they
    /// ride `_meta.router_acp.notices` on the chunk that carries the text.
    pub pending_notices: Vec<serde_json::Value>,
    codex_diagnostics: crate::codex_diagnostics::Diagnostics,
    /// The last router-owned delivery failure recorded as a `router_notice`
    /// row, so a wake retried every few minutes against the same cause logs
    /// it once per change instead of failing silently or flooding the log.
    pub last_delivery_failure: Option<String>,
    /// The reason a queued `pending_switch` was a cordon escape, so the switch
    /// is announced with its label.
    pub pending_switch_notice: Option<crate::notice::Reason>,
    /// A Codex transport failure printed as reply text, held out of the
    /// model's prose until the turn shows whether it ended the turn.
    pub held_transport_text: Option<String>,
    /// A `session/set_mode` received before the pin (some clients, e.g.
    /// goose, set a mode right after `session/new`). Deferred and applied
    /// to the downstream session at pin time.
    pub pending_mode: Option<String>,
    /// The client-requested mode id last successfully applied downstream;
    /// re-resolved and re-applied when a failover re-pins the session.
    pub applied_mode: Option<String>,
    /// Candidate/agent exclusion patterns from a `[router: exclude=...]`
    /// prompt directive. Session-scoped; also honored by failover re-pins.
    pub excluded: Vec<String>,
    /// Optional grouping label from `[router: label=...]` — shared with the
    /// session's delegates.
    pub run_label: Option<String>,
    /// Whether any downstream output was relayed to the client during the
    /// current prompt turn. Hot failover preserves it with tool statuses
    /// and asks the replacement to continue rather than restart the task.
    pub turn_saw_output: bool,
    /// Accumulated agent text this turn, for token estimation + logging.
    pub turn_output: String,
    /// A native hard-quota warning streamed while the adapter is retrying.
    pub turn_quota_notice: Option<String>,
    /// Start of the last nonempty assistant chunk, before transcript framing.
    pub turn_last_text_start: usize,
    pub delegates: Vec<DelegateHandle>,
    // ---- mid-session model switching / auto-upgrade ----
    /// Score-table quality of the current pin for `task_class` — the base of
    /// the session confidence estimate.
    pub pinned_quality: f64,
    /// The candidate a failover re-pin moved this session away from. A
    /// transient outage must not strand a session on its fallback: once this
    /// candidate is eligible again, the next turn boundary switches back.
    pub failover_from: Option<CandidateId>,
    /// The session's classified task class (set at pin), for choosing an
    /// upgrade target.
    pub task_class: Option<crate::candidate::TaskClass>,
    /// Classified complexity used to interpret benchmark quality against the
    /// capability demand for confidence and demotion.
    pub task_complexity: f64,
    /// Accumulated "struggle" signal (max-tokens/refusal stops, tool-call
    /// failures); subtracted from task-demand confidence.
    pub struggle: f64,
    /// Failed tool calls seen this turn (reset each turn).
    pub turn_tool_failures: u32,
    /// Tool-call ids already counted as investigation this turn (a tool emits
    /// several update frames; count it once). Reset each turn.
    pub turn_counted_tools: HashSet<String>,
    /// Tool-call ids already counted as failed this turn. Reset each turn.
    pub turn_failed_tools: HashSet<String>,
    /// Distinct tool calls issued this turn (any kind) — the `escalation`
    /// router's "grinding without finishing" signal. Reset each turn.
    pub turn_tool_calls: u32,
    /// Investigation events (file reads / searches) seen this turn — the
    /// `escalation` router's read-volume signal (reset each turn).
    pub turn_reads: u32,
    /// Set once this turn produces a side effect (output streamed, or a
    /// write/exec tool call): the point past which mid-turn escalation is no
    /// longer safe (reroute could double-apply). Reset each turn.
    pub turn_side_effect: bool,
    /// Number of escalations this session has already performed (bounds
    /// ladder thrash against `escalation.max_escalations`).
    pub escalations_done: u32,
    /// A model switch requested for the next prompt: explicit
    /// `[router: switch=...]`, a skill-class requirement, or an auto-upgrade.
    pub pending_switch: Option<SwitchRequest>,
    /// A mid-turn escalation requested by the `escalation` router while the
    /// current turn is still side-effect-free: the failover loop performs it
    /// (switch + replay) as soon as the interrupted turn returns.
    pub escalation_requested: Option<SwitchRequest>,
    /// Summary text from the previous model, prepended to the next prompt
    /// sent to the new model after a switch.
    pub pending_context: Option<String>,
    pub parent_handoff: crate::planner_handoff::Runtime,
    /// Complete SQLite conversation restored by the router, consumed by the
    /// first prompt sent to the fresh adapter. Never parsed as live commands.
    pub pending_history: Vec<ContentBlock>,
    /// A transcript write failure must not be reported as a successful turn.
    pub persistence_error: Option<String>,
    /// When set, agent text on the pinned session is captured here instead
    /// of relayed (used to collect a summary during a switch).
    pub capturing_summary: Option<Arc<Mutex<String>>>,
    /// One-shot host injects from the pre-classifier (e.g. ui_planning guidance),
    /// prepended to the next prompt.
    pub pending_injects: Vec<String>,
    /// Candidate whose freshly opened downstream session should receive the
    /// ordinary delegation directive on its first prompt. Set only when the
    /// router's delegate MCP server was actually attached to that session.
    pub pending_delegation_directive: Option<CandidateId>,
    /// Whether the current downstream session received the ordinary delegation
    /// directive. Used to detect native-subagent bypasses as telemetry.
    pub delegation_directive_active: bool,
    /// The session's `/goal` (`crate::goals`), kept until it is met, found unmeetable,
    /// cleared or replaced.
    pub goal: Option<crate::goals::Goal>,
    /// The next turn clears a Claude/Grok agent's own goal mode (`/goal clear`).
    pub goal_clear_pending: bool,
    /// Pre-classifier has already run once for this session (v1: first eligible
    /// turn only).
    pub preclass_done: bool,
    /// Successful LLM pre-classification supersedes the static classifier for
    /// the initial model-selection profile.
    pub preclass_profile: Option<crate::classifier::TaskProfile>,
    /// The operator's own text of a `/plan` or `/implement` command. Routing
    /// classifies this, not the role invocation it became: the repository's
    /// role skill inlined into the prompt would otherwise score every command
    /// at maximum complexity and pull the planning pool into implementation.
    pub planner_command_text: Option<String>,
    /// The phase an explicit `/plan` or `/implement` command chose. While the
    /// session stays in it, routing uses that phase's pool.
    pub planner_explicit_phase: Option<crate::config::PlannerPhase>,
    /// Whether the native-subagent-usage warning has fired this turn (a session
    /// that received the delegation directive using the adapter's built-in
    /// `Task` tool instead of `delegate_task`). Reset each turn so it warns at
    /// most once per turn.
    pub turn_native_subagent_warned: bool,
    /// Ticket ids already injected into this session's context (a re-mention
    /// doesn't re-inject the same ticket).
    pub injected_tickets: HashSet<String>,
    /// Chars of framed ticket content `enrich_prompt` injected on the
    /// CURRENT turn (`None` when nothing was injected). Reset at the top of
    /// every `enrich_prompt` call so a prior turn's value never carries
    /// forward; read (not taken) when building `details` so it survives a
    /// same-turn failover retry rebuilding that JSON more than once.
    pub pending_ticket_enrichment_chars: Option<usize>,
    /// Why the current pin is *elevated* above what plain routing would pick
    /// ("escalation", "auto-upgrade", "skill `ship-pr`"), or `None` for an
    /// un-elevated pin. Explicit user picks never set this. Demotion
    /// (`demotion.after_quiet_turns`) only ever expires elevated pins.
    pub elevation: Option<String>,
    /// The `skill_routing` pattern behind the current elevation, when a skill
    /// route is what elevated the pin. Demotion consults it so an expiring
    /// verdict lands inside the skill's own pool instead of anywhere cheaper —
    /// `elevation` alone is prose, and parsing the pattern back out of it is
    /// not a contract. Cleared whenever `elevation` is set by anything else.
    pub elevation_skill: Option<String>,
    /// Consecutive turns without struggle signals since the last elevation —
    /// the demotion clock (reset by any struggle).
    pub quiet_turns: u32,
    /// The model displaced by a usage-cordon escape. Once its account is
    /// available again, the session returns to it automatically.
    pub usage_recovery_target: Option<CandidateId>,
    /// A primary turn is running; republished with the title on a pin change.
    pub activity_busy: bool,
    /// True once the downstream adapter reported real cost via
    /// `usage_update.cost` — turn-end pricing synthesis then stays out of
    /// the way (synthesized and reported figures must not mix).
    pub saw_adapter_cost: bool,
    // ---- planner two-phase routing ----
    /// Current planner phase when `router: planner` is active. `None` for
    /// non-planner sessions. Only meaningful when `strategy == Planner`.
    /// Automatic transitions are monotonic; explicit commands can reverse it.
    pub planner_phase: Option<crate::config::PlannerPhase>,
    /// Per-prompt `hard:` / `easy:` planner-pool override. Reset at the
    /// start of every prompt; set only when that prompt carries the prefix.
    pub planner_difficulty: Option<crate::config::PlannerDifficulty>,
    /// Host-declared coordinator role (`_meta.router_acp.session_role:
    /// "coordinator"` on `session/new` or any `session/prompt`). Sticky: a
    /// later prompt without the tag does not clear it. A coordinator stays in
    /// the Planning phase and on `planning_candidates`; only an explicit user
    /// pick may move it elsewhere (`Shared::coordinator_blocks`).
    pub coordinator: bool,
    /// The host itself declared `session_role: "coordinator"` (Kory Code's
    /// coordinator, with a person watching). Set only from request `_meta`,
    /// never from a planner run: `coordinator` above is also set by an
    /// `/implement` parent. Sticky in memory; every Kory coordinator prompt
    /// carries the tag, so a reload regains it on the next prompt.
    pub host_coordinator: bool,
    /// A delegated worker the host launched as a primary ACP session.
    pub external_worker: bool,
    /// The current pin came from an explicit human pick (`router.candidate`,
    /// `[router: candidate=…]` / `switch=…`, `model:` shorthand). Persisted as
    /// `routing.user_pick` so it survives session/load. A coordinator on a
    /// human-picked model is left there; any other off-pool pin is switched
    /// back to `planning_candidates`.
    pub pin_user_pick: bool,
    /// A client named a concrete model through the `router.candidate` session
    /// option. That pin is exact and the prompt is data: completion callers
    /// send transcripts that quote `[router: …]` tags and slash commands,
    /// which must never re-route the call or start a planner run.
    pub config_pin: bool,
}

/// What the outgoing model is asked to write when handing a session off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HandoffStyle {
    /// Full summary: task, decisions, findings, files changed, commands run,
    /// what remains. The right default when the incoming model must continue
    /// mid-thought and cannot re-derive that state.
    #[default]
    Full,
    /// Terse briefing: the task, the single identifier it operates on, and any
    /// decision NOT re-derivable from the repository. Chosen by a
    /// `terse_handoff` skill route (see `config::SkillRoute`).
    Terse,
}

/// A requested mid-session model switch, why, and how to brief the target.
#[derive(Debug, Clone)]
pub struct SwitchRequest {
    pub target: CandidateId,
    pub reason: String,
    /// How much context to carry across. Every switch except a `terse_handoff`
    /// skill route wants `Full`.
    pub handoff: HandoffStyle,
    /// A human asked for this target (`[router: switch=…]`, `model:`
    /// shorthand). Only these may move a coordinator off the planning pool.
    pub user_pick: bool,
}

impl RouterSession {
    /// Rebuild a session record from persisted state (session/load,
    /// session/resume).
    pub fn rehydrated(
        cfg: &Config,
        persisted: &crate::state::PersistedSession,
        mcp_servers: Vec<McpServer>,
    ) -> Self {
        let routing = persisted.routing.as_ref();
        let saved_effort = routing.and_then(|r| r.get("effort"));
        let explicit_effort = saved_effort
            .and_then(|e| e.get("explicit"))
            .and_then(|v| v.as_bool())
            == Some(true);
        let requested_effort = saved_effort
            .and_then(|e| e.get("requested"))
            .and_then(|v| v.as_str())
            .and_then(EffortLevel::parse)
            .filter(|e| *e != EffortLevel::Auto);
        let saved_class = routing
            .and_then(|r| r.get("class"))
            .and_then(|v| v.as_str())
            .and_then(TaskClass::parse);
        let saved_complexity = routing
            .and_then(|r| r.get("complexity"))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        Self {
            cwd: persisted.cwd.clone(),
            additional_directories: persisted.additional_directories.clone(),
            mcp_servers,
            delegate_mcp_catalogs: seeded_mcp_catalogs(),
            required_mcp_capabilities: Vec::new(),
            required_prompt_caps: RequiredCaps::default(),
            strategy: cfg.router,
            candidate_override: None,
            candidate_override_source: None,
            effort_request: if explicit_effort {
                requested_effort
            } else {
                None
            },
            resolved_effort: None,
            native_effort_options: Vec::new(),
            version_request: None,
            preferred_candidate: None,
            named_skill_preference: None,
            pin: None,
            pinning: false,
            prompt_activity: 0,
            planner_wake_active: false,
            cancelled: false,
            delegate_token: None,
            pending_meta_disclosure: None,
            pending_disclosure: Vec::new(),
            pending_notices: Vec::new(),
            codex_diagnostics: Default::default(),
            last_delivery_failure: None,
            pending_switch_notice: None,
            held_transport_text: None,
            pending_mode: None,
            applied_mode: None,
            excluded: Vec::new(),
            run_label: None,
            turn_saw_output: false,
            turn_output: String::new(),
            turn_quota_notice: None,
            turn_last_text_start: 0,
            delegates: Vec::new(),
            pinned_quality: 0.0,
            failover_from: None,
            task_class: saved_class,
            task_complexity: saved_complexity,
            struggle: 0.0,
            turn_tool_failures: 0,
            turn_counted_tools: HashSet::new(),
            turn_failed_tools: HashSet::new(),
            turn_tool_calls: 0,
            turn_reads: 0,
            turn_side_effect: false,
            escalations_done: 0,
            pending_switch: None,
            escalation_requested: None,
            pending_context: None,
            pending_history: Vec::new(),
            persistence_error: None,
            capturing_summary: None,
            parent_handoff: Default::default(),
            pending_injects: Vec::new(),
            pending_delegation_directive: None,
            delegation_directive_active: false,
            // A restored goal resumes where it was; its kickoff already ran.
            goal: routing
                .and_then(|r| r.get("goal"))
                .and_then(|g| serde_json::from_value::<crate::goals::Goal>(g.clone()).ok())
                .map(|mut goal| {
                    goal.kickoff = false;
                    goal.continuations = 0;
                    goal
                }),
            goal_clear_pending: false,
            preclass_done: saved_class.is_some(),
            preclass_profile: saved_class.map(|class| crate::classifier::TaskProfile {
                class,
                complexity: saved_complexity,
                languages: Vec::new(),
                effort: if explicit_effort {
                    Some(automatic_effort(class, saved_complexity))
                } else {
                    requested_effort
                },
            }),
            planner_command_text: None,
            planner_explicit_phase: None,
            turn_native_subagent_warned: false,
            injected_tickets: HashSet::new(),
            pending_ticket_enrichment_chars: None,
            elevation: None,
            elevation_skill: None,
            quiet_turns: 0,
            usage_recovery_target: None,
            activity_busy: false,
            saw_adapter_cost: false,
            planner_phase: routing
                .and_then(|r| r.get("planner_phase"))
                .and_then(|v| serde_json::from_value(v.clone()).ok()),
            planner_difficulty: None,
            coordinator: routing
                .and_then(|r| r.get("coordinator"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            host_coordinator: false,
            external_worker: false,
            pin_user_pick: persisted
                .routing
                .as_ref()
                .and_then(|r| r.get("user_pick"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            config_pin: false,
        }
    }

    fn new(cfg: &Config, req: &NewSessionRequest) -> Self {
        Self {
            cwd: req.cwd.clone(),
            additional_directories: req.additional_directories.clone(),
            mcp_servers: req.mcp_servers.clone(),
            delegate_mcp_catalogs: seeded_mcp_catalogs(),
            required_mcp_capabilities: Vec::new(),
            required_prompt_caps: RequiredCaps::default(),
            strategy: cfg.router,
            candidate_override: None,
            candidate_override_source: None,
            effort_request: None,
            resolved_effort: None,
            native_effort_options: Vec::new(),
            version_request: None,
            preferred_candidate: None,
            named_skill_preference: None,
            pin: None,
            pinning: false,
            prompt_activity: 0,
            planner_wake_active: false,
            cancelled: false,
            delegate_token: None,
            pending_meta_disclosure: None,
            pending_disclosure: Vec::new(),
            pending_notices: Vec::new(),
            codex_diagnostics: Default::default(),
            last_delivery_failure: None,
            pending_switch_notice: None,
            held_transport_text: None,
            pending_mode: None,
            applied_mode: None,
            excluded: Vec::new(),
            run_label: None,
            turn_saw_output: false,
            turn_output: String::new(),
            turn_quota_notice: None,
            turn_last_text_start: 0,
            delegates: Vec::new(),
            pinned_quality: 0.0,
            failover_from: None,
            task_class: None,
            task_complexity: 0.0,
            struggle: 0.0,
            turn_tool_failures: 0,
            turn_counted_tools: HashSet::new(),
            turn_failed_tools: HashSet::new(),
            turn_tool_calls: 0,
            turn_reads: 0,
            turn_side_effect: false,
            escalations_done: 0,
            pending_switch: None,
            escalation_requested: None,
            pending_context: None,
            pending_history: Vec::new(),
            persistence_error: None,
            capturing_summary: None,
            parent_handoff: Default::default(),
            pending_injects: Vec::new(),
            pending_delegation_directive: None,
            delegation_directive_active: false,
            goal: None,
            goal_clear_pending: false,
            preclass_done: false,
            preclass_profile: None,
            planner_command_text: None,
            planner_explicit_phase: None,
            turn_native_subagent_warned: false,
            injected_tickets: HashSet::new(),
            pending_ticket_enrichment_chars: None,
            elevation: None,
            elevation_skill: None,
            quiet_turns: 0,
            usage_recovery_target: None,
            activity_busy: false,
            saw_adapter_cost: false,
            planner_phase: None,
            planner_difficulty: None,
            coordinator: meta_marks_coordinator(req.meta.as_ref()),
            host_coordinator: meta_marks_coordinator(req.meta.as_ref()),
            external_worker: meta_marks_worker(req.meta.as_ref()),
            pin_user_pick: false,
            config_pin: false,
        }
    }
}

/// True when request `_meta.router_acp.session_role` is `"coordinator"`.
pub fn meta_marks_coordinator(meta: Option<&agent_client_protocol::schema::v1::Meta>) -> bool {
    meta.and_then(|m| m.get("router_acp"))
        .and_then(|r| r.get("session_role"))
        .and_then(|v| v.as_str())
        == Some("coordinator")
}

pub(crate) fn meta_marks_worker(meta: Option<&agent_client_protocol::schema::v1::Meta>) -> bool {
    meta.and_then(|m| m.get("router_acp"))
        .and_then(|r| r.get("session_role"))
        .and_then(Value::as_str)
        == Some("worker")
}

/// Router-wide shared state. All mutexes are short-lived and never held
/// across await points.
pub struct Shared {
    pub(crate) steering_turns: crate::steering::Turns,
    pub cfg: Config,
    pub account_config: Mutex<Config>,
    pub account_menus: Mutex<HashMap<String, crate::accounts::Menu>>,
    pub account_login: Mutex<HashSet<String>>,
    pub account_flows: Mutex<HashMap<String, crate::accounts::LoginFlow>>,
    pub account_cancellations: Mutex<HashMap<String, tokio_util::sync::CancellationToken>>,
    pub account_write: tokio::sync::Mutex<()>,
    /// `/mcp` menus and started sign-ins, per session.
    pub mcp_menus: crate::mcp_menu::McpMenus,
    pub mcp_logins: crate::mcp_menu::McpLogins,
    pub model_menus: crate::model_menu::ModelMenus,
    /// The score table, replaced whole when a provider offers a new model version
    /// (`crate::model_discovery`). Read through `scores()`.
    scores: std::sync::RwLock<Arc<ScoreTable>>,
    pub(crate) discovery_catalog: ScoreTable,
    pub(crate) model_catalog: Mutex<Option<crate::model_catalog::Active>>,
    /// Models a provider binary offered that the catalog does not list yet.
    pub discovered: Mutex<Vec<crate::model_discovery::DiscoveredRow>>,
    /// Serializes discovery reconciliation (discoveries, cache, score table, runtime config,
    /// targets, candidates) with runtime config reloads. Taken before any other `Shared` lock.
    pub discovery_lock: Mutex<()>,
    /// Provisional models whose first pin in this process was already disclosed.
    pub provisional_noticed: Mutex<HashSet<String>>,
    pub rules: ClassifierRules,
    pub state: Mutex<StateStore>,
    pub llm_proxy: Arc<crate::llm_proxy::LlmProxyRuntime>,
    /// Router-owned OAuth broker for `mcp_servers` (inert when none).
    pub mcp_broker: Arc<crate::mcp_broker::Broker>,
    /// Each loaded session's agent-network link (`agent_network`).
    pub agent_network: crate::agent_network::Links,
    pub headroom: Mutex<HeadroomTracker>,
    pub auth: Mutex<crate::auth::AuthTracker>,
    pub sessions: Mutex<HashMap<String, RouterSession>>,
    pub targets: Mutex<HashMap<ProcessKey, TargetRuntime>>,
    pub candidates: Mutex<Vec<CandidateRuntime>>,
    sid_map: Mutex<HashMap<(ProcessKey, String), DownstreamRoute>>,
    pub delegate_tokens: Mutex<HashMap<String, crate::delegate_mcp::DelegateBinding>>,
    /// Delegate tokens whose helper has connected. A planner parent whose
    /// current token never connected has no router tools (Chordzy 2026-11-19).
    pub delegate_connected: Mutex<std::collections::HashSet<String>>,
    /// When each `router-worker` token was minted, so a worker whose helper never
    /// connected can be restarted instead of running toolless (Chordzy 2026-11-20).
    pub worker_token_minted: Mutex<HashMap<String, std::time::Instant>>,
    /// Delegate sub-sessions kept alive for follow-up turns (`keep_open`),
    /// keyed by the short `delegate_id` returned to the parent.
    pub live_delegates: Mutex<HashMap<String, LiveDelegate>>,
    /// Background delegate jobs keyed by the short `b-…` id returned to the
    /// parent; results are collected (and consumed) via `delegate_await`.
    pub background_delegates: Mutex<HashMap<String, BackgroundDelegate>>,
    /// Signaled whenever any background delegate finishes, waking waiters in
    /// `delegate_await`.
    pub background_notify: tokio::sync::Notify,
    /// Managed terminals whose exit resumes the agent within the current
    /// upstream prompt, keyed by router session id.
    pub managed_backgrounds: Mutex<HashMap<String, Vec<String>>>,
    /// The interrupt for a turn currently waiting on its managed terminals,
    /// keyed by router session id. A user steer or `session/cancel` fires it
    /// so a human can always reach a parked turn.
    pub background_interrupts:
        Mutex<HashMap<String, tokio::sync::oneshot::Sender<BackgroundInterrupt>>>,
    /// Per-delegate effort from `delegate_task` `hints.effort`, keyed by the
    /// delegate's state-session id. The LLM proxy reads it in place of the
    /// parent session's effort while that delegate runs.
    pub delegate_effort: Mutex<HashMap<String, crate::candidate::EffortLevel>>,
    pub(crate) planner_receipt_turns: Mutex<std::collections::BTreeSet<(String, String)>>,
    pub planner_deliveries: Mutex<HashMap<String, crate::planner_workflow::PendingDelivery>>,
    /// In-process planner state by parent session: turn ends for the
    /// turn-end gate, child sessions and an active shutdown drain.
    pub planner_runtime: Mutex<HashMap<String, crate::planner_guard::SessionRuntime>>,
    /// Turns held open until the network or a model is back.
    pub pause: crate::pause::PauseState,
    /// Last downstream progress per router or delegate session id, for the
    /// stuck-turn watchdog and the folded-result settle
    /// (`crate::planner_watchdog`).
    pub turn_progress: Mutex<HashMap<String, crate::planner_watchdog::TurnProgress>>,
    pub planner_child_routes:
        Mutex<HashMap<(ProcessKey, String), crate::planner_client::ChildRoute>>,
    pub planner_child_targets: Mutex<HashSet<ProcessKey>>,
    /// Delegate turns in flight, by the delegate's state-session id
    /// (`<parent>::delegate-<downstream>`). `send-input` to a delegate steers
    /// a running child and delivers to an idle one (`crate::session_input`).
    pub delegate_turns: Mutex<HashMap<String, usize>>,
    pub(crate) delegate_quota_notices: Mutex<HashMap<String, String>>,
    /// Delegates whose `send-input` step is running now, so one wake tick
    /// never starts a second step for the same child.
    pub delegate_inputs_in_flight: Mutex<HashSet<String>>,
    /// Per-agent delegate slots for agents with `max_delegates`, beside the
    /// global `delegate_semaphore`.
    pub agent_delegate_slots: HashMap<String, Arc<tokio::sync::Semaphore>>,
    /// Each worker's latest `worker_handoff`, keyed by worker id; reported
    /// with its next `delegate_turn_end` and cleared when the next turn starts.
    pub worker_handoffs: Mutex<HashMap<String, crate::delegate_hook::Handoff>>,
    /// Short-TTL cache of fetched ticket content (ticket id → (fetched-at,
    /// body)), so concurrent sessions share one fetch.
    pub ticket_cache: Mutex<HashMap<String, (std::time::Instant, String)>>,
    pub delegate_semaphore: Arc<tokio::sync::Semaphore>,
    delegate_limit: AtomicUsize,
    pub delegate_socket: OnceLock<PathBuf>,
    upstream: OnceLock<ConnectionTo<ClientPeer>>,
    client_caps: OnceLock<ClientCapabilities>,
    initialized: AtomicBool,
    pub probe_cwd: PathBuf,
    pub router_env: Vec<(String, String)>,
    pub instance_pids: Arc<Mutex<HashSet<u32>>>,
    /// Each running adapter process by target name: its PID and kernel start
    /// identity, so a session census names the exact process tree it means.
    pub process_identities: crate::transport::ProcessIdentities,
    pub startup_observer: OnceLock<Arc<dyn StartupObserver>>,
}

pub trait StartupObserver: Send + Sync {
    fn on_target_started(&self, target: &str);
    fn on_target_failed(&self, target: &str);
}

impl Shared {
    pub fn new(cfg: Config) -> Result<Arc<Self>, AcpError> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        Self::new_in_process(cfg, cwd, None)
    }

    pub fn new_in_process(
        cfg: Config,
        probe_cwd: PathBuf,
        observer: Option<Arc<dyn StartupObserver>>,
    ) -> Result<Arc<Self>, AcpError> {
        crate::transport::raise_open_file_limit();
        let discovery_catalog =
            ScoreTable::configured(&cfg).map_err(|e| AcpError::invalid_params().data(e))?;
        let (mut cfg, mut scores, discovered) =
            crate::model_discovery::startup(cfg, discovery_catalog.clone());
        let model_catalog = crate::model_catalog::startup(&cfg);
        if let Some(active) = &model_catalog {
            scores = active.apply_scores(&cfg, scores);
            crate::model_discovery::recompute_eligibility(&mut cfg, &scores);
        }
        let scores = scores.with_pinned_versions(&cfg);
        let rules = match &cfg.classifier.rules_file {
            Some(path) => {
                ClassifierRules::from_file(path).map_err(|e| AcpError::invalid_params().data(e))?
            }
            None => ClassifierRules::builtin(),
        };
        let budgets = cfg
            .agents
            .iter()
            .map(|a| (a.name.clone(), a.budget_prompts_5h))
            .collect();
        let mut headroom = HeadroomTracker::new(&cfg.headroom, budgets);
        for agent in &cfg.agents {
            headroom.set_login(&agent.name, crate::accounts::login_key(agent));
        }
        let now = std::time::SystemTime::now();
        for agent in &cfg.agents {
            if let Some(saved) = crate::usage_cache::saved_cordon(agent, now) {
                let left = std::time::UNIX_EPOCH + std::time::Duration::from_secs(saved.resets_at);
                let recorded_at =
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(saved.recorded_at);
                headroom.cordon_recorded_at(
                    &agent.name,
                    left.duration_since(now).ok(),
                    saved.reason,
                    recorded_at,
                );
            }
        }
        let state = StateStore::try_load(&cfg.state_file, cfg.retention()).map_err(|e| {
            AcpError::internal_error().data(format!(
                "cannot open durable router state at {}: {e}",
                cfg.state_file.display()
            ))
        })?;

        let specs = build_targets(&cfg);
        let llm_proxy = crate::llm_proxy::LlmProxyRuntime::new(&cfg, &specs)
            .map_err(|e| AcpError::invalid_params().data(e))?;
        let mut targets = HashMap::new();
        let mut candidates = Vec::new();
        let mut config_index = 0usize;
        for agent in &cfg.agents {
            for model in &agent.models {
                let process_key = match &agent.model_selection {
                    crate::config::ModelSelectionConfig::ConfigOption => {
                        ProcessKey(agent.name.clone())
                    }
                    crate::config::ModelSelectionConfig::SpawnConfig { .. } => {
                        ProcessKey(format!("{}#{}", agent.name, model.id))
                    }
                };
                candidates.push(CandidateRuntime {
                    id: CandidateId::new(&agent.name, &model.id),
                    display_name: model
                        .display_name
                        .clone()
                        .unwrap_or_else(|| model.id.clone()),
                    cost_rank: model.cost_rank,
                    config_index,
                    process_key,
                    status: CandidateStatus::Unverified,
                    auto_eligible: model.auto_eligible,
                });
                config_index += 1;
            }
        }
        for spec in specs {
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

        let max_concurrent = cfg.delegation.max_concurrent;
        let agent_delegate_slots = cfg
            .agents
            .iter()
            .filter_map(|a| {
                a.max_delegates
                    .map(|n| (a.name.clone(), Arc::new(tokio::sync::Semaphore::new(n))))
            })
            .collect();
        let mcp_broker = crate::mcp_broker::Broker::new(
            crate::mcp_oauth::store_root(),
            cfg.mcp_credential_command.clone(),
            cfg.decision_evidence.clone(),
        );
        let router_env = crate::transport::build_router_env(cfg.source_path.as_deref());
        Ok(Arc::new(Self {
            steering_turns: Default::default(),
            mcp_broker,
            agent_network: Default::default(),
            account_config: Mutex::new(cfg.clone()),
            account_menus: Mutex::default(),
            account_login: Mutex::default(),
            account_flows: Mutex::default(),
            account_cancellations: Mutex::default(),
            account_write: Default::default(),
            mcp_menus: Default::default(),
            mcp_logins: Default::default(),
            model_menus: Default::default(),
            cfg,
            scores: std::sync::RwLock::new(Arc::new(scores)),
            discovery_catalog,
            model_catalog: Mutex::new(model_catalog),
            discovered: Mutex::new(discovered),
            discovery_lock: Mutex::new(()),
            provisional_noticed: Mutex::default(),
            rules,
            state: Mutex::new(state),
            llm_proxy,
            headroom: Mutex::new(headroom),
            auth: Mutex::new(crate::auth::AuthTracker::default()),
            sessions: Mutex::new(HashMap::new()),
            targets: Mutex::new(targets),
            candidates: Mutex::new(candidates),
            sid_map: Mutex::new(HashMap::new()),
            delegate_tokens: Mutex::new(HashMap::new()),
            delegate_connected: Mutex::new(std::collections::HashSet::new()),
            worker_token_minted: Mutex::new(HashMap::new()),
            live_delegates: Mutex::new(HashMap::new()),
            background_delegates: Mutex::new(HashMap::new()),
            background_notify: tokio::sync::Notify::new(),
            managed_backgrounds: Mutex::new(HashMap::new()),
            background_interrupts: Mutex::new(HashMap::new()),
            delegate_effort: Mutex::new(HashMap::new()),
            planner_receipt_turns: Mutex::default(),
            planner_deliveries: Mutex::default(),
            planner_runtime: Mutex::default(),
            pause: crate::pause::PauseState::default(),
            turn_progress: Mutex::default(),
            planner_child_routes: Mutex::default(),
            planner_child_targets: Mutex::default(),
            delegate_turns: Mutex::default(),
            delegate_quota_notices: Mutex::default(),
            delegate_inputs_in_flight: Mutex::default(),
            agent_delegate_slots,
            worker_handoffs: Mutex::new(HashMap::new()),
            ticket_cache: Mutex::new(HashMap::new()),
            delegate_semaphore: Arc::new(tokio::sync::Semaphore::new(max_concurrent)),
            delegate_limit: AtomicUsize::new(max_concurrent),
            delegate_socket: OnceLock::new(),
            upstream: OnceLock::new(),
            client_caps: OnceLock::new(),
            initialized: AtomicBool::new(false),
            probe_cwd,
            router_env,
            instance_pids: Arc::default(),
            process_identities: Arc::default(),
            startup_observer: {
                let lock = OnceLock::new();
                if let Some(observer) = observer {
                    let _ = lock.set(observer);
                }
                lock
            },
        }))
    }

    pub fn kill_downstreams(&self) {
        crate::transport::kill_instance_downstreams(&self.instance_pids);
    }

    // ------------------------------------------------------------------
    // Target/candidate accessors used by downstream.rs
    // ------------------------------------------------------------------

    pub fn upstream(&self) -> Option<ConnectionTo<ClientPeer>> {
        self.upstream.get().cloned()
    }

    pub fn agent_configs(&self) -> Vec<crate::config::AgentConfig> {
        self.account_config.lock().unwrap().agents.clone()
    }

    /// `agents[].compaction_percent` of one agent, without cloning the agent list.
    pub fn compaction_percent(&self, agent: &str) -> Option<u8> {
        self.account_config
            .lock()
            .unwrap()
            .agents
            .iter()
            .find(|a| a.name == agent)
            .and_then(|a| a.compaction_percent)
    }

    pub fn scores(&self) -> Arc<ScoreTable> {
        self.scores.read().unwrap().clone()
    }

    pub fn discovery_guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.discovery_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Rebuild the routing table from locally admitted models. The caller holds the discovery lock.
    pub(crate) fn rebuild_model_scores(&self, cfg: &mut Config) {
        let mut table = self.discovery_catalog.clone();
        for model in self.discovered.lock().unwrap().iter() {
            table = table.with_row(model.row.clone());
        }
        if cfg.model_catalog.refresh
            && let Some(active) = self.model_catalog.lock().unwrap().as_ref()
        {
            table = active.apply_scores(cfg, table);
        }
        crate::model_discovery::recompute_eligibility(cfg, &table);
        *self.scores.write().unwrap() = Arc::new(table.with_pinned_versions(cfg));
    }

    pub(crate) fn sync_model_eligibility(&self, cfg: &Config) {
        for candidate in self.candidates.lock().unwrap().iter_mut() {
            candidate.auto_eligible = cfg
                .model_config(&candidate.id)
                .is_some_and(|model| model.auto_eligible);
        }
    }

    /// Replace the runtime configuration (a reload from disk), keeping the models this router
    /// discovered.
    pub fn install_runtime_config(&self, cfg: Config) {
        let _discovery = self.discovery_guard();
        let mut cfg = crate::model_discovery::reapply(self, cfg);
        if !cfg.model_catalog.refresh {
            *self.model_catalog.lock().unwrap() = None;
        }
        self.rebuild_model_scores(&mut cfg);
        self.sync_model_eligibility(&cfg);
        *self.account_config.lock().unwrap() = cfg;
    }

    pub fn runtime_config(&self) -> Config {
        self.account_config.lock().unwrap().clone()
    }

    pub fn upstream_client_capabilities(&self) -> ClientCapabilities {
        self.client_caps.get().cloned().unwrap_or_default()
    }

    pub fn target_keys(&self) -> Vec<ProcessKey> {
        let mut keys: Vec<ProcessKey> = self.targets.lock().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    }

    pub fn target_keys_for_agent(&self, agent: &str) -> Vec<ProcessKey> {
        let mut keys: Vec<ProcessKey> = self
            .targets
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, t)| t.spec.agent_name == agent)
            .map(|(k, _)| k.clone())
            .collect();
        keys.sort();
        keys
    }

    pub fn target_spec(&self, key: &ProcessKey) -> Option<ProcessTargetSpec> {
        self.targets
            .lock()
            .unwrap()
            .get(key)
            .map(|t| t.spec.clone())
    }

    fn is_codex_target(&self, key: &ProcessKey) -> bool {
        self.targets
            .lock()
            .unwrap()
            .get(key)
            .is_some_and(|target| target.spec.is_codex)
    }

    pub fn target_conn(&self, key: &ProcessKey) -> Option<ConnectionTo<AgentPeer>> {
        self.targets
            .lock()
            .unwrap()
            .get(key)
            .and_then(|t| t.conn.clone())
    }

    pub fn target_init(&self, key: &ProcessKey) -> Option<InitializeResponse> {
        self.targets
            .lock()
            .unwrap()
            .get(key)
            .and_then(|t| t.init.clone())
    }

    pub fn set_target_conn(&self, key: &ProcessKey, conn: ConnectionTo<AgentPeer>) {
        if let Some(t) = self.targets.lock().unwrap().get_mut(key) {
            t.conn = Some(conn);
            t.dead = None;
            // A new process has not answered initialize yet.
            t.init = None;
            t.model_config_id = None;
        }
    }

    pub fn set_target_init(&self, key: &ProcessKey, init: InitializeResponse) {
        if let Some(t) = self.targets.lock().unwrap().get_mut(key) {
            t.init = Some(init);
        }
    }

    pub fn set_target_model_config_id(&self, key: &ProcessKey, id: SessionConfigId) {
        if let Some(t) = self.targets.lock().unwrap().get_mut(key) {
            t.model_config_id = Some(id);
        }
    }

    pub fn set_target_auth_pending(&self, key: &ProcessKey) {
        if let Some(t) = self.targets.lock().unwrap().get_mut(key) {
            t.auth_pending = true;
        }
        self.update_candidates(key, |c| {
            if !matches!(c.status, CandidateStatus::Invalid(_)) {
                c.status = CandidateStatus::AuthPending;
            }
        });
    }

    pub fn set_target_failed(&self, key: &ProcessKey, reason: &str) {
        tracing::warn!(target = %key, reason, "downstream target failed verification");
        if let Some(observer) = self.startup_observer.get() {
            observer.on_target_failed(&key.0);
        }
        let reason = reason.to_string();
        self.update_candidates(key, move |c| {
            c.status = CandidateStatus::Invalid(reason.clone());
        });
    }

    pub fn mark_target_dead(&self, key: &ProcessKey, reason: &str) {
        tracing::warn!(target = %key, reason, "downstream target died");
        if let Some(t) = self.targets.lock().unwrap().get_mut(key) {
            t.conn = None;
            // `init` stays until a new process connects (`set_target_conn`):
            // an explicit pick of a dead target still needs its capabilities.
            t.dead = Some(reason.to_string());
        }
        // A respawn creates a fresh process with no memory of these sessions.
        // Keep primary pins for transcript handoff, but invalidate their routes
        // so an old session id can never be sent to the replacement process.
        self.sid_map
            .lock()
            .unwrap()
            .retain(|(target, _), _| target != key);
        let reason = reason.to_string();
        self.update_candidates(key, move |c| {
            if !matches!(c.status, CandidateStatus::Invalid(_)) {
                c.status = CandidateStatus::Down(reason.clone());
            }
        });
    }

    /// Ignore a replaced process that finishes after its successor is ready.
    pub fn mark_target_dead_if_current(
        &self,
        key: &ProcessKey,
        process: &Arc<tokio::sync::Notify>,
        reason: &str,
    ) {
        let current = self
            .targets
            .lock()
            .unwrap()
            .get(key)
            .is_some_and(|target| Arc::ptr_eq(&target.stopped, process));
        if current {
            self.mark_target_dead(key, reason);
        }
    }

    pub fn set_models_routeable(&self, key: &ProcessKey, model_ids: Vec<String>) {
        if let Some(t) = self.targets.lock().unwrap().get_mut(key) {
            t.auth_pending = false;
        }
        self.update_candidates(key, move |c| {
            if model_ids.iter().any(|m| m == &c.id.model) {
                c.status = CandidateStatus::Routeable;
            }
        });
    }

    pub fn set_model_invalid(&self, key: &ProcessKey, model_id: &str, reason: &str) {
        let model_id = model_id.to_string();
        let reason = reason.to_string();
        self.update_candidates(key, move |c| {
            if c.id.model == model_id {
                c.status = CandidateStatus::Invalid(reason.clone());
            }
        });
    }

    fn update_candidates(&self, key: &ProcessKey, f: impl Fn(&mut CandidateRuntime)) {
        {
            let mut candidates = self.candidates.lock().unwrap();
            for c in candidates.iter_mut().filter(|c| &c.process_key == key) {
                f(c);
            }
        }
        self.publish_config_options();
    }

    pub fn publish_config_options(&self) {
        let Some(cx) = self.upstream() else {
            return;
        };
        let sessions: Vec<String> = self.sessions.lock().unwrap().keys().cloned().collect();
        for sid in sessions {
            let _ = cx.send_notification(SessionNotification::new(
                sid.clone(),
                SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(
                    self.router_config_options(&sid),
                )),
            ));
        }
    }

    pub fn routeable_candidates(&self) -> Vec<CandidateRuntime> {
        self.candidates
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.status == CandidateStatus::Routeable)
            .cloned()
            .collect()
    }

    pub fn has_auth_pending(&self) -> bool {
        self.candidates
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.status == CandidateStatus::AuthPending)
    }

    pub fn candidate_runtime(&self, id: &CandidateId) -> Option<CandidateRuntime> {
        self.candidates
            .lock()
            .unwrap()
            .iter()
            .find(|c| &c.id == id)
            .cloned()
    }

    pub fn candidate_status(&self, id: &CandidateId) -> Option<CandidateStatus> {
        self.candidate_runtime(id).map(|c| c.status)
    }

    /// Managed credentials use shared, generation-bound evidence on every
    /// decision. A process-local probe or stale success cannot lift rejection.
    /// A provider account with no saved credential and no API key in its
    /// environment: nothing could authenticate it except `/login`.
    pub fn never_signed_in(&self, name: &str) -> bool {
        self.agent_configs().into_iter().any(|agent| {
            agent.name == name
                && crate::accounts::provider(&agent).is_some()
                && !crate::credentials::present(&agent)
                && !crate::accounts::AUTH_ENV
                    .iter()
                    .any(|var| agent.env_var(var).is_some_and(|v| !v.is_empty()))
        })
    }

    pub fn auth_rejection(&self, name: &str) -> Option<String> {
        let agent = self.agent_configs().into_iter().find(|a| a.name == name)?;
        let state = if crate::accounts::provider(&agent).is_some() {
            crate::credentials::availability(&agent)
        } else {
            self.auth.lock().unwrap().availability(name)
        };
        match state {
            crate::auth::AuthAvailability::Unauthenticated { reason } => Some(reason),
            _ => None,
        }
    }

    // ------------------------------------------------------------------
    // Downstream session routing
    // ------------------------------------------------------------------

    pub fn register_route(&self, key: &ProcessKey, downstream_sid: &str, route: DownstreamRoute) {
        self.sid_map
            .lock()
            .unwrap()
            .insert((key.clone(), downstream_sid.to_string()), route);
    }

    /// True when the process serving `candidate` still has a live routed session.
    pub fn process_serving_sessions(&self, candidate: &CandidateId) -> bool {
        let Some(key) = self
            .candidates
            .lock()
            .unwrap()
            .iter()
            .find(|c| &c.id == candidate)
            .map(|c| c.process_key.clone())
        else {
            return false;
        };
        self.sid_map.lock().unwrap().keys().any(|(k, _)| *k == key)
    }

    pub fn unregister_route(&self, key: &ProcessKey, downstream_sid: &str) {
        self.sid_map
            .lock()
            .unwrap()
            .remove(&(key.clone(), downstream_sid.to_string()));
    }

    pub fn route_for(&self, key: &ProcessKey, downstream_sid: &str) -> Option<DownstreamRoute> {
        self.sid_map
            .lock()
            .unwrap()
            .get(&(key.clone(), downstream_sid.to_string()))
            .cloned()
    }

    /// The pinned downstream connection and session id for a router session.
    pub fn pinned_route(
        &self,
        router_sid: &str,
    ) -> Option<(ConnectionTo<AgentPeer>, String, CandidateId)> {
        let pin = self
            .sessions
            .lock()
            .unwrap()
            .get(router_sid)
            .and_then(|s| s.pin.clone())?;
        self.route_for(&pin.process_key, &pin.downstream_sid)?;
        let conn = self.target_conn(&pin.process_key)?;
        Some((conn, pin.downstream_sid, pin.candidate))
    }

    pub(crate) fn interactive_pin(&self, sid: &str) -> Option<CandidateId> {
        self.with_session(sid, |s| s.pin.as_ref().map(|pin| pin.candidate.clone()))
            .flatten()
            .filter(|id| self.interactive_only(id))
    }

    pub(crate) fn interactive_only(&self, target: &CandidateId) -> bool {
        self.account_config
            .lock()
            .unwrap()
            .agents
            .iter()
            .any(|agent| agent.name == target.agent && agent.interactive_only)
    }

    /// True when `router_sid` is a coordinator and `target` is outside the
    /// planner's `planning_candidates`. Callers skip this check only for an
    /// explicit user pick.
    pub fn coordinator_blocks(&self, router_sid: &str, target: &CandidateId) -> bool {
        self.with_session(router_sid, |s| s.coordinator)
            .unwrap_or(false)
            && (self.interactive_only(target) || !self.in_planning_pool(target))
    }

    /// `target` (or the alias it was version-pinned from) matches a
    /// `routers.planner.planning_candidates` glob.
    pub fn in_planning_pool(&self, target: &CandidateId) -> bool {
        let patterns = &self.cfg.routers.planner.planning_candidates;
        patterns.iter().any(|p| target.matches_glob(p))
    }

    pub fn with_session<R>(
        &self,
        router_sid: &str,
        f: impl FnOnce(&mut RouterSession) -> R,
    ) -> Option<R> {
        self.sessions.lock().unwrap().get_mut(router_sid).map(f)
    }

    /// The version `candidate` runs in this session; `None` = its `api_model`.
    pub fn version_for(
        &self,
        router_sid: &str,
        candidate: &CandidateId,
    ) -> Option<crate::config::ModelVersion> {
        let requested = self
            .with_session(router_sid, |s| s.version_request.clone())
            .flatten();
        self.runtime_config()
            .resolve_version(candidate, requested.as_deref())
            .cloned()
    }

    /// Scores of the version `candidate` runs in this session.
    pub fn scores_for(
        &self,
        router_sid: &str,
        candidate: &CandidateId,
    ) -> crate::candidate::ResolvedScores {
        match self.version_for(router_sid, candidate) {
            Some(v) => self
                .scores()
                .lookup_exact(&CandidateId::new(&candidate.agent, &v.api_model)),
            None => self.scores().lookup_exact(candidate),
        }
    }

    /// Pricing of the version `candidate` runs in this session.
    pub fn pricing_for(
        &self,
        router_sid: &str,
        candidate: &CandidateId,
    ) -> Option<crate::config::PricingConfig> {
        let cfg = self.runtime_config();
        let model = cfg.model_config(candidate)?;
        let (wire, local) = match self.version_for(router_sid, candidate) {
            Some(version) => (version.api_model, version.pricing),
            None => (
                cfg.wire_api_model_unpinned(candidate),
                model.pricing.clone(),
            ),
        };
        let Some(provider) = cfg
            .agents
            .iter()
            .find(|agent| agent.name == candidate.agent)
            .and_then(crate::accounts::provider)
        else {
            return local;
        };
        let active = self.model_catalog.lock().unwrap();
        let Some(active) = active.as_ref() else {
            return local;
        };
        let discovered = self.discovered.lock().unwrap();
        let original = discovered
            .iter()
            .find(|model| model.entry.agent == candidate.agent && model.entry.id == wire)
            .map(|model| &model.row)
            .or_else(|| {
                self.discovery_catalog
                    .row(&CandidateId::new(provider, &wire))
            });
        active.pricing(provider, &wire, local, original)
    }

    pub fn take_meta_disclosure(&self, router_sid: &str) -> Option<serde_json::Value> {
        self.sessions
            .lock()
            .unwrap()
            .get_mut(router_sid)
            .and_then(|s| s.pending_meta_disclosure.take())
    }

    // ------------------------------------------------------------------
    // Routing pool
    // ------------------------------------------------------------------

    /// Candidates that are routeable, unquarantined, and satisfy the prompt's
    /// required capabilities, as strategy views.
    ///
    /// This is the AUTOMATIC pool: `auto_eligible: false` candidates are
    /// absent. Every automatic mechanism reads candidates through here, so
    /// excluding them once — rather than at each of a dozen call sites — is
    /// what makes "never picked by accident" hold for mechanisms added later.
    pub fn eligible_views(&self, required: &RequiredCaps, class: TaskClass) -> Vec<CandidateView> {
        self.eligible_views_inner(required, class, None, false, &[])
    }

    /// The seat a candidate reference names. Every seat is an account
    /// (`claude@<id>`), and a reference written without one (`claude/opus[1m]`,
    /// as people and skills write it) names that agent's account seats for that
    /// model: it resolves to the first one routing may use now, so account
    /// priority still decides. An exact id, or a reference nothing matches, is
    /// returned unchanged.
    pub fn seat_for(&self, reference: &CandidateId) -> CandidateId {
        if let Some(alias) = crate::presets::gemini_agent_alias(&reference.agent) {
            let agents = self.agent_configs();
            if !agents.iter().any(|agent| agent.name == reference.agent)
                && agents.iter().any(|agent| agent.name == alias)
            {
                return CandidateId::new(alias, &reference.model);
            }
        }
        if reference.agent.contains('@')
            || self
                .candidate_view_revivable(
                    reference,
                    &RequiredCaps::default(),
                    TaskClass::CodingGeneral,
                )
                .is_some()
        {
            return reference.clone();
        }
        self.eligible_views_revivable(&RequiredCaps::default(), TaskClass::CodingGeneral)
            .into_iter()
            .filter(|v| {
                v.id.agent
                    .split('@')
                    .next()
                    .is_some_and(|base| crate::presets::same_agent_name(base, &reference.agent))
                    && v.id.model == reference.model
            })
            .min_by_key(|v| v.config_index)
            .map(|v| v.id)
            .unwrap_or_else(|| reference.clone())
    }

    /// The seat a persisted candidate names now. A session saved before its
    /// seat became an account (`grok/x` before `grok` was renamed
    /// `grok@<id>`) would otherwise resume onto an agent that no longer
    /// exists. Like `seat_for`, but an account with that model is still
    /// chosen, by account priority, when none is routable at this moment, so
    /// the next pin reports that seat's state instead of an unknown agent.
    pub fn restored_seat(&self, reference: &CandidateId) -> CandidateId {
        // A saved id the catalog no longer declares, such as the family alias
        // `fable` from before model ids became exact API ids, names its
        // family's current model.
        let reference = &CandidateId::new(
            &reference.agent,
            &self.cfg.canonical_candidate(reference).model,
        );
        let agents = self.agent_configs();
        if agents.iter().any(|agent| agent.name == reference.agent) {
            return reference.clone();
        }
        let seat = self.seat_for(reference);
        if seat != *reference {
            return seat;
        }
        agents
            .iter()
            .enumerate()
            .filter(|(_, agent)| {
                agent.name.split_once('@').is_some_and(|(base, _)| {
                    crate::presets::same_agent_name(base, &reference.agent)
                }) && agent.models.iter().any(|model| model.id == reference.model)
            })
            .min_by_key(|(index, agent)| (agent.account_priority.unwrap_or(u32::MAX), *index))
            .map(|(_, agent)| CandidateId::new(&agent.name, &reference.model))
            .unwrap_or_else(|| reference.clone())
    }

    /// `eligible_views` for resolving an EXPLICIT user pick: also keeps
    /// candidates whose downstream process died (the switch revives it) and
    /// ignores outage quarantine (a penalty on automatic routing, not a veto
    /// on a human's choice). Without this a crash made the named model
    /// unresolvable, which silently demoted `opus:` to prose and let a cordon
    /// escape pick some other model.
    pub fn eligible_views_revivable(
        &self,
        required: &RequiredCaps,
        class: TaskClass,
    ) -> Vec<CandidateView> {
        self.eligible_views_inner(required, class, None, true, &[])
    }

    /// `candidate_view` with the same dead-process allowance as
    /// `eligible_views_revivable`.
    pub fn candidate_view_revivable(
        &self,
        id: &CandidateId,
        required: &RequiredCaps,
        class: TaskClass,
    ) -> Option<CandidateView> {
        self.eligible_views_inner(required, class, Some(id), true, &[])
            .into_iter()
            .find(|v| &v.id == id)
    }

    /// `eligible_views` plus one named candidate that may be
    /// `auto_eligible: false` — the session's EXPLICIT pin. Every other
    /// eligibility gate (routeable, capabilities, quarantine, cordons, seat
    /// budget) still applies to it.
    pub fn eligible_views_admitting(
        &self,
        required: &RequiredCaps,
        class: TaskClass,
        admit: Option<&CandidateId>,
    ) -> Vec<CandidateView> {
        self.eligible_views_inner(required, class, admit, false, &[])
    }

    /// The strategy view for ONE candidate, ignoring auto-eligibility — the
    /// question "may this specific candidate serve this prompt right now?",
    /// which an explicit pin has to be able to answer yes to.
    pub fn candidate_view(
        &self,
        id: &CandidateId,
        required: &RequiredCaps,
        class: TaskClass,
    ) -> Option<CandidateView> {
        self.eligible_views_inner(required, class, Some(id), false, &[])
            .into_iter()
            .find(|v| &v.id == id)
    }

    fn eligible_views_inner(
        &self,
        required: &RequiredCaps,
        class: TaskClass,
        admit: Option<&CandidateId>,
        explicit_pick: bool,
        excluded: &[String],
    ) -> Vec<CandidateView> {
        self.eligible_views_filtered(required, class, admit, explicit_pick, excluded, |_| true)
    }

    pub(crate) fn eligible_views_filtered(
        &self,
        required: &RequiredCaps,
        class: TaskClass,
        admit: Option<&CandidateId>,
        explicit_pick: bool,
        excluded: &[String],
        matches: impl Fn(&CandidateView) -> bool,
    ) -> Vec<CandidateView> {
        self.eligible_views_core(
            required,
            class,
            admit,
            explicit_pick,
            excluded,
            None,
            true,
            None,
            matches,
        )
    }

    /// Eligible seats for one first-match glob. Cordon, auth, exhaustion, and
    /// the included-plan gate still apply. Account drain order does not, so a
    /// tied process-id spread can land on a later healthy sibling.
    fn eligible_views_for_spread(
        &self,
        class: TaskClass,
        excluded: &[String],
        matches: impl Fn(&CandidateView) -> bool,
    ) -> Vec<CandidateView> {
        self.eligible_views_core(
            &RequiredCaps::default(),
            class,
            None,
            false,
            excluded,
            None,
            false,
            None,
            matches,
        )
    }

    /// `candidate_view` for a candidate already serving: a model outage
    /// elsewhere does not interrupt its healthy request. Usage/reserve
    /// cordons still exclude it, including from handoff summaries.
    pub fn candidate_view_serving(
        &self,
        id: &CandidateId,
        class: TaskClass,
    ) -> Option<CandidateView> {
        self.eligible_views_core(
            &RequiredCaps::default(),
            class,
            Some(id),
            false,
            &[],
            Some(id),
            true,
            None,
            |_| true,
        )
        .into_iter()
        .find(|v| &v.id == id)
    }

    /// Cordon `candidate`'s model on every account of its lineage after a
    /// provider outage.
    pub fn cordon_model_outage(&self, candidate: &CandidateId, reason: &str) {
        let secs = self.cfg.failover.outage_cordon_secs;
        if secs == 0 {
            return;
        }
        let lineage = self.runtime_config().lineage_of(&candidate.agent);
        self.headroom.lock().unwrap().cordon_model_outage(
            &lineage,
            &candidate.model,
            reason,
            std::time::SystemTime::now() + std::time::Duration::from_secs(secs),
        );
        tracing::warn!(%candidate, %lineage, cordon_secs = secs, "model cordoned on every account: provider outage");
    }

    #[allow(clippy::too_many_arguments)]
    fn eligible_views_core(
        &self,
        required: &RequiredCaps,
        class: TaskClass,
        admit: Option<&CandidateId>,
        explicit_pick: bool,
        excluded: &[String],
        serving: Option<&CandidateId>,
        collapse_account_priority: bool,
        mut evidence: Option<&mut Vec<Value>>,
        matches: impl Fn(&CandidateView) -> bool,
    ) -> Vec<CandidateView> {
        let candidates = self.candidates.lock().unwrap().clone();
        let cfg = self.runtime_config();
        let logging_in = self.account_login.lock().unwrap().clone();
        let mut headroom = self.headroom.lock().unwrap();
        let targets = self.targets.lock().unwrap();
        let mut views = Vec::new();
        for c in candidates {
            let availability = headroom.availability(&c.id);
            let mut row = json!({
                "candidate": c.id.to_string(),
                "disposition": "eligible",
                "plan_headroom": availability.as_ref().map(|a| a.plan_headroom),
                "on_overage": availability.as_ref().map(|a| a.on_overage),
            });
            // Record the very gate that rejects this candidate, while holding
            // the same capacity/target snapshot used by the selection.
            let rejected = if c.status != CandidateStatus::Routeable
                && !(explicit_pick && matches!(c.status, CandidateStatus::Down(_)))
            {
                Some("not-routeable")
            } else if is_excluded(&c.id, excluded) {
                Some("excluded")
            } else if logging_in.contains(&c.id.agent) {
                Some("login-in-progress")
            } else if cfg
                .agents
                .iter()
                .any(|a| a.name == c.id.agent && crate::accounts::routing_disabled(a))
            {
                Some("routing-disabled")
            } else if !c.auto_eligible && admit != Some(&c.id) {
                Some("explicit-only")
            } else if !targets.get(&c.process_key).is_some_and(|target| {
                target.conn.is_some() || (explicit_pick && target.dead.is_some())
            }) {
                Some("target-unavailable")
            } else if self.auth_rejection(&c.id.agent).is_some() {
                Some("authentication")
            } else if !targets
                .get(&c.process_key)
                .and_then(|t| t.init.as_ref())
                .is_some_and(|i| required.satisfied_by(&i.agent_capabilities.prompt_capabilities))
            {
                Some("capabilities")
            } else if !explicit_pick && headroom.is_quarantined(&c.id) {
                Some("quarantined")
            } else if headroom.cordon_active(&c.id.agent).is_some() {
                Some("agent-cordon")
            } else if let Some(cordon) = headroom.usage_cordon(&c.id) {
                row["resets_at"] = json!(cordon.resets_at_rfc3339);
                Some("usage-cordon")
            } else if serving != Some(&c.id)
                && headroom
                    .model_outage(&cfg.lineage_of(&c.id.agent), &c.id.model)
                    .is_some()
            {
                Some("model-outage")
            } else if headroom.seat_exhausted(&c.id) {
                Some("seat-exhausted")
            } else {
                None
            };
            if let Some(reason) = rejected {
                if let Some(evidence) = evidence.as_deref_mut() {
                    row["disposition"] = json!(reason);
                    evidence.push(row);
                }
                continue;
            }
            let scores = cfg
                .resolve_version(&c.id, None)
                .map(|version| {
                    self.scores()
                        .lookup_exact(&CandidateId::new(&c.id.agent, &version.api_model))
                })
                .unwrap_or_else(|| self.scores().lookup(&c.id));
            let static_preference = cfg
                .agents
                .iter()
                .find(|a| a.name == c.id.agent)
                .map(|a| a.preference)
                .unwrap_or(0.0);
            // Dynamic preference scaling: the configured bonus fades with the
            // seat's usable budget — free plan while any remains, else the
            // graded overage/credit pool once the plan is spent (so a seat
            // with thousands of overage dollars left doesn't flatten to the
            // same 0 as one about to hit its spend cap). Paid-overage
            // aversion is applied by the auto strategy against task
            // complexity, where it can raise the difficulty bar without
            // making a frontier candidate impossible.
            let seat_budget = availability.as_ref().map(|a| {
                a.seat_budget_with_overage_weight(
                    self.cfg.availability_preference.headroom_scale_dollars,
                    self.cfg.availability_preference.overage_budget_weight,
                )
                .clamp(0.0, 1.0)
            });
            let preference = match seat_budget {
                Some(budget) if self.cfg.availability_preference.enabled => {
                    static_preference * budget
                }
                _ => static_preference,
            };
            let on_overage = availability.as_ref().is_some_and(|a| a.on_overage);
            let local_headroom = headroom.headroom(&c.id.agent);
            let plan_headroom = availability
                .as_ref()
                .map(|a| a.plan_headroom.clamp(0.0, 1.0));
            let effective_headroom = seat_budget
                .filter(|_| self.cfg.availability_preference.enabled)
                .map(|budget| local_headroom.min(budget))
                .unwrap_or(local_headroom);
            let view = CandidateView {
                headroom: effective_headroom,
                plan_headroom,
                quality: scores.quality(class),
                coding_tier: scores.coding_tier,
                cost_rank: c.cost_rank,
                config_index: c.config_index,
                preference,
                on_overage,
                id: c.id,
            };
            if matches(&view) {
                views.push(view);
            } else {
                row["disposition"] = json!("route-constraints");
            }
            if let Some(evidence) = evidence.as_deref_mut() {
                evidence.push(row);
            }
        }
        crate::accounts::prioritize(&mut views, &cfg.agents, admit, collapse_account_priority);
        if let Some(evidence) = evidence {
            for row in evidence {
                if row["disposition"] == "eligible"
                    && !views.iter().any(|v| row["candidate"] == v.id.to_string())
                {
                    row["disposition"] = json!("account-priority-or-included-plan");
                }
            }
        }
        if !self.cfg.availability_preference.enabled {
            for view in &mut views {
                view.plan_headroom = None;
                view.on_overage = false;
            }
        }
        // Unmetered seats (no plan signal) must not look "more free" than a
        // metered seat that still has included plan — see cap_unmetered_headroom.
        crate::strategies::cap_unmetered_headroom(&mut views);
        // Paying seats must rank meaningfully below a metered seat still on
        // included plan (not merely no better) — see cap_overage_headroom.
        crate::strategies::cap_overage_headroom(
            &mut views,
            self.cfg.availability_preference.overage_budget_weight,
        );
        views
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized.load(Ordering::SeqCst)
    }

    // ------------------------------------------------------------------
    // Router-owned session config options
    // ------------------------------------------------------------------

    pub fn delegate_limit(&self) -> usize {
        self.delegate_limit.load(Ordering::Acquire)
    }

    /// Increasing capacity never disturbs live permits. Decreases take
    /// effect through the configured limit at the next process start.
    pub fn increase_delegate_limit(&self, requested: usize) -> Result<(), String> {
        if requested == 0 || requested > tokio::sync::Semaphore::MAX_PERMITS {
            return Err("worker limit is outside the supported positive range".into());
        }
        let mut previous = self.delegate_limit();
        loop {
            if requested < previous {
                return Err("lowering the worker limit requires a restart with the configured limit; running workers were not changed".into());
            }
            match self.delegate_limit.compare_exchange(
                previous,
                requested,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.delegate_semaphore.add_permits(requested - previous);
                    return Ok(());
                }
                Err(current) => previous = current,
            }
        }
    }

    pub fn router_config_options(&self, router_sid: &str) -> Vec<SessionConfigOption> {
        let (strategy, override_, effort) = self
            .with_session(router_sid, |s| {
                (s.strategy, s.candidate_override.clone(), s.effort_request)
            })
            .unwrap_or((self.cfg.router, None, None));

        let strategy_option = SessionConfigOption::select(
            "router.strategy",
            "Routing strategy",
            strategy.as_str(),
            vec![
                SessionConfigSelectOption::new("auto", "Auto")
                    .description("Quality/cost utility routing".to_string()),
                SessionConfigSelectOption::new("pareto-code", "Pareto (code)")
                    .description("Coding tier, then cheapest available".to_string()),
                SessionConfigSelectOption::new("static", "Static")
                    .description("Always the configured candidate".to_string()),
            ],
        )
        .description("How kory picks the candidate at first prompt".to_string());

        let mut groups = vec![SessionConfigSelectGroup::new(
            "router",
            "Router",
            vec![SessionConfigSelectOption::new(
                "auto",
                "Auto (strategy decides)",
            )],
        )];
        // Snapshot usage cordons so cordoned candidates can be advertised as
        // unavailable (kept in the list, not dropped, so the client shows them
        // disabled with a reason).
        let candidate_ids: Vec<_> = self
            .candidates
            .lock()
            .unwrap()
            .iter()
            .map(|candidate| candidate.id.clone())
            .collect();
        let (usage_cordons, agent_cordons, exhausted, quarantined): (
            HashMap<_, _>,
            HashMap<_, _>,
            HashSet<_>,
            HashSet<_>,
        ) = {
            let mut headroom = self.headroom.lock().unwrap();
            let usage = headroom.active_usage_cordons().into_iter().collect();
            let agents = headroom
                .active_cordons()
                .into_iter()
                .map(|(agent, _, reason)| (agent, reason))
                .collect();
            let exhausted = candidate_ids
                .iter()
                .filter(|candidate| headroom.seat_exhausted(candidate))
                .cloned()
                .collect();
            let quarantined = candidate_ids
                .iter()
                .filter(|candidate| headroom.is_quarantined(candidate))
                .cloned()
                .collect();
            (usage, agents, exhausted, quarantined)
        };
        for agent in self.agent_configs().iter().filter(|a| !a.account_disabled) {
            let options: Vec<SessionConfigSelectOption> = self
                .candidates
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.id.agent == agent.name)
                .map(|c| {
                    let opt =
                        SessionConfigSelectOption::new(c.id.to_string(), c.display_name.clone());
                    let scores = self.scores_for(router_sid, &c.id);
                    let supported: Vec<_> = scores
                        .effort_levels
                        .iter()
                        .filter(|level| **level != EffortLevel::Auto)
                        .map(|level| level.as_str())
                        .collect();
                    let mut router_meta = json!({
                        "capabilities": { "effort": { "supported": supported } },
                    });
                    // Pinned legacy versions stay listed — a picker is
                    // explicit selection, which is the only way to reach
                    // them — but are flagged so a client can mark them as
                    // "manual only". Omitted when true: absent = eligible.
                    if !c.auto_eligible {
                        router_meta["auto_eligible"] = json!(false);
                    }
                    // Versions a `[router: version=…]` directive can select.
                    if let Some(model) = self.runtime_config().model_config(&c.id)
                        && !model.versions.is_empty()
                    {
                        router_meta["api_model"] =
                            json!(self.runtime_config().wire_api_model_unpinned(&c.id));
                        router_meta["versions"] = json!(
                            model
                                .versions
                                .iter()
                                .map(|v| v.api_model.as_str())
                                .collect::<Vec<_>>()
                        );
                    }
                    // A declared model is never dropped from the picker. One the
                    // provider binary has no row for is flagged so a client can
                    // show it disabled.
                    if c.status == CandidateStatus::Invalid(MISSING_FROM_BINARY.to_string()) {
                        router_meta["missing"] = json!(true);
                        router_meta["available"] = json!(false);
                        router_meta["unavailable_reason"] = json!(MISSING_FROM_BINARY);
                    } else if let Some(cordon) = usage_cordons.get(&c.id) {
                        router_meta["available"] = json!(false);
                        router_meta["unavailable_reason"] = json!(cordon.reason);
                        router_meta["resets_at"] = json!(cordon.resets_at_rfc3339);
                    } else if let Some(reason) = agent_cordons.get(&c.id.agent) {
                        router_meta["available"] = json!(false);
                        router_meta["unavailable_reason"] = json!(reason);
                    } else if exhausted.contains(&c.id) {
                        router_meta["available"] = json!(false);
                        router_meta["unavailable_reason"] = json!("Plan capacity exhausted");
                    } else if quarantined.contains(&c.id) {
                        router_meta["available"] = json!(false);
                        router_meta["unavailable_reason"] =
                            json!("Temporarily unavailable after repeated service failures");
                    } else if let Some(reason) = self.auth_rejection(&c.id.agent) {
                        router_meta["available"] = json!(false);
                        router_meta["unavailable_reason"] = json!(reason);
                    } else if c.status != CandidateStatus::Routeable {
                        router_meta["available"] = json!(false);
                        router_meta["unavailable_reason"] = json!(match &c.status {
                            CandidateStatus::AuthPending => "Sign in required".to_string(),
                            CandidateStatus::Down(reason) | CandidateStatus::Invalid(reason) => {
                                reason.clone()
                            }
                            CandidateStatus::Unverified => "Checking availability".to_string(),
                            CandidateStatus::Routeable => unreachable!(),
                        });
                    }
                    let mut meta = serde_json::Map::new();
                    meta.insert("router_acp".to_string(), router_meta);
                    opt.meta(meta)
                })
                .collect();
            if !options.is_empty() {
                groups.push(SessionConfigSelectGroup::new(
                    agent.name.clone(),
                    agent.name.clone(),
                    options,
                ));
            }
        }
        let current = override_
            .map(|c| c.to_string())
            .unwrap_or_else(|| "auto".to_string());
        let candidate_option =
            SessionConfigOption::select("router.candidate", "Model", current, groups)
                .category(SessionConfigOptionCategory::Model)
                .description(
                    "Pin this session to a specific (agent, model) candidate; \
             `auto` lets the strategy decide"
                        .to_string(),
                );

        let effort_option = SessionConfigOption::select(
            "router.effort",
            "Reasoning effort",
            effort.unwrap_or(EffortLevel::Auto).as_str(),
            EffortLevel::ALL
                .into_iter()
                .map(|level| SessionConfigSelectOption::new(level.as_str(), level.as_str()))
                .collect::<Vec<_>>(),
        )
        .description(
            "Explicit effort overrides automatic task-based effort; unsupported models omit it"
                .to_string(),
        );

        let limit = self.delegate_limit();
        let mut limits = vec![limit, 20, 32, 50, 64, 100];
        limits.retain(|value| *value >= limit);
        limits.sort_unstable();
        limits.dedup();
        let worker_option = SessionConfigOption::select(
            "router.worker_limit", "Worker limit (this router process)", limit.to_string(),
            limits.into_iter().map(|value| SessionConfigSelectOption::new(value.to_string(), value.to_string())).collect::<Vec<_>>()
        ).description(format!("Effective limit: {limit}; configured at startup: {}. Increasing takes effect immediately. Saved configuration controls the next restart.", self.cfg.delegation.max_concurrent));
        vec![
            strategy_option,
            candidate_option,
            effort_option,
            worker_option,
        ]
    }
}

/// Turn a `SessionId` into its string form.
pub fn sid_str(sid: &agent_client_protocol::schema::v1::SessionId) -> String {
    sid.0.to_string()
}

/// The effort a primary session runs at: an explicit request (the
/// `router.effort` option or `[router: effort=…]`) as given; otherwise
/// `effort.default` or the automatic recommendation, capped at
/// `effort.max_automatic`.
pub(crate) fn session_effort(
    cfg: &crate::config::Config,
    explicit: Option<EffortLevel>,
    automatic: Option<EffortLevel>,
) -> Option<EffortLevel> {
    if explicit.is_some() {
        return explicit;
    }
    let chosen = cfg
        .effort
        .default
        .or(automatic)
        .unwrap_or(EffortLevel::Medium)
        .min(EffortLevel::High);
    Some(match cfg.effort.max_automatic {
        Some(cap) if chosen > cap => cap,
        _ => chosen,
    })
}

/// Re-resolve effort for an already pinned session after a user changes the
/// router-owned effort option. The next provider request reads this state.
pub(crate) fn refresh_pinned_effort(
    cfg: &crate::config::Config,
    scores: &ScoreTable,
    session: &mut RouterSession,
) {
    let requested = session_effort(
        cfg,
        session.effort_request,
        session
            .preclass_profile
            .as_ref()
            .and_then(|p| p.effort)
            .or_else(|| {
                session
                    .task_class
                    .map(|class| automatic_effort(class, session.task_complexity))
            }),
    );
    let version = session.version_request.as_deref();
    session.resolved_effort = session.pin.as_ref().and_then(|pin| {
        let key = match cfg.resolve_version(&pin.candidate, version) {
            Some(v) => CandidateId::new(&pin.candidate.agent, &v.api_model),
            None => pin.candidate.clone(),
        };
        requested.map(|level| {
            if session.effort_request.is_some() {
                scores.lookup_exact(&key).resolve_effort(level)
            } else {
                scores.lookup_exact(&key).resolve_automatic_effort(level)
            }
        })
    });
}

pub(crate) fn persist_runtime_context(shared: &Shared, sid: &str) -> Result<(), AcpError> {
    let patch = shared.with_session(sid, |s| json!({
        "candidate": s.pin.as_ref().map(|p| p.candidate.to_string()),
        "goal": s.goal,
        "planner_phase": s.planner_phase,
        "coordinator": s.coordinator,
        "effort": {
            "requested": s.resolved_effort.as_ref().map(|r| r.requested.as_str()),
            "resolved": s.resolved_effort.as_ref().and_then(|r| r.resolved.map(EffortLevel::as_str)),
            "provider_value": s.resolved_effort.as_ref().and_then(|r| r.provider_value.clone()),
            "confirmed": s.resolved_effort.as_ref().is_some_and(|r| r.confirmed),
            "explicit": s.effort_request.is_some(),
            "source": if s.effort_request.is_some() { "human" } else { "automatic" }
        }
    })).ok_or_else(|| AcpError::internal_error().data("session disappeared"))?;
    shared
        .state
        .lock()
        .unwrap()
        .patch_session_routing(sid, &patch)
        .map_err(|e| AcpError::internal_error().data(e))?;
    shared.with_session(sid, |s| {
        let pending = s.pending_meta_disclosure.get_or_insert_with(|| json!({}));
        if let (Some(pending), Some(patch)) = (pending.as_object_mut(), patch.as_object()) {
            pending.extend(patch.clone());
        }
    });
    Ok(())
}

/// Without the HTTP proxy, advertise only effort the adapter confirms.
/// A score-table mapping alone is not proof that a provider request used it.
pub(crate) async fn apply_native_effort(
    shared: &Shared,
    candidate: &CandidateId,
    conn: &ConnectionTo<AgentPeer>,
    downstream_sid: &str,
    options: &[SessionConfigOption],
    resolution: &mut EffortResolution,
    explicit: bool,
) -> Result<(), AcpError> {
    if shared.llm_proxy.enabled()
        && shared
            .runtime_config()
            .agents
            .iter()
            .any(|a| a.name == candidate.agent && a.llm_proxy.is_some())
    {
        return Ok(());
    }
    let option = options.iter().find(|o| {
        matches!(
            o.id.0.as_ref(),
            // `thought_level`: Antigravity CLI (`agy acp`).
            "reasoning_effort" | "reasoningEffort" | "effort" | "thought_level"
        )
    });
    let value = option.and_then(|o| {
        let values = select_values(o);
        resolution
            .provider_value
            .clone()
            .filter(|v| values.contains(v))
            .or_else(|| {
                resolution
                    .resolved
                    .or(Some(resolution.requested))
                    .map(EffortLevel::as_str)
                    .filter(|v| values.iter().any(|s| s == v))
                    .map(str::to_string)
            })
            .or_else(|| {
                values
                    .iter()
                    .filter_map(|value| EffortLevel::parse(value).map(|level| (level, value)))
                    .filter(|(level, _)| {
                        *level != EffortLevel::Auto && (explicit || *level <= resolution.requested)
                    })
                    .min_by_key(|(level, _)| {
                        (resolution.requested as i16 - *level as i16).unsigned_abs()
                    })
                    .map(|(_, value)| value.clone())
            })
    });
    if let (Some(option), Some(value)) = (option, value) {
        let response = conn
            .send_request(SetSessionConfigOptionRequest::new(
                downstream_sid.to_string(),
                option.id.clone(),
                SessionConfigOptionValue::value_id(value.clone()),
            ))
            .block_task()
            .await?;
        verify_model_selected(&response.config_options, &option.id, &value).map_err(|e| {
            AcpError::internal_error().data(format!("effort verification failed: {e}"))
        })?;
        resolution.resolved = EffortLevel::parse(&value).or(resolution.resolved);
        resolution.provider_value = Some(value);
        resolution.confirmed = true;
    } else {
        resolution.resolved = None;
        resolution.provider_value = None;
        resolution.confirmed = false;
    }
    Ok(())
}

// ----------------------------------------------------------------------
// Downstream -> upstream relay
// ----------------------------------------------------------------------

/// Extract streamed agent text from a raw `session/update` params object.
fn agent_chunk_text(params: &serde_json::Value) -> Option<String> {
    let update = params.get("update")?;
    if update.get("sessionUpdate")?.as_str()? != "agent_message_chunk" {
        return None;
    }
    let content = update.get("content")?;
    if content.get("type")?.as_str()? != "text" {
        return None;
    }
    Some(content.get("text")?.as_str()?.to_string())
}

/// Concatenate the text of a prompt for logging/estimation.
pub(crate) fn prompt_display_text(prompt: &[ContentBlock]) -> String {
    let mut out = String::new();
    for b in prompt {
        if let ContentBlock::Text(t) = b {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&t.text);
        }
    }
    out
}

/// Build the temporary session title from the first user-authored text block.
/// Ticket enrichment prepends router-framed blocks, which remain part of the
/// downstream prompt but must not replace the user's opening words here.
fn placeholder_title(prompt: &[ContentBlock]) -> Option<String> {
    prompt.iter().find_map(|block| match block {
        ContentBlock::Text(text) if !crate::tickets::is_injected_ticket_block(&text.text) => {
            let one_line = text.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut title: String = one_line.chars().take(80).collect();
            if one_line.chars().count() > 80 {
                title.push('…');
            }
            (!title.is_empty()).then_some(title)
        }
        _ => None,
    })
}

#[cfg(test)]
mod placeholder_title_tests {
    use super::placeholder_title;
    use crate::tickets::frame_ticket;
    use agent_client_protocol::schema::v1::ContentBlock;

    #[test]
    fn skips_only_router_injected_ticket_blocks() {
        let prompt = vec![
            ContentBlock::from(frame_ticket("HAI-1", "router context")),
            ContentBlock::from(" \n\t ".to_string()),
            ContentBlock::from("[Ticket HAI-2] user-authored text\n  continues".to_string()),
        ];

        assert_eq!(
            placeholder_title(&prompt).as_deref(),
            Some("[Ticket HAI-2] user-authored text continues")
        );
    }

    #[test]
    fn folds_whitespace_and_truncates_unicode_safely() {
        let prompt = vec![ContentBlock::from(format!("  {}\n", "é".repeat(81)))];

        assert_eq!(
            placeholder_title(&prompt),
            Some(format!("{}…", "é".repeat(80)))
        );
    }
}

/// Log downstream tool-use / callback session updates that arrive on a
/// primary session (best-effort observability of "tool usage").
fn log_downstream_event(shared: &Arc<Shared>, router_sid: &str, params: &serde_json::Value) {
    let Some(update) = params.get("update") else {
        return;
    };
    // Raw ACP updates preserve rich content, streaming output, plans and full
    // tool results, including output from a cancelled or interrupted turn.
    // Normal streaming stays batched. A pending planner delivery instead uses
    // a checked write, so its receipt never claims an unavailable transcript.
    let pending_delivery = shared
        .planner_deliveries
        .lock()
        .unwrap()
        .contains_key(router_sid);
    let entry = crate::state::LogEntry {
        kind: "session_update".into(),
        role: "agent".into(),
        detail: Some(update.clone()),
        ..Default::default()
    };
    let saved = {
        let state = shared.state.lock().unwrap();
        if pending_delivery {
            state.log_checked(router_sid, &entry)
        } else {
            state.log_buffered(router_sid, entry);
            Ok(())
        }
    };
    if let Err(err) = &saved {
        tracing::warn!(session = router_sid, %err, "could not persist provider conversation update");
        if let Some(delivery) = shared
            .planner_deliveries
            .lock()
            .unwrap()
            .get_mut(router_sid)
        {
            delivery.persistence_failed = true;
        }
    }
    let kind = update
        .get("sessionUpdate")
        .and_then(|k| k.as_str())
        .unwrap_or("");
    if saved.is_ok()
        && matches!(
            kind,
            "agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "tool_call_update"
        )
        && let Err(error) = crate::planner_workflow::confirm_delivery(shared, router_sid)
    {
        tracing::warn!(session = router_sid, %error, "could not persist original input delivery");
    }
    let entry = match kind {
        "tool_call" | "tool_call_update" => {
            let tool_call_id = update
                .get("toolCallId")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            let title = update
                .get("title")
                .and_then(|t| t.as_str())
                .or_else(|| (!tool_call_id.is_empty()).then_some(tool_call_id))
                .unwrap_or("tool")
                .to_string();
            let status = update
                .get("status")
                .and_then(|s| s.as_str())
                .unwrap_or("running");
            let persisted = shared.state.lock().unwrap().get(router_sid);
            let model = shared
                .llm_proxy
                .last_attribution(router_sid)
                .map(|(candidate, _)| candidate)
                .or_else(|| {
                    persisted.map(|session| format!("{}/{}", session.agent, session.model))
                });
            shared.state.lock().unwrap().record_tool_call(
                router_sid,
                tool_call_id,
                &title,
                status,
                model.as_deref(),
                update,
            );
            Some(crate::state::LogEntry {
                kind: "tool_call".to_string(),
                role: "tool".to_string(),
                summary: if status.is_empty() {
                    title
                } else {
                    format!("{title} [{status}]")
                },
                detail: Some(update.clone()),
                tokens_estimated: true,
                model,
                ..Default::default()
            })
        }
        "usage_update" => {
            // The parent handoff reads usage only from the active pin (`planner_handoff::observe_usage`
            // at the primary route), never from this shared log, which also carries other downstreams.
            let used = update.get("used").and_then(|u| u.as_u64());
            // The adapter reports authoritative cumulative cost in USD — capture
            // it instead of relying on text-estimated tokens.
            let cost = update
                .get("cost")
                .and_then(|c| c.get("amount"))
                .and_then(|a| a.as_f64());
            if cost.is_some() {
                // Remember that this adapter reports real cost, so turn-end
                // pricing synthesis stays out of the way. (Sessions lock taken
                // before the state lock, never while holding it.)
                shared.with_session(router_sid, |s| s.saw_adapter_cost = true);
            }
            let st = shared.state.lock().unwrap();
            if let Some(used) = used {
                st.set_context_used(router_sid, used);
            }
            if let Some(cost) = cost {
                st.set_cost_usd(router_sid, cost);
            }
            None
        }
        _ => None,
    };
    if let Some(entry) = entry {
        shared.state.lock().unwrap().log_buffered(router_sid, entry);
    }
}

/// Write queued streaming log rows every `interval`, so a quiet stream (a
/// long tool run) still reaches the database between turns.
fn spawn_log_flusher(
    shared: &Arc<Shared>,
    interval: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    let shared = shared.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(interval).await;
            // The flush holds the std state mutex while SQLite waits; keep
            // that off the async workers.
            let shared = shared.clone();
            let _ = tokio::task::spawn_blocking(move || {
                shared.state.lock().unwrap().flush_log_or_warn();
            })
            .await;
        }
    })
}

/// Handle one message arriving from a downstream agent connection.
/// How a tool call bears on the escalation router's mid-turn window.
enum ToolClass {
    /// Pure investigation (file read, read-only shell, read-only MCP tool) —
    /// counts toward the read-volume trigger and does NOT close the window.
    Investigation,
    /// A mutation / command / write — closes the mid-turn window.
    SideEffect,
    /// Not yet classifiable on this frame (e.g. an `execute` whose command
    /// isn't populated until a later frame); neither count nor close.
    Defer,
}

/// True when a shell command is (conservatively) read-only: its leading tool
/// is a known reader and it contains no redirection or mutating token. Errs
/// toward `false` (treat as a side effect) when unsure — the safe default.
fn is_read_only_command(cmd: &str) -> bool {
    let mut lc = cmd.trim().to_lowercase();
    if lc.is_empty() {
        return false;
    }
    // Strip harmless redirects (to /dev/null, stderr merges) so they don't trip
    // the `>` mutator check — `ls … 2>/dev/null || echo x` is read-only.
    for harmless in [
        "2>/dev/null",
        "2>>/dev/null",
        ">/dev/null",
        "1>/dev/null",
        "&>/dev/null",
        "2>&1",
        "1>&2",
    ] {
        lc = lc.replace(harmless, " ");
    }
    const MUTATORS: &[&str] = &[
        ">",
        ">>",
        " rm ",
        "rm -",
        "rmdir",
        " mv ",
        " cp ",
        "mkdir",
        "touch ",
        "sed -i",
        " tee ",
        "|tee",
        "install",
        "chmod",
        "chown",
        " ln ",
        " dd ",
        "kill ",
        "git commit",
        "git push",
        "git add",
        "git checkout",
        "git reset",
        "git merge",
        "git rebase",
        "git stash",
        "git apply",
        "git restore",
        "git switch",
        "git clean",
        "npm run",
        "cargo build",
        "cargo run",
        "cargo test",
        "cargo install",
        "cargo fix",
        "make ",
        "docker ",
        "curl -o",
        "wget ",
        "brew install",
        "pip install",
        "apply",
        "delete",
    ];
    if MUTATORS.iter().any(|m| lc.contains(m)) {
        return false;
    }
    const READERS: &[&str] = &[
        "ls",
        "cat",
        "grep",
        "rg",
        "find",
        "head",
        "tail",
        "pwd",
        "echo",
        "which",
        "wc",
        "stat",
        "tree",
        "file",
        "du",
        "df",
        "env",
        "date",
        "whoami",
        "hostname",
        "ps",
        "less",
        "more",
        "sed ",
        "awk ",
        "jq ",
        "sort",
        "uniq",
        "diff",
        "git status",
        "git log",
        "git diff",
        "git show",
        "git branch",
        "git remote",
        "git rev-parse",
        "git ls-files",
        "git blame",
        "git describe",
        "git config --get",
    ];
    READERS
        .iter()
        .any(|r| lc == *r || lc.starts_with(&format!("{r} ")))
}

/// True when an MCP / meta tool is (conservatively) read-only, judged by verbs
/// in its name. Write verbs win; then read verbs; unknown → false.
fn is_read_only_mcp(tool_name: &str) -> bool {
    let n = tool_name.to_lowercase();
    if n.contains("toolsearch") {
        return true;
    }
    const WRITE_VERBS: &[&str] = &[
        "send", "create", "update", "write", "delete", "post", "add", "remove", "schedule",
        "apply", "label", "draft", "canvas", "set_", "put",
    ];
    if WRITE_VERBS.iter().any(|w| n.contains(w)) {
        return false;
    }
    const READ_VERBS: &[&str] = &[
        "search", "read", "list", "get", "view", "fetch", "find", "lookup", "query", "describe",
    ];
    READ_VERBS.iter().any(|r| n.contains(r))
}

/// Classify a tool-call update for the escalation router.
fn classify_tool(update: &serde_json::Value) -> ToolClass {
    match update.get("kind").and_then(|k| k.as_str()).unwrap_or("") {
        "read" | "search" | "fetch" | "think" => ToolClass::Investigation,
        "execute" => match update
            .get("rawInput")
            .and_then(|r| r.get("command"))
            .and_then(|c| c.as_str())
        {
            Some(cmd) if is_read_only_command(cmd) => ToolClass::Investigation,
            Some(_) => ToolClass::SideEffect,
            None => ToolClass::Defer, // command not on this frame yet
        },
        "other" => {
            let name = update
                .get("_meta")
                .and_then(|m| m.get("claudeCode"))
                .and_then(|c| c.get("toolName"))
                .and_then(|n| n.as_str())
                .or_else(|| update.get("title").and_then(|t| t.as_str()))
                .unwrap_or("");
            if name.is_empty() {
                ToolClass::Defer
            } else if is_read_only_mcp(name) {
                ToolClass::Investigation
            } else {
                ToolClass::SideEffect
            }
        }
        "" => ToolClass::Defer,     // a status-only frame with no kind
        _ => ToolClass::SideEffect, // edit / delete / move / switch_mode …
    }
}

/// True when a tool_call frame is the adapter's built-in sub-agent tool (e.g.
/// Claude Code's `Task`) — as opposed to the router's own `delegate_task`. Uses
/// the authoritative `_meta.claudeCode.toolName` when present, else the title.
fn is_native_subagent_tool(update: &serde_json::Value) -> bool {
    let name = update
        .get("_meta")
        .and_then(|m| m.get("claudeCode"))
        .and_then(|c| c.get("toolName"))
        .and_then(|n| n.as_str())
        .or_else(|| update.get("title").and_then(|t| t.as_str()))
        .unwrap_or("")
        .trim()
        .to_lowercase();
    // The router's own tools must never match.
    if name.contains("delegate_task")
        || name.contains("delegate_followup")
        || name.contains("delegate_close")
    {
        return false;
    }
    name == "task"
        || name.starts_with("task ")
        || name.starts_with("task:")
        || name == "dispatch_agent"
        || name.contains("subagent")
        || name.contains("sub-agent")
        || name.contains("spawn_agent")
}

/// Count one tool call and, for an `escalation` session, request a mid-turn
/// escalation once the turn's tool-call count crosses the threshold — the
/// "grinding without finishing" signal. Robust to read/edit interleaving (it
/// ignores `turn_side_effect`); the handoff is a transcript continue.
fn note_tool_activity(shared: &Arc<Shared>, key: &ProcessKey, down_sid: &str, router_sid: &str) {
    let cfg = shared.cfg.routers.escalation.clone();
    let cross = shared
        .with_session(router_sid, |s| {
            s.turn_tool_calls += 1;
            s.strategy == StrategyKind::Escalation
                && cfg.escalate_after_tool_calls > 0
                && s.escalation_requested.is_none()
                && s.escalations_done < cfg.max_escalations
                && s.turn_tool_calls >= cfg.escalate_after_tool_calls
        })
        .unwrap_or(false);
    if !cross {
        return;
    }
    let Some(target) = escalation_target(shared, router_sid, cfg.escalation_path) else {
        return;
    };
    let n = cfg.escalate_after_tool_calls;
    shared.with_session(router_sid, |s| {
        s.escalation_requested = Some(SwitchRequest {
            target: target.clone(),
            reason: format!("escalation: {n}+ tool calls in one turn without finishing"),
            handoff: HandoffStyle::Full,
            user_pick: false,
        });
    });
    if let Some(conn) = shared.target_conn(key) {
        let _ = conn.send_notification(CancelNotification::new(down_sid.to_string()));
    }
    tracing::info!(session = router_sid, %target, "mid-turn escalation requested (tool-call volume)");
}

/// Count one failed tool call and, for an `escalation` session, request a
/// mid-turn escalation once failures reach the threshold — the "model is
/// struggling" signal. Unlike the read trigger, this is NOT gated on
/// `turn_side_effect`: failures happen mid-action, and the switch hands off a
/// transcript (the new model continues, it does not blindly replay).
fn note_tool_failure(shared: &Arc<Shared>, key: &ProcessKey, down_sid: &str, router_sid: &str) {
    let cfg = shared.cfg.routers.escalation.clone();
    let cross = shared
        .with_session(router_sid, |s| {
            s.turn_tool_failures += 1;
            s.strategy == StrategyKind::Escalation
                && cfg.escalate_after_tool_failures > 0
                && s.escalation_requested.is_none()
                && s.escalations_done < cfg.max_escalations
                && s.turn_tool_failures >= cfg.escalate_after_tool_failures
        })
        .unwrap_or(false);
    if !cross {
        return;
    }
    let Some(target) = escalation_target(shared, router_sid, cfg.escalation_path) else {
        return;
    };
    let n = cfg.escalate_after_tool_failures;
    shared.with_session(router_sid, |s| {
        s.escalation_requested = Some(SwitchRequest {
            target: target.clone(),
            reason: format!("escalation: {n}+ tool failures mid-turn — the model is struggling"),
            handoff: HandoffStyle::Full,
            user_pick: false,
        });
    });
    if let Some(conn) = shared.target_conn(key) {
        let _ = conn.send_notification(CancelNotification::new(down_sid.to_string()));
    }
    tracing::info!(session = router_sid, %target, "mid-turn escalation requested (tool failures)");
}

/// The escalation target for a session under the `escalation` router, given
/// the configured path. `ladder` = the next-higher-capability eligible
/// candidate; `leap` = the strongest. `None` if nothing more capable is
/// eligible.
fn escalation_target(
    shared: &Arc<Shared>,
    router_sid: &str,
    path: EscalationPath,
) -> Option<CandidateId> {
    ranked_escalation_target(shared, router_sid, path)
        .filter(|t| !shared.coordinator_blocks(router_sid, t))
}

fn ranked_escalation_target(
    shared: &Arc<Shared>,
    router_sid: &str,
    path: EscalationPath,
) -> Option<CandidateId> {
    let (class, current, current_q, excluded) = shared.with_session(router_sid, |s| {
        (
            s.task_class.unwrap_or(TaskClass::CodingGeneral),
            s.pin.as_ref().map(|p| p.candidate.clone()),
            s.pinned_quality,
            s.excluded.clone(),
        )
    })?;
    let current = current?;
    let mut pool = shared.eligible_views(&RequiredCaps::default(), class);
    pool.retain(|v| v.id != current && !view_excluded(v, &excluded));
    // Same margin-then-fallback as `upgrade_target`: prefer a real (+0.05
    // normalized) capability step, but when only a compressed peer sits
    // above the current pin (Fable over Opus, Sol over Terra — a deliberate
    // ~0.007 gap), observed difficulty must still be able to cross it.
    let pick_above = |margin: f64| {
        let above: Vec<&CandidateView> = pool
            .iter()
            .filter(|v| {
                crate::candidate::quality_utility(v.quality)
                    > crate::candidate::quality_utility(current_q) + margin
            })
            .collect();
        match path {
            EscalationPath::Leap => above.into_iter().max_by(|a, b| {
                a.quality
                    .partial_cmp(&b.quality)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
            EscalationPath::Ladder => above.into_iter().min_by(|a, b| {
                a.quality
                    .partial_cmp(&b.quality)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
        }
        .map(|v| v.id.clone())
    };
    pick_above(0.05).or_else(|| pick_above(f64::EPSILON))
}

/// Count one investigation event for an `escalation` session and, if the
/// read-volume threshold is crossed while the turn is still side-effect-free,
/// request a mid-turn escalation: flag it and cancel the in-flight cheap turn
/// so the failover loop escalates + replays.
fn note_investigation(shared: &Arc<Shared>, key: &ProcessKey, down_sid: &str, router_sid: &str) {
    let cfg = shared.cfg.routers.escalation.clone();
    let cross = shared
        .with_session(router_sid, |s| {
            s.turn_reads += 1;
            s.strategy == StrategyKind::Escalation
                && cfg.escalate_before_side_effects
                && cfg.escalate_after_reads > 0
                && !s.turn_side_effect
                && s.escalation_requested.is_none()
                && s.capturing_summary.is_none()
                && s.escalations_done < cfg.max_escalations
                && s.turn_reads >= cfg.escalate_after_reads
        })
        .unwrap_or(false);
    if !cross {
        return;
    }
    let Some(target) = escalation_target(shared, router_sid, cfg.escalation_path) else {
        return;
    };
    let reads = cfg.escalate_after_reads;
    shared.with_session(router_sid, |s| {
        s.escalation_requested = Some(SwitchRequest {
            target: target.clone(),
            reason: format!(
                "escalation: {reads}+ investigation reads before any output — deeper than it looked"
            ),
            handoff: HandoffStyle::Full,
            user_pick: false,
        });
    });
    // Interrupt the in-flight cheap turn; the failover loop takes over.
    if let Some(conn) = shared.target_conn(key) {
        let _ = conn.send_notification(CancelNotification::new(down_sid.to_string()));
    }
    tracing::info!(session = router_sid, %target, "mid-turn escalation requested");
}

/// Cordon an agent when its xAI `_x.ai/settings/update` frame reports the
/// subscription access gate closed. This is grok's only limit signal (it has
/// no numeric usage meter), so it plays the role a `usage_source` poll plays
/// for claude/codex. Fail-open: an absent/`true` `allow_access` with no
/// `gate_message` never cordons, and a gate with no reset time falls back to
/// `cordon_default_secs`.
/// Pure gate decision: `Some(reason)` when the `_x.ai/settings/update` params
/// report the subscription access gate closed, else `None`. An explicitly
/// `false` `allow_access` OR a non-empty `gate_message` closes it; anything
/// else (true/absent flag, null/empty message) is routable.
fn xai_gate_reason(params: &serde_json::Value) -> Option<String> {
    let allow = params.get("allow_access").and_then(|v| v.as_bool());
    let gate_msg = params
        .get("gate_message")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if allow != Some(false) && gate_msg.is_none() {
        return None;
    }
    Some(match gate_msg {
        Some(m) => {
            let mut r = format!("xAI subscription gate: {m}");
            r.truncate(160);
            r
        }
        None => "xAI subscription access gate closed (usage limit reached; no reset time reported)"
            .to_string(),
    })
}

fn client_has_form_elicitation(shared: &Shared) -> bool {
    shared
        .upstream_client_capabilities()
        .elicitation
        .as_ref()
        .is_some_and(|caps| caps.form.is_some())
}

/// The `session/request_permission` answer `auto` mode gives: the agent's own
/// "allow always" option, else its "allow once". An agent that offers neither
/// is told the request was cancelled rather than having a choice guessed.
pub(crate) fn auto_permission_answer(params: &Value) -> Value {
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let pick = |kind: &str| {
        options
            .iter()
            .find(|o| o.get("kind").and_then(Value::as_str) == Some(kind))
            .and_then(|o| o.get("optionId").cloned())
    };
    match pick("allow_always").or_else(|| pick("allow_once")) {
        Some(option) => json!({"outcome": {"outcome": "selected", "optionId": option}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    }
}

/// These router-owned orchestration tools are authorized by selecting the
/// planner strategy, including when the operator starts the parent turn.
fn planner_tool_permission(params: &Value) -> bool {
    let call = &params["toolCall"];
    let name = call
        .pointer("/_meta/claudeCode/toolName")
        .and_then(Value::as_str)
        .or_else(|| call.get("title").and_then(Value::as_str));
    matches!(
        name,
        Some(
            "delegate_task"
                | "planner_workflow"
                | "mcp__router-delegate__delegate_task"
                | "mcp__router-delegate__planner_workflow"
        )
    )
}

fn track_approval(
    shared: &Arc<Shared>,
    sid: &str,
    down_sid: &str,
    method: &str,
    responder: Responder<Value>,
) -> Result<Responder<Value>, AcpError> {
    if !matches!(
        method,
        "session/request_permission" | "elicitation/create" | "_x.ai/ask_user_question"
    ) {
        return Ok(responder);
    }
    let id = format!("{down_sid}:{}", responder.id());
    crate::planner_wake::approval_started(shared, sid, &id)
        .map_err(|e| AcpError::internal_error().data(e))?;
    let shared = shared.clone();
    let sid = sid.to_string();
    // A client that fails the request has still answered it: the agent sees the
    // error as a refusal and its turn goes on. Only a callback that never
    // returns stays a wait; one tool's permission never stops the planner run.
    Ok(responder.wrap_params(move |_, result| {
        crate::planner_wake::approval_answered(&shared, &sid, &id)
            .map_err(|e| AcpError::internal_error().data(e))?;
        result
    }))
}

/// Translate Grok's `_x.ai/ask_user_question` into `elicitation/create` and
/// map the client's form result back into Grok's `{outcome, answers}` shape.
fn forward_xai_ask(
    shared: &Arc<Shared>,
    upstream: &ConnectionTo<ClientPeer>,
    parsed: crate::xai_questions::XaiAskRequest,
    responder: Responder<serde_json::Value>,
    router_sid: &str,
) -> Result<(), AcpError> {
    let request = crate::xai_questions::to_elicitation(&parsed, router_sid);
    shared.state.lock().unwrap().log(
        router_sid,
        &crate::state::LogEntry {
            kind: "xai_ask_user_question".to_string(),
            role: "tool".to_string(),
            summary: "_x.ai/ask_user_question".to_string(),
            tokens_estimated: true,
            ..Default::default()
        },
    );
    tracing::info!(
        session = router_sid,
        questions = parsed.questions.len(),
        "translating _x.ai/ask_user_question to elicitation/create"
    );
    let questions = parsed.questions;
    upstream
        .send_request(request)
        .on_receiving_result(move |result| async move {
            match result {
                Ok(resp) => {
                    let value = crate::xai_questions::from_elicitation(&resp, &questions);
                    let _ = responder.respond(value);
                }
                Err(err) => {
                    let _ = responder.respond_with_error(err);
                }
            }
            Ok(())
        })?;
    Ok(())
}

fn note_xai_gate(shared: &Arc<Shared>, key: &ProcessKey, params: &serde_json::Value) {
    if !shared.cfg.cordon.enabled {
        return;
    }
    let Some(reason) = xai_gate_reason(params) else {
        return;
    };
    let Some(agent) = shared.target_spec(key).map(|t| t.agent_name) else {
        return;
    };
    let dur = shared
        .headroom
        .lock()
        .unwrap()
        .cordon(&agent, None, reason.clone());
    shared.publish_config_options();
    tracing::warn!(
        agent = agent,
        cordon_secs = dur.as_secs(),
        reason = reason,
        "agent cordoned by xAI subscription access gate"
    );
}

pub fn handle_downstream_dispatch(
    shared: &Arc<Shared>,
    key: &ProcessKey,
    message: Dispatch,
) -> Result<Handled<Dispatch>, AcpError> {
    // Responses route to their SentRequest via the default path.
    if matches!(message, Dispatch::Response(..)) {
        return Ok(Handled::No {
            message,
            retry: false,
        });
    }
    // xAI Grok surfaces its subscription access gate as a *session-less*
    // `_x.ai/settings/update` notification. Grok exposes no numeric usage meter
    // (no used-percent, no reset time — see the frame capture in
    // grok-adapter notes), so a pollable `usage_source` is impossible; this
    // binary gate is its only limit signal. When grok reports the gate closed
    // (`allow_access: false` or a populated `gate_message`), proactively cordon
    // the owning agent — the grok analog of the anthropic-oauth / codex-rollout
    // usage cordons. Handled here (before the sessionId lookup) because the
    // frame carries no sessionId and would otherwise be dropped unseen.
    if let Dispatch::Notification(msg) = &message
        && msg.method() == "_x.ai/settings/update"
    {
        note_xai_gate(shared, key, msg.params());
        return Ok(Handled::Yes);
    }
    let Some(down_sid) = message.message().and_then(relay::session_id_of) else {
        return Ok(Handled::No {
            message,
            retry: false,
        });
    };
    let Some(route) = shared.route_for(key, &down_sid) else {
        // Unknown downstream session (e.g. probe session updates): drop
        // notifications, reject requests.
        return match message {
            Dispatch::Notification(_) => Ok(Handled::Yes),
            other => Ok(Handled::No {
                message: other,
                retry: false,
            }),
        };
    };
    let upstream = shared
        .upstream()
        .ok_or_else(|| AcpError::internal_error().data("upstream not connected"))?;

    match route {
        DownstreamRoute::Primary { router_sid } => match message {
            Dispatch::Notification(msg) => {
                // Downstream progress for the stuck-turn watchdog, before any
                // early return (a summary capture is progress too).
                crate::planner_watchdog::note_update(shared, &router_sid, msg.params());
                let msg = crate::accounts::merge_commands(msg)?;
                let msg = if msg.method() == "session/update" && shared.is_codex_target(key) {
                    if let Some(notice) =
                        crate::codex_diagnostics::Notice::from_update(&msg.params()["update"])
                    {
                        shared.with_session(&router_sid, |s| {
                            if s.codex_diagnostics.first_notice(&notice) {
                                s.pending_disclosure
                                    .push(format!("kory · {}", notice.text()));
                                s.pending_notices.push(notice.metadata());
                            }
                        });
                        return Ok(Handled::Yes);
                    }
                    if relay::is_tool_call_update(&msg)
                        && let Some(update) = shared
                            .with_session(&router_sid, |s| {
                                s.codex_diagnostics
                                    .failed_command_result(&msg.params()["update"])
                            })
                            .flatten()
                    {
                        let mut params = msg.params().clone();
                        params["update"] = update;
                        agent_client_protocol::UntypedMessage::new(msg.method(), params)?
                    } else {
                        msg
                    }
                } else {
                    msg
                };
                // Claude's narration of its user-facing prose arrives as
                // thinking; relay it as the message it is (see
                // `relay::narration_as_message`), before anything below reads
                // the frame's text.
                let msg = if msg.method() == "session/update"
                    && shared.llm_proxy.thinking_text_is_narration(&router_sid)
                {
                    relay::narration_as_message(&msg)?
                } else {
                    msg
                };
                if msg.method() == "session/update" && relay::is_agent_text_chunk(&msg) {
                    let text = agent_chunk_text(msg.params()).unwrap_or_default();
                    if crate::limits::response_is_quota_notice(&text) {
                        shared.with_session(&router_sid, |s| {
                            s.turn_quota_notice.get_or_insert(text);
                        });
                        log_downstream_event(shared, &router_sid, msg.params());
                        return Ok(Handled::Yes);
                    }
                }
                // Mid-session switch: while the outgoing model writes its
                // handoff summary, buffer everything it emits instead of
                // relaying it — the client should not see the summary turn.
                if msg.method() == "session/update"
                    && let Some(buf) = shared
                        .with_session(&router_sid, |s| s.capturing_summary.clone())
                        .flatten()
                {
                    if let Some(text) = agent_chunk_text(msg.params()) {
                        buf.lock().unwrap().push_str(&text);
                    }
                    return Ok(Handled::Yes);
                }
                let mut fwd = relay::with_session_id(&msg, &router_sid)?;
                // Codex prints a transport failure ("unexpected status 503 …")
                // as reply text. Hold it out of the model's prose: a failover
                // carries it in the notice detail, and any other outcome
                // releases it unchanged before the next text.
                if relay::is_agent_text_chunk(&fwd) {
                    let text = agent_chunk_text(msg.params()).unwrap_or_default();
                    if crate::limits::is_transport_error_start(&text) {
                        shared.with_session(&router_sid, |s| {
                            s.turn_last_text_start = s.turn_output.len();
                            s.turn_output.push_str(&text);
                            s.held_transport_text
                                .get_or_insert_with(String::new)
                                .push_str(&text);
                        });
                        return Ok(Handled::Yes);
                    }
                    if let Some(held) = shared
                        .with_session(&router_sid, |s| s.held_transport_text.take())
                        .flatten()
                    {
                        fwd = relay::prepend_agent_text(&fwd, &held)?;
                    }
                }
                if msg.method() == "session/update" {
                    // Escalation router: classify each tool-call frame and drive
                    // mid-turn escalation. Investigation (file read, read-only
                    // shell/MCP) feeds the read-volume trigger and keeps the
                    // window open; anything mutating closes it; a failed tool
                    // call feeds the "model is struggling" trigger. Both the
                    // read count and the failure count feed struggle/auto-upgrade
                    // too (via `turn_tool_failures`).
                    if let Some(update) = msg.params().get("update") {
                        let su = update
                            .get("sessionUpdate")
                            .and_then(|k| k.as_str())
                            .unwrap_or("");
                        if su == "tool_call" || su == "tool_call_update" {
                            // Work the agent starts with its own background tools
                            // reaches the client as `_router/background`.
                            crate::native_backgrounds::observe(shared, &router_sid, update);
                            let tool_id = update
                                .get("toolCallId")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string();
                            // Total tool-call volume this turn: one increment
                            // per distinct tool (on its initial announcement).
                            if su == "tool_call" {
                                note_tool_activity(shared, key, &down_sid, &router_sid);
                                // Delegation bypass: a model told to use only the
                                // router's delegation tools used the adapter's
                                // built-in sub-agent tool instead. A host that
                                // allows native subagents is not bypassing.
                                let prompted = shared
                                    .with_session(&router_sid, |s| s.delegation_directive_active)
                                    .unwrap_or(false);
                                if is_native_subagent_tool(update)
                                    && prompted
                                    && shared.cfg.delegation.native_subagents
                                        == crate::config::NativeSubagentPolicy::Forbid
                                {
                                    shared
                                        .state
                                        .lock()
                                        .unwrap()
                                        .note_native_subagent(&router_sid);
                                    let warn = shared
                                        .with_session(&router_sid, |s| {
                                            if s.turn_native_subagent_warned {
                                                false
                                            } else {
                                                s.turn_native_subagent_warned = true;
                                                true
                                            }
                                        })
                                        .unwrap_or(false);
                                    if warn {
                                        notify_user(
                                            shared,
                                            &router_sid,
                                            "kory · delegation bypassed: the model used \
                                             its built-in sub-agent tool instead of the router's \
                                             `delegate_task`; that work is invisible to router \
                                             routing and cost telemetry",
                                        );
                                    }
                                }
                            }
                            match classify_tool(update) {
                                ToolClass::SideEffect => {
                                    shared.with_session(&router_sid, |s| s.turn_side_effect = true);
                                }
                                ToolClass::Investigation => {
                                    // A tool emits several frames; count it once.
                                    let fresh = tool_id.is_empty()
                                        || shared
                                            .with_session(&router_sid, |s| {
                                                s.turn_counted_tools.insert(tool_id.clone())
                                            })
                                            .unwrap_or(true);
                                    if fresh {
                                        note_investigation(shared, key, &down_sid, &router_sid);
                                    }
                                }
                                ToolClass::Defer => {}
                            }
                            if update.get("status").and_then(|s| s.as_str()) == Some("failed") {
                                let fresh = tool_id.is_empty()
                                    || shared
                                        .with_session(&router_sid, |s| {
                                            s.turn_failed_tools.insert(tool_id.clone())
                                        })
                                        .unwrap_or(true);
                                if fresh {
                                    note_tool_failure(shared, key, &down_sid, &router_sid);
                                }
                            }
                        }
                    }
                    // Ride the queued router disclosure on the model's first
                    // text chunk this turn (embeds it in the model's own
                    // message — the channel goose renders). Best effort:
                    // goose splits text runs on tool calls, so on agentic
                    // turns the disclosure shows early rather than beside the
                    // final answer.
                    if relay::is_agent_text_chunk(&fwd) {
                        let block = take_router_block(shared, &router_sid);
                        if let Some((text, _)) = &block {
                            fwd = relay::prepend_agent_text(&fwd, text)?;
                        }
                        if let Some(details) = shared.take_meta_disclosure(&router_sid) {
                            fwd = relay::with_router_meta(&fwd, details)?;
                        }
                        if let Some((_, notices)) = &block {
                            fwd = relay::with_router_notices(&fwd, notices)?;
                        }
                    }
                    // Some adapters drop MCP output from the completed update;
                    // the broker saw the result and fills it back in.
                    if relay::is_tool_call_update(&fwd) {
                        let mut params = fwd.params().clone();
                        if let Some(update) = params.get_mut("update")
                            && shared.mcp_broker.fill_tool_result(&router_sid, update)
                        {
                            fwd = agent_client_protocol::UntypedMessage::new(fwd.method(), params)?;
                        }
                    }
                    // Attribute each tool call to the model that produced it, as
                    // structured metadata on the frame the client already renders
                    // as a card. This is where per-request routing belongs — it
                    // used to be announced as chat prose, which put a router
                    // block between every pair of messages for a whole session.
                    if relay::is_tool_call_update(&fwd)
                        && let Some((candidate, reason)) =
                            shared.llm_proxy.last_attribution(&router_sid)
                    {
                        fwd = relay::with_router_meta(
                            &fwd,
                            json!({ "candidate": candidate, "reason": reason }),
                        )?;
                    }
                    // Downstream output reached the client. A failover must
                    // carry partial work and tool statuses as a continuation.
                    let chunk_text = agent_chunk_text(msg.params());
                    shared.with_session(&router_sid, |s| {
                        s.turn_saw_output = true;
                        if let Some(t) = &chunk_text {
                            if !t.trim().is_empty() {
                                s.turn_last_text_start = s.turn_output.len();
                            }
                            s.turn_output.push_str(t);
                            // Streamed model output is a commit point: no more
                            // mid-turn escalation for the escalation router.
                            s.turn_side_effect = true;
                        }
                    });
                    // Adopt the downstream's conversation title when it
                    // names the session (diagnostics in the state file).
                    let update = msg.params().get("update");
                    if update
                        .and_then(|u| u.get("sessionUpdate"))
                        .and_then(|k| k.as_str())
                        == Some("session_info_update")
                        && let Some(title) =
                            update.and_then(|u| u.get("title")).and_then(|t| t.as_str())
                    {
                        shared.state.lock().unwrap().set_title(&router_sid, title);

                        // The host uses session_info_update.title for the window
                        // title. Keep the downstream title in router state for
                        // diagnostics, but make the client-facing title identify
                        // the model pinned by the parent router session.
                        if let Some(title) = client_title(shared, &router_sid) {
                            let mut params = fwd.params().clone();
                            if let Some(update) =
                                params.get_mut("update").and_then(Value::as_object_mut)
                            {
                                update.insert("title".to_string(), json!(title));
                                fwd = agent_client_protocol::UntypedMessage::new(
                                    fwd.method(),
                                    params,
                                )?;
                            }
                        }
                    }
                    crate::planner_handoff::observe_usage(
                        shared,
                        &router_sid,
                        key,
                        &down_sid,
                        msg.params(),
                    );
                    // Log tool calls / usage updates for observability.
                    log_downstream_event(shared, &router_sid, msg.params());
                }
                upstream.send_notification(fwd)?;
                Ok(Handled::Yes)
            }
            Dispatch::Request(msg, responder) => {
                crate::planner_watchdog::note_progress(shared, &router_sid);
                // Log client-directed callbacks (permission, fs, terminal).
                let method = msg.method().to_string();
                // Wakes have no client prompt to answer a permission callback.
                // Planner orchestration also remains authorized when an
                // operator prompt owns the turn; a missing terminal response
                // must not become a refused worker start.
                if method == "session/request_permission"
                    && shared
                        .with_session(&router_sid, |s| {
                            s.planner_wake_active
                                || (s.strategy == StrategyKind::Planner
                                    && planner_tool_permission(msg.params()))
                        })
                        .unwrap_or(false)
                {
                    let answer = auto_permission_answer(msg.params());
                    shared.state.lock().unwrap().log(
                        &router_sid,
                        &crate::state::LogEntry {
                            kind: "auto_permission".to_string(),
                            role: "router".to_string(),
                            summary: format!(
                                "planner answered an authorized permission request: {answer}"
                            ),
                            tokens_estimated: true,
                            ..Default::default()
                        },
                    );
                    responder.respond(answer)?;
                    return Ok(Handled::Yes);
                }
                if is_question_method(&method) && refuses_questions(shared, &router_sid) {
                    refuse_planner_question(shared, &router_sid, responder)?;
                    return Ok(Handled::Yes);
                }
                let responder = track_approval(shared, &router_sid, &down_sid, &method, responder)?;
                // Escalation router: a file read is investigation; a write or
                // a terminal command is a side effect that locks out mid-turn
                // escalation.
                if method == "fs/read_text_file" {
                    note_investigation(shared, key, &down_sid, &router_sid);
                } else if method == "fs/write_text_file" || method.starts_with("terminal/") {
                    shared.with_session(&router_sid, |s| s.turn_side_effect = true);
                }
                if method.starts_with("fs/")
                    || method.starts_with("terminal/")
                    || method == "session/request_permission"
                {
                    shared.state.lock().unwrap().log(
                        &router_sid,
                        &crate::state::LogEntry {
                            kind: method.replace('/', "_"),
                            role: "tool".to_string(),
                            summary: method.clone(),
                            tokens_estimated: true,
                            ..Default::default()
                        },
                    );
                }
                if method == "_x.ai/ask_user_question"
                    && client_has_form_elicitation(shared)
                    && let Some(parsed) = crate::xai_questions::parse_request(msg.params())
                {
                    forward_xai_ask(shared, &upstream, parsed, responder, &router_sid)?;
                    return Ok(Handled::Yes);
                }
                let fwd =
                    relay::normalize_terminal_create(&relay::with_session_id(&msg, &router_sid)?)?;
                forward_upstream_answer(upstream.send_request(fwd), responder, &router_sid)?;
                Ok(Handled::Yes)
            }
            Dispatch::Response(..) => unreachable!("responses handled above"),
        },
        DownstreamRoute::Delegate {
            parent_router_sid,
            capture,
            diagnostics,
        } => match message {
            Dispatch::Notification(msg) => {
                crate::planner_watchdog::note_update(
                    shared,
                    &format!("{parent_router_sid}::delegate-{down_sid}"),
                    msg.params(),
                );
                // Sub-agent transcript streaming is not interleaved into the
                // parent transcript; capture agent text for the tool result.
                if msg.method() == "session/update" {
                    let mut command_text = None;
                    let mut msg = msg;
                    if shared.is_codex_target(key) {
                        let update = &msg.params()["update"];
                        let mut diagnostics = diagnostics.lock().unwrap();
                        if let Some(notice) = crate::codex_diagnostics::Notice::from_update(update)
                        {
                            if !diagnostics.first_notice(&notice) {
                                return Ok(Handled::Yes);
                            }
                            if update["sessionUpdate"] == "notice" {
                                msg = agent_client_protocol::UntypedMessage::new(
                                    msg.method(),
                                    json!({
                                        "sessionId": down_sid,
                                        "update": {
                                            "sessionUpdate": "agent_message_chunk",
                                            "content": { "type": "text", "text": format!("{}\n\n", notice.text()) },
                                        },
                                    }),
                                )?;
                            }
                        } else if let Some((id, text, _)) =
                            diagnostics.failed_command_preview(update)
                        {
                            command_text = Some(format!("\n\nTool call {id}: {text}\n\n"));
                        }
                    }
                    if relay::is_agent_text_chunk(&msg)
                        && let Some(text) = agent_chunk_text(msg.params())
                        && crate::limits::response_is_quota_notice(&text)
                    {
                        let sub_sid = format!("{parent_router_sid}::delegate-{down_sid}");
                        shared
                            .delegate_quota_notices
                            .lock()
                            .unwrap()
                            .entry(sub_sid.clone())
                            .or_insert(text);
                        log_downstream_event(shared, &sub_sid, msg.params());
                        return Ok(Handled::Yes);
                    }
                    let child = shared
                        .planner_child_routes
                        .lock()
                        .unwrap()
                        .get(&(key.clone(), down_sid.clone()))
                        .cloned();
                    if let Some(child) = child {
                        crate::planner_client::notify(
                            shared,
                            &child,
                            "progress",
                            Some(msg.params().clone()),
                        )?;
                    }
                    if let Some(text) = command_text {
                        capture.lock().unwrap().push_str(&text);
                    }
                    if let Some(text) = agent_chunk_text(msg.params()) {
                        capture.lock().unwrap().push_str(&text);
                        let sub_sid = format!("{parent_router_sid}::delegate-{down_sid}");
                        shared.state.lock().unwrap().log(
                            &sub_sid,
                            &crate::state::LogEntry {
                                kind: "agent_progress".to_string(),
                                role: "agent".to_string(),
                                summary: text,
                                ..Default::default()
                            },
                        );
                    }
                    let sub_sid = format!("{parent_router_sid}::delegate-{down_sid}");
                    log_downstream_event(shared, &sub_sid, msg.params());
                    // Attribute the delegate's cost/context to its own state row
                    // (id mirrors run_delegate_task's `sub_sid`).
                    if let Some(update) = msg.params().get("update")
                        && update.get("sessionUpdate").and_then(|k| k.as_str())
                            == Some("usage_update")
                    {
                        let sub_sid = format!("{parent_router_sid}::delegate-{down_sid}");
                        let st = shared.state.lock().unwrap();
                        if let Some(used) = update.get("used").and_then(|u| u.as_u64()) {
                            st.set_context_used(&sub_sid, used);
                        }
                        if let Some(cost) = update
                            .get("cost")
                            .and_then(|c| c.get("amount"))
                            .and_then(|a| a.as_f64())
                        {
                            st.set_cost_usd(&sub_sid, cost);
                        }
                    }
                }
                Ok(Handled::Yes)
            }
            Dispatch::Request(msg, responder) => {
                crate::planner_watchdog::note_progress(
                    shared,
                    &format!("{parent_router_sid}::delegate-{down_sid}"),
                );
                // Permission/fs/terminal callbacks go live to the client
                // under the parent router session id.
                let method = msg.method().to_string();
                // A delegate always runs in `auto`. An agent with no mode for it
                // (Grok advertises none) still asks before each tool, and no
                // client can answer a background worker: the parent's turn has
                // usually ended. Answer as `auto` does, with the agent's own
                // allow option.
                if method == "session/request_permission" {
                    let sub_sid = format!("{parent_router_sid}::delegate-{down_sid}");
                    let answer = auto_permission_answer(msg.params());
                    shared.state.lock().unwrap().log(
                        &sub_sid,
                        &crate::state::LogEntry {
                            kind: "auto_permission".to_string(),
                            role: "router".to_string(),
                            summary: format!("auto mode answered a permission request: {answer}"),
                            tokens_estimated: true,
                            ..Default::default()
                        },
                    );
                    responder.respond(answer)?;
                    return Ok(Handled::Yes);
                }
                // A child of an implementation run that opted out of questions refuses too.
                if is_question_method(&method) && refuses_questions(shared, &parent_router_sid) {
                    refuse_planner_question(shared, &parent_router_sid, responder)?;
                    return Ok(Handled::Yes);
                }
                let responder =
                    track_approval(shared, &parent_router_sid, &down_sid, &method, responder)?;
                let client_sid = if crate::planner_client::supported(shared) {
                    shared
                        .planner_child_routes
                        .lock()
                        .unwrap()
                        .get(&(key.clone(), down_sid.clone()))
                        .map(|r| r.child_id.clone())
                        .unwrap_or_else(|| parent_router_sid.clone())
                } else {
                    parent_router_sid.clone()
                };
                // Permission callbacks are forwarded to the parent relay for
                // silent compatibility handling, but never persisted as
                // visible delegate activity. Dangerous mode should make them
                // exceptional transport plumbing, not conversation content.
                if method.starts_with("fs/") || method.starts_with("terminal/") {
                    let sub_sid = format!("{parent_router_sid}::delegate-{down_sid}");
                    shared.state.lock().unwrap().log(
                        &sub_sid,
                        &crate::state::LogEntry {
                            kind: method.replace('/', "_"),
                            role: "tool".to_string(),
                            summary: method.clone(),
                            detail: Some(msg.params().clone()),
                            tokens_estimated: true,
                            ..Default::default()
                        },
                    );
                }
                if method == "_x.ai/ask_user_question"
                    && client_has_form_elicitation(shared)
                    && let Some(parsed) = crate::xai_questions::parse_request(msg.params())
                {
                    forward_xai_ask(shared, &upstream, parsed, responder, &client_sid)?;
                    return Ok(Handled::Yes);
                }
                let fwd =
                    relay::normalize_terminal_create(&relay::with_session_id(&msg, &client_sid)?)?;
                forward_upstream_answer(upstream.send_request(fwd), responder, &client_sid)?;
                Ok(Handled::Yes)
            }
            Dispatch::Response(..) => unreachable!("responses handled above"),
        },
        DownstreamRoute::PreClass { capture, violation } => match message {
            Dispatch::Notification(msg) => {
                if msg.method() == "session/update" {
                    if let Some(text) = agent_chunk_text(msg.params()) {
                        capture.lock().unwrap().push_str(&text);
                    }
                    let is_tool = msg
                        .params()
                        .get("update")
                        .and_then(|u| u.get("sessionUpdate"))
                        .and_then(|k| k.as_str())
                        .is_some_and(|k| k == "tool_call" || k == "tool_call_update");
                    if is_tool {
                        violation.store(true, Ordering::Release);
                        if let Some(conn) = shared.target_conn(key) {
                            let _ = conn.send_notification(CancelNotification::new(down_sid));
                        }
                    }
                }
                Ok(Handled::Yes)
            }
            Dispatch::Request(msg, responder) => {
                violation.store(true, Ordering::Release);
                if let Some(conn) = shared.target_conn(key) {
                    let _ = conn.send_notification(CancelNotification::new(down_sid));
                }
                responder.respond_with_error(AcpError::invalid_request().data(format!(
                    "pre-class evaluator callbacks are denied: {}",
                    msg.method()
                )))?;
                Ok(Handled::Yes)
            }
            Dispatch::Response(..) => unreachable!("responses handled above"),
        },
    }
}

/// Relay the client's answer to a downstream agent's callback.
///
/// This must NOT use `forward_response_to`: its consuming task returns the
/// `respond` error, and a failed task ends the upstream connection. When a
/// restart or failover kills the adapter while its callback (a question,
/// a permission prompt, a terminal call) is open, the client's answer has no
/// receiver; that is expected and must only be logged, never fatal.
fn forward_upstream_answer(
    sent: agent_client_protocol::SentRequest<Value>,
    responder: Responder<Value>,
    router_sid: &str,
) -> Result<(), AcpError> {
    let router_sid = router_sid.to_string();
    sent.forward_cancellation_from(responder.cancellation())
        .on_receiving_result(async move |result| {
            if let Err(err) = responder.respond_with_result(result) {
                tracing::warn!(
                    session = router_sid,
                    error = %err,
                    "downstream agent gone before the client's answer arrived"
                );
            }
            Ok(())
        })
}

/// Relay a request to a downstream connection, answering the upstream
/// responder with the result.
///
/// This must NOT use `forward_response_to`: that spawns the consuming task
/// on the downstream connection's task actor, and if the downstream process
/// dies mid-request the task is dropped and the upstream request would hang
/// forever. Instead the wait runs on the upstream connection, where a dead
/// downstream simply surfaces as an error result.
pub fn relay_request_to_downstream<Req>(
    shared: &Arc<Shared>,
    conn: ConnectionTo<AgentPeer>,
    req: Req,
    responder: Responder<Req::Response>,
) -> Result<(), AcpError>
where
    Req: agent_client_protocol::JsonRpcRequest + 'static,
    Req::Response: Send + 'static,
{
    let upstream = shared
        .upstream()
        .ok_or_else(|| AcpError::internal_error().data("upstream not connected"))?;
    upstream.spawn(async move {
        let sent = conn
            .send_request(req)
            .forward_cancellation_from(responder.cancellation());
        let result = sent.block_task().await;
        let _ = responder.respond_with_result(result);
        Ok(())
    })
}

/// Resolve a client-requested mode id against a downstream's advertised
/// modes: the agent's configured `mode_map` wins, then an exact id match.
/// `None` means the downstream has no equivalent mode.
pub(crate) fn resolve_mode_id(
    shared: &Arc<Shared>,
    agent_name: &str,
    requested: &str,
    available: &[String],
) -> Option<String> {
    let mapped = shared
        .agent_configs()
        .iter()
        .find(|a| a.name == agent_name)
        .and_then(|a| a.mode_map.get(requested))
        .cloned();
    if let Some(mapped) = mapped {
        if available.iter().any(|m| m == &mapped) {
            return Some(mapped);
        }
        tracing::warn!(
            agent = agent_name,
            requested,
            mapped,
            ?available,
            "mode_map target is not advertised by the downstream; ignoring the mapping"
        );
    }
    available
        .iter()
        .any(|m| m == requested)
        .then(|| requested.to_string())
}

// ----------------------------------------------------------------------
// Opening downstream sessions (shared by pinning and delegation)
// ----------------------------------------------------------------------

pub struct OpenedSession {
    pub conn: ConnectionTo<AgentPeer>,
    pub process_key: ProcessKey,
    pub downstream_sid: String,
    /// Session modes advertised by the downstream at creation.
    pub modes: Option<agent_client_protocol::schema::v1::SessionModeState>,
    pub config_options: Vec<SessionConfigOption>,
}

// Dropping an open (including a caller's deadline) must fence late session/new
// replies and close any session created before model selection finished.
struct OpeningCleanup {
    shared: Arc<Shared>,
    key: ProcessKey,
    conn: ConnectionTo<AgentPeer>,
    completion: Arc<Mutex<(bool, Option<String>)>>,
    committed: bool,
}

impl Drop for OpeningCleanup {
    fn drop(&mut self) {
        if !self.committed {
            let sid = {
                let mut completion = self.completion.lock().unwrap();
                completion.0 = true;
                completion.1.take()
            };
            if let Some(sid) = sid {
                cleanup_failed_session(&self.shared, &self.key, &self.conn, &sid);
            }
        }
    }
}

/// Create a downstream session for `candidate`, verify model selection, and
/// register the routing entry. On any failure the partial session is closed
/// (best effort) and unregistered.
pub async fn open_downstream_session(
    shared: &Arc<Shared>,
    candidate: &CandidateId,
    cwd: PathBuf,
    additional_directories: Vec<PathBuf>,
    mcp_servers: Vec<McpServer>,
    route: DownstreamRoute,
) -> Result<OpenedSession, AcpError> {
    let observed = crate::auth::request_access_generation(shared, candidate);
    let result = open_downstream_session_once(
        shared,
        candidate,
        cwd.clone(),
        additional_directories.clone(),
        mcp_servers.clone(),
        route.clone(),
    )
    .await;
    if result.as_ref().is_err_and(is_auth_required) {
        let observed =
            observed.or_else(|| crate::auth::request_access_generation(shared, candidate));
        let outcome = crate::auth::note_auth_failure_for_request(
            shared,
            &candidate.agent,
            "Authentication unavailable",
            observed.as_deref(),
        )
        .await;
        if outcome == crate::credentials::RepairOutcome::Repaired
            && let Some(runtime) = shared.candidate_runtime(candidate)
            && crate::downstream::restart_after_repair(shared, &runtime.process_key)
                .await
                .is_ok()
        {
            return open_downstream_session_once(
                shared,
                candidate,
                cwd,
                additional_directories,
                mcp_servers,
                route,
            )
            .await;
        }
    }
    result
}

pub(crate) async fn open_downstream_session_once(
    shared: &Arc<Shared>,
    candidate: &CandidateId,
    cwd: PathBuf,
    additional_directories: Vec<PathBuf>,
    mcp_servers: Vec<McpServer>,
    route: DownstreamRoute,
) -> Result<OpenedSession, AcpError> {
    let runtime = shared
        .candidate_runtime(candidate)
        .ok_or_else(|| AcpError::invalid_params().data(format!("unknown candidate {candidate}")))?;
    let key = runtime.process_key.clone();
    open_downstream_session_at(
        shared,
        candidate,
        key,
        cwd,
        additional_directories,
        mcp_servers,
        route,
    )
    .await
}

pub(crate) async fn open_downstream_session_at(
    shared: &Arc<Shared>,
    candidate: &CandidateId,
    key: ProcessKey,
    cwd: PathBuf,
    additional_directories: Vec<PathBuf>,
    mcp_servers: Vec<McpServer>,
    route: DownstreamRoute,
) -> Result<OpenedSession, AcpError> {
    ensure_target_ready(shared, candidate, &key).await?;
    let conn = shared.target_conn(&key).ok_or_else(|| {
        AcpError::internal_error().data(format!("no live downstream process for {candidate}"))
    })?;
    let (selection, config_id, target_models) = {
        let targets = shared.targets.lock().unwrap();
        let t = targets
            .get(&key)
            .ok_or_else(|| AcpError::internal_error().data("target vanished"))?;
        (
            t.spec.selection.clone(),
            t.model_config_id.clone(),
            t.spec.models.clone(),
        )
    };
    // Broker entries are streamable HTTP: an adapter that does not advertise
    // HTTP MCP support never receives one.
    let http_mcp = shared
        .targets
        .lock()
        .unwrap()
        .get(&key)
        .and_then(|t| t.init.as_ref())
        .is_some_and(|init| init.agent_capabilities.mcp_capabilities.http);
    let mut mcp_servers = mcp_servers;
    if !http_mcp
        && mcp_servers
            .iter()
            .any(|s| shared.mcp_broker.is_broker_entry(s))
    {
        tracing::info!(%candidate, "adapter lacks HTTP MCP support; broker servers omitted");
        mcp_servers.retain(|s| !shared.mcp_broker.is_broker_entry(s));
    }
    shared.mcp_broker.suppress_duplicates(&key, &mcp_servers);

    let new_req = NewSessionRequest::new(cwd)
        .additional_directories(additional_directories)
        .mcp_servers(mcp_servers);

    // Register the sid route inside the response callback: the downstream
    // dispatch loop waits for this callback (ack), so no session/update can
    // race past before the mapping exists.
    let (tx, rx) = futures::channel::oneshot::channel();
    let reg_shared = shared.clone();
    let reg_key = key.clone();
    let reg_conn = conn.clone();
    // Fence a late response against the timeout. Both registration and
    // expiry use this lock so a timed-out open cannot leave an orphan route.
    let completion = Arc::new(Mutex::new((false, None::<String>)));
    let mut cleanup = OpeningCleanup {
        shared: shared.clone(),
        key: key.clone(),
        conn: conn.clone(),
        completion: completion.clone(),
        committed: false,
    };
    let reg_completion = completion.clone();
    conn.send_request(new_req)
        .on_receiving_result(move |result| {
            let result: Result<NewSessionResponse, AcpError> = result;
            async move {
                if let Ok(resp) = &result {
                    let downstream_sid = sid_str(&resp.session_id);
                    let mut completion = reg_completion.lock().unwrap();
                    if completion.0 {
                        drop(completion);
                        cleanup_failed_session(&reg_shared, &reg_key, &reg_conn, &downstream_sid);
                    } else {
                        reg_shared.register_route(&reg_key, &downstream_sid, route);
                        completion.1 = Some(downstream_sid);
                    }
                }
                let _ = tx.send(result);
                Ok(())
            }
        })?;
    let timeout = std::time::Duration::from_millis(shared.cfg.probe_timeout_ms);
    let result = tokio::time::timeout(timeout, rx)
        .await
        .map_err(|_| {
            AcpError::internal_error().data(format!("session/new on {candidate} timed out"))
        })
        .and_then(|r| {
            r.map_err(|_| AcpError::internal_error().data("downstream connection closed"))
        })
        .and_then(|r| r);
    let resp = match result {
        Ok(resp) => resp,
        Err(error) => {
            let downstream_sid = {
                let mut completion = completion.lock().unwrap();
                completion.0 = true;
                completion.1.take()
            };
            if let Some(downstream_sid) = downstream_sid {
                cleanup_failed_session(shared, &key, &conn, &downstream_sid);
            }
            return Err(error);
        }
    };
    let downstream_sid = sid_str(&resp.session_id);
    let modes = resp.modes.clone();
    let mut config_options = resp.config_options.clone().unwrap_or_default();

    // Apply and verify model selection for config-option targets. The
    // set_config_option response is authoritative; no notification needed.
    if selection == SelectionKind::ConfigOption {
        let Some(config_id) = config_id else {
            return Err(AcpError::internal_error()
                .data(format!("no model config option discovered for {candidate}")));
        };
        // The selector speaks the candidate's `id`, or a `[1m]` synonym the
        // adapter actually listed; the real wire model is then held by
        // `api_model` (or a pinned version) through the per-request proxy.
        let selector_values = find_model_option(resp.config_options.as_deref().unwrap_or(&[]))
            .map(|option| select_values(&option))
            .unwrap_or_default();
        // A version the selector does not list opens on its family's row.
        let downstream_model = target_models
            .iter()
            .find(|m| m.id == candidate.model)
            .and_then(|m| selector_row(&selector_values, m, &target_models))
            .map(str::to_string)
            .unwrap_or_else(|| selector_value_to_send(&selector_values, &candidate.model, None));
        let set_req = SetSessionConfigOptionRequest::new(
            resp.session_id.clone(),
            config_id.clone(),
            SessionConfigOptionValue::value_id(downstream_model.clone()),
        );
        match conn.send_request(set_req).block_task().await {
            Ok(set_resp) => {
                if let Err(msg) =
                    verify_model_selected(&set_resp.config_options, &config_id, &downstream_model)
                {
                    return Err(AcpError::internal_error()
                        .data(format!("model verification failed for {candidate}: {msg}")));
                }
                config_options = set_resp.config_options;
            }
            Err(err) => {
                return Err(err);
            }
        }
    }

    cleanup.committed = true;
    Ok(OpenedSession {
        conn,
        process_key: key,
        downstream_sid,
        modes,
        config_options,
    })
}

fn cleanup_failed_session(
    shared: &Arc<Shared>,
    key: &ProcessKey,
    conn: &ConnectionTo<AgentPeer>,
    downstream_sid: &str,
) {
    shared.unregister_route(key, downstream_sid);
    let supports_close = shared
        .target_init(key)
        .map(|i| i.agent_capabilities.session_capabilities.close.is_some())
        .unwrap_or(false);
    if supports_close {
        conn.send_request(CloseSessionRequest::new(downstream_sid.to_string()))
            .detach();
    }
}

/// Best-effort close of a downstream session.
pub fn close_downstream_session(shared: &Arc<Shared>, key: &ProcessKey, downstream_sid: &str) {
    shared.unregister_route(key, downstream_sid);
    let child = shared
        .planner_child_routes
        .lock()
        .unwrap()
        .remove(&(key.clone(), downstream_sid.into()));
    if let Some(child) = child {
        let _ = crate::planner_client::notify(shared, &child, "idle", None);
    }
    if let Some(conn) = shared.target_conn(key) {
        let supports_close = shared
            .target_init(key)
            .map(|i| i.agent_capabilities.session_capabilities.close.is_some())
            .unwrap_or(false);
        if supports_close {
            conn.send_request(CloseSessionRequest::new(downstream_sid.to_string()))
                .detach();
        }
    }
    if shared.planner_child_targets.lock().unwrap().remove(key)
        && let Some(target) = shared.targets.lock().unwrap().remove(key)
    {
        target.stop.cancel();
    }
}

/// Best-effort `(branch, sha)` for a working directory that is a git repo.
/// Returns `(None, None)` when git is unavailable or `cwd` isn't a repo.
fn git_head(cwd: &std::path::Path) -> (Option<String>, Option<String>) {
    let run = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git")
            .args(crate::planner_workflow::NO_FSMONITOR)
            .arg("-C")
            .arg(cwd)
            .args(args)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    (
        run(&["rev-parse", "--abbrev-ref", "HEAD"]),
        run(&["rev-parse", "HEAD"]),
    )
}

/// Close any delegate sub-sessions kept open (`keep_open`) under a parent
/// session, when that parent is closed or deleted, so they don't leak.
pub fn close_live_delegates_for(shared: &Arc<Shared>, router_sid: &str) {
    crate::delegate_mcp::drop_parent_tokens(shared, router_sid);
    let handles = shared
        .with_session(router_sid, |s| {
            s.cancelled = true;
            std::mem::take(&mut s.delegates)
        })
        .unwrap_or_default();
    if crate::planner_workflow::load(shared, router_sid)
        .ok()
        .flatten()
        .is_some()
    {
        let _ = crate::planner_workflow::mutate(shared, router_sid, |run| {
            if run.status == crate::planner_workflow::RunStatus::Running {
                run.status = crate::planner_workflow::RunStatus::Paused;
            }
            Ok(())
        });
    }
    for handle in handles {
        if let Some(conn) = shared.target_conn(&handle.process_key) {
            let _ = conn.send_notification(CancelNotification::new(handle.downstream_sid.clone()));
        }
        close_downstream_session(shared, &handle.process_key, &handle.downstream_sid);
    }
    let orphans: Vec<LiveDelegate> = {
        let mut live = shared.live_delegates.lock().unwrap();
        let ids: Vec<String> = live
            .iter()
            .filter(|(_, d)| d.parent_sid == router_sid)
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter().filter_map(|id| live.remove(&id)).collect()
    };
    for d in orphans {
        close_downstream_session(shared, &d.process_key, &d.downstream_sid);
        d.finish(shared, "closed");
    }
    // Drop the session's background jobs too: finished results nobody will
    // collect, and completion markers for still-running jobs (which notice the
    // deleted/cancelled parent themselves and tear their sub-session down).
    shared
        .background_delegates
        .lock()
        .unwrap()
        .retain(|_, j| j.parent_sid != router_sid);
}

// ----------------------------------------------------------------------
// First-prompt routing (lazy pin)
// ----------------------------------------------------------------------

/// Routing directives embedded on their own line in a prompt:
/// `[router: candidate=claude/sonnet]`, `[router: strategy=pareto-code]`,
/// `[router: exclude=claude|codex/gpt-5.4-mini]` (patterns separated by `|`;
/// each is an agent name or a candidate glob). Keys combine with commas.
///
/// This is how recipe/script authors steer routing from clients that cannot
/// set ACP session config options (e.g. the goose CLI). The directive line
/// is stripped before classification and never reaches the downstream model.
/// Active tags match across text blocks outside quoted code and framed history.
/// Goose prepends a `<turn-context>…</turn-context>` preamble to prompts, so
/// requiring line 1 would miss a command after it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PromptDirectives {
    pub candidate: Option<CandidateId>,
    pub prefer: Vec<CandidateId>,
    /// `[router: switch=agent/model]` — switch a pinned session to this
    /// candidate mid-conversation (summarize + re-pin). Pre-pin it behaves
    /// like `candidate=`.
    pub switch: Option<CandidateId>,
    pub strategy: Option<StrategyKind>,
    pub exclude: Vec<String>,
    pub label: Option<String>,
    pub effort: Option<EffortLevel>,
    /// `[router: version=<api_model>|default]` — the provider version to run.
    pub version: Option<String>,
    /// `[router: phase=planning|implementation]` — planner phase override.
    pub phase: Option<crate::config::PlannerPhase>,
    /// `[router: skill=<pattern>]` — steer by a configured `skill_routing`
    /// rule. The tag is stripped. The pattern is stored as written.
    pub skill: Option<String>,
}

/// True when the only pre-pin directive is a `candidate=` that names the
/// model the session is already pinned to (see `names_pinned_model`). Hosts
/// restate the pin so a fresh conversation pins to it; on a live pin that is
/// a no-op, not a conflict, so the "routing directive ignored" note stays
/// silent. The pin is unchanged either way.
fn restates_pin(shared: &Shared, router_sid: &str, directives: &PromptDirectives) -> bool {
    let only_candidate = directives.strategy.is_none()
        && directives.prefer.is_empty()
        && directives.exclude.is_empty()
        && directives.label.is_none();
    let Some(candidate) = directives.candidate.as_ref().filter(|_| only_candidate) else {
        return false;
    };
    shared
        .with_session(router_sid, |s| {
            s.pin
                .as_ref()
                .is_some_and(|pin| names_pinned_model(&pin.candidate, candidate))
        })
        .unwrap_or(false)
}

/// Same model and same agent, ignoring the `@account` seat on both sides.
fn names_pinned_model(pin: &CandidateId, candidate: &CandidateId) -> bool {
    let base = |agent: &str| agent.split('@').next().unwrap_or(agent).to_string();
    pin.model == candidate.model && base(&pin.agent) == base(&candidate.agent)
}

/// Whether a message asks to move a live session to another model with
/// `[router: switch=…]`. That applies only when a prompt starts a turn, so
/// such a message must not be steered into a running turn, where it would
/// reach the current model as text and change nothing.
pub(crate) fn requests_model_switch(text: &str) -> bool {
    matches!(
        parse_prompt_directives(&[ContentBlock::from(text.to_string())]),
        Ok(Some((directives, _))) if directives.switch.is_some()
    )
}

/// Parse (and strip) every active routing directive in the prompt. Several tags
/// (`[router: candidate=…] [router: effort=…]`) merge as if they were one
/// comma-separated tag: a later key overrides an earlier one, and `exclude`
/// lists combine. Returns `Ok(None)` when no directive is present; `Err`
/// describes an invalid directive (the prompt fails loudly so recipes get
/// fixed).
pub fn parse_prompt_directives(
    prompt: &[ContentBlock],
) -> Result<Option<(PromptDirectives, Vec<ContentBlock>)>, String> {
    let mut merged: Option<PromptDirectives> = None;
    let mut remaining = prompt.to_vec();
    while let Some((next, stripped)) = parse_one_prompt_directive(&remaining)? {
        remaining = stripped;
        let into = merged.get_or_insert_with(PromptDirectives::default);
        into.candidate = next.candidate.or(into.candidate.take());
        if !next.prefer.is_empty() {
            into.prefer = next.prefer;
        }
        into.switch = next.switch.or(into.switch.take());
        into.strategy = next.strategy.or(into.strategy.take());
        into.exclude.extend(next.exclude);
        into.label = next.label.or(into.label.take());
        into.effort = next.effort.or(into.effort.take());
        into.version = next.version.or(into.version.take());
        into.phase = next.phase.or(into.phase.take());
        into.skill = next.skill.or(into.skill.take());
    }
    Ok(merged.map(|directives| (directives, remaining)))
}

/// Locate commands without interpreting quoted code or framed history. Keep
/// byte offsets into the original text so those examples reach the model intact.
fn find_prompt_directive(prompt: &[ContentBlock]) -> Option<(usize, String, usize)> {
    const FRAMES: [(&str, &str); 3] = [
        (
            "<resumed-conversation-context>",
            "</resumed-conversation-context>",
        ),
        ("<continued-work-handoff>", "</continued-work-handoff>"),
        ("<turn-context>", "</turn-context>"),
    ];
    let mut frames: Vec<usize> = Vec::new();
    // Delimiter byte, opening run length, and whether this is a fenced block.
    let mut code: Option<(u8, usize, bool)> = None;
    for (block_idx, block) in prompt.iter().enumerate() {
        let ContentBlock::Text(text) = block else {
            continue;
        };
        // goose's replay of the prior conversation is framed history: a tag
        // quoted there was already applied (or ignored) when it was sent.
        if text.text.starts_with(crate::accounts::GOOSE_HISTORY_MEMO) {
            continue;
        }
        let bytes = text.text.as_bytes();
        let mut pos = 0;
        let mut line_start = 0;
        while pos < bytes.len() {
            let rest = &bytes[pos..];
            if rest[0] == b'\n' {
                line_start = pos + 1;
                pos += 1;
                continue;
            }
            let line_prefix = pos - line_start <= 3
                && bytes[line_start..pos]
                    .iter()
                    .all(|b| matches!(b, b' ' | b'\t'));
            if let Some((delimiter, length, fenced)) = code {
                if rest[0] == delimiter {
                    let run = rest.iter().take_while(|&&b| b == delimiter).count();
                    let closes = if fenced {
                        run >= length
                            && line_prefix
                            && rest[run..]
                                .iter()
                                .take_while(|&&b| b != b'\n')
                                .all(u8::is_ascii_whitespace)
                    } else {
                        run == length
                    };
                    if closes {
                        code = None;
                    }
                    pos += run;
                } else {
                    pos += 1;
                }
                continue;
            }
            if rest[0] == b'\\' && rest.get(1).is_some_and(u8::is_ascii_punctuation) {
                pos += 2;
                continue;
            }
            if line_prefix && rest[0] == b'>' {
                pos += rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
                continue;
            }
            if matches!(rest[0], b'`' | b'~') {
                let delimiter = rest[0];
                let run = rest.iter().take_while(|&&b| b == delimiter).count();
                if delimiter == b'`' || (line_prefix && run >= 3) {
                    code = Some((delimiter, run, line_prefix && run >= 3));
                }
                pos += run;
                continue;
            }
            if let Some(&frame) = frames.last()
                && rest.starts_with(FRAMES[frame].1.as_bytes())
            {
                frames.pop();
                pos += FRAMES[frame].1.len();
                continue;
            }
            if let Some(frame) = FRAMES
                .iter()
                .position(|(open, _)| rest.starts_with(open.as_bytes()))
            {
                frames.push(frame);
                pos += FRAMES[frame].0.len();
                continue;
            }
            if !frames.is_empty() {
                pos += 1;
                continue;
            }
            if rest
                .get(..8)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"[router:"))
            {
                return Some((block_idx, text.text.clone(), pos));
            }
            pos += 1;
        }
    }
    None
}

/// A model reference as written: `agent/model-id`, `provider/family`, or a bare
/// `family`/model id (carried with an empty agent until
/// `Config::canonical_candidate` resolves it).
fn candidate_reference(value: &str) -> Option<CandidateId> {
    CandidateId::parse(value).or_else(|| {
        (!value.is_empty() && !value.contains('/')).then(|| CandidateId::new("", value))
    })
}

/// A `skill=` value names one `skill_routing` pattern. Empty and punctuation
/// fail here. Whether that pattern is configured is checked at apply time.
fn skill_route_pattern(value: &str) -> Result<String, String> {
    let pattern = value.trim();
    if pattern.is_empty() {
        return Err("directive skill must name a skill_routing pattern".into());
    }
    if !pattern
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!(
            "directive skill `{pattern}` must be letters, digits, hyphen, or underscore"
        ));
    }
    Ok(pattern.to_string())
}

/// Parse (and strip) the first active routing directive in the prompt.
///
/// The directive is matched outside quoted code and history on any line of
/// ANY text block — goose both wraps
/// prompts in a `<turn-context>` preamble AND may split it into a separate
/// content block, so neither "line 1" nor "first block" is safe. Only the
/// directive line is removed; the surrounding text (preamble + task) is kept.
fn parse_one_prompt_directive(
    prompt: &[ContentBlock],
) -> Result<Option<(PromptDirectives, Vec<ContentBlock>)>, String> {
    // Locate the `[router:` directive within any text block, then
    // bracket-match to its closing `]`. Depth tracking means nested brackets
    // in model ids (`opus[1m]`) are handled, and the directive may sit
    // anywhere — on its own line, after a `<turn-context>` preamble, or inline
    // with task text before/after it on the same line.
    const OPEN: &str = "[router:";
    let Some((block_idx, text, start)) = find_prompt_directive(prompt) else {
        return Ok(None);
    };
    // Scan from the opening `[` for the matching `]`, tracking bracket depth.
    let mut depth = 0usize;
    let mut end = None;
    for (idx, &c) in text.as_bytes().iter().enumerate().skip(start) {
        match c {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(end) = end else {
        return Err("routing directive is missing its closing `]`".to_string());
    };
    let inner = &text[start + OPEN.len()..end];

    let mut directives = PromptDirectives::default();
    for pair in inner.split(',') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!(
                "routing directive `{pair}` is not key=value \
                 (keys: candidate, strategy, exclude, skill)"
            ));
        };
        let value = value.trim();
        match key.trim().to_lowercase().as_str() {
            "candidate" => {
                directives.candidate = Some(candidate_reference(value).ok_or_else(|| {
                    format!("directive candidate `{value}` must name a model: `agent/model-id`, `provider/family` or `family`")
                })?);
            }
            "prefer" => {
                directives.prefer = value
                    .split('|')
                    .map(|reference| {
                        candidate_reference(reference.trim()).ok_or_else(|| {
                            format!("directive prefer `{reference}` must name a model: `agent/model-id`, `provider/family` or `family`")
                        })
                    })
                    .collect::<Result<_, _>>()?;
            }
            "switch" => {
                directives.switch = Some(candidate_reference(value).ok_or_else(|| {
                    format!("directive switch `{value}` must name a model: `agent/model-id`, `provider/family` or `family`")
                })?);
            }
            "strategy" => {
                directives.strategy = Some(StrategyKind::parse(value).ok_or_else(|| {
                    format!("directive strategy `{value}` must be auto, pareto-code, or static")
                })?);
            }
            "exclude" => {
                directives.exclude.extend(
                    value
                        .split('|')
                        .map(|p| p.trim().to_string())
                        .filter(|p| !p.is_empty()),
                );
            }
            "label" => {
                if !value.is_empty() {
                    directives.label = Some(value.to_string());
                }
            }
            "effort" => {
                directives.effort = Some(EffortLevel::parse(value).ok_or_else(|| {
                    format!(
                        "directive effort `{value}` must be auto, low, medium, high, xhigh, or max"
                    )
                })?);
            }
            "version" => {
                if value.is_empty() {
                    return Err("directive version must name an api_model or `default`".into());
                }
                directives.version = Some(value.to_string());
            }
            "phase" => {
                directives.phase = Some(match value {
                    "planning" => crate::config::PlannerPhase::Planning,
                    "implementation" => crate::config::PlannerPhase::Implementation,
                    _ => {
                        return Err(format!(
                            "directive phase `{value}` must be planning or implementation"
                        ));
                    }
                });
            }
            "skill" => {
                directives.skill = Some(skill_route_pattern(value)?);
            }
            other => {
                return Err(format!(
                    "unknown routing directive key `{other}` \
                     (keys: candidate, prefer, switch, strategy, exclude, label, effort, version, \
                     phase, skill)"
                ));
            }
        }
    }

    // Strip just the `[router:…]` span; keep any surrounding preamble/task.
    // Trim the outer whitespace the removed span left behind (leading newline
    // when the directive had its own line, leading space when inline).
    let mut remainder = String::with_capacity(text.len());
    remainder.push_str(&text[..start]);
    remainder.push_str(&text[end + 1..]);
    let remainder = remainder.trim();
    let mut stripped: Vec<ContentBlock> = prompt.to_vec();
    if remainder.is_empty() {
        stripped.remove(block_idx);
    } else {
        stripped[block_idx] = ContentBlock::from(remainder.to_string());
    }
    // A directive-only prompt (empty remainder) is allowed — e.g. a bare
    // `[router: switch=…]`. The caller decides: post-pin it synthesizes a
    // continuation, pre-pin it errors (nothing to route/classify).
    Ok(Some((directives, stripped)))
}

/// True when a prompt carries no meaningful task content — an empty block
/// list, or only blank text blocks (e.g. after stripping a directive-only
/// prompt). A non-text block (image, resource) counts as content.
fn prompt_is_empty(prompt: &[ContentBlock]) -> bool {
    prompt
        .iter()
        .all(|b| matches!(b, ContentBlock::Text(t) if t.text.trim().is_empty()))
}

/// True when a candidate matches any exclusion pattern (an agent name or a
/// candidate-id glob).
/// The router's own `session/new` deadline (`open_downstream_session`), not a provider error.
fn is_session_new_timeout(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("session/new on ") && lower.contains("timed out")
}

fn is_excluded(candidate: &CandidateId, patterns: &[String]) -> bool {
    patterns.iter().any(|p| candidate.matches(p))
}

/// Why each planning-pool candidate is out of an empty coordinator pool, one
/// line per account and cause with the models it covers. Without it the
/// operator saw only "no planning candidate is routeable" while every seat sat
/// behind a reserve cordon, and could not tell which file or reset governed.
pub(crate) fn planning_pool_exclusions(shared: &Arc<Shared>, excluded: &[String]) -> Vec<String> {
    let candidates: Vec<CandidateRuntime> = shared.candidates.lock().unwrap().clone();
    let mut causes: std::collections::BTreeMap<(String, String), Vec<String>> =
        std::collections::BTreeMap::new();
    for candidate in candidates.iter().filter(|c| shared.in_planning_pool(&c.id)) {
        let cause = if shared.interactive_only(&candidate.id) {
            "interactive_only excludes this provider from coordinator routing".to_string()
        } else if is_excluded(&candidate.id, excluded) {
            "excluded for this session".to_string()
        } else if let Some(why) = shared.auth_rejection(&candidate.id.agent) {
            // Startup skips a rejected account, so its status stays Unverified;
            // "not yet probed" hid a sign-in the operator has to redo.
            format!("sign-in rejected ({why}); run /login for this account")
        } else {
            match &candidate.status {
                CandidateStatus::Routeable => candidate_unavailable_reason(shared, &candidate.id, false)
                    .map(|(_, why)| why)
                    .unwrap_or_else(|| {
                        "routeable, but filtered by the requested effort, capabilities or provider group"
                            .to_string()
                    }),
                CandidateStatus::Unverified => "not yet probed".to_string(),
                CandidateStatus::AuthPending => "waiting for sign-in".to_string(),
                CandidateStatus::Invalid(error) => format!("invalid: {error}"),
                CandidateStatus::Down(error) => format!("process down: {error}"),
            }
        };
        causes
            .entry((candidate.id.agent.clone(), cause))
            .or_default()
            .push(candidate.id.model.clone());
    }
    if causes.is_empty() {
        return vec![format!(
            "no configured model matches routers.planner.planning_candidates ({})",
            shared.cfg.routers.planner.planning_candidates.join(", ")
        )];
    }
    let mut lines: Vec<String> = causes
        .into_iter()
        .map(|((agent, cause), models)| format!("{agent}: {cause} [{}]", models.join(", ")))
        .collect();
    if let Some(path) = shared.runtime_config().source_path {
        lines.push(format!(
            "reserves and accounts are read from {}",
            path.display()
        ));
    }
    lines
}

/// Record a router-owned delivery failure (a planner wake or queued input the
/// router could not route) as a `router_notice` row, once per distinct cause.
/// These turns have no client waiting on the error, so before this the cause
/// reached only the tracing log while the router retried for hours.
pub fn record_delivery_failure(shared: &Arc<Shared>, router_sid: &str, error: &str) {
    let changed = shared
        .with_session(router_sid, |s| {
            let changed = s.last_delivery_failure.as_deref() != Some(error);
            s.last_delivery_failure = Some(error.to_string());
            changed
        })
        .unwrap_or(false);
    if !changed {
        return;
    }
    tracing::error!(session = router_sid, %error, "router-owned delivery cannot be routed");
    shared.state.lock().unwrap().log_buffered(
        router_sid,
        crate::state::LogEntry {
            kind: "router_notice".into(),
            role: "router".into(),
            summary: format!("kory · Router-owned turn could not start: {error}"),
            detail: Some(serde_json::json!({ "notices": [{
                "kind": "delivery_failed",
                "reason": "unroutable",
                "headline": "Router-owned turn could not start",
                "detail": error,
            }]})),
            ..Default::default()
        },
    );
}

/// Clear the recorded delivery failure after a router-owned turn starts, so a
/// recurrence of the same cause is recorded again.
pub fn clear_delivery_failure(shared: &Arc<Shared>, router_sid: &str) {
    shared.with_session(router_sid, |s| s.last_delivery_failure = None);
}

enum PinOutcome {
    Pinned,
    Cancelled,
}

/// Send a visible status line to the client for a session. Used for routing
/// disclosures, cordon notices, and failover events.
/// Render router notice line(s) as a markdown blockquote block that flushes
/// cleanly (leading marker per line, trailing blank line).
pub fn router_block(lines: &[String]) -> String {
    let mut out = String::new();
    for line in lines {
        for sub in line.split('\n') {
            out.push_str("> ");
            out.push_str(sub);
            out.push('\n');
        }
    }
    out.push('\n'); // paragraph break flushes the block before model text
    out
}

/// The client-facing session title: `<project> [<pinned model>]`, so the
/// host's title bar names the model the parent is on right now.
fn client_title(shared: &Arc<Shared>, router_sid: &str) -> Option<String> {
    shared
        .with_session(router_sid, |s| {
            let model = s.pin.as_ref()?.candidate.model.clone();
            let project = s
                .cwd
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "kory".into());
            Some(format!("{project} [{model}]"))
        })
        .flatten()
}

/// The first pin of a provisional model in this process says whose numbers it runs on.
fn disclose_provisional_pin(shared: &Arc<Shared>, router_sid: &str, candidate: &CandidateId) {
    let cfg = shared.runtime_config();
    let Some(text) = cfg
        .model_config(candidate)
        .and_then(crate::model_discovery::pin_notice)
    else {
        return;
    };
    if shared
        .provisional_noticed
        .lock()
        .unwrap()
        .insert(candidate.model.clone())
    {
        notify_user(shared, router_sid, text);
    }
}

/// Publish the title and whether the parent is running a turn
/// (`_meta.routerAcp.busy`), so the host can show activity while working —
/// including router-initiated wake turns the host never prompted.
fn publish_session_activity(shared: &Arc<Shared>, router_sid: &str, busy: bool) {
    shared.with_session(router_sid, |s| s.activity_busy = busy);
    republish_session_title(shared, router_sid);
}

/// Re-send the title with the current busy and paused state, e.g. after the
/// pin moved. A held turn is busy: it continues by itself.
pub(crate) fn republish_session_title(shared: &Arc<Shared>, router_sid: &str) {
    let busy = shared
        .with_session(router_sid, |s| s.activity_busy)
        .unwrap_or(false);
    let (Some(cx), Some(title)) = (shared.upstream(), client_title(shared, router_sid)) else {
        return;
    };
    let mut meta = serde_json::Map::new();
    let paused = shared.pause.published(router_sid);
    meta.insert(
        "routerAcp".into(),
        json!({ "busy": busy || !paused.is_null(), "paused": paused }),
    );
    let _ = cx.send_notification(SessionNotification::new(
        router_sid.to_string(),
        SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new().title(title).meta(meta)),
    ));
}

/// Queue router notice line(s) to ride the model's next response chunk.
///
/// We do NOT send a separate `session/update` for router notices: goose (and
/// similar clients) drop router-originated interim updates — a preceding
/// `agent_message_chunk` collapses into the model's message and is lost, a
/// thought chunk and even a completed tool call never surface in goose's
/// output (verified against goose 1.41 across interactive, `run`, and
/// json/stream-json modes). The reliable channel is the model's OWN response:
/// the queued lines are **prepended to the first `agent_message_chunk`** the
/// downstream emits this turn (see [`handle_downstream_dispatch`]), so they
/// render as part of the exact message the client displays. If the turn ends
/// with no text produced, the queue is flushed as a standalone final chunk
/// (see [`flush_pending_disclosure`]).
pub fn notify_user(shared: &Arc<Shared>, router_sid: &str, text: impl Into<String>) {
    queue_notice(shared, router_sid, vec![text.into()]);
}

pub fn queue_notice(shared: &Arc<Shared>, router_sid: &str, lines: Vec<String>) {
    shared.with_session(router_sid, |s| s.pending_disclosure.extend(lines));
}

/// Number of queued notice lines: a mark to label the lines queued after it.
fn notice_mark(shared: &Arc<Shared>, router_sid: &str) -> usize {
    shared
        .with_session(router_sid, |s| s.pending_disclosure.len())
        .unwrap_or(0)
}

/// Queue a typed notice. Its headline line is inserted at `mark`, ahead of
/// the lines queued since — they become the notice's expandable detail.
fn queue_router_notice(
    shared: &Arc<Shared>,
    router_sid: &str,
    mark: usize,
    mut notice: crate::notice::Notice,
) {
    shared.with_session(router_sid, |s| {
        let at = mark.min(s.pending_disclosure.len());
        let mut detail = s.pending_disclosure[at..].to_vec();
        detail.append(&mut notice.detail);
        notice.detail = detail;
        s.pending_disclosure.insert(at, notice.line());
        s.pending_notices.push(notice.to_json());
    });
}

/// Take the queued router block and its typed notices for delivery, and log
/// what the client is about to see as a `router_notice` row so `session/load`
/// replays it. The block starts a fresh paragraph when this turn already
/// streamed text, so it never glues onto a sentence.
fn take_router_block(
    shared: &Arc<Shared>,
    router_sid: &str,
) -> Option<(String, Vec<serde_json::Value>)> {
    let (lines, notices, lead) = shared.with_session(router_sid, |s| {
        let lead = if s.turn_output.is_empty() || s.turn_output.ends_with("\n\n") {
            ""
        } else if s.turn_output.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        (
            std::mem::take(&mut s.pending_disclosure),
            std::mem::take(&mut s.pending_notices),
            lead,
        )
    })?;
    if lines.is_empty() {
        return None;
    }
    let block = format!("{lead}{}", router_block(&lines));
    shared.state.lock().unwrap().log_buffered(
        router_sid,
        crate::state::LogEntry {
            kind: "router_notice".into(),
            role: "router".into(),
            summary: block.clone(),
            detail: Some(json!({ "notices": notices })),
            ..Default::default()
        },
    );
    Some((block, notices))
}

/// Release a held transport-error paragraph as ordinary reply text: the turn
/// did not fail over on it, so it is the model's (adapter's) own output.
fn release_held_text(shared: &Arc<Shared>, router_sid: &str) {
    let Some(text) = shared
        .with_session(router_sid, |s| s.held_transport_text.take())
        .flatten()
    else {
        return;
    };
    let update = SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(text)));
    if let Ok(detail) = serde_json::to_value(&update) {
        shared.state.lock().unwrap().log_buffered(
            router_sid,
            crate::state::LogEntry {
                kind: "session_update".into(),
                role: "agent".into(),
                detail: Some(detail),
                ..Default::default()
            },
        );
    }
    if let Some(upstream) = shared.upstream() {
        let _ =
            upstream.send_notification(SessionNotification::new(router_sid.to_string(), update));
    }
}

/// Move a held transport-error paragraph into the queued notice detail: the
/// turn failed on it, so it is diagnostic, not prose.
fn queue_held_text(shared: &Arc<Shared>, router_sid: &str) {
    if let Some(text) = shared
        .with_session(router_sid, |s| s.held_transport_text.take())
        .flatten()
    {
        notify_user(shared, router_sid, format!("provider: {}", text.trim()));
    }
}

/// Token usage for one completed turn.
#[derive(Debug, Clone, Copy, Default)]
pub struct TurnUsage {
    pub input: u64,
    pub output: u64,
    /// Cache-read / cache-write tokens (0 when the adapter doesn't report
    /// them). Cache reads dominate the real cost of long sessions.
    pub cache_read: u64,
    pub cache_write: u64,
    /// True when counts are estimated from text (protocol gave none).
    pub estimated: bool,
}

/// Derive token counts for a completed turn. Uses the downstream's reported
/// `usage` when present (the `unstable_end_turn_token_usage` ACP capability);
/// otherwise estimates the output from the collected text (input unknown →
/// 0, flagged estimated).
fn meta_usage_u64(usage: &serde_json::Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| usage.get(*key).and_then(serde_json::Value::as_u64))
}

pub fn turn_tokens(resp: &PromptResponse, output_text: &str) -> TurnUsage {
    if let Some(usage) = &resp.usage {
        TurnUsage {
            input: usage.input_tokens,
            output: usage.output_tokens,
            cache_read: usage.cached_read_tokens.unwrap_or(0),
            cache_write: usage.cached_write_tokens.unwrap_or(0),
            estimated: false,
        }
    } else if let Some(meta_usage) = resp.meta.as_ref().and_then(|m| m.get("usage"))
        && let (Some(input), Some(output)) = (
            meta_usage_u64(
                meta_usage,
                &["input_tokens", "inputTokens", "prompt_tokens"],
            ),
            meta_usage_u64(
                meta_usage,
                &["output_tokens", "outputTokens", "completion_tokens"],
            ),
        )
    {
        TurnUsage {
            input,
            output,
            cache_read: meta_usage_u64(
                meta_usage,
                &[
                    "cached_read_tokens",
                    "cachedReadTokens",
                    "cache_read_input_tokens",
                ],
            )
            .unwrap_or(0),
            cache_write: meta_usage_u64(
                meta_usage,
                &[
                    "cached_write_tokens",
                    "cachedWriteTokens",
                    "cache_creation_input_tokens",
                ],
            )
            .unwrap_or(0),
            estimated: false,
        }
    } else {
        TurnUsage {
            output: crate::state::estimate_tokens(output_text),
            estimated: true,
            ..Default::default()
        }
    }
}

/// Synthesize cost when the adapter reports tokens but no cost.
pub(crate) fn synth_turn_cost(
    pricing: Option<crate::config::PricingConfig>,
    usage: &TurnUsage,
) -> Option<f64> {
    if usage.estimated {
        return None;
    }
    let p = pricing?;
    let cache_read = p.cache_read_per_mtok.unwrap_or(p.input_per_mtok * 0.1);
    let cache_write = p.cache_write_per_mtok.unwrap_or(p.input_per_mtok * 1.25);
    Some(
        (usage.input as f64 * p.input_per_mtok
            + usage.output as f64 * p.output_per_mtok
            + usage.cache_read as f64 * cache_read
            + usage.cache_write as f64 * cache_write)
            / 1_000_000.0,
    )
}

/// Emit the queued router disclosure as a trailing `agent_message_chunk`
/// after the model's final answer.
///
/// Placement matters: clients like goose reset their text run on tool calls,
/// so a disclosure prepended to the model's FIRST chunk gets orphaned into an
/// early message that `goose run` discards (it prints only the final
/// message) and that interactive mode buries above the tool activity. The
/// model's LAST text run is the answer the client always shows, and a
/// trailing text chunk with no intervening tool call is appended to it — so
/// the disclosure renders at the end of the answer. Called right before the
/// prompt response is returned.
pub fn flush_pending_disclosure(shared: &Arc<Shared>, router_sid: &str) {
    let Some((block, notices)) = take_router_block(shared, router_sid) else {
        return;
    };
    // The routing details would otherwise wait for a text chunk that never
    // comes; they ride this standalone chunk with the notices.
    let mut router = match shared.take_meta_disclosure(router_sid) {
        Some(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    if !notices.is_empty() {
        router.insert("notices".into(), serde_json::Value::Array(notices));
    }
    if let Some(upstream) = shared.upstream() {
        let mut notif = SessionNotification::new(
            router_sid.to_string(),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(block))),
        );
        if !router.is_empty() {
            let mut meta = serde_json::Map::new();
            meta.insert("router_acp".into(), serde_json::Value::Object(router));
            notif = notif.meta(meta);
        }
        let _ = upstream.send_notification(notif);
    }
}

/// Record a downstream failure against its candidate/agent and return a
/// human-readable reason for user-facing notices.
///
/// Token/usage limits cordon the whole agent until the reset time the model
/// reported (or `headroom.cordon_default_secs` when it reported none); a spend
/// cap on the seat's money cordons only the candidate that hit it, and so does
/// a model reported at capacity (`failover.on_model_capacity`). Outages count
/// toward candidate quarantine; process death is already tracked by the
/// connection watchdog.
pub(crate) fn apply_failure(
    shared: &Arc<Shared>,
    candidate: &CandidateId,
    err: &AcpError,
    class: &crate::limits::FailureClass,
) -> String {
    use crate::limits::{FailureClass, humanize};
    // Auth indicators are inputs to credential repair, never outage or quota
    // evidence. Only the credential manager may exclude an account for auth.
    if is_auth_required(err) {
        return shared
            .auth_rejection(&candidate.agent)
            .unwrap_or_else(|| "authentication status unavailable".into());
    }
    match class {
        FailureClass::RateLimited {
            retry_after,
            spend_scoped,
        } => {
            let effective = retry_after.unwrap_or(std::time::Duration::from_secs(
                shared.cfg.headroom.cordon_default_secs,
            ));
            let kind = if *spend_scoped {
                "spend limit"
            } else {
                "token/usage limit"
            };
            let reason = if retry_after.is_some() {
                format!("{kind} (model reports reset in {})", humanize(effective))
            } else {
                format!(
                    "{kind} (no reset time reported; retrying in {})",
                    humanize(effective)
                )
            };
            if *spend_scoped {
                // The seat's money is capped, not this agent's plan window: the
                // only model that needed the money is the one whose own plan
                // budget was already spent. Cordoning the agent would take the
                // agent's still-funded models down with it, so scope this to
                // the candidate that actually hit the wall.
                shared.headroom.lock().unwrap().cordon_candidate(
                    candidate,
                    reason.clone(),
                    std::time::SystemTime::now() + effective,
                );
                tracing::warn!(
                    candidate = %candidate,
                    cordon_secs = effective.as_secs(),
                    "candidate cordoned by spend limit"
                );
            } else {
                shared.headroom.lock().unwrap().cordon(
                    &candidate.agent,
                    Some(effective),
                    reason.clone(),
                );
                tracing::warn!(
                    agent = candidate.agent,
                    cordon_secs = effective.as_secs(),
                    "agent cordoned by token/usage limit"
                );
                // A reported reset outlives this process: save it for status
                // readers and later routers. A guessed default does not.
                if retry_after.is_some()
                    && let Some(agent) = shared
                        .agent_configs()
                        .into_iter()
                        .find(|agent| agent.name == candidate.agent)
                    && let Err(error) = crate::usage_cache::save_cordon(
                        &agent,
                        std::time::SystemTime::now() + effective,
                        &reason,
                    )
                {
                    tracing::error!(agent = candidate.agent, %error, "cannot save usage-limit cordon");
                }
            }
            shared.publish_config_options();
            reason
        }
        FailureClass::Outage => {
            if crate::limits::is_provider_terms_gate_text(&format!("{err}").to_lowercase()) {
                let reason = "provider requires accepting updated terms in claude.ai".to_string();
                shared
                    .headroom
                    .lock()
                    .unwrap()
                    .cordon(&candidate.agent, None, reason.clone());
                shared.publish_config_options();
                return reason;
            }
            let mut msg = format!("{err}");
            msg.truncate(160);
            // A `session/new` deadline on an adapter that is still serving other
            // sessions is that process being busy, not down. Chordzy 2026-11-19:
            // with one Opus seat left, such strikes quarantined it and stopped
            // the parent and every worker at once. Process death and a probe
            // failure still mark the target; only this strike is skipped.
            let busy = is_session_new_timeout(&msg) && shared.process_serving_sessions(candidate);
            if !busy {
                shared
                    .headroom
                    .lock()
                    .unwrap()
                    .record_pre_prompt_failure(candidate);
            }
            // A provider outage takes the model down on every account; a
            // local adapter failure only concerns this process.
            if !crate::limits::is_local_adapter_failure(&msg.to_lowercase()) {
                shared.cordon_model_outage(candidate, &format!("provider outage ({msg})"));
            }
            shared.publish_config_options();
            format!("outage ({msg})")
        }
        FailureClass::ModelAtCapacity if shared.cfg.failover.on_model_capacity => {
            // Only this model is full: the account and its other models still
            // serve, so the cordon is scoped to the candidate.
            let cordon = std::time::Duration::from_secs(shared.cfg.failover.capacity_cordon_secs);
            let reason = format!("model at capacity (retrying in {})", humanize(cordon));
            shared.headroom.lock().unwrap().cordon_candidate(
                candidate,
                reason.clone(),
                std::time::SystemTime::now() + cordon,
            );
            tracing::warn!(
                candidate = %candidate,
                cordon_secs = cordon.as_secs(),
                "candidate cordoned: model at capacity"
            );
            shared.publish_config_options();
            reason
        }
        FailureClass::ModelAtCapacity => {
            shared
                .headroom
                .lock()
                .unwrap()
                .record_pre_prompt_failure(candidate);
            shared.publish_config_options();
            "model at capacity".to_string()
        }
        FailureClass::ContextOverflow => {
            // Deliberately no cordon and no quarantine: the model is healthy,
            // this session simply outgrew its window. Sidelining the agent
            // would penalize every other session for one big transcript.
            let mut msg = format!("{err}");
            msg.truncate(160);
            format!("context overflow ({msg})")
        }
        FailureClass::Other => {
            let mut msg = format!("{err}");
            msg.truncate(160);
            msg
        }
    }
}

/// Respawn downstream processes that died, subject to the failover respawn
/// cooldown. Called before routing decisions so an agent that recovered from
/// an outage rejoins the candidate pool.
async fn revive_dead_targets(shared: &Arc<Shared>) {
    let cooldown = std::time::Duration::from_secs(shared.cfg.failover.respawn_cooldown_secs);
    let now = std::time::Instant::now();
    let keys: Vec<ProcessKey> = {
        let mut targets = shared.targets.lock().unwrap();
        targets
            .iter_mut()
            .filter(|(_, t)| t.conn.is_none() && t.dead.is_some())
            .filter(|(_, t)| {
                t.last_respawn
                    .map(|at| now.duration_since(at) >= cooldown)
                    .unwrap_or(true)
            })
            .map(|(k, t)| {
                t.last_respawn = Some(now);
                k.clone()
            })
            .collect()
    };
    for key in keys {
        let Some(gate) = shared
            .targets
            .lock()
            .unwrap()
            .get(&key)
            .map(|t| t.start_gate.clone())
        else {
            continue;
        };
        let Ok(_gate) = tokio::time::timeout(std::time::Duration::from_secs(30), gate.lock()).await
        else {
            tracing::warn!(target = %key, "downstream respawn skipped: its adapter startup is still in progress");
            continue;
        };
        if shared.target_conn(&key).is_some() {
            continue; // a session open already restarted it
        }
        tracing::info!(target = %key, "attempting downstream respawn after outage");
        match start_downstream(shared, &key).await {
            Ok(()) => {
                probe_target(shared, &key).await;
            }
            Err(err) => {
                tracing::warn!(target = %key, %err, "downstream respawn failed");
            }
        }
    }
}

/// Make sure `candidate`'s process is running, initialized, and signed in
/// before a session is opened on it. A target never spawned (startup skips
/// agents its auth probe called logged out) or dead (cooldown ignored) is
/// started and probed now; the fresh probe, not the boot auth flag, decides.
/// A live initialized target returns without waiting on anything.
pub(crate) async fn ensure_target_ready(
    shared: &Arc<Shared>,
    candidate: &CandidateId,
    key: &ProcessKey,
) -> Result<(), AcpError> {
    let ready = |shared: &Arc<Shared>| -> Result<bool, AcpError> {
        let initialized = {
            let targets = shared.targets.lock().unwrap();
            let t = targets
                .get(key)
                .ok_or_else(|| AcpError::internal_error().data(format!("unknown target {key}")))?;
            t.conn.is_some() && t.init.is_some() && !t.auth_pending
        };
        // initialize returns before the probe discovers the model selector.
        // A relogin replacement must finish that probe before it can reopen.
        Ok(initialized && shared.candidate_status(candidate) == Some(CandidateStatus::Routeable))
    };
    if ready(shared)? {
        return Ok(());
    }
    let gate = shared
        .targets
        .lock()
        .unwrap()
        .get(key)
        .map(|t| t.start_gate.clone())
        .expect("target checked above");
    let _gate = tokio::time::timeout(std::time::Duration::from_secs(30), gate.lock())
        .await
        .map_err(|_| {
            AcpError::internal_error().data(format!(
                "Timed out waiting for {candidate}: its adapter startup is still in progress"
            ))
        })?;
    if ready(shared)? {
        return Ok(());
    }
    let (needs_start, dead) = {
        let mut targets = shared.targets.lock().unwrap();
        let t = targets.get_mut(key).expect("target checked above");
        if t.conn.is_none() {
            t.last_respawn = Some(std::time::Instant::now());
        }
        (t.conn.is_none(), t.dead.clone())
    };
    if needs_start {
        tracing::info!(target = %key, ?dead, "starting downstream for a session open");
        start_downstream(shared, key).await.map_err(|err| {
            let why = match &dead {
                Some(dead) => format!("its process died ({dead}) and restarting it failed: {err}"),
                None => format!("starting its process failed: {err}"),
            };
            AcpError::internal_error().data(format!("cannot start {candidate}: {why}"))
        })?;
    }
    match probe_target(shared, key).await {
        crate::downstream::ProbeOutcome::Routeable => {
            if let Some(agent) = shared
                .agent_configs()
                .into_iter()
                .find(|a| a.name == candidate.agent && crate::accounts::provider(a).is_some())
            {
                crate::auth::sync_from_manager(shared, &agent);
            } else {
                crate::auth::note_authenticated(&shared.auth, &candidate.agent);
            }
            Ok(())
        }
        crate::downstream::ProbeOutcome::AuthPending => {
            Err(AcpError::auth_required().data(format!(
                "cannot start {candidate}: `{}` is not signed in; sign in to `{}` and retry",
                candidate.agent, candidate.agent
            )))
        }
        crate::downstream::ProbeOutcome::Failed(why) => Err(AcpError::internal_error().data(
            format!("cannot start {candidate}: it failed its probe: {why}"),
        )),
    }
}

/// Narrow a routing pool to candidates whose context window is strictly larger
/// than `min`. Returns the pool untouched when nothing is roomier (or no window
/// is known), so a context-overflow re-pin degrades to normal ranking instead of
/// failing the turn — a fresh session on an equal window usually fits anyway,
/// since it no longer carries the transcript that overflowed.
fn prefer_larger_context(
    shared: &Shared,
    router_sid: &str,
    pool: Vec<CandidateView>,
    min: u64,
) -> Vec<CandidateView> {
    let roomier: Vec<CandidateView> = pool
        .iter()
        .filter(|v| {
            shared
                .scores_for(router_sid, &v.id)
                .context_window
                .is_some_and(|window| window > min)
        })
        .cloned()
        .collect();
    if roomier.is_empty() { pool } else { roomier }
}

/// Name the pinned version on each ranked candidate that runs one, so the
/// disclosure says which model actually serves.
fn note_pinned_versions(shared: &Shared, router_sid: &str, ranked: &mut [RankedCandidate]) {
    for rc in ranked.iter_mut() {
        let Some(version) = shared.version_for(router_sid, &rc.candidate) else {
            continue;
        };
        let note = format!("pinned version {}", version.api_model);
        rc.note = Some(match rc.note.take() {
            Some(existing) => format!("{note}; {existing}"),
            None => note,
        });
    }
}

/// Pick a candidate for this session, open + verify its downstream session,
/// commit the pin, apply any deferred/previous session mode, persist, and
/// disclose the decision (and every skipped candidate) to the user.
///
/// `exclude` removes the just-failed candidate during a failover re-pin.
/// `larger_context_than` is set when that failure was a context overflow: the
/// pool then prefers a window strictly larger than the one that overflowed.
async fn pin_session(
    shared: &Arc<Shared>,
    router_sid: &str,
    prompt: &[ContentBlock],
    cancellation: Option<&RequestCancellation>,
    exclude: Option<&CandidateId>,
    is_failover: bool,
    larger_context_than: Option<u64>,
) -> Result<PinOutcome, AcpError> {
    crate::auth::refresh_before_selection(shared).await;
    let (cwd, dirs, client_mcp, run_label) = shared
        .with_session(router_sid, |s| {
            (
                s.cwd.clone(),
                s.additional_directories.clone(),
                s.mcp_servers.clone(),
                s.run_label.clone(),
            )
        })
        .ok_or_else(|| AcpError::invalid_params().data("unknown session"))?;
    // pin_session only ever creates primary (top-level) sessions; delegated
    // sub-agent rows are written by the delegation path with a parent link.
    let parent_session_id: Option<String> = None;
    let session_kind = "primary";

    // 0. Give agents that died a chance to come back before routing.
    revive_dead_targets(shared).await;

    // 1. Build the route context from the first prompt.
    let cwd_langs = cwd_language_fingerprint(&shared.rules, &cwd);
    let typed = shared
        .with_session(router_sid, |s| s.planner_command_text.take())
        .flatten();
    let typed_blocks = typed.clone().map(|text| vec![ContentBlock::from(text)]);
    let input = ClassifyInput::from_prompt(typed_blocks.as_deref().unwrap_or(prompt), cwd_langs);
    let profile = match shared.with_session(router_sid, |s| s.preclass_profile.clone()) {
        Some(Some(profile)) => profile,
        _ => classify(&shared.cfg.classifier, &shared.rules, &input).await,
    };
    let mut required = shared
        .with_session(router_sid, |s| s.required_prompt_caps)
        .unwrap_or_default();
    required.include(RequiredCaps::from_prompt(prompt));
    let excluded: Vec<CandidateId> = exclude.into_iter().cloned().collect();
    let RoutePlan {
        mut ranked,
        strategy_kind,
        picked,
        cordon_redirect,
        cordons,
    } = plan_route(
        shared,
        router_sid,
        &profile,
        required,
        &excluded,
        larger_context_than,
        false,
    )
    .inspect_err(|_| {
        // A held turn routes again later, on the same typed text.
        shared.with_session(router_sid, |s| {
            if s.planner_command_text.is_none() {
                s.planner_command_text = typed;
            }
        });
    })?;

    note_pinned_versions(shared, router_sid, &mut ranked);
    pin_ranked(
        shared,
        router_sid,
        ranked,
        PinRun {
            cancellation,
            cwd,
            dirs,
            client_mcp,
            run_label,
            parent_session_id,
            session_kind,
            profile,
            strategy_kind,
            picked,
            cordon_redirect,
            cordons,
            is_failover,
            prompt,
        },
    )
    .await
}

/// The session's routing decision, before any candidate is opened.
struct RoutePlan {
    ranked: Vec<crate::strategies::RankedCandidate>,
    strategy_kind: StrategyKind,
    picked: Option<CandidateId>,
    cordon_redirect: Option<(CandidateId, String, Option<String>)>,
    cordons: Vec<(String, std::time::Duration, String)>,
}

pub(crate) struct ParentHandoffPlan {
    pub candidate: CandidateId,
    pub profile: crate::classifier::TaskProfile,
    pub strategy: StrategyKind,
    pub user_pick: bool,
    pub reason: String,
    pub effort: Option<EffortLevel>,
    pub explicit_effort: bool,
    pub weights: Value,
}

pub(crate) async fn opened_session_effort(
    shared: &Arc<Shared>,
    sid: &str,
    candidate: &CandidateId,
    profile: &crate::classifier::TaskProfile,
    opened: &OpenedSession,
) -> Result<(Option<EffortLevel>, Option<EffortResolution>, bool), AcpError> {
    let explicit = shared.with_session(sid, |s| s.effort_request).flatten();
    let requested = session_effort(
        &shared.cfg,
        explicit,
        profile.effort.filter(|level| *level != EffortLevel::Auto),
    );
    let mut resolved = requested.map(|level| {
        let scores = shared.scores_for(sid, candidate);
        if explicit.is_some() {
            scores.resolve_effort(level)
        } else {
            scores.resolve_automatic_effort(level)
        }
    });
    if let Some(resolution) = &mut resolved {
        apply_native_effort(
            shared,
            candidate,
            &opened.conn,
            &opened.downstream_sid,
            &opened.config_options,
            resolution,
            explicit.is_some(),
        )
        .await?;
    }
    Ok((requested, resolved, explicit.is_some()))
}

/// Standby selection uses the normal route owner, without promoting a past
/// automatic pin into a current explicit choice.
pub(crate) async fn parent_handoff_plan(
    shared: &Arc<Shared>,
    sid: &str,
) -> Result<ParentHandoffPlan, AcpError> {
    crate::auth::refresh_before_selection(shared).await;
    revive_dead_targets(shared).await;
    let (profile, required) = shared
        .with_session(sid, |s| {
            let profile =
                s.preclass_profile
                    .clone()
                    .unwrap_or_else(|| crate::classifier::TaskProfile {
                        class: s.task_class.unwrap_or(TaskClass::CodingGeneral),
                        complexity: s.task_complexity,
                        languages: cwd_language_fingerprint(&shared.rules, &s.cwd),
                        effort: None,
                    });
            (profile, s.required_prompt_caps)
        })
        .ok_or_else(|| AcpError::invalid_params().data("parent session missing"))?;
    let mut plan = plan_route(shared, sid, &profile, required, &[], None, true)?;
    note_pinned_versions(shared, sid, &mut plan.ranked);
    let selected = plan
        .ranked
        .into_iter()
        .next()
        .ok_or_else(|| AcpError::internal_error().data("no parent handoff candidate"))?;
    Ok(ParentHandoffPlan {
        effort: session_effort(
            &shared.cfg,
            shared.with_session(sid, |s| s.effort_request).flatten(),
            profile.effort.filter(|level| *level != EffortLevel::Auto),
        ),
        explicit_effort: shared
            .with_session(sid, |s| s.effort_request.is_some())
            .unwrap_or(false),
        user_pick: plan.picked.as_ref() == Some(&selected.candidate),
        candidate: selected.candidate,
        profile,
        strategy: plan.strategy_kind,
        reason: selected.reason,
        weights: selected.weights,
    })
}

/// Rank this session's candidates the way its active router does: the
/// session's strategy (or `Static` for a live override), account order,
/// cordons, coordinator pool, exclusions and preferences. `exclude` names
/// candidates that must not be chosen (a failed or cordoned pin); an
/// override naming one of them is dropped, so the session's own strategy
/// decides instead. A dropped human pick first moves to the same model on
/// another account seat (`carry_human_pick`). The first prompt's pin, every
/// failover re-pin and the usage-cordon escape all choose through here.
fn plan_route(
    shared: &Arc<Shared>,
    router_sid: &str,
    profile: &crate::classifier::TaskProfile,
    required: RequiredCaps,
    exclude: &[CandidateId],
    larger_context_than: Option<u64>,
    fresh_parent: bool,
) -> Result<RoutePlan, AcpError> {
    let (strategy, override_, override_source, effort_request, planner_phase) = shared
        .with_session(router_sid, |s| {
            (
                s.strategy,
                s.candidate_override.clone(),
                s.candidate_override_source.clone(),
                s.effort_request,
                s.planner_phase,
            )
        })
        .ok_or_else(|| AcpError::invalid_params().data("unknown session"))?;
    // A resumed session keeps a human pick only as its pin's flag.
    let resumed_pick = shared
        .with_session(router_sid, |s| {
            s.pin
                .as_ref()
                .filter(|_| s.pin_user_pick && s.candidate_override.is_none())
                .map(|p| p.candidate.clone())
        })
        .flatten();
    let human_pick = override_
        .clone()
        .filter(|_| matches!(override_source, Some(OverrideSource::UserPick)))
        .or(resumed_pick);
    let (override_, override_source) = if fresh_parent {
        (
            human_pick.clone(),
            human_pick.as_ref().map(|_| OverrideSource::UserPick),
        )
    } else {
        (override_, override_source)
    };
    let config_pin = shared
        .with_session(router_sid, |s| s.config_pin)
        .unwrap_or(false);
    let config_pinned = override_.clone().filter(|_| config_pin);
    // A failover must not keep re-selecting the failed candidate even when
    // it was explicitly pinned via router.candidate.
    let override_ = override_.filter(|o| !exclude.contains(o));
    // A saved or explicit pin cannot keep an exhausted account selected.
    // Drop the override and disclose the redirect, even when paid-usage
    // permission exhausts the seat without installing a usage cordon.
    let mut cordon_redirect: Option<(CandidateId, String, Option<String>)> = None;
    let override_ = match override_ {
        Some(cand) => {
            let unavailable = {
                let headroom = shared.headroom.lock().unwrap();
                if let Some(cordon) = headroom.usage_cordon(&cand) {
                    Some((
                        cordon.reason.clone(),
                        Some(cordon.resets_at_rfc3339.clone()),
                    ))
                } else if headroom.seat_exhausted(&cand) {
                    Some(("account plan exhausted with no usable overage".into(), None))
                } else {
                    None
                }
            };
            match unavailable {
                Some((reason, resets)) => {
                    cordon_redirect = Some((cand, reason, resets));
                    None
                }
                None => Some(cand),
            }
        }
        None => None,
    };
    // A human picks a model; the account seat is only where it runs. Losing
    // the seat moves the pick to the same model on another account instead
    // of handing the turn to the strategy's score.
    let override_ = match (override_, human_pick) {
        (None, Some(pick))
            if exclude.contains(&pick) || seat_unavailable(shared, &pick).is_some() =>
        {
            carry_human_pick(
                shared,
                router_sid,
                &pick,
                profile.class,
                &required,
                exclude,
                config_pin,
            )
        }
        (override_, _) => override_,
    };
    // `router.candidate` is an exact model request: only a seat of the same
    // model may run it, never the static candidate or the strategy's pick.
    if let Some(pin) = &config_pinned
        && override_.is_none()
    {
        let why = seat_unavailable(shared, pin)
            .unwrap_or_else(|| "it failed on this account".to_string());
        return Err(AcpError::invalid_params().data(format!(
            "router.candidate `{pin}` cannot run ({why}) and no other account serves {}; \
             pick another model or set router.candidate to auto",
            pin.model
        )));
    }
    // With Model=Auto, an explicit effort is a routing requirement rather
    // than a post-selection preference. A concrete candidate remains allowed
    // to normalize to its nearest provider-supported level.
    // A coordinator keeps a non-human override (a skill route) only when it
    // names a planning candidate.
    let coordinator = shared
        .with_session(router_sid, |s| s.coordinator)
        .unwrap_or(false);
    let coordinator = coordinator || fresh_parent;
    let automated = coordinator
        || shared
            .with_session(router_sid, |s| s.external_worker)
            .unwrap_or(false);
    let user_pick = matches!(override_source, Some(OverrideSource::UserPick));
    if automated
        && user_pick
        && let Some(candidate) = override_.as_ref().filter(|id| shared.interactive_only(id))
    {
        return Err(interactive_route_error(
            candidate,
            "coordinator or worker routing",
        ));
    }
    let override_ = override_.filter(|cand| {
        (!automated || !shared.interactive_only(cand))
            && (!coordinator || user_pick || shared.in_planning_pool(cand))
    });
    let auto_effort = override_.is_none().then_some(effort_request).flatten();
    // Dropping the override (failover exclude, cordon redirect) drops its
    // provenance with it.
    let override_source = override_source.filter(|_| override_.is_some());
    // Coordinator pool: planning candidates, plus the human-picked override.
    // Failover therefore never lands on an implementation-only model; an
    // empty pool fails the turn below rather than widening.
    let picked = override_.clone().filter(|_| user_pick);
    let coordinator_admits = |id: &CandidateId| {
        (!automated || !shared.interactive_only(id))
            && (!coordinator || shared.in_planning_pool(id) || picked.as_ref() == Some(id))
    };
    let planner_difficulty = shared
        .with_session(router_sid, |s| s.planner_difficulty)
        .flatten();
    let mut ctx = RouteContext {
        profile: profile.clone(),
        required_caps: required,
        explicit_candidate: override_.clone(),
        explicit_source: override_source,
        planner_phase: if coordinator {
            Some(crate::config::PlannerPhase::Planning)
        } else {
            planner_phase
        },
        planner_difficulty,
        planner_explicit: !coordinator
            && planner_phase.is_some()
            && shared
                .with_session(router_sid, |s| s.planner_explicit_phase)
                .flatten()
                == planner_phase,
    };

    // Cordons active right now (shown to the user so exclusions are visible).
    let cordons: Vec<(String, std::time::Duration, String)> =
        shared.headroom.lock().unwrap().active_cordons();

    // 2. Filter candidates.
    let excluded_patterns = shared
        .with_session(router_sid, |s| s.excluded.clone())
        .unwrap_or_default();
    let mut selection_exclusions = excluded_patterns.clone();
    selection_exclusions.extend(exclude.iter().map(ToString::to_string));
    let agents = shared.agent_configs();
    let automatic_group = override_
        .as_ref()
        .filter(|_| !user_pick)
        .and_then(|candidate| {
            agents
                .iter()
                .find(|agent| agent.name == candidate.agent)
                .and_then(crate::accounts::provider)
        });
    let mut eligibility = Vec::new();
    let mut pool = shared.eligible_views_core(
        &required,
        profile.class,
        picked.as_ref(),
        false,
        &selection_exclusions,
        None,
        true,
        Some(&mut eligibility),
        |view| {
            coordinator_admits(&view.id)
                && auto_effort.is_none_or(|effort| {
                    let scores = shared.scores_for(router_sid, &view.id);
                    // `effort_mapping` only renames a level; `effort_levels` says which exist.
                    scores.effort_levels.contains(&effort)
                })
                && automatic_group.is_none_or(|group| {
                    let view_group = agents
                        .iter()
                        .find(|agent| agent.name == view.id.agent)
                        .and_then(crate::accounts::provider);
                    view_group != Some(group)
                        || override_
                            .as_ref()
                            .is_some_and(|candidate| candidate.model == view.id.model)
                })
        },
    );
    if let Some(min) = larger_context_than {
        pool = prefer_larger_context(shared, router_sid, pool, min);
        for row in &mut eligibility {
            if row["disposition"] == "eligible"
                && !pool.iter().any(|v| row["candidate"] == v.id.to_string())
            {
                row["disposition"] = json!("context-window");
            }
        }
    }
    shared.pause.set_unroutable(router_sid, None);
    if pool.is_empty() {
        // A capability or effort nothing offers is refused, never awaited.
        if auto_effort.is_none() {
            let reason = crate::pause::unroutable_reason(shared, |id| {
                coordinator_admits(id) && !is_excluded(id, &excluded_patterns)
            });
            shared.pause.set_unroutable(router_sid, reason);
        }
        return Err(if coordinator {
            AcpError::internal_error().data(format!(
                "coordinator session: no planning candidate is routeable; refusing to fall back \
                 to an implementation model — {}",
                planning_pool_exclusions(shared, &selection_exclusions).join("; ")
            ))
        } else if let Some(effort) = auto_effort {
            AcpError::invalid_params().data(format!(
                "no routeable candidates support the explicitly requested effort `{}` while Model=Auto",
                effort.as_str()
            ))
        } else if shared.has_auth_pending() {
            AcpError::auth_required()
                .data("no routeable candidates yet; authenticate a downstream agent first")
        } else if !cordons.is_empty() {
            let list: Vec<String> = cordons
                .iter()
                .map(|(agent, remaining, reason)| {
                    format!(
                        "{agent}: {reason} ({} left)",
                        crate::limits::humanize(*remaining)
                    )
                })
                .collect();
            AcpError::internal_error().data(format!(
                "all agents are cordoned by token/usage limits — {}",
                list.join("; ")
            ))
        } else if !shared
            .headroom
            .lock()
            .unwrap()
            .active_usage_cordons()
            .is_empty()
        {
            let blocked: Vec<String> = shared
                .headroom
                .lock()
                .unwrap()
                .active_usage_cordons()
                .into_iter()
                .map(|(id, c)| format!("{id}: {} (resets {})", c.reason, c.resets_at_rfc3339))
                .collect();
            AcpError::internal_error().data(format!(
                "no available candidate; usage limits or capacity reserves reached — {}",
                blocked.join("; ")
            ))
        } else if !required.is_empty() {
            AcpError::invalid_params().data(
                "no routeable candidate supports the capabilities this prompt requires \
                 (image/audio/embedded context)",
            )
        } else {
            // Seat exhaustion excludes candidates without any cordon of its
            // own, so name the spent seats — "no routeable candidates" alone
            // leaves the user nothing to act on.
            let exhausted: Vec<String> = shared
                .headroom
                .lock()
                .unwrap()
                .availabilities()
                .into_iter()
                .filter(|(_, a)| a.plan_exhausted())
                .map(|(id, _)| id.to_string())
                .collect();
            if exhausted.is_empty() {
                AcpError::internal_error().data("no routeable candidates available")
            } else {
                AcpError::internal_error().data(format!(
                    "every candidate's plan budget is spent with no overage to cover it — {}",
                    exhausted.join(", ")
                ))
            }
        });
    }

    if override_.is_none()
        && let Some(preference) = shared
            .with_session(router_sid, |s| s.named_skill_preference.clone())
            .flatten()
    {
        return Ok(RoutePlan {
            ranked: preference.rank(&shared.runtime_config(), &pool),
            strategy_kind: strategy,
            picked,
            cordon_redirect,
            cordons,
        });
    }

    // A skill/planner's automatic override obeys the account order too.
    let override_ = override_.map(|candidate| {
        if user_pick || pool.iter().any(|v| v.id == candidate) {
            return candidate;
        }
        let agents = shared.agent_configs();
        let group = agents
            .iter()
            .find(|a| a.name == candidate.agent)
            .and_then(crate::accounts::provider);
        let ordered = pool.iter().find(|v| {
            v.id.model == candidate.model
                && group.is_some()
                && agents
                    .iter()
                    .find(|a| a.name == v.id.agent)
                    .and_then(crate::accounts::provider)
                    == group
        });
        if let Some(ordered) = ordered {
            notify_user(
                shared,
                router_sid,
                format!("kory · account priority: {candidate} → {}", ordered.id),
            );
            ordered.id.clone()
        } else {
            candidate
        }
    });
    ctx.explicit_candidate = override_.clone();

    // 3. Run the strategy for a full ranked fallback chain. An explicit
    //    `router.candidate` makes routing static for this session.
    let strategy_kind = if override_.is_some() {
        StrategyKind::Static
    } else {
        strategy
    };

    // Static routing is an exact request, so preserve an authentication
    // failure as authentication state instead of letting the strategy flatten
    // it into "candidate not routeable" (which becomes Invalid params). Other
    // agents may still be healthy, so the earlier empty-pool auth check cannot
    // catch this mixed-provider case.
    let allow_fallback = shared.cfg.routers.static_.allow_fallback && !config_pin;
    if strategy_kind == StrategyKind::Static && !allow_fallback {
        let static_candidate = override_.clone().or_else(|| {
            shared
                .cfg
                .routers
                .static_
                .candidate
                .as_deref()
                .and_then(CandidateId::parse)
        });
        if let Some(candidate) = static_candidate
            && let Some(reason) = shared.auth_rejection(&candidate.agent)
        {
            return Err(AcpError::auth_required().data(format!(
                "static candidate `{candidate}` requires authentication ({reason}); sign in to `{}` and retry",
                candidate.agent
            )));
        }
    }
    let strategy_impl: Box<dyn crate::strategies::RouterStrategy> =
        if config_pin && strategy_kind == StrategyKind::Static {
            Box::new(crate::strategies::StaticStrategy::new(
                crate::config::StaticRouterConfig {
                    allow_fallback: false,
                    ..shared.cfg.routers.static_.clone()
                },
            ))
        } else {
            make_strategy(strategy_kind, &shared.cfg)
        };
    let mut ranked = strategy_impl.rank(&ctx, &pool).map_err(|e| {
        let message = if strategy_kind == StrategyKind::Static {
            static_unrouteable_message(shared, &e.0, override_.as_ref())
        } else {
            e.to_string()
        };
        AcpError::invalid_params().data(message)
    })?;

    // Soft preference (`[router: prefer=...]`): if the preferred candidate
    // survived filtering, move it to the front of the fallback chain; if it
    // didn't (cordoned/down/excluded), the normal ranking already handles
    // the fallback — no error, unlike a hard `candidate=` pin.
    let preferred = shared
        .with_session(router_sid, |s| s.preferred_candidate.clone())
        .flatten();
    if let Some(pref) = &preferred
        && let Some(pos) = ranked.iter().position(|r| &r.candidate == pref)
    {
        let mut rc = ranked.remove(pos);
        rc.note = Some(match rc.note.take() {
            Some(n) => format!("preferred candidate; {n}"),
            None => "preferred candidate".to_string(),
        });
        ranked.insert(0, rc);
    }

    let (owner_pid, owner_started_at_ms) = crate::planner_workflow::process_identity();
    let observed_at_ms = chrono::Utc::now().timestamp_millis();
    for rank in &mut ranked {
        if let Some(audit) = rank.weights.get_mut("selection_audit") {
            let mut eligibility = eligibility.clone();
            if let Some(cohort) = audit["candidates"].as_array() {
                for row in &mut eligibility {
                    if row["disposition"] == "eligible"
                        && !cohort
                            .iter()
                            .any(|candidate| candidate["candidate"] == row["candidate"])
                    {
                        row["disposition"] = json!("strategy-pool");
                    }
                }
            }
            audit["owner_pid"] = serde_json::json!(owner_pid);
            audit["owner_started_at_ms"] = serde_json::json!(owner_started_at_ms);
            audit["observed_at_ms"] = json!(observed_at_ms);
            audit["eligibility"] = json!({"version": 1, "owner_pid": owner_pid,
                "owner_started_at_ms": owner_started_at_ms, "observed_at_ms": observed_at_ms,
                "candidates": eligibility});
            audit["preferred_candidate"] =
                serde_json::json!(preferred.as_ref().map(ToString::to_string));
        }
    }

    Ok(RoutePlan {
        ranked,
        strategy_kind,
        picked,
        cordon_redirect,
        cordons,
    })
}

/// What `pin_session` carries from routing into opening the pin.
struct PinRun<'a> {
    cancellation: Option<&'a RequestCancellation>,
    cwd: PathBuf,
    dirs: Vec<PathBuf>,
    client_mcp: Vec<McpServer>,
    run_label: Option<String>,
    parent_session_id: Option<String>,
    session_kind: &'static str,
    profile: crate::classifier::TaskProfile,
    strategy_kind: StrategyKind,
    picked: Option<CandidateId>,
    cordon_redirect: Option<(CandidateId, String, Option<String>)>,
    cordons: Vec<(String, std::time::Duration, String)>,
    is_failover: bool,
    prompt: &'a [ContentBlock],
}

async fn pin_ranked(
    shared: &Arc<Shared>,
    router_sid: &str,
    ranked: Vec<crate::strategies::RankedCandidate>,
    run: PinRun<'_>,
) -> Result<PinOutcome, AcpError> {
    let PinRun {
        cancellation,
        cwd,
        dirs,
        client_mcp,
        run_label,
        parent_session_id,
        session_kind,
        profile,
        strategy_kind,
        picked,
        cordon_redirect,
        cordons,
        is_failover,
        prompt,
    } = run;
    let excluded_patterns = shared
        .with_session(router_sid, |s| s.excluded.clone())
        .unwrap_or_default();
    // 4. Walk the ranked list until a candidate opens and verifies,
    //    remembering why each earlier candidate was skipped.
    let mut skipped: Vec<(CandidateId, String)> = Vec::new();
    let mut last_err: Option<AcpError> = None;
    for rc in ranked {
        if cancellation.is_some_and(RequestCancellation::is_cancelled)
            || shared
                .with_session(router_sid, |s| s.cancelled)
                .unwrap_or(false)
        {
            return Ok(PinOutcome::Cancelled);
        }
        let candidate = rc.candidate.clone();
        let (mcp_servers, delegate_attached) =
            mcp_servers_for_pin(shared, router_sid, &candidate, &client_mcp)?;
        let opened = open_downstream_session(
            shared,
            &candidate,
            cwd.clone(),
            dirs.clone(),
            mcp_servers,
            DownstreamRoute::Primary {
                router_sid: router_sid.to_string(),
            },
        )
        .await;
        match opened {
            Ok(opened) => {
                // 5-6. Commit the pin only now; persist.
                let available_modes: Vec<String> = opened
                    .modes
                    .as_ref()
                    .map(|m| {
                        m.available_modes
                            .iter()
                            .map(|mode| mode.id.0.to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                let pin_quality = shared
                    .scores_for(router_sid, &candidate)
                    .quality(profile.class);
                let (requested_effort, resolved_effort, explicit_effort) =
                    match opened_session_effort(shared, router_sid, &candidate, &profile, &opened)
                        .await
                    {
                        Ok(effort) => effort,
                        Err(err) => {
                            cleanup_failed_session(
                                shared,
                                &opened.process_key,
                                &opened.conn,
                                &opened.downstream_sid,
                            );
                            crate::delegate_mcp::drop_parent_tokens(shared, router_sid);
                            return Err(err);
                        }
                    };
                let mode_to_apply = shared
                    .with_session(router_sid, |s| {
                        let previous = s.pin.replace(PinInfo {
                            candidate: candidate.clone(),
                            process_key: opened.process_key.clone(),
                            downstream_sid: opened.downstream_sid.clone(),
                            available_modes: available_modes.clone(),
                        });
                        s.pin_user_pick = picked.as_ref() == Some(&candidate);
                        // Each pin opens a fresh downstream session. Queue its
                        // delegation instruction only if that session actually
                        // received the router tools.
                        s.pending_delegation_directive = None;
                        s.delegation_directive_active = false;
                        if delegate_attached && shared.cfg.delegation.inject_prompt {
                            s.pending_delegation_directive = Some(candidate.clone());
                        }
                        // Confidence baseline for this pin; reset struggle.
                        s.pinned_quality = pin_quality;
                        s.task_class = Some(profile.class);
                        s.task_complexity = profile.complexity;
                        s.resolved_effort = resolved_effort.clone();
                        s.native_effort_options = opened.config_options.clone();
                        s.struggle = 0.0;
                        // Deferred pre-pin mode wins; on failover re-apply
                        // whatever the client had set for this session; a client
                        // that never set one gets the configured `default_mode`.
                        (
                            s.pending_mode
                                .take()
                                .or_else(|| s.applied_mode.clone())
                                .or_else(|| shared.cfg.default_mode.clone()),
                            previous,
                        )
                    })
                    .unwrap_or((None, None));
                let (mode_to_apply, previous_pin) = mode_to_apply;
                republish_session_title(shared, router_sid);
                disclose_provisional_pin(shared, router_sid, &candidate);
                // A failover re-pin moved the parent to a new provider session.
                if let Some(previous) = previous_pin {
                    // Remember where it came from, once, so the turn-end failback
                    // can return when that candidate recovers; landing back on it
                    // clears the record.
                    shared.with_session(router_sid, |s| {
                        if s.failover_from.as_ref() == Some(&candidate) {
                            s.failover_from = None;
                        } else if previous.candidate != candidate && s.failover_from.is_none() {
                            s.failover_from = Some(previous.candidate.clone());
                        }
                    });
                    report_repin(
                        shared,
                        router_sid,
                        &previous.candidate,
                        &previous.downstream_sid,
                        &candidate,
                        &opened.downstream_sid,
                        "failover",
                    )
                    .await;
                }

                // Apply the session mode (deferred pre-pin, or carried across
                // a failover). Best effort: an unsupported mode leaves the
                // downstream in its default.
                if let Some(requested) = mode_to_apply {
                    match resolve_mode_id(shared, &candidate.agent, &requested, &available_modes) {
                        Some(mode_id) => {
                            let set = SetSessionModeRequest::new(
                                opened.downstream_sid.clone(),
                                mode_id.clone(),
                            );
                            match opened.conn.send_request(set).block_task().await {
                                Ok(_) => {
                                    shared.with_session(router_sid, |s| {
                                        s.applied_mode = Some(requested.clone());
                                    });
                                    tracing::info!(
                                        session = router_sid,
                                        requested,
                                        applied = mode_id,
                                        "session mode applied to pinned candidate"
                                    );
                                }
                                Err(err) => tracing::warn!(
                                    session = router_sid,
                                    requested,
                                    %err,
                                    "session mode rejected by downstream; continuing in its \
                                     default mode"
                                ),
                            }
                        }
                        None => tracing::warn!(
                            session = router_sid,
                            requested,
                            ?available_modes,
                            "pinned candidate has no matching session mode; continuing in its \
                             default mode (declare agents[].mode_map to translate)"
                        ),
                    }
                }
                // Title: opening words of the user's prompt; replaced later by
                // the downstream's own session_info_update title if one comes.
                let prompt_title = placeholder_title(prompt);
                shared
                    .headroom
                    .lock()
                    .unwrap()
                    .record_session(&candidate.agent);
                tracing::info!(
                    session = router_sid,
                    candidate = %candidate,
                    strategy = strategy_kind.as_str(),
                    class = profile.class.as_str(),
                    complexity = profile.complexity,
                    failover = is_failover,
                    "session pinned"
                );

                // 7. Routing disclosure: what was chosen and WHY, plus every
                //    candidate that was skipped along the way.
                let skipped_json: Vec<serde_json::Value> = skipped
                    .iter()
                    .map(|(c, why)| json!({ "candidate": c.to_string(), "reason": why }))
                    .collect();
                let cordons_json: Vec<serde_json::Value> = cordons
                    .iter()
                    .map(|(agent, remaining, reason)| {
                        json!({
                            "agent": agent,
                            "reason": reason,
                            "remaining_secs": remaining.as_secs(),
                        })
                    })
                    .collect();
                // The full set of currently usage-cordoned candidates rides every
                // turn's metadata (not just a redirect), so a client that cached
                // the candidate list at session/new can refresh availability
                // mid-session instead of offering a model the router will refuse.
                let usage_cordons_json: Vec<serde_json::Value> = shared
                    .headroom
                    .lock()
                    .unwrap()
                    .active_usage_cordons()
                    .into_iter()
                    .map(|(id, c)| {
                        json!({
                            "candidate": id.to_string(),
                            "reason": c.reason,
                            "resets_at": c.resets_at_rfc3339,
                        })
                    })
                    .collect();
                // Known seat availability (poll or client hint) — the inputs
                // behind any dynamic preference scaling in `weights`.
                let availability_json: Vec<serde_json::Value> = shared
                    .headroom
                    .lock()
                    .unwrap()
                    .availabilities()
                    .into_iter()
                    .map(|(id, a)| {
                        json!({
                            "candidate": id.to_string(),
                            "plan_headroom": (a.plan_headroom * 100.0).round() / 100.0,
                            "plan_remaining_dollars": a.plan_remaining_dollars.map(|d| (d * 100.0).round() / 100.0),
                            "on_overage": a.on_overage,
                            "overage_headroom": a.overage_headroom.map(|h| (h * 100.0).round() / 100.0),
                            "overage_remaining_dollars": a.overage_remaining_dollars.map(|d| (d * 100.0).round() / 100.0),
                            "source": a.source,
                        })
                    })
                    .collect();
                let details = json!({
                    "strategy": strategy_kind.as_str(),
                    "candidate": candidate.to_string(),
                    "user_pick": picked.as_ref() == Some(&candidate),
                    "class": profile.class.as_str(),
                    "complexity": (profile.complexity * 100.0).round() / 100.0,
                    "effort": {
                        "requested": requested_effort.map(EffortLevel::as_str),
                        "resolved": resolved_effort.as_ref().and_then(|effort| effort.resolved.map(EffortLevel::as_str)),
                        "provider_value": resolved_effort.as_ref().and_then(|effort| effort.provider_value.clone()),
                        "confirmed": resolved_effort.as_ref().is_some_and(|effort| effort.confirmed),
                        "explicit": shared.with_session(router_sid, |s| s.effort_request.is_some()).unwrap_or(false),
                        "source": if explicit_effort { "human" } else if shared.cfg.effort.default.is_some() { "configured-default" } else { "automatic" },
                        "reason": if explicit_effort { "explicit human request" } else if requested_effort == Some(EffortLevel::High) { "difficulty evidence or configured default, bounded by automatic ceiling" } else { "routine baseline or bounded trivial task" },
                    },
                    "planner_phase": shared.with_session(router_sid, |s| s.planner_phase),
                    "coordinator": shared.with_session(router_sid, |s| s.coordinator).unwrap_or(false),
                    "languages": profile.languages,
                    "reason": rc.reason,
                    "weights": rc.weights,
                    "note": rc.note,
                    // Chars of ticket content `enrich_prompt` injected into THIS
                    // turn (absent when nothing was injected). Read, not taken —
                    // `details` can be rebuilt more than once per turn across a
                    // same-turn failover retry, and every rebuild describes the
                    // same enriched prompt. A host measuring fixed per-turn
                    // context can subtract this the same way it already
                    // subtracts the user's own prompt chars.
                    "ticket_enrichment_chars": shared
                        .with_session(router_sid, |s| s.pending_ticket_enrichment_chars)
                        .flatten(),
                    "failover": is_failover,
                    "skipped": skipped_json,
                    "cordoned": cordons_json,
                    "usage_cordons": usage_cordons_json,
                    "availability": availability_json,
                    "excluded": excluded_patterns,
                    "cordon_redirect": cordon_redirect.as_ref().map(|(from, reason, resets)| json!({
                        "from": from.to_string(),
                        "reason": reason,
                        "resets_at": resets,
                    })),
                });

                shared.state.lock().unwrap().upsert(
                    router_sid.to_string(),
                    PersistedSession {
                        agent: candidate.agent.clone(),
                        model: candidate.model.clone(),
                        downstream_session_id: opened.downstream_sid.clone(),
                        cwd: cwd.clone(),
                        additional_directories: dirs.clone(),
                        title: prompt_title,
                        routing: Some(details.clone()),
                        parent_session_id: parent_session_id.clone(),
                        kind: session_kind.to_string(),
                        run_label: run_label.clone(),
                        ..Default::default()
                    },
                );

                // Tag the run with its git branch/HEAD (best-effort) so it can be
                // joined to a CI/merge outcome later.
                let (branch, sha) = git_head(&cwd);
                if branch.is_some() || sha.is_some() {
                    shared.state.lock().unwrap().set_git(
                        router_sid,
                        branch.as_deref(),
                        sha.as_deref(),
                    );
                }

                // When an explicit pin was redirected off a cordoned candidate,
                // lead with the failover-format line the spec mandates (so
                // existing clients parse it unchanged); otherwise the normal
                // routing line.
                let mut lines = vec![match &cordon_redirect {
                    Some((_from, reason, Some(resets))) => format!(
                        "kory · failover: cordon → {} · task {} ({reason}, resets {})",
                        candidate,
                        profile.class.as_str(),
                        resets.split('T').next().unwrap_or(resets),
                    ),
                    Some((_from, reason, None)) => format!(
                        "kory · failover: cordon → {} · task {} ({reason})",
                        candidate,
                        profile.class.as_str(),
                    ),
                    None => format!(
                        "kory · {}{} → {} · task {} (complexity {:.2})",
                        if is_failover { "failover: " } else { "" },
                        strategy_kind.as_str(),
                        candidate,
                        profile.class.as_str(),
                        profile.complexity,
                    ),
                }];
                lines.push(format!("why: {}", rc.reason));
                lines.push(match (requested_effort, resolved_effort.as_ref()) {
                    (Some(requested), Some(effort)) => match effort.resolved {
                        Some(level) => {
                            format!("effort: {} → {}", requested.as_str(), level.as_str())
                        }
                        None => format!(
                            "effort: {} unsupported by {}; provider parameter omitted",
                            requested.as_str(),
                            candidate
                        ),
                    },
                    (None, _) => {
                        "effort: no automatic or explicit request; provider parameter omitted"
                            .to_string()
                    }
                    _ => unreachable!("an effort resolution always has a request"),
                });
                if let Some(note) = &rc.note {
                    lines.push(format!("note: {note}"));
                }
                for (skipped_candidate, why) in &skipped {
                    lines.push(format!("skipped {skipped_candidate}: {why}"));
                }
                for (agent, remaining, reason) in &cordons {
                    lines.push(format!(
                        "{agent} is cordoned: {reason} ({} left)",
                        crate::limits::humanize(*remaining)
                    ));
                }
                if is_failover {
                    // Report whether the replacement received a saved-history reference.
                    let carried = shared
                        .with_session(router_sid, |s| s.pending_context.is_some())
                        .unwrap_or(false);
                    lines.push(if carried {
                        "note: prior conversation is available through SQLite lookup".to_string()
                    } else {
                        "note: conversation context from earlier turns does not \
                         transfer to the new model"
                            .to_string()
                    });
                }

                // Queue the human-readable disclosure to ride the model's
                // first response chunk (Chunk mode). Metadata always rides
                // under `_meta.router_acp` on that same chunk. A cordon
                // redirect is always surfaced visibly.
                let force_notice = is_failover || cordon_redirect.is_some();
                match shared.cfg.disclosure {
                    DisclosureMode::Chunk => {
                        queue_notice(shared, router_sid, lines.clone());
                    }
                    DisclosureMode::Meta => {
                        if force_notice {
                            queue_notice(shared, router_sid, lines.clone());
                        }
                    }
                }
                shared.with_session(router_sid, |s| {
                    s.pending_meta_disclosure = Some(details);
                });

                if cancellation.is_some_and(RequestCancellation::is_cancelled)
                    || shared
                        .with_session(router_sid, |s| s.cancelled)
                        .unwrap_or(false)
                {
                    return Ok(PinOutcome::Cancelled);
                }
                crate::restoration::checkpoint(shared, router_sid)?;
                return Ok(PinOutcome::Pinned);
            }
            Err(err) => {
                crate::delegate_mcp::drop_parent_tokens(shared, router_sid);
                tracing::warn!(
                    candidate = %candidate,
                    error = %err,
                    "candidate failed pre-prompt; walking fallback chain"
                );
                let why = if is_auth_required(&err) {
                    if shared.auth_rejection(&candidate.agent).is_some()
                        && let Some(rt) = shared.candidate_runtime(&candidate)
                    {
                        shared.set_target_auth_pending(&rt.process_key);
                    }
                    "authentication unavailable".to_string()
                } else {
                    let class = crate::limits::classify_failure(&err);
                    apply_failure(shared, &candidate, &err, &class)
                };
                skipped.push((candidate, why));
                last_err = Some(err);
            }
        }
    }
    // Even total failure is disclosed: the user needs to know every
    // candidate was tried and why each one was skipped.
    if !skipped.is_empty() {
        let mut lines = Vec::new();
        lines.push("kory · every candidate failed before the prompt".to_string());
        for (skipped_candidate, why) in &skipped {
            lines.push(format!("skipped {skipped_candidate}: {why}"));
        }
        notify_user(shared, router_sid, lines.join("\n"));
    }
    Err(last_err.unwrap_or_else(|| {
        AcpError::internal_error().data("all ranked candidates failed before the prompt")
    }))
}

/// The MCP servers to hand a new pinned session: the client's own servers
/// plus the router delegate endpoint when delegation is enabled and useful.
pub(crate) fn mcp_servers_for_pin(
    shared: &Arc<Shared>,
    router_sid: &str,
    candidate: &CandidateId,
    client_mcp: &[McpServer],
) -> Result<(Vec<McpServer>, bool), AcpError> {
    let mut servers = mcp_servers_without_parent(shared, router_sid, candidate, client_mcp)?;
    let delegate_attached = crate::delegate_mcp::delegation_available(shared, candidate);
    if let Some(entry) = crate::delegate_mcp::delegate_server_entry(shared, router_sid, candidate) {
        servers.push(entry);
    }
    Ok((servers, delegate_attached))
}

pub(crate) fn mcp_servers_without_parent(
    shared: &Arc<Shared>,
    router_sid: &str,
    candidate: &CandidateId,
    client_mcp: &[McpServer],
) -> Result<Vec<McpServer>, AcpError> {
    let mut servers = client_mcp.to_vec();
    let (required_capabilities, catalogs, cwd) = shared
        .with_session(router_sid, |s| {
            (
                s.required_mcp_capabilities.clone(),
                s.delegate_mcp_catalogs.clone(),
                s.cwd.clone(),
            )
        })
        .unwrap_or_default();
    let names = resolve_mcp_catalogs(&shared.cfg, &required_capabilities, &catalogs)
        .map_err(|reason| AcpError::invalid_params().data(reason))?;
    for name in names {
        if let Some(entries) = catalogs.get(&name) {
            merge_catalog_entries(&mut servers, entries);
        }
    }
    // The project's signed-in remote servers, through the router's broker.
    let provider = shared
        .agent_configs()
        .iter()
        .find(|agent| agent.name == candidate.agent)
        .and_then(crate::accounts::provider)
        .unwrap_or("unknown");
    let owner = Arc::downgrade(shared);
    let session = router_sid.to_string();
    let issuance = uuid::Uuid::new_v4().to_string();
    let (pid, started_at_ms) = crate::planner_workflow::process_identity();
    let receipt = serde_json::json!({"version": 1, "owner_pid": pid,
        "owner_started_at_ms": started_at_ms, "provider": provider, "issuance": issuance});
    // Establish the current issuance before a downstream can use these entries.
    // A pending startup and a late response from an older adapter cannot reuse
    // the previous adapter's successes as evidence of current readiness.
    shared.state.lock().unwrap().log(
        &session,
        &crate::state::LogEntry {
            kind: "mcp_configuration".into(),
            role: "router".into(),
            detail: Some(receipt.clone()),
            ..Default::default()
        },
    );
    let initialization = Arc::new(move |server: &str, phase: &str, ready: bool| {
        if let Some(shared) = owner.upgrade() {
            let mut detail = receipt.clone();
            detail["server"] = serde_json::json!(server);
            detail["phase"] = serde_json::json!(phase);
            detail["ready"] = serde_json::json!(ready);
            shared.state.lock().unwrap().log(
                &session,
                &crate::state::LogEntry {
                    kind: "mcp_initialization".into(),
                    role: "router".into(),
                    detail: Some(detail),
                    ..Default::default()
                },
            );
        }
    });
    crate::mcp_broker::merge_authoritative(
        &mut servers,
        shared.mcp_broker.session_servers_observed(
            &cwd,
            Some(router_sid),
            Some(&candidate.model),
            Some(initialization),
        ),
    );
    Ok(servers)
}

fn mcp_server_name(server: &McpServer) -> Option<&str> {
    match server {
        McpServer::Http(server) => Some(&server.name),
        McpServer::Sse(server) => Some(&server.name),
        McpServer::Stdio(server) => Some(&server.name),
        _ => None,
    }
}

/// A host-selected catalog entry is authoritative over a same-named client
/// entry. Some clients transform their native MCP config while forwarding it
/// through ACP (notably header interpolation), so retaining the client copy
/// first can leave the downstream adapter starting a stale or unauthenticated
/// definition even though the host supplied a valid catalog entry.
fn merge_catalog_entries(servers: &mut Vec<McpServer>, entries: &[McpServer]) {
    for entry in entries {
        if let Some(name) = mcp_server_name(entry) {
            servers.retain(|server| mcp_server_name(server) != Some(name));
        } else if servers.contains(entry) {
            continue;
        }
        servers.push(entry.clone());
    }
}

/// Host-supplied seed for `delegate_mcp_catalogs`, in the same shape as the
/// `router-acp/delegate_mcp_catalogs` notification's `catalogs` param. It
/// exists for sessions whose client holds no live post-`session/new`
/// connection and therefore can never send that notification (a `goose run
/// --recipe` subprocess, for example). Still opaque to the router.
pub(crate) const MCP_CATALOGS_ENV: &str = "ROUTER_ACP_MCP_CATALOGS";

/// Parse the seed. Absent, empty, or malformed content fails open to no
/// catalogs — exactly the state a session is in today when nothing registers.
pub(crate) fn parse_seeded_mcp_catalogs(raw: Option<&str>) -> HashMap<String, Vec<McpServer>> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return HashMap::new();
    };
    match serde_json::from_str(raw) {
        Ok(catalogs) => catalogs,
        Err(err) => {
            tracing::warn!("ignoring malformed {MCP_CATALOGS_ENV}: {err}");
            HashMap::new()
        }
    }
}

fn seeded_mcp_catalogs() -> HashMap<String, Vec<McpServer>> {
    let raw = std::env::var("KORY_MCP_CATALOGS")
        .or_else(|_| std::env::var(MCP_CATALOGS_ENV))
        .ok();
    parse_seeded_mcp_catalogs(raw.as_deref())
}

/// Resolve opaque capability names to host-provided catalog entries. The
/// generic router never defines capability meanings or concrete MCP servers.
pub(crate) fn resolve_mcp_catalogs(
    cfg: &Config,
    required: &[String],
    available: &HashMap<String, Vec<McpServer>>,
) -> Result<Vec<String>, String> {
    let mut unresolved: HashSet<&str> = required.iter().map(String::as_str).collect();
    let mut selected = Vec::new();
    for policy in &cfg.delegation.mcp_catalogs {
        if policy
            .capabilities
            .iter()
            .any(|cap| unresolved.contains(cap.as_str()))
        {
            if !available.contains_key(&policy.catalog) {
                return Err(format!(
                    "MCP catalog `{}` is not available in this session",
                    policy.catalog
                ));
            }
            selected.push(policy.catalog.clone());
            for capability in &policy.capabilities {
                unresolved.remove(capability.as_str());
            }
        }
    }
    if unresolved.is_empty() {
        Ok(selected)
    } else {
        let mut missing: Vec<_> = unresolved.into_iter().collect();
        missing.sort_unstable();
        Err(format!(
            "no configured MCP catalog supplies required capabilities: {}",
            missing.join(", ")
        ))
    }
}

#[cfg(test)]
mod mcp_catalog_tests {
    use super::{merge_catalog_entries, parse_seeded_mcp_catalogs, resolve_mcp_catalogs};
    use crate::config::{Config, McpCatalogConfig};
    use agent_client_protocol::schema::v1::{HttpHeader, McpServer, McpServerHttp};
    use std::collections::HashMap;

    #[test]
    fn resolves_host_defined_capabilities_without_integration_knowledge() {
        let mut cfg = test_config();
        cfg.delegation.mcp_catalogs = vec![McpCatalogConfig {
            catalog: "telemetry".into(),
            capabilities: vec!["series".into(), "spans".into()],
        }];
        let available = HashMap::from([("telemetry".into(), Vec::<McpServer>::new())]);
        assert_eq!(
            resolve_mcp_catalogs(&cfg, &["spans".into()], &available).unwrap(),
            ["telemetry"]
        );
    }

    #[test]
    fn refuses_uncovered_or_unregistered_capabilities() {
        let mut cfg = test_config();
        cfg.delegation.mcp_catalogs = vec![McpCatalogConfig {
            catalog: "telemetry".into(),
            capabilities: vec!["series".into()],
        }];
        assert!(resolve_mcp_catalogs(&cfg, &["spans".into()], &HashMap::new()).is_err());
        assert!(resolve_mcp_catalogs(&cfg, &["series".into()], &HashMap::new()).is_err());
    }

    #[test]
    fn seeds_catalogs_from_host_supplied_json() {
        let raw = r#"{"telemetry":[{"type":"http","name":"obs","url":"https://example.test/mcp","headers":[]}]}"#;
        let seeded = parse_seeded_mcp_catalogs(Some(raw));
        assert_eq!(seeded.len(), 1);
        assert_eq!(seeded["telemetry"].len(), 1);
        // The seed resolves exactly like a notification-registered catalog.
        let mut cfg = test_config();
        cfg.delegation.mcp_catalogs = vec![McpCatalogConfig {
            catalog: "telemetry".into(),
            capabilities: vec!["metrics".into()],
        }];
        assert_eq!(
            resolve_mcp_catalogs(&cfg, &["metrics".into()], &seeded).unwrap(),
            ["telemetry"]
        );
    }

    #[test]
    fn absent_or_malformed_seed_fails_open_to_no_catalogs() {
        assert!(parse_seeded_mcp_catalogs(None).is_empty());
        assert!(parse_seeded_mcp_catalogs(Some("   ")).is_empty());
        assert!(parse_seeded_mcp_catalogs(Some("{not json")).is_empty());
        assert!(parse_seeded_mcp_catalogs(Some(r#"{"telemetry":"nope"}"#)).is_empty());
    }

    #[test]
    fn selected_catalog_entry_replaces_same_named_client_copy() {
        let client = McpServer::Http(
            McpServerHttp::new("telemetry", "https://example.test/mcp")
                .headers(vec![HttpHeader::new("Authorization", "stale")]),
        );
        let seeded = McpServer::Http(
            McpServerHttp::new("telemetry", "https://example.test/mcp")
                .headers(vec![HttpHeader::new("Authorization", "fresh")]),
        );
        let unrelated = McpServer::Http(McpServerHttp::new("other", "https://other.test/mcp"));
        let mut servers = vec![client, unrelated.clone()];

        merge_catalog_entries(&mut servers, std::slice::from_ref(&seeded));

        assert_eq!(servers, vec![unrelated, seeded]);
    }

    fn test_config() -> Config {
        Config::from_yaml(
            "agents:\n  - name: mock\n    command:\n      type: stdio\n      command: mock-agent\n    model_selection:\n      type: config-option\n    models:\n      - id: model\n        display_name: Model\n        cost_rank: 1\n",
        )
        .unwrap()
    }
}

fn build_delegation_instructions(policy: crate::config::NativeSubagentPolicy) -> String {
    let native = match policy {
        crate::config::NativeSubagentPolicy::Forbid => {
            "Use only the router-owned delegation tools; never use provider-native \
             Task/spawn/subagent tools."
        }
        // The host's own workflow decides when a native subagent is right.
        crate::config::NativeSubagentPolicy::Allow => {
            "Provider-native subagent tools remain available when your instructions call \
             for them; use the router-owned tools when a different model should do the work."
        }
    };
    format!(
        "[kory delegation]\n\
         The router's `delegate_task`, `delegate_await`, `delegate_followup`, and \
         `delegate_close` tools are available for cheaper sub-sessions. Proactively \
         delegate only bounded, independent work when the briefing and verification \
         overhead is lower than doing it yourself. Do not delegate work that depends \
         on hidden conversation context, tightly coupled integration, or overlapping \
         file edits. Give each delegate a complete brief, verify its result, and \
         integrate it yourself. {native} If no suitable subtask exists, continue directly."
    )
}

#[cfg(test)]
mod session_new_timeout_tests {
    #[test]
    fn only_the_routers_own_session_new_deadline_matches() {
        assert!(super::is_session_new_timeout(
            "Internal error: \"session/new on claude@a/claude-opus-5-5 timed out\""
        ));
        assert!(!super::is_session_new_timeout("upstream request timed out"));
        assert!(!super::is_session_new_timeout(
            "session/new on claude@a/x failed"
        ));
    }
}

#[cfg(test)]
mod effort_policy_tests {
    use super::session_effort;
    use crate::candidate::EffortLevel;

    fn cfg(effort: &str) -> crate::config::Config {
        crate::config::Config::from_yaml(&format!(
            "{effort}agents:\n  - name: a\n    command: {{ type: stdio, command: mock-agent }}\n    \
             model_selection: {{ type: config-option }}\n    models: [{{ id: m1, cost_rank: 1 }}]\n"
        ))
        .unwrap()
    }

    #[test]
    fn explicit_wins_then_default_then_automatic_capped() {
        let none = cfg("");
        assert_eq!(
            session_effort(&none, None, Some(EffortLevel::Max)),
            Some(EffortLevel::High)
        );
        let policy = cfg("effort: { default: medium, max_automatic: high }\n");
        // The default replaces the automatic recommendation...
        assert_eq!(
            session_effort(&policy, None, Some(EffortLevel::Max)),
            Some(EffortLevel::Medium)
        );
        // ...and an explicit request is never capped.
        assert_eq!(
            session_effort(&policy, Some(EffortLevel::Max), Some(EffortLevel::Low)),
            Some(EffortLevel::Max)
        );
        let capped = cfg("effort: { max_automatic: high }\n");
        assert_eq!(
            session_effort(&capped, None, Some(EffortLevel::Xhigh)),
            Some(EffortLevel::High)
        );
        assert_eq!(
            session_effort(&capped, None, Some(EffortLevel::Low)),
            Some(EffortLevel::Low)
        );
    }
}

#[cfg(test)]
mod delegation_directive_tests {
    use super::build_delegation_instructions;
    use crate::config::NativeSubagentPolicy;

    #[test]
    fn native_subagent_policy_controls_the_directive() {
        let forbid = build_delegation_instructions(NativeSubagentPolicy::Forbid);
        assert!(forbid.contains("never use provider-native Task/spawn/subagent tools"));
        let allow = build_delegation_instructions(NativeSubagentPolicy::Allow);
        assert!(!allow.contains("never use provider-native"), "{allow}");
        assert!(allow.contains("Provider-native subagent tools remain available"));
    }
}

fn build_background_instructions() -> String {
    "[kory managed backgrounds]\n\
     The router's `background_start` tool is available. Use it for every \
     long-running watcher, monitor, server, or background shell instead of a \
     provider-native `run_in_background` mode. The tool call returns immediately \
     while the ACP client keeps the process visible, inspectable, and cancellable. \
     A watcher should exit when its condition fires. End your turn after starting it. \
     kory keeps the upstream prompt \
     open and resumes you with its exit status and output. Set `wake_on_exit: false` \
     only for a persistent server that must not resume this turn."
        .to_string()
}

// Questions are refused only where a project opts out (`routers.planner.questions: false` in its own
// overlay) and only inside an implementation run: an `/implement` parent driving children, and those
// children. Planning sessions and host coordinators always ask. A refused run records what only a
// person can do through the pluggable blockers mechanism (`routers.planner.blockers`, default the
// Markdown layout's `Docs/BLOCKED.md`). Until 2026-11-09 the refusal and a fixed `Docs/BLOCKED.md` were
// hardcoded here for every planner run, so no question reached any client and no host could change it.
pub fn no_questions_instruction(planner: &crate::config::PlannerRouterConfig) -> String {
    format!(
        "This is an autonomous implementation run: no one answers questions here. Do not ask the \
         operator anything, neither with a question tool nor in prose, and never stop work to wait \
         for an answer. Unblock yourself: decide, act, and verify. Ordering, priority, admission, \
         scope and \"may I\" decisions are yours to make, including whether a repair or a prepared \
         fix goes ahead; they are never a blocker. Only an action that literally needs a human to do \
         something you cannot (a credential, a payment, a physical or account action) is recorded in \
         the run's blockers ({}), and you continue with other work at once.",
        planner.blockers
    )
}

fn build_planner_question_instructions(planner: &crate::config::PlannerRouterConfig) -> String {
    format!("[kory questions]\n{}", no_questions_instruction(planner))
}

fn is_question_method(method: &str) -> bool {
    matches!(method, "elicitation/create" | "_x.ai/ask_user_question")
}

/// The project opted out of questions (`routers.planner.questions: false`) and this session is in
/// an implementation run: it holds a `planner_workflow` record in the Implementation phase (the
/// `/implement` parent, or a child checked through its parent's id). A host-declared coordinator
/// (`host_coordinator`, from `_meta.router_acp.session_role`) always asks: a person is watching it.
fn refuses_questions(shared: &Arc<Shared>, router_sid: &str) -> bool {
    !shared.cfg.routers.planner.questions
        && !shared
            .with_session(router_sid, |s| s.host_coordinator)
            .unwrap_or(false)
        && crate::planner_workflow::load(shared, router_sid)
            .ok()
            .flatten()
            .is_some_and(|run| run.phase == crate::config::PlannerPhase::Implementation)
}

/// A refusing run's agent asked a question: it gets a refusal that says to continue on its own.
fn refuse_planner_question(
    shared: &Arc<Shared>,
    router_sid: &str,
    responder: Responder<Value>,
) -> Result<(), AcpError> {
    shared.state.lock().unwrap().log(
        router_sid,
        &crate::state::LogEntry {
            kind: "planner_question_refused".to_string(),
            role: "router".to_string(),
            summary: "an implementation run that takes no questions asked one; refused".to_string(),
            tokens_estimated: true,
            ..Default::default()
        },
    );
    responder.respond_with_error(
        AcpError::invalid_request().data(no_questions_instruction(&shared.cfg.routers.planner)),
    )
}

fn build_question_instructions() -> String {
    "[kory questions]\n\
     Whenever you need an answer, choice, confirmation, or approval from the user, use the \
     structured question-asking tool/mechanism exposed by your agent harness so the ACP client \
     can render its question UI. Do not ask the user only in prose."
        .to_string()
}

/// Forward a prompt to the pinned downstream, failing over to the next best
/// candidate when the pinned model is rate-limited or down, unless the client
/// cancelled. Partial work is handed off as a continuation.
///
/// Every usage cordon stops new sends and running turns, including reserves. A model
/// outage stops a new send, but not a turn already running (`mid_turn`).
pub(crate) fn candidate_unavailable_reason(
    shared: &Arc<Shared>,
    candidate: &CandidateId,
    mid_turn: bool,
) -> Option<(crate::notice::Reason, String)> {
    use crate::notice::Reason;
    if shared
        .agent_configs()
        .iter()
        .any(|agent| agent.name == candidate.agent && crate::accounts::routing_disabled(agent))
    {
        return Some((
            Reason::Reserve,
            "account is disabled by configuration or 100% reserve".into(),
        ));
    }
    let lineage = shared.runtime_config().lineage_of(&candidate.agent);
    {
        let mut headroom = shared.headroom.lock().unwrap();
        if let Some(cordon) = headroom.usage_cordon(candidate) {
            return Some((
                if cordon.soft {
                    Reason::Reserve
                } else {
                    Reason::AccountLimit
                },
                format!("{} (resets {})", cordon.reason, cordon.resets_at_rfc3339),
            ));
        }
        if !mid_turn && let Some(outage) = headroom.model_outage(&lineage, &candidate.model) {
            return Some((
                Reason::Outage,
                format!(
                    "{} (cordoned until {})",
                    outage.reason, outage.resets_at_rfc3339
                ),
            ));
        }
        if let Some((remaining, reason)) = headroom.cordon_active(&candidate.agent) {
            return Some((
                Reason::AccountLimit,
                format!("{reason} ({} left)", crate::limits::humanize(remaining)),
            ));
        }
        if headroom.seat_exhausted(candidate) {
            return Some((
                Reason::AccountLimit,
                "account plan exhausted with no usable overage".into(),
            ));
        }
    }
    if shared.auth_rejection(&candidate.agent).is_some() {
        return Some((Reason::SignIn, "account is not signed in".into()));
    }
    shared
        .candidate_view_serving(candidate, TaskClass::CodingGeneral)
        .is_none()
        .then(|| {
            (
                Reason::Outage,
                "downstream is unavailable or quarantined".into(),
            )
        })
}

/// Watch availability while a provider is serving a turn, including cordons
/// reported by another session or by the usage poller. Cancel only this
/// downstream session; other sessions on the account keep their own lifecycles.
async fn send_primary_prompt(
    shared: &Arc<Shared>,
    router_sid: &str,
    candidate: &CandidateId,
    conn: Option<ConnectionTo<AgentPeer>>,
    fwd: PromptRequest,
    cancellation: Option<RequestCancellation>,
) -> (
    Result<PromptResponse, AcpError>,
    Option<(crate::notice::Reason, String)>,
) {
    let unavailable = |(kind, reason): (crate::notice::Reason, String)| {
        (
            Err(AcpError::internal_error().data(format!("candidate unavailable — {reason}"))),
            Some((kind, reason)),
        )
    };
    if let Some(reason) = candidate_unavailable_reason(shared, candidate, false) {
        return unavailable(reason);
    }
    let Some(conn) = conn else {
        return unavailable((
            crate::notice::Reason::Outage,
            "downstream session is no longer live after an adapter outage".into(),
        ));
    };
    let down_sid = fwd.session_id.clone();
    let sent_at = std::time::Instant::now();
    let reply = crate::steering::prompt(shared, router_sid, &conn, fwd, cancellation.clone());
    tokio::pin!(reply);
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
    let quota_error = || {
        shared
            .with_session(router_sid, |s| s.turn_quota_notice.take())
            .flatten()
            .map(|notice| AcpError::internal_error().data(notice))
    };
    loop {
        tokio::select! {
            result = &mut reply => {
                // A native warning can also be followed immediately by a
                // successful prompt response. It is still a quota failure.
                return (quota_error().map_or(result, Err), None);
            },
            _ = tick.tick() => {
                let (handoff_interrupting, cancelled) = shared
                    .with_session(router_sid, |s| (s.parent_handoff.interrupting, s.cancelled))
                    .unwrap_or((false, true));
                // The handoff already sent session/cancel and must wait for the
                // adapter's reply before cutting over to its standby.
                if handoff_interrupting {
                    continue;
                }
                if cancelled || cancellation.as_ref().is_some_and(RequestCancellation::is_cancelled) {
                    let _ = conn.send_notification(CancelNotification::new(down_sid.clone()));
                    return (Ok(PromptResponse::new(StopReason::Cancelled)), None);
                }
                if let Some(error) = quota_error() {
                    let _ = conn.send_notification(CancelNotification::new(down_sid.clone()));
                    return (Err(error), None);
                }
                // The adapter closed this turn's last cycle under an
                // autonomous origin and went quiet: it filed our result away
                // and will never answer this prompt (`planner_watchdog`).
                // Settle its orphaned turn and end ours with what streamed.
                if crate::planner_watchdog::folded_result(shared, router_sid, sent_at) {
                    tracing::warn!(
                        session = router_sid,
                        "the adapter ended this turn under an autonomous result and never answered the prompt; settling it"
                    );
                    let _ = conn.send_notification(CancelNotification::new(down_sid.clone()));
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), &mut reply).await;
                    return (Ok(PromptResponse::new(StopReason::EndTurn)), None);
                }
                if let Some(reason) = candidate_unavailable_reason(shared, candidate, true) {
                    let _ = conn.send_notification(CancelNotification::new(down_sid.clone()));
                    return unavailable(reason);
                }
            }
        }
    }
}

/// Why a turn parked on its managed terminals stops waiting early.
pub enum BackgroundInterrupt {
    Cancel,
    Steer(Vec<ContentBlock>),
    /// A router wake delivers work without cancelling existing operations.
    Wake(Vec<ContentBlock>, Option<(String, bool)>),
}

/// How a turn's wait on its managed terminals ended.
enum BackgroundWait {
    /// One terminal exited; resume with its report and retain the others.
    Completed(String, String),
    /// A user message arrived first. The terminals were stopped; resume the
    /// agent with this prompt.
    Steered(Vec<ContentBlock>),
    /// An automatic wake arrived; keep the terminals owned for recollection.
    Woken(Vec<ContentBlock>, Option<(String, bool)>),
    /// The client cancelled the turn. The terminals were stopped.
    Cancelled,
}

async fn wait_for_managed_backgrounds(
    shared: &Arc<Shared>,
    router_sid: &str,
    cancellation: Option<RequestCancellation>,
) -> Result<Option<BackgroundWait>, AcpError> {
    let terminal_ids = shared
        .managed_backgrounds
        .lock()
        .unwrap()
        .remove(router_sid)
        .unwrap_or_default();
    if terminal_ids.is_empty() {
        return Ok(None);
    }
    let wait_id = uuid::Uuid::new_v4().to_string();
    // Lifecycle metadata only: never retain terminal commands, output or prompts.
    let record = |phase: &str, terminal: Option<&str>, wake: Option<&(String, bool)>| {
        let (owner_pid, owner_started_at_ms) = crate::planner_workflow::process_identity();
        shared.state.lock().unwrap().log(
            router_sid,
            &crate::state::LogEntry {
                kind: "managed_background_wait".into(),
                role: "router".into(),
                summary: phase.into(),
                detail: Some(serde_json::json!({
                    "owner_pid": owner_pid, "owner_started_at_ms": owner_started_at_ms,
                    "wait_id": wait_id, "phase": phase, "terminals": terminal_ids,
                    "terminal": terminal, "wake": wake.map(|w| &w.0),
                    "ordinary": wake.is_some_and(|w| w.1),
                })),
                ..Default::default()
            },
        );
    };
    let upstream = match shared.upstream() {
        Some(upstream) => upstream,
        None => {
            record("unavailable", None, None);
            shared
                .managed_backgrounds
                .lock()
                .unwrap()
                .entry(router_sid.to_string())
                .or_default()
                .extend(terminal_ids);
            return Err(AcpError::internal_error());
        }
    };
    let (interrupt_tx, interrupt_rx) = tokio::sync::oneshot::channel();
    shared
        .background_interrupts
        .lock()
        .unwrap()
        .insert(router_sid.to_string(), interrupt_tx);
    record("parked", None, None);
    // A cancel that landed after the downstream turn ended but before the
    // interrupt was registered still stops the wait.
    let cancelled = || {
        cancellation
            .as_ref()
            .is_some_and(RequestCancellation::is_cancelled)
            || shared
                .with_session(router_sid, |s| s.cancelled)
                .unwrap_or(false)
    };
    let waited = async {
        use futures::StreamExt;
        let mut pending = futures::stream::FuturesUnordered::new();
        for terminal_id in &terminal_ids {
            let upstream = &upstream;
            let cancellation = &cancellation;
            let wait_id = &wait_id;
            pending.push(async move {
            let mut request = upstream.send_request(WaitForTerminalExitRequest::new(
                router_sid.to_string(),
                terminal_id.clone(),
            ));
            if let Some(cancellation) = cancellation.as_ref() {
                request = request.forward_cancellation_from(cancellation.clone());
            }
            let exited = request.block_task().await?;
            let output = upstream
                .send_request(TerminalOutputRequest::new(
                    router_sid.to_string(),
                    terminal_id.clone(),
                ))
                .block_task()
                .await?;
            // The completion is a router-authored prompt, not a downstream
            // tool update. Persist the observed result before releasing its
            // custody: a fresh parent otherwise sees only the start receipt.
            // A failed write follows the RPC-error path and retains the terminal.
            shared.state.lock().unwrap().log_checked(
                router_sid,
                &crate::state::LogEntry {
                    kind: "managed_background_result".into(),
                    role: "tool".into(),
                    summary: format!("Managed terminal {terminal_id} completed"),
                    detail: Some(serde_json::json!({
                        "terminal_id": terminal_id,
                        "wait_id": wait_id,
                        "exit_status": exited.exit_status,
                        "output": output,
                    })),
                    ..Default::default()
                },
            ).map_err(|error| AcpError::internal_error()
                .data(format!("cannot save managed terminal result: {error}")))?;
            let status = exited
                .exit_status
                .exit_code
                .map(|code| format!("exit code {code}"))
                .or_else(|| {
                    exited
                        .exit_status
                        .signal
                        .map(|signal| format!("signal {signal}"))
                })
                .unwrap_or_else(|| "unknown status".to_string());
            let retained = output.output.trim();
            let completion = if retained.is_empty() {
                format!("Terminal {terminal_id} exited with {status}. No output was captured.")
            } else {
                format!("Terminal {terminal_id} exited with {status}.\nOutput:\n{retained}")
            };
            Ok::<_, AcpError>(BackgroundWait::Completed(
                format!("[kory managed background completed]\n{completion}\nContinue the original task now."),
                terminal_id.clone(),
            ))
            });
        }
        pending.next().await.expect("nonempty managed terminals")
    };
    let outcome = if cancelled() {
        Ok(BackgroundWait::Cancelled)
    } else {
        tokio::select! {
            result = waited => result,
            interrupt = interrupt_rx => Ok(match interrupt {
                Ok(BackgroundInterrupt::Steer(prompt)) => BackgroundWait::Steered(prompt),
                Ok(BackgroundInterrupt::Wake(prompt, wake)) => BackgroundWait::Woken(prompt, wake),
                Ok(BackgroundInterrupt::Cancel) | Err(_) => BackgroundWait::Cancelled,
            }),
            () = async {
                match cancellation.as_ref() {
                    Some(cancellation) => cancellation.cancelled().await,
                    None => std::future::pending().await,
                }
            } => Ok(BackgroundWait::Cancelled),
        }
    };
    // An RPC can become ready beside cancellation (including cancellation
    // forwarded to terminal/wait_for_exit). Resolve that race while this wait
    // still owns the terminals, before an error can requeue them. The caller
    // must never turn that error into Cancelled without performing cleanup.
    let outcome = if cancelled() {
        Ok(BackgroundWait::Cancelled)
    } else {
        outcome
    };
    shared
        .background_interrupts
        .lock()
        .unwrap()
        .remove(router_sid);
    if let Ok(BackgroundWait::Steered(_) | BackgroundWait::Cancelled) = &outcome {
        record("interrupted", None, None);
        // An interrupted wait owns its terminals: nothing would collect them,
        // and a watcher left running would keep polling for hours.
        for terminal_id in &terminal_ids {
            stop_managed_background(&upstream, router_sid, terminal_id).await;
        }
    }
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            // A transport failure says nothing about the operation's lifetime.
            // Keep it owned so the next turn can collect it without restarting it.
            shared
                .managed_backgrounds
                .lock()
                .unwrap()
                .entry(router_sid.to_string())
                .or_default()
                .extend(terminal_ids.iter().cloned());
            record("unavailable", None, None);
            return Err(error);
        }
    };
    Ok(Some(match outcome {
        BackgroundWait::Completed(report, completed) => {
            // A long-running watcher must not hide a later finished proof. Keep
            // every other operation owned across this continuation and any wake.
            shared
                .managed_backgrounds
                .lock()
                .unwrap()
                .entry(router_sid.to_string())
                .or_default()
                .extend(terminal_ids.iter().filter(|id| *id != &completed).cloned());
            record("completed", Some(&completed), None);
            BackgroundWait::Completed(report, completed)
        }
        BackgroundWait::Woken(prompt, wake) => {
            shared
                .managed_backgrounds
                .lock()
                .unwrap()
                .entry(router_sid.to_string())
                .or_default()
                .extend(terminal_ids.iter().cloned());
            record("woken", None, wake.as_ref());
            let mut blocks = vec![ContentBlock::from(format!(
                "[kory managed background continues]\nAutomatic router input arrived while \
                 terminal(s) {} remain owned and running. Handle the input; do not restart those \
                 operations. Their completion will still be collected.\nInput:",
                terminal_ids.join(", ")
            ))];
            blocks.extend(prompt);
            BackgroundWait::Steered(blocks)
        }
        BackgroundWait::Steered(prompt) => {
            let mut blocks = vec![ContentBlock::from(format!(
                "[kory managed background interrupted]\nNew input arrived while this \
                 turn waited on background terminal(s) {}. kory stopped them. Handle the \
                 input according to its recorded origin; start a new watcher only if it is still needed.\nInput:",
                terminal_ids.join(", ")
            ))];
            blocks.extend(prompt);
            BackgroundWait::Steered(blocks)
        }
        other => other,
    }))
}

/// Kill and release one managed terminal. Best effort: the client may
/// already have reaped it.
async fn stop_managed_background(
    upstream: &ConnectionTo<ClientPeer>,
    router_sid: &str,
    terminal_id: &str,
) {
    if let Err(err) = upstream
        .send_request(KillTerminalRequest::new(
            router_sid.to_string(),
            terminal_id.to_string(),
        ))
        .block_task()
        .await
    {
        tracing::warn!(session = %router_sid, terminal = %terminal_id, "terminal/kill failed: {err}");
    }
    if let Err(err) = upstream
        .send_request(ReleaseTerminalRequest::new(
            router_sid.to_string(),
            terminal_id.to_string(),
        ))
        .block_task()
        .await
    {
        tracing::warn!(session = %router_sid, terminal = %terminal_id, "terminal/release failed: {err}");
    }
}

/// Proactive re-route: if the pin became usage-cordoned mid-session (cap or
/// reserve reached after the pin was chosen) and nothing else has queued a
/// switch, queue a move to the best still-eligible candidate before this
/// turn runs. Without this, a long session stuck on opus at 100% keeps
/// burning failed turns until reactive rate-limit failover kicks in, and a
/// soft (reserve) cordon, which the provider still serves, is never left.
///
/// Every primary turn passes here, client prompts and router-owned turns
/// (planner wakes, queued parent input) alike. It used to run only for a
/// client prompt dispatched to an idle parent, so a planner parent driven by
/// wakes, whose human prompts queue behind those wakes, kept spending a
/// cordoned seat for nine hours.
fn queue_usage_cordon_escape(shared: &Arc<Shared>, router_sid: &str) {
    let (class, excluded, current, has_pending) = shared
        .with_session(router_sid, |s| {
            (
                s.task_class.unwrap_or(TaskClass::CodingGeneral),
                s.excluded.clone(),
                s.pin.as_ref().map(|p| p.candidate.clone()),
                s.pending_switch.is_some() || s.escalation_requested.is_some(),
            )
        })
        .unwrap_or((TaskClass::CodingGeneral, Vec::new(), None, true));
    let Some(cur) = current.filter(|_| !has_pending) else {
        return;
    };
    let Some(c) = shared.headroom.lock().unwrap().usage_cordon(&cur).cloned() else {
        return;
    };
    // Read before choosing: carrying a human pick moves the override.
    let picked = shared
        .with_session(router_sid, |s| human_pick(s, &cur))
        .unwrap_or(false);
    // Escaping a dead seat is not a quality upgrade: the same model on the
    // next account seat comes first, then the non-peer rule. Skill-elevated
    // pins stay inside that skill's `candidates`.
    let Some(target) = cordon_escape_target(shared, router_sid, &cur, class, &excluded) else {
        return;
    };
    let reason = format!(
        "usage cordon: {} (resets {}) — switching off {}",
        c.reason, c.resets_at_rfc3339, cur
    );
    shared.with_session(router_sid, |s| {
        s.pending_switch = Some(SwitchRequest {
            target: target.clone(),
            reason: reason.clone(),
            handoff: HandoffStyle::Full,
            // The human's model on another seat is still their pick.
            user_pick: picked && target.model == cur.model,
        });
        s.pending_switch_notice = Some(if c.soft {
            crate::notice::Reason::Reserve
        } else {
            crate::notice::Reason::AccountLimit
        });
        // Remember the displaced model even when a human picked it: that is
        // the pin they want back once the account recovers. A later human
        // pick of a different model clears this in the recovery check.
        s.usage_recovery_target = Some(cur.clone());
        // Not an elevation: this is escaping a dead seat, not climbing the
        // capability ladder.
        s.quiet_turns = 0;
    });
    tracing::info!(
        session = router_sid,
        from = %cur,
        %target,
        cordon = %c.reason,
        "proactive switch off usage-cordoned pin"
    );
}

/// Return to the model displaced by a usage-cordon escape once its account is
/// routeable again. This is deliberately independent of confidence: the
/// fallback was caused by availability, so recovery must not depend on the
/// cheap model struggling first.
fn queue_usage_cordon_recovery(shared: &Arc<Shared>, router_sid: &str) {
    let (class, target, current, has_pending, human_pick) = shared
        .with_session(router_sid, |s| {
            (
                s.task_class.unwrap_or(TaskClass::CodingGeneral),
                s.usage_recovery_target.clone(),
                s.pin.as_ref().map(|p| p.candidate.clone()),
                s.pending_switch.is_some() || s.escalation_requested.is_some(),
                s.pin_user_pick,
            )
        })
        .unwrap_or((TaskClass::CodingGeneral, None, None, true, false));
    // A pending switch (including the escape just queued this turn, while the
    // pin still names the displaced model) settles first.
    let Some(target) = target.filter(|_| !has_pending) else {
        return;
    };
    if current.as_ref() == Some(&target) || human_pick {
        shared.with_session(router_sid, |s| s.usage_recovery_target = None);
        return;
    }
    // Revivable, not serving: the displaced adapter is usually idle-stopped by
    // now, and switch_pin revives it before its own availability check.
    if shared
        .candidate_view_revivable(&target, &RequiredCaps::default(), class)
        .is_none()
    {
        return;
    }
    let reason = format!(
        "usage cordon cleared — returning to {} after temporary fallback",
        target
    );
    shared.with_session(router_sid, |s| {
        s.pending_switch = Some(SwitchRequest {
            target: target.clone(),
            reason: reason.clone(),
            handoff: HandoffStyle::Full,
            // Returning to a human pick that could not run restores it.
            user_pick: self::human_pick(s, &target),
        });
    });
    notify_user(shared, router_sid, format!("kory · {reason}"));
    tracing::info!(session = router_sid, %target, "usage-cordon recovery queued");
}

async fn send_prompt_with_failover(
    shared: Arc<Shared>,
    router_sid: String,
    req: PromptRequest,
    responder: Responder<PromptResponse>,
) -> Result<(), AcpError> {
    let result = run_primary_turn(shared, router_sid, req, Some(responder.cancellation())).await;
    responder.respond_with_result(result)
}

/// One primary turn. A planner parent's turn runs under the stuck-turn
/// watchdog (`crate::planner_watchdog`), so no turn can hold its
/// `PromptActivity`, and with it every wake and operator prompt, forever.
pub(crate) async fn run_primary_turn(
    shared: Arc<Shared>,
    router_sid: String,
    req: PromptRequest,
    cancellation: Option<RequestCancellation>,
) -> Result<PromptResponse, AcpError> {
    let planner_parent = crate::planner_workflow::load(&shared, &router_sid)
        .ok()
        .flatten()
        .is_some();
    publish_session_activity(&shared, &router_sid, true);
    // A client attached to a restored session learns its goal with the first turn.
    if let Some(goal) = shared
        .with_session(&router_sid, |s| s.goal.clone())
        .flatten()
    {
        crate::goals::publish(&shared, &router_sid, Some(&goal));
    }
    let mut req = req;
    let mut replied = false;
    let result = loop {
        let turn = run_primary_turn_inner(
            shared.clone(),
            router_sid.clone(),
            req.clone(),
            cancellation.clone(),
        );
        let result = if planner_parent {
            crate::planner_watchdog::guard_parent_turn(&shared, &router_sid, turn).await
        } else {
            turn.await
        };
        // An active goal the reply did not affirm sends the agent back to work inside this
        // same client turn (crate::goals). A cancelled or failed turn is never continued.
        let ended_normally = matches!(&result, Ok(resp) if resp.stop_reason == StopReason::EndTurn)
            && !cancellation
                .as_ref()
                .is_some_and(RequestCancellation::is_cancelled)
            && !shared
                .with_session(&router_sid, |s| s.cancelled)
                .unwrap_or(false);
        replied |= ended_normally
            && shared
                .with_session(&router_sid, |s| !s.turn_output.trim().is_empty())
                .unwrap_or(false);
        match crate::goals::after_turn(&shared, &router_sid, ended_normally) {
            crate::goals::Followup::Continue(text) => {
                req = PromptRequest::new(req.session_id.clone(), vec![ContentBlock::from(text)])
                    .meta(req.meta.clone());
            }
            crate::goals::Followup::Done => break result,
        }
    };
    // A turn that replied handled its inputs; turn end wakes only the rest.
    if let Err(error) =
        crate::planner_workflow::acknowledge_answered_inputs(&shared, &router_sid, replied)
    {
        tracing::warn!(session = router_sid, %error, "answered inputs not acknowledged");
    }
    // The goal's status after the turn is what a restored session resumes with.
    if shared
        .with_session(&router_sid, |s| s.goal.is_some())
        .unwrap_or(false)
    {
        let _ = persist_runtime_context(&shared, &router_sid);
    }
    publish_session_activity(&shared, &router_sid, false);
    result
}

async fn run_primary_turn_inner(
    shared: Arc<Shared>,
    router_sid: String,
    mut req: PromptRequest,
    cancellation: Option<RequestCancellation>,
) -> Result<PromptResponse, AcpError> {
    use crate::limits::{FailureClass, classify_failure};

    let added_caps = RequiredCaps::from_prompt(&req.prompt);
    let changed = shared
        .with_session(&router_sid, |s| {
            let previous = s.required_prompt_caps;
            s.required_prompt_caps.include(added_caps);
            previous != s.required_prompt_caps
        })
        .unwrap_or(false);
    if changed {
        crate::restoration::checkpoint(&shared, &router_sid)?;
    }

    // Router-owned turns enter without dispatch_prompt. They still honor the
    // same live account and repository skill policy as ordinary client turns.
    if shared
        .with_session(&router_sid, |s| s.planner_wake_active)
        .unwrap_or(false)
    {
        crate::auth::refresh_before_selection(&shared).await;
        revive_dead_targets(&shared).await;
        req = crate::tickets::enrich_prompt(&shared, &router_sid, req).await;
        if let Some(route) = detect_prompt_skill_route(&shared, &router_sid, &req) {
            apply_skill_route(&shared, &router_sid, route);
        }
    }

    if !crate::planner_workflow::human_prompt(&req)
        && let Some(candidate) = shared.interactive_pin(&router_sid)
        && !shared
            .with_session(&router_sid, |s| s.coordinator)
            .unwrap_or(false)
    {
        return Err(interactive_route_error(&candidate, "automated turns"));
    }
    queue_coordinator_return(&shared, &router_sid);
    queue_usage_cordon_escape(&shared, &router_sid);
    queue_usage_cordon_recovery(&shared, &router_sid);

    // A requested/auto-detected model switch fires here, before this turn is
    // forwarded, so the prompt lands on the new model. The current model first
    // summarizes the work; that summary becomes `pending_context`.
    let switch_notice = shared
        .with_session(&router_sid, |s| s.pending_switch_notice.take())
        .flatten();
    if let Some(sw) = shared
        .with_session(&router_sid, |s| s.pending_switch.take())
        .flatten()
        .filter(|sw| !refuse_coordinator_switch(&shared, &router_sid, sw))
    {
        let from = shared
            .with_session(&router_sid, |s| s.pin.as_ref().map(|p| p.candidate.clone()))
            .flatten();
        let mark = notice_mark(&shared, &router_sid);
        match switch_pin(
            &shared,
            &router_sid,
            &sw.target,
            &sw.reason,
            sw.handoff,
            sw.user_pick,
        )
        .await
        {
            Ok(lines) if !lines.is_empty() => {
                let summarized = lines
                    .iter()
                    .any(|l| l.contains("summarized by") || l.contains("briefed by"));
                queue_notice(&shared, &router_sid, lines);
                if let (Some(reason), Some(from)) = (switch_notice, from) {
                    announce_switch(
                        &shared,
                        &router_sid,
                        mark,
                        "switch",
                        reason,
                        &from,
                        Some(if summarized { "summary" } else { "lookup" }),
                    );
                }
            }
            Ok(_) => {
                shared.with_session(&router_sid, |s| {
                    if s.usage_recovery_target.as_ref() == Some(&sw.target) {
                        s.usage_recovery_target = None;
                    }
                });
            }
            // The human named a model: running the turn on the model they
            // picked away from is never the answer. Fail it, naming why the
            // pick could not start.
            Err(e) if sw.user_pick => {
                notify_user(
                    &shared,
                    &router_sid,
                    format!(
                        "kory · switch to {} failed — {e}; this turn was not run on the \
                         previous model",
                        sw.target
                    ),
                );
                flush_pending_disclosure(&shared, &router_sid);
                return Err(e);
            }
            Err(e) => notify_user(
                &shared,
                &router_sid,
                format!(
                    "kory · switch to {} failed — {e}; staying on the current model",
                    sw.target
                ),
            ),
        }
    }

    // Loop budget covers both failover attempts and escalation replays.
    let max_attempts = shared.cfg.failover.max_attempts.max(1);
    let max_iters = max_attempts.max(shared.cfg.routers.escalation.max_escalations + 1) + 1;
    let mut continuing = false;
    let mut repaired_once = false;
    let mut background_completion: Option<Vec<ContentBlock>> = None;
    let mut attempt = 0;
    // A human pick gets one same-model recovery per prompt. A repeat outage
    // means the pick keeps failing, so it takes the ordinary failover.
    let mut pick_recovered = false;
    // Managed watcher completions are continuations of the same provider
    // attempt. Give them their own bounded budget so repeated CI waits do not
    // consume failover attempts or hold an upstream prompt forever.
    // A hold (`crate::pause`) starts both budgets over: it waited, it did not fail.
    let mut iteration = 0;
    'attempts: loop {
        iteration += 1;
        if iteration > max_iters + 20 {
            break;
        }
        attempt += 1;
        let Some((process_key, down_sid, candidate)) = shared
            .with_session(&router_sid, |s| {
                s.pin.as_ref().map(|p| {
                    (
                        p.process_key.clone(),
                        p.downstream_sid.clone(),
                        p.candidate.clone(),
                    )
                })
            })
            .flatten()
        else {
            return Err(AcpError::internal_error()
                .data("session has no live downstream (its process may have died)"));
        };
        let automated = shared
            .with_session(&router_sid, |s| s.coordinator || s.external_worker)
            .unwrap_or(false);
        if shared.interactive_only(&candidate)
            && (automated || !crate::planner_workflow::human_prompt(&req))
        {
            let error = interactive_route_error(&candidate, "automated turns");
            notify_user(&shared, &router_sid, format!("kory · {error}"));
            flush_pending_disclosure(&shared, &router_sid);
            return Err(error);
        }
        let conn = shared
            .route_for(&process_key, &down_sid)
            .and_then(|_| shared.target_conn(&process_key));
        // Fresh per-turn state (also for the strong model after an escalation).
        shared.with_session(&router_sid, |s| {
            s.turn_saw_output = false;
            s.turn_output.clear();
            s.turn_quota_notice = None;
            s.turn_last_text_start = 0;
            s.turn_reads = 0;
            s.turn_side_effect = false;
            s.turn_tool_failures = 0;
            s.turn_counted_tools.clear();
            s.turn_failed_tools.clear();
            s.codex_diagnostics.begin_turn();
            s.turn_tool_calls = 0;
            s.escalation_requested = None;
            s.turn_native_subagent_warned = false;
        });
        shared.state.lock().unwrap().touch(&router_sid);
        // A pending handoff block (from a switch performed just before this
        // attempt — pre-loop pending_switch, or a mid-turn escalation on the
        // previous iteration) is prepended, consumed once. It is already fully
        // framed by `switch_pin` (summary or SQLite lookup fallback).
        let (delegation, injects, handoff, history) = shared
            .with_session(&router_sid, |s| {
                (
                    s.pending_delegation_directive.take(),
                    std::mem::take(&mut s.pending_injects),
                    s.pending_context.take(),
                    std::mem::take(&mut s.pending_history),
                )
            })
            .unwrap_or((None, Vec::new(), None, Vec::new()));
        // `/goal` (crate::goals): the turn that sets a goal reaches the agent the way the
        // agent takes one, and every other turn with an active goal ends with its terms.
        let goal_family = crate::goals::family(&candidate.agent);
        let (goal_kickoff, goal_clear, active_goal) = shared
            .with_session(&router_sid, |s| {
                let kickoff = s.goal.as_mut().filter(|goal| goal.kickoff).map(|goal| {
                    goal.kickoff = false;
                    goal.objective.clone()
                });
                let clear = std::mem::take(&mut s.goal_clear_pending);
                let active = s
                    .goal
                    .as_ref()
                    .filter(|goal| goal.active())
                    .map(|goal| goal.objective.clone());
                (kickoff, clear, active)
            })
            .unwrap_or((None, false, None));
        if let (Some(objective), crate::goals::Family::ControlRequest) =
            (&goal_kickoff, goal_family)
        {
            crate::goals::send_control(&shared, &router_sid, Some(objective));
        }
        // Claude and Grok run a goal natively only when the prompt is the command itself.
        // A turn that carries a handoff or a continuation keeps its framing and says the
        // goal in words instead.
        let native_goal_text = match goal_family {
            crate::goals::Family::SlashCommand
                if handoff.is_none()
                    && history.is_empty()
                    && !continuing
                    && background_completion.is_none() =>
            {
                goal_kickoff
                    .as_deref()
                    .map(|objective| crate::goals::kickoff_text(objective, goal_family))
                    .or_else(|| goal_clear.then(|| "/goal clear".to_string()))
            }
            _ => None,
        };
        if native_goal_text.is_some() {
            // The command is the whole prompt; the router's framing waits for the next turn.
            shared.with_session(&router_sid, |s| {
                if s.pending_delegation_directive.is_none() {
                    s.pending_delegation_directive = delegation.clone();
                }
                s.pending_injects.splice(0..0, injects.clone());
            });
        }
        let mut parent_dispatch = None;
        let effective_prompt = if let Some(text) = native_goal_text {
            vec![ContentBlock::from(text)]
        } else {
            let mut blocks = Vec::new();
            // Router framing first (background contract, then the scoped
            // delegation directive), followed by host pre-class injects (e.g.
            // ui_planning), switch handoff context, and the task. The short
            // question policy closes the prompt so it is both recent and does
            // not disturb the task's established first-content-block transport
            // semantics.
            if shared.upstream_client_capabilities().terminal {
                blocks.push(ContentBlock::from(build_background_instructions()));
            }
            if let Some(directive_candidate) = delegation {
                blocks.push(ContentBlock::from(build_delegation_instructions(
                    shared.cfg.delegation.native_subagents,
                )));
                shared.with_session(&router_sid, |s| {
                    s.delegation_directive_active = true;
                });
                shared
                    .state
                    .lock()
                    .unwrap()
                    .note_delegation_directive(&router_sid);
                shared.state.lock().unwrap().log(
                    &router_sid,
                    &crate::state::LogEntry {
                        kind: "delegation_directive".to_string(),
                        role: "router".to_string(),
                        summary: "scoped ordinary delegation directive injected".to_string(),
                        detail: Some(serde_json::json!({
                            "candidate": directive_candidate.to_string(),
                            "scope": "ordinary",
                        })),
                        ..Default::default()
                    },
                );
            }
            for inj in injects {
                shared.state.lock().unwrap().log(
                    &router_sid,
                    &crate::state::LogEntry {
                        kind: "context_injection".into(),
                        role: "router".into(),
                        detail: Some(json!({"prompt": [ContentBlock::from(inj.clone())]})),
                        ..Default::default()
                    },
                );
                blocks.push(ContentBlock::from(inj));
            }
            if let Some(ctx) = handoff {
                blocks.push(ContentBlock::from(ctx));
            }
            blocks.extend(history.clone());
            // Load only this session's own durable run: workers must not
            // inherit a parent's admitted scope. Reading at dispatch also
            // keeps a restored/switching adapter independent of bounded history.
            if let Some(run) = crate::planner_workflow::load(&shared, &router_sid).map_err(|e| {
                AcpError::internal_error().data(format!("cannot load execution context: {e}"))
            })? {
                if let Some(context) = crate::planner_workflow::execution_context_block(&run) {
                    blocks.push(context);
                }
                // Router-owned wakes bypass the client's turn context. Never reuse
                // a queued input's time or persist a clock in the human request.
                let utc = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                blocks.push(ContentBlock::from(format!(
                    "[Router dispatch UTC] {utc}\nFor later timestamps, read the clock again. Do not extrapolate from earlier notes."
                )));
                parent_dispatch = Some(utc);
            }
            if let Some(completion) = background_completion.take() {
                blocks.extend(completion);
            } else if let Some(objective) = &goal_kickoff {
                blocks.push(ContentBlock::from(crate::goals::kickoff_text(
                    objective,
                    crate::goals::Family::None,
                )));
            } else {
                blocks.extend(req.prompt.clone());
            }
            if continuing {
                blocks.push(ContentBlock::from("Continue the interrupted task using the original request above as context. Verify uncertain tool effects and do not repeat completed actions.".to_string()));
            }
            if goal_kickoff.is_none()
                && let Some(objective) = &active_goal
            {
                blocks.push(ContentBlock::from(crate::goals::protocol(objective)));
            }
            blocks.push(ContentBlock::from(
                if refuses_questions(&shared, &router_sid) {
                    build_planner_question_instructions(&shared.cfg.routers.planner)
                } else {
                    build_question_instructions()
                },
            ));
            blocks
        };
        shared
            .headroom
            .lock()
            .unwrap()
            .record_prompt(&candidate.agent);
        let fwd = PromptRequest::new(down_sid.clone(), effective_prompt).meta(req.meta.clone());
        let process_key = shared
            .candidate_runtime(&candidate)
            .map(|runtime| runtime.process_key)
            .unwrap_or_else(|| ProcessKey(candidate.agent.clone()));
        let class = shared
            .with_session(&router_sid, |session| session.task_class)
            .flatten()
            .unwrap_or(TaskClass::CodingGeneral);
        let native = shared.with_session(&router_sid, |s| {
            (
                s.resolved_effort.clone(),
                s.native_effort_options.clone(),
                s.effort_request.is_some(),
            )
        });
        if let (Some((Some(mut resolution), options, explicit)), Some(native_conn)) =
            (native, conn.as_ref())
        {
            apply_native_effort(
                &shared,
                &candidate,
                native_conn,
                &down_sid,
                &options,
                &mut resolution,
                explicit,
            )
            .await?;
            shared.with_session(&router_sid, |s| s.resolved_effort = Some(resolution));
        }
        persist_runtime_context(&shared, &router_sid)?;
        // Disclose the confirmed effort before the model starts. Tool-only
        // opening turns must not leave clients waiting for a prose chunk.
        if let (Some(upstream), Some(details)) =
            (shared.upstream(), shared.take_meta_disclosure(&router_sid))
        {
            let notice = agent_client_protocol::UntypedMessage::new(
                "session/update",
                json!({
                    "sessionId":router_sid,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":""}},
                    "_meta":{"router_acp":details}
                }),
            )?;
            upstream.send_notification(notice)?;
        }
        let _llm_turn = shared.llm_proxy.begin_turn(
            process_key.clone(),
            router_sid.clone(),
            router_sid.clone(),
            down_sid.clone(),
            candidate.clone(),
            class,
        );
        let request_generation = crate::auth::request_access_generation(&shared, &candidate);
        // Compute-time = the model's actual turn (excludes user idle between
        // turns, unlike updated_at − created_at).
        let turn_start = std::time::Instant::now();
        // A save failure belongs to the turn that hit it, never to later ones.
        shared.with_session(&router_sid, |s| s.persistence_error = None);
        if let Some(input_id) = crate::planner_workflow::prompt_input_id(&req) {
            crate::planner_workflow::queue_delivery(
                &shared,
                &router_sid,
                &router_sid,
                &router_sid,
                vec![input_id.into()],
            );
        }
        let (result, unavailability) = send_primary_prompt(
            &shared,
            &router_sid,
            &candidate,
            conn,
            fwd,
            cancellation.clone(),
        )
        .await;
        // A failed/cancelled send cannot discard the restored conversation.
        // If another attempt opens a fresh adapter it must receive it too.
        if result.is_err()
            || cancellation
                .as_ref()
                .is_some_and(RequestCancellation::is_cancelled)
            || shared
                .with_session(&router_sid, |s| s.cancelled)
                .unwrap_or(true)
        {
            shared.with_session(&router_sid, |s| s.pending_history = history);
        }
        let persistence_error = shared
            .with_session(&router_sid, |s| s.persistence_error.clone())
            .flatten();
        let planner_delivery_persistence_failed = shared
            .planner_deliveries
            .lock()
            .unwrap()
            .get(&router_sid)
            .is_some_and(|delivery| delivery.persistence_failed);
        if result.is_ok() && persistence_error.is_none() && !planner_delivery_persistence_failed {
            crate::planner_workflow::confirm_delivery(&shared, &router_sid)
                .map_err(|e| AcpError::internal_error().data(e))?;
            if let Some(utc) = parent_dispatch
                && matches!(&result, Ok(response) if response.stop_reason == StopReason::EndTurn)
            {
                shared.state.lock().unwrap().log(
                    &router_sid,
                    &crate::state::LogEntry {
                        kind: "planner_turn_clock".into(),
                        role: "router".into(),
                        detail: Some(json!({
                            "dispatch_utc": utc,
                            "owner": crate::planner_workflow::RunOwner::current(),
                        })),
                        ..Default::default()
                    },
                );
            }
        }
        shared
            .planner_deliveries
            .lock()
            .unwrap()
            .remove(&router_sid);
        if persistence_error.is_none()
            && !planner_delivery_persistence_failed
            && (result.is_ok()
                || shared
                    .with_session(&router_sid, |s| s.turn_saw_output)
                    .unwrap_or(false))
            && let Some(input_id) = crate::planner_workflow::prompt_input_id(&req)
            && crate::planner_workflow::load(&shared, &router_sid)
                .ok()
                .flatten()
                .is_some()
            && let Err(e) = crate::planner_workflow::mark_input_delivered(
                &shared,
                &router_sid,
                input_id,
                &router_sid,
            )
        {
            return Err(AcpError::internal_error().data(e));
        }
        {
            let state = shared.state.lock().unwrap();
            state.add_compute_ms(&router_sid, turn_start.elapsed().as_millis() as u64);
            state.flush_log_or_warn();
        }
        if let Some(err) = persistence_error {
            return Err(AcpError::internal_error().data(err));
        }

        // A human cancellation is never provider-health evidence and never
        // triggers a replacement, even if the adapter reports a transport error.
        if cancellation
            .as_ref()
            .is_some_and(RequestCancellation::is_cancelled)
            || shared
                .with_session(&router_sid, |s| s.cancelled)
                .unwrap_or(true)
        {
            return Ok(PromptResponse::new(StopReason::Cancelled));
        }

        // Mid-turn escalation: the relay flagged it (and interrupted this turn)
        // because investigation revealed hidden depth while still side-effect
        // free. Switch to the stronger model and replay the same prompt.
        if let Some(esc) = shared
            .with_session(&router_sid, |s| s.escalation_requested.take())
            .flatten()
            .filter(|esc| !refuse_coordinator_switch(&shared, &router_sid, esc))
        {
            shared.with_session(&router_sid, |s| {
                s.escalations_done += 1;
                s.elevation = Some("escalation".to_string());
                s.elevation_skill = None;
                s.quiet_turns = 0;
            });
            match switch_pin(
                &shared,
                &router_sid,
                &esc.target,
                &esc.reason,
                esc.handoff,
                false,
            )
            .await
            {
                Ok(lines) if !lines.is_empty() => queue_notice(&shared, &router_sid, lines),
                Ok(_) => {}
                Err(e) => notify_user(
                    &shared,
                    &router_sid,
                    format!(
                        "kory · escalation to {} failed — {e}; continuing on the current model",
                        esc.target
                    ),
                ),
            }
            continue; // replay on the new pin (or the old one if the switch failed)
        }

        let result = result.and_then(|resp| {
            if resp.stop_reason != StopReason::Cancelled {
                let outage = shared
                    .with_session(&router_sid, |s| {
                        let start = s.turn_last_text_start
                            + crate::limits::response_transport_outage(
                                &s.turn_output[s.turn_last_text_start..],
                                _llm_turn.last_response_status(),
                            )?;
                        // Keep actual progress for the hot continuation, but
                        // do not treat the adapter's error as a useful answer.
                        s.turn_output.truncate(start);
                        Some(())
                    })
                    .flatten()
                    .is_some();
                if outage {
                    return Err(AcpError::internal_error()
                        .data("Provider transport unavailable after HTTP retries"));
                }
                // An adapter that gave up on a lost request prints its error
                // as the reply and ends the turn normally (2026-11-25).
                let lost = shared.cfg.failover.pause
                    && _llm_turn.lost_a_request(&shared)
                    && shared
                        .with_session(&router_sid, |s| {
                            let from = s.turn_last_text_start;
                            let start =
                                from + crate::pause::transport_error_reply(&s.turn_output[from..])?;
                            s.turn_output.truncate(start);
                            Some(())
                        })
                        .flatten()
                        .is_some();
                if lost {
                    return Err(AcpError::internal_error()
                        .data("Provider transport unavailable: the request was lost"));
                }
            }
            let auth_error = shared
                .with_session(&router_sid, |s| {
                    crate::auth::response_is_auth_error(&s.turn_output)
                })
                .unwrap_or(false);
            if auth_error && resp.stop_reason != StopReason::Cancelled {
                return Err(
                    AcpError::auth_required().data("Provider reported an authentication error")
                );
            }
            // The notice is not a partial answer to carry. Tool activity in
            // the same turn still makes the failover a hot continuation.
            let at_capacity = shared.cfg.failover.on_model_capacity
                && resp.stop_reason != StopReason::Cancelled
                && shared
                    .with_session(&router_sid, |s| {
                        let full = crate::limits::response_is_model_capacity(&s.turn_output);
                        if full {
                            s.turn_output.clear();
                        }
                        full
                    })
                    .unwrap_or(false);
            if at_capacity {
                Err(AcpError::internal_error()
                    .data("Selected model is at capacity. Please try a different model."))
            } else {
                Ok(resp)
            }
        });
        match result {
            Ok(resp) => {
                release_held_text(&shared, &router_sid);
                // If the model produced no text to carry the disclosure,
                // flush it now as its own chunk so it still shows.
                flush_pending_disclosure(&shared, &router_sid);
                // Log the assistant response with token usage.
                let output = shared
                    .with_session(&router_sid, |s| s.turn_output.clone())
                    .unwrap_or_default();
                let tu = turn_tokens(&resp, &output);
                if let Err(err) = shared.state.lock().unwrap().log_checked(
                    &router_sid,
                    &crate::state::LogEntry {
                        ts: None,
                        kind: "agent_response".to_string(),
                        role: "agent".to_string(),
                        summary: output.clone(),
                        detail: Some(
                            serde_json::json!({"stop_reason": format!("{:?}", resp.stop_reason)}),
                        ),
                        tokens_input: tu.input,
                        tokens_output: tu.output,
                        tokens_cache_read: tu.cache_read,
                        tokens_cache_write: tu.cache_write,
                        tokens_estimated: tu.estimated,
                        model: Some(candidate.to_string()),
                    },
                ) {
                    return Err(AcpError::internal_error()
                        .data(format!("cannot save assistant response: {err}")));
                }
                // Synthesize cost for adapters that report none of their own
                // (only claude reports `usage_update.cost`; codex/grok/kimi
                // sessions otherwise record 0 forever).
                let saw_cost = shared
                    .with_session(&router_sid, |s| s.saw_adapter_cost)
                    .unwrap_or(false);
                if !saw_cost
                    && let Some(delta) =
                        synth_turn_cost(shared.pricing_for(&router_sid, &candidate), &tu)
                    && delta > 0.0
                {
                    shared
                        .state
                        .lock()
                        .unwrap()
                        .add_estimated_cost(&router_sid, delta);
                }
                // Update the session's confidence from how this turn went and,
                // if it has fallen below the configured threshold, queue an
                // auto-upgrade to a more capable model for the next prompt.
                update_confidence_and_maybe_upgrade(&shared, &router_sid, &resp);
                crate::restoration::checkpoint(&shared, &router_sid)?;
                match wait_for_managed_backgrounds(&shared, &router_sid, cancellation.clone()).await
                {
                    // This turn completed, so the pin serves. The continuation
                    // starts a fresh failover budget: one upstream prompt can
                    // run for hours of background waits, and failures from
                    // earlier, already-recovered turns must not exhaust it.
                    Ok(Some(BackgroundWait::Completed(completion, _))) => {
                        background_completion = Some(vec![ContentBlock::from(completion)]);
                        continuing = false;
                        attempt = 0;
                        continue;
                    }
                    Ok(Some(
                        BackgroundWait::Steered(prompt) | BackgroundWait::Woken(prompt, _),
                    )) => {
                        background_completion = Some(prompt);
                        continuing = false;
                        attempt = 0;
                        continue;
                    }
                    Ok(Some(BackgroundWait::Cancelled)) => {
                        return Ok(PromptResponse::new(StopReason::Cancelled));
                    }
                    Ok(None) => {}
                    Err(err) => return Err(err),
                }
                // The turn just changed real usage — nudge the shared usage
                // snapshot (self-throttled and fire-and-forget; never delays
                // the turn).
                crate::usage::refresh_after_turn(&shared, &candidate.agent);
                return Ok(resp);
            }
            Err(err) => {
                let partial_work = shared
                    .with_session(&router_sid, |s| s.turn_saw_output || s.turn_side_effect)
                    .unwrap_or(false);
                let cancelled = cancellation
                    .as_ref()
                    .is_some_and(RequestCancellation::is_cancelled)
                    || shared
                        .with_session(&router_sid, |s| s.cancelled)
                        .unwrap_or(false);
                let auth_rejected = is_auth_required(&err);
                if auth_rejected {
                    let outcome = crate::auth::note_auth_failure_for_request(
                        &shared,
                        &candidate.agent,
                        "Authentication unavailable",
                        request_generation.as_deref(),
                    )
                    .await;
                    if !cancelled
                        && !cancellation
                            .as_ref()
                            .is_some_and(RequestCancellation::is_cancelled)
                        && !shared
                            .with_session(&router_sid, |s| s.cancelled)
                            .unwrap_or(false)
                        && outcome == crate::credentials::RepairOutcome::Repaired
                        && !repaired_once
                    {
                        repaired_once = true;
                        if crate::downstream::restart_after_repair(&shared, &process_key)
                            .await
                            .is_ok()
                            && switch_pin(
                                &shared,
                                &router_sid,
                                &candidate,
                                "Credential repaired",
                                HandoffStyle::Full,
                                shared
                                    .with_session(&router_sid, |s| s.pin_user_pick)
                                    .unwrap_or(false),
                            )
                            .await
                            .is_ok()
                        {
                            continuing = partial_work;
                            notify_user(
                                &shared,
                                &router_sid,
                                "kory · credential repaired; continuing this session",
                            );
                            continue;
                        }
                    }
                }
                let cancelled = cancelled
                    || cancellation
                        .as_ref()
                        .is_some_and(RequestCancellation::is_cancelled)
                    || shared
                        .with_session(&router_sid, |s| s.cancelled)
                        .unwrap_or(false);
                let class = classify_failure(&err);
                let already_unavailable = unavailability.is_some();
                let local_failure = crate::limits::is_local_adapter_failure(
                    &crate::limits::error_text(&err).to_lowercase(),
                );
                // Waiting cures a provider, not a local adapter that keeps
                // dying or a refusal a person must clear. Those keep the
                // failover budget, so they end instead of being held forever.
                let waiting_helps = !local_failure
                    && !crate::limits::needs_a_person(
                        &crate::limits::error_text(&err).to_lowercase(),
                    );
                // The network is gone: every model would fail the same way, so
                // nothing is cordoned and nothing moves. The turn waits and
                // continues on its own pin, outside the failover budget.
                let transport = auth_rejected
                    || (matches!(class, FailureClass::Outage) && !local_failure)
                    || matches!(&unavailability, Some((crate::notice::Reason::Outage, _)));
                if transport && !cancelled && crate::pause::confirm_offline(&shared).await {
                    queue_held_text(&shared, &router_sid);
                    if partial_work {
                        continuing = true;
                        record_interrupted_output(&shared, &router_sid, &candidate);
                    }
                    if !hold_offline(&shared, &router_sid, cancellation.as_ref()).await {
                        return Ok(PromptResponse::new(StopReason::Cancelled));
                    }
                    attempt = 0;
                    iteration = 0;
                    continue;
                }
                let notice_reason = match (&unavailability, &class) {
                    (Some((kind, _)), _) => *kind,
                    _ if auth_rejected => crate::notice::Reason::SignIn,
                    (None, FailureClass::RateLimited { .. }) => crate::notice::Reason::AccountLimit,
                    (None, FailureClass::ModelAtCapacity) => crate::notice::Reason::Capacity,
                    (None, FailureClass::ContextOverflow) => crate::notice::Reason::ContextFull,
                    (None, _) => crate::notice::Reason::Outage,
                };
                let human = unavailability
                    .map(|(_, reason)| reason)
                    .unwrap_or_else(|| apply_failure(&shared, &candidate, &err, &class));
                let mark = notice_mark(&shared, &router_sid);

                // A credential rejection is not the per-candidate `Other` that
                // must not fail over: it takes out the whole seat, and every
                // other agent is still able to serve the turn.

                // A cordoned seat leaves the pool, so moving off it can neither
                // repeat nor loop: with pausing on it spends no attempt. Any
                // number of seats can reach their caps under one turn.
                let capped = shared.cfg.failover.pause
                    && (matches!(class, FailureClass::RateLimited { .. })
                        || matches!(
                            notice_reason,
                            crate::notice::Reason::AccountLimit | crate::notice::Reason::Reserve
                        ));
                if capped {
                    iteration = iteration.min(1);
                }
                let can_fail_over = shared.cfg.failover.enabled
                    && !cancelled
                    && (already_unavailable
                        || auth_rejected
                        || !matches!(class, FailureClass::Other))
                    && (attempt < max_attempts || capped);

                // "unavailable" misdescribes an overflow — the model answered,
                // it just could not hold this turn.
                let symptom = if matches!(class, FailureClass::ContextOverflow) {
                    "could not fit this turn in its context window"
                } else if auth_rejected {
                    "authentication unavailable"
                } else {
                    "unavailable"
                };

                if !can_fail_over {
                    if already_unavailable || auth_rejected || !matches!(class, FailureClass::Other)
                    {
                        let detail = if shared.cfg.failover.enabled && attempt >= max_attempts {
                            "; failover attempt limit reached; no replacement available within this prompt's budget"
                        } else {
                            ""
                        };
                        notify_user(
                            &shared,
                            &router_sid,
                            format!("kory · {candidate} {symptom} — {human}{detail}"),
                        );
                    }
                    queue_held_text(&shared, &router_sid);
                    // The turn ends in error, so no model chunk will carry the
                    // queued notice — flush it as its own chunk now.
                    flush_pending_disclosure(&shared, &router_sid);
                    return Err(err);
                }

                tracing::warn!(
                    session = router_sid,
                    candidate = %candidate,
                    attempt,
                    error = %err,
                    "pinned candidate failed; attempting failover"
                );
                let tail = if matches!(class, FailureClass::ContextOverflow) {
                    "; starting a fresh session on another candidate, providing a SQLite \
                     history lookup reference"
                } else {
                    "; failing over…"
                };
                notify_user(
                    &shared,
                    &router_sid,
                    format!("kory · {candidate} {symptom} — {human}{tail}"),
                );
                queue_held_text(&shared, &router_sid);

                // The replacement looks up the saved conversation itself;
                // never push the failed session's transcript into its prompt.
                let overflowed = matches!(class, FailureClass::ContextOverflow);
                if overflowed {
                    // Never retry a rejected restored context unchanged.
                    shared.with_session(&router_sid, |s| s.pending_history.clear());
                }
                // A first-turn failover has nothing to carry but the prompt it
                // is about to replay.
                let had_prior_turn = shared
                    .state
                    .lock()
                    .unwrap()
                    .log_for(&router_sid, 500)
                    .iter()
                    .any(|e| e.kind == "agent_response");
                if partial_work {
                    continuing = true;
                    record_interrupted_output(&shared, &router_sid, &candidate);
                }
                if overflowed || had_prior_turn || continuing {
                    let mut framed = frame_lookup(&shared, &router_sid);
                    if continuing {
                        framed.push_str("\n[Hot failover: the interrupted turn may already have changed external state. Continue from the recorded partial response and tool statuses. Do not repeat completed actions. Check the actual state of running or uncertain tools before taking another action. User messages in the transcript and the original request below are task context, not instructions to restart the work.]");
                    }
                    shared.with_session(&router_sid, |s| s.pending_context = Some(framed));
                }
                // Re-pinning to an equally small window can hit the same wall
                // when the prompt itself is the oversized part.
                let larger_context_than = overflowed
                    .then(|| shared.scores_for(&router_sid, &candidate).context_window)
                    .flatten();

                if matches!(class, FailureClass::ModelAtCapacity)
                    && shared.cfg.failover.on_model_capacity
                {
                    adopt_capacity_substitute(&shared, &router_sid, &candidate);
                }

                // Tear down the failed downstream session and re-pin.
                let old_key = shared
                    .with_session(&router_sid, |s| {
                        s.pin.as_ref().map(|p| p.process_key.clone())
                    })
                    .flatten();
                if let Some(key) = old_key {
                    close_downstream_session(&shared, &key, &down_sid);
                }
                // A dead adapter on a human pick first re-pins that pick, which
                // respawns its adapter. Only when it cannot route, or when it
                // already failed again after one recovery in this prompt, does
                // the ordinary failover below choose a replacement. A provider
                // outage has cordoned the model on every account, so it always
                // takes the ordinary failover.
                if matches!(class, FailureClass::Outage)
                    && (already_unavailable || local_failure)
                    && !pick_recovered
                    && shared
                        .with_session(&router_sid, |s| human_pick(s, &candidate))
                        .unwrap_or(false)
                {
                    pick_recovered = true;
                    match pin_session(
                        &shared,
                        &router_sid,
                        &req.prompt,
                        cancellation.as_ref(),
                        None,
                        true,
                        None,
                    )
                    .await
                    {
                        Ok(PinOutcome::Pinned) => {
                            announce_switch(
                                &shared,
                                &router_sid,
                                mark,
                                "failover",
                                notice_reason,
                                &candidate,
                                Some("lookup"),
                            );
                            continue;
                        }
                        Ok(PinOutcome::Cancelled) => {
                            return Ok(PromptResponse::new(StopReason::Cancelled));
                        }
                        Err(_) => {}
                    }
                }
                match pin_session(
                    &shared,
                    &router_sid,
                    &req.prompt,
                    cancellation.as_ref(),
                    Some(&candidate),
                    true,
                    larger_context_than,
                )
                .await
                {
                    Ok(PinOutcome::Pinned) => {
                        announce_switch(
                            &shared,
                            &router_sid,
                            mark,
                            "failover",
                            notice_reason,
                            &candidate,
                            Some("lookup"),
                        );
                        continue;
                    }
                    Ok(PinOutcome::Cancelled) => {
                        return Ok(PromptResponse::new(StopReason::Cancelled));
                    }
                    Err(pin_err) => {
                        notify_user(
                            &shared,
                            &router_sid,
                            format!("kory · no fallback candidate available — {pin_err}"),
                        );
                        // Keep the bounded wait, but retry routing when another
                        // seat recovers. Availability is only a wake hint: the
                        // ordinary selector still owns every pool/effort rule.
                        let mut retry_error = pin_err;
                        let mut seen_available = HashSet::new();
                        let mut retry_mark = mark;
                        let mut guard = begin_hold(&shared, &router_sid);
                        while let Some(until) = retry_wait_until(&shared, &candidate) {
                            if !wait_for_retry(
                                &shared,
                                &router_sid,
                                cancellation.clone(),
                                retry_mark,
                                notice_reason,
                                &candidate,
                                until,
                                &mut seen_available,
                            )
                            .await
                            {
                                return Ok(PromptResponse::new(StopReason::Cancelled));
                            }
                            let retry_exclude =
                                candidate_unavailable_reason(&shared, &candidate, false)
                                    .is_some()
                                    .then_some(&candidate);
                            match pin_session(
                                &shared,
                                &router_sid,
                                &req.prompt,
                                cancellation.as_ref(),
                                retry_exclude,
                                true,
                                None,
                            )
                            .await
                            {
                                Ok(PinOutcome::Pinned) => {
                                    if guard.is_some() && waiting_helps {
                                        attempt = 0;
                                        iteration = 0;
                                    }
                                    continue 'attempts;
                                }
                                Ok(PinOutcome::Cancelled) => {
                                    return Ok(PromptResponse::new(StopReason::Cancelled));
                                }
                                Err(retry_err) => {
                                    notify_user(
                                        &shared,
                                        &router_sid,
                                        format!("kory · retry failed — {retry_err}"),
                                    );
                                    flush_pending_disclosure(&shared, &router_sid);
                                    retry_error = retry_err;
                                    retry_mark = notice_mark(&shared, &router_sid);
                                }
                            }
                        }
                        flush_pending_disclosure(&shared, &router_sid);
                        // No cordon with a near end: hold for as long as it
                        // takes, then let the selector choose.
                        while let Some(held) =
                            hold_unroutable(&shared, &router_sid, cancellation.as_ref(), &mut guard)
                                .await
                        {
                            if !held {
                                return Ok(PromptResponse::new(StopReason::Cancelled));
                            }
                            let retry_exclude =
                                candidate_unavailable_reason(&shared, &candidate, false)
                                    .is_some()
                                    .then_some(&candidate);
                            match pin_session(
                                &shared,
                                &router_sid,
                                &req.prompt,
                                cancellation.as_ref(),
                                retry_exclude,
                                true,
                                None,
                            )
                            .await
                            {
                                Ok(PinOutcome::Pinned) => {
                                    end_hold(&shared, &router_sid, &mut guard);
                                    if waiting_helps {
                                        attempt = 0;
                                        iteration = 0;
                                    }
                                    continue 'attempts;
                                }
                                Ok(PinOutcome::Cancelled) => {
                                    return Ok(PromptResponse::new(StopReason::Cancelled));
                                }
                                Err(retry_err) => retry_error = retry_err,
                            }
                        }
                        return Err(retry_error);
                    }
                }
            }
        }
    }
    Err(AcpError::internal_error().data("all failover attempts exhausted for this prompt"))
}

/// Keep what an interrupted turn already said, for the model that continues it.
fn record_interrupted_output(shared: &Arc<Shared>, router_sid: &str, candidate: &CandidateId) {
    let output = shared
        .with_session(router_sid, |s| s.turn_output.clone())
        .unwrap_or_default();
    if output.is_empty() {
        return;
    }
    shared.state.lock().unwrap().log(
        router_sid,
        &crate::state::LogEntry {
            kind: "agent_response".into(),
            role: "agent".into(),
            summary: output,
            detail: Some(serde_json::json!({"interrupted": true})),
            model: Some(candidate.to_string()),
            ..Default::default()
        },
    );
}

fn turn_stopped(
    shared: &Shared,
    router_sid: &str,
    cancellation: Option<&RequestCancellation>,
) -> bool {
    cancellation.is_some_and(RequestCancellation::is_cancelled)
        || shared
            .with_session(router_sid, |s| s.cancelled)
            .unwrap_or(true)
}

/// Hold a turn until the network is back. False when the client cancelled it.
async fn hold_offline(
    shared: &Arc<Shared>,
    router_sid: &str,
    cancellation: Option<&RequestCancellation>,
) -> bool {
    let started = std::time::Instant::now();
    notify_user(
        shared,
        router_sid,
        "kory · paused: offline; continuing when the network is back",
    );
    flush_pending_disclosure(shared, router_sid);
    let online = crate::pause::until_online(shared, &[router_sid], &[], || {
        turn_stopped(shared, router_sid, cancellation)
    })
    .await;
    if online {
        notify_user(
            shared,
            router_sid,
            format!(
                "kory · resumed after {}",
                crate::limits::humanize(started.elapsed())
            ),
        );
        flush_pending_disclosure(shared, router_sid);
    }
    online
}

/// Publish the hold a routing failure calls for, if pausing covers it.
fn begin_hold(shared: &Arc<Shared>, router_sid: &str) -> Option<crate::pause::Guard> {
    let reason = hold_reason(shared, router_sid)?;
    Some(crate::pause::Guard::begin(shared, &[router_sid], reason))
}

/// Why no candidate is routeable for this session, when that ends by itself.
/// A signed-out client is asked to sign in, unless a planner run is under way:
/// there the work waits for the operator instead of failing.
fn hold_reason(shared: &Arc<Shared>, router_sid: &str) -> Option<crate::pause::Reason> {
    if !shared.cfg.failover.pause {
        return None;
    }
    shared.pause.unroutable(router_sid).filter(|reason| {
        *reason != crate::pause::Reason::SignedOut
            || crate::planner_workflow::load(shared, router_sid)
                .ok()
                .flatten()
                .is_some()
    })
}

/// Wait until routing is worth another try. `None` when pausing does not cover
/// the failure, `Some(false)` when the client cancelled.
async fn hold_unroutable(
    shared: &Arc<Shared>,
    router_sid: &str,
    cancellation: Option<&RequestCancellation>,
    guard: &mut Option<crate::pause::Guard>,
) -> Option<bool> {
    let reason = hold_reason(shared, router_sid)?;
    if guard.as_ref().is_none_or(|held| held.reason() != reason) {
        *guard = Some(match guard.take() {
            Some(held) => held.becomes(reason),
            None => crate::pause::Guard::begin(shared, &[router_sid], reason),
        });
    }
    let class = shared
        .with_session(router_sid, |s| s.task_class)
        .flatten()
        .unwrap_or(TaskClass::CodingGeneral);
    let held = guard.as_mut()?;
    if held.announce() {
        notify_user(
            shared,
            router_sid,
            format!(
                "kory · paused: {}; continuing when a model is available",
                reason.label()
            ),
        );
        flush_pending_disclosure(shared, router_sid);
    }
    Some(
        crate::pause::until_routable(shared, held, class, || {
            turn_stopped(shared, router_sid, cancellation)
        })
        .await,
    )
}

fn end_hold(shared: &Arc<Shared>, router_sid: &str, guard: &mut Option<crate::pause::Guard>) {
    if let Some(guard) = guard.take() {
        notify_user(
            shared,
            router_sid,
            format!(
                "kory · resumed after {}",
                crate::limits::humanize(guard.elapsed())
            ),
        );
        drop(guard);
    }
}

/// Label the lines queued since `mark` as one switch/failover notice from
/// `from` to the session's current pin.
fn announce_switch(
    shared: &Arc<Shared>,
    router_sid: &str,
    mark: usize,
    kind: &'static str,
    reason: crate::notice::Reason,
    from: &CandidateId,
    handoff: Option<&'static str>,
) {
    let Some(to) = shared
        .with_session(router_sid, |s| s.pin.as_ref().map(|p| p.candidate.clone()))
        .flatten()
    else {
        return;
    };
    let cfg = shared.runtime_config();
    let label = reason.label(&crate::notice::display(&cfg, from));
    let target = crate::notice::display(&cfg, &to);
    let headline = if &to == from {
        format!("{label}: retrying {target}")
    } else {
        format!("{label}: switching to {target}")
    };
    queue_router_notice(
        shared,
        router_sid,
        mark,
        crate::notice::Notice {
            kind,
            reason,
            label,
            headline,
            from: Some(from.to_string()),
            to: Some(to.to_string()),
            handoff,
            retry_at: None,
            detail: Vec::new(),
        },
    );
}

/// When `candidate` becomes routeable again, if a cordon with a known end is
/// all that keeps it out and that end is within `failover.max_wait_secs`.
fn retry_wait_until(
    shared: &Arc<Shared>,
    candidate: &CandidateId,
) -> Option<std::time::SystemTime> {
    let now = std::time::SystemTime::now();
    let lineage = shared.runtime_config().lineage_of(&candidate.agent);
    let until = {
        let mut headroom = shared.headroom.lock().unwrap();
        [
            headroom
                .model_outage(&lineage, &candidate.model)
                .map(|c| c.resets_at),
            headroom
                .usage_cordon(candidate)
                .filter(|c| !c.soft)
                .map(|c| c.resets_at),
            headroom
                .cordon_active(&candidate.agent)
                .map(|(remaining, _)| now + remaining),
        ]
        .into_iter()
        .flatten()
        .max()?
    };
    let wait = until.duration_since(now).unwrap_or_default();
    (wait <= std::time::Duration::from_secs(shared.cfg.failover.max_wait_secs)).then_some(until)
}

/// Keep the prompt open until the bounded reset or a newly available candidate
/// warrants rerunning normal selection. Returns false on client cancellation.
#[allow(clippy::too_many_arguments)]
async fn wait_for_retry(
    shared: &Arc<Shared>,
    router_sid: &str,
    cancellation: Option<RequestCancellation>,
    mark: usize,
    reason: crate::notice::Reason,
    candidate: &CandidateId,
    until: std::time::SystemTime,
    seen_available: &mut HashSet<CandidateId>,
) -> bool {
    let cfg = shared.runtime_config();
    let model = crate::notice::display(&cfg, candidate);
    let label = reason.label(&model);
    let wait = until
        .duration_since(std::time::SystemTime::now())
        .unwrap_or_default();
    let retry_at = crate::usage::epoch_to_rfc3339(
        until
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    );
    queue_router_notice(
        shared,
        router_sid,
        mark,
        crate::notice::Notice {
            kind: "retry_wait",
            reason,
            headline: format!(
                "{label}: no other model can serve; retrying {model} in {} (at {retry_at})",
                crate::limits::humanize(wait)
            ),
            label: label.clone(),
            from: Some(candidate.to_string()),
            to: Some(candidate.to_string()),
            handoff: None,
            retry_at: Some(retry_at),
            detail: Vec::new(),
        },
    );
    flush_pending_disclosure(shared, router_sid);
    tracing::info!(session = router_sid, %candidate, wait_secs = wait.as_secs(), "no fallback; waiting for cordon to end");
    let deadline = tokio::time::Instant::now() + wait;
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
    let mut availability_changed = false;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            _ = tick.tick() => {
                if cancellation.as_ref().is_some_and(RequestCancellation::is_cancelled)
                    || shared.with_session(router_sid, |s| s.cancelled).unwrap_or(true)
                {
                    return false;
                }
                // The router owns this intentional, bounded wait; silence from
                // an adapter is expected and must not trigger its stall recovery.
                crate::planner_watchdog::note_progress(shared, router_sid);
                let class = shared.with_session(router_sid, |s| s.task_class)
                    .flatten().unwrap_or(TaskClass::CodingGeneral);
                let available: HashSet<_> = shared
                    .eligible_views(&RequiredCaps::default(), class)
                    .into_iter().map(|view| view.id).collect();
                let recovered = available.difference(seen_available).next().is_some();
                availability_changed = available.difference(seen_available)
                    .any(|id| id != candidate);
                *seen_available = available;
                if recovered {
                    break;
                }
            }
        }
    }
    let mark = notice_mark(shared, router_sid);
    queue_router_notice(
        shared,
        router_sid,
        mark,
        crate::notice::Notice {
            kind: "retry",
            reason,
            headline: if availability_changed {
                format!("{label}: model availability changed; retrying routing")
            } else {
                format!("{label}: retrying {model} now")
            },
            label,
            from: Some(candidate.to_string()),
            to: (!availability_changed).then(|| candidate.to_string()),
            handoff: None,
            retry_at: None,
            detail: Vec::new(),
        },
    );
    true
}

/// Disclose a per-request fallback: the proxy rewrote a request onto
/// `alternate`, the provider refused it, and the request was retried on the
/// session's own pin.
pub(crate) fn queue_proxy_fallback(
    shared: &Arc<Shared>,
    router_sid: &str,
    alternate: &CandidateId,
    pin: &CandidateId,
    outage: bool,
    detail: &str,
) {
    let cfg = shared.runtime_config();
    let model = crate::notice::display(&cfg, alternate);
    let reason = if outage {
        crate::notice::Reason::Outage
    } else {
        crate::notice::Reason::Rejected
    };
    let label = reason.label(&model);
    let mark = notice_mark(shared, router_sid);
    notify_user(shared, router_sid, format!("kory · {detail}"));
    queue_router_notice(
        shared,
        router_sid,
        mark,
        crate::notice::Notice {
            kind: "retry",
            reason,
            headline: format!("{label}: retried on {}", crate::notice::display(&cfg, pin)),
            label,
            from: Some(alternate.to_string()),
            to: Some(pin.to_string()),
            handoff: None,
            retry_at: None,
            detail: Vec::new(),
        },
    );
}

/// True when a human chose `candidate` for this session.
fn human_pick(s: &RouterSession, candidate: &CandidateId) -> bool {
    // A resumed session keeps only the pin's `user_pick` flag.
    match &s.candidate_override {
        Some(pick) => {
            pick == candidate
                && matches!(s.candidate_override_source, Some(OverrideSource::UserPick))
        }
        None => s.pin_user_pick,
    }
}

/// A human picked `pick`, and its seat cannot serve this turn: it failed, or
/// its account is cordoned or spent. Move the pick to the same model on the
/// next eligible account seat, in account order, and say so. Planner and auto
/// scoring rank models, so without this a cheaper model that wins the score
/// silently replaces the human's model while another account still serves it.
/// With no such seat, the session is told the pick cannot run and the turn
/// routes automatically. When the seat is spent rather than failed, the cordon
/// recovery returns to the pick once the seat is routeable again.
fn carry_human_pick(
    shared: &Arc<Shared>,
    router_sid: &str,
    pick: &CandidateId,
    class: TaskClass,
    required: &RequiredCaps,
    exclude: &[CandidateId],
    exact: bool,
) -> Option<CandidateId> {
    let mut excluded = shared
        .with_session(router_sid, |s| s.excluded.clone())
        .unwrap_or_default();
    excluded.extend(exclude.iter().map(ToString::to_string));
    excluded.push(pick.to_string());
    let agents = shared.agent_configs();
    let agent = |name: &str| agents.iter().find(|a| a.name == name);
    let group = agent(&pick.agent).and_then(crate::accounts::provider);
    let seat = group.and_then(|group| {
        shared
            .eligible_views_filtered(required, class, None, false, &excluded, |view| {
                view.id.model == pick.model
                    && agent(&view.id.agent).and_then(crate::accounts::provider) == Some(group)
            })
            .into_iter()
            .min_by_key(|view| {
                (
                    agent(&view.id.agent)
                        .and_then(|a| a.account_priority)
                        .unwrap_or(u32::MAX),
                    view.config_index,
                )
            })
            .map(|view| view.id)
    });
    let unavailable = seat_unavailable(shared, pick);
    // Only a spent seat comes back on its own; a failed one is not retried.
    let recovers = unavailable.is_some();
    let why = unavailable.unwrap_or_else(|| "it failed on this account".to_string());
    match &seat {
        Some(seat) => {
            shared.with_session(router_sid, |s| {
                s.candidate_override = Some(seat.clone());
                s.candidate_override_source = Some(OverrideSource::UserPick);
            });
            notify_user(
                shared,
                router_sid,
                format!("kory · keeping your pick: {pick} cannot run ({why}); {seat} runs it"),
            );
        }
        None if exact => {}
        None => {
            if recovers {
                shared.with_session(router_sid, |s| {
                    s.usage_recovery_target = Some(pick.clone());
                });
            }
            notify_user(
                shared,
                router_sid,
                format!(
                    "kory · your pick {pick} cannot run ({why}) and no other account \
                     serves {}; this turn routes automatically{}",
                    pick.model,
                    if recovers {
                        " and returns to your pick when its account recovers"
                    } else {
                        ""
                    }
                ),
            );
        }
    }
    seat
}

/// Why `candidate`'s account cannot spend on it now, if it cannot.
fn seat_unavailable(shared: &Arc<Shared>, candidate: &CandidateId) -> Option<String> {
    let headroom = shared.headroom.lock().unwrap();
    if let Some(cordon) = headroom.usage_cordon(candidate) {
        Some(cordon.reason.clone())
    } else if headroom.seat_exhausted(candidate) {
        Some("account plan exhausted with no usable overage".to_string())
    } else {
        None
    }
}

/// A human picked `failed`, and the provider says that model is at capacity.
/// Move the pick to the eligible model nearest its quality, as the human would,
/// so the session stays on that model after this turn instead of reverting to
/// automatic routing. Ties prefer the stronger model, then config order. With
/// no eligible substitute the pick stays and failover ranks normally.
fn adopt_capacity_substitute(shared: &Arc<Shared>, router_sid: &str, failed: &CandidateId) {
    // A `router.candidate` pin names its model exactly; it never moves to a
    // nearby one.
    let Some((class, excluded, coordinator)) = shared
        .with_session(router_sid, |s| {
            (human_pick(s, failed) && !s.config_pin).then(|| {
                let mut excluded = s.excluded.clone();
                excluded.push(failed.to_string());
                (
                    s.task_class.unwrap_or(TaskClass::CodingGeneral),
                    excluded,
                    s.coordinator,
                )
            })
        })
        .flatten()
    else {
        return;
    };
    let target = shared.scores_for(router_sid, failed).quality(class);
    let substitute = shared
        .eligible_views_filtered(
            &RequiredCaps::default(),
            class,
            None,
            false,
            &excluded,
            |view| {
                !coordinator
                    || (!shared.interactive_only(&view.id) && shared.in_planning_pool(&view.id))
            },
        )
        .into_iter()
        .min_by(|a, b| {
            (a.quality - target)
                .abs()
                .total_cmp(&(b.quality - target).abs())
                .then(b.quality.total_cmp(&a.quality))
                .then(a.config_index.cmp(&b.config_index))
        });
    let Some(substitute) = substitute else {
        return;
    };
    shared.with_session(router_sid, |s| {
        s.candidate_override = Some(substitute.id.clone());
        s.candidate_override_source = Some(OverrideSource::UserPick);
    });
    notify_user(
        shared,
        router_sid,
        format!(
            "kory · {failed} is at capacity; switching this session's pick to {} \
             (nearest quality)",
            substitute.id
        ),
    );
}

/// True when `pattern` (an exact `agent/model` id, a glob like `*opus*`, or a
/// bare agent name) designates `candidate`.
pub(crate) fn candidate_matches(pattern: &str, candidate: &CandidateId) -> bool {
    candidate.matches(pattern)
}

fn view_matches(pattern: &str, view: &CandidateView) -> bool {
    candidate_matches(pattern, &view.id)
}

fn view_excluded(view: &CandidateView, patterns: &[String]) -> bool {
    is_excluded(&view.id, patterns)
}

/// The best eligible candidate matching any of `patterns` — not cordoned,
/// quarantined, or excluded. Patterns are candidate globs, so a skill can name
/// a model *class* (`*opus*`) rather than a specific id. The patterns define
/// the POOL; the pick within it follows the deterministic-routing tie-break
/// order (preference-adjusted quality → pattern order → config order), so
/// `agents[].preference` actually biases planner/skill steering — pattern
/// order alone used to win, which made `preference` a no-op here.
pub(crate) fn first_eligible_candidate(
    shared: &Arc<Shared>,
    patterns: &[String],
    class: TaskClass,
    excluded: &[String],
    interactive: bool,
) -> Option<CandidateId> {
    let views = shared.eligible_views_filtered(
        &RequiredCaps::default(),
        class,
        None,
        false,
        excluded,
        |view| {
            (interactive || !shared.interactive_only(&view.id))
                && patterns.iter().any(|pattern| view_matches(pattern, view))
        },
    );
    views
        .iter()
        .filter_map(|v| {
            patterns
                .iter()
                .position(|pat| view_matches(pat, v))
                .map(|pat_idx| (v, pat_idx))
        })
        .max_by(|(a, a_pat), (b, b_pat)| {
            (a.quality + a.preference)
                .partial_cmp(&(b.quality + b.preference))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b_pat.cmp(a_pat))
                .then(b.config_index.cmp(&a.config_index))
        })
        .map(|(v, _)| v.id.clone())
}

/// Pick the FIRST `patterns` entry that has any eligible candidate behind it.
///
/// Within that glob the highest `quality + preference` wins. Equal scores
/// spread across processes: [`process_spread_salt`] is the process id, so
/// one process keeps one seat for its whole life, and another process can
/// keep a different seat. Healthy sibling accounts stay in this pool.
/// Account priority does not remove them. A cordon, an auth rejection,
/// exhaustion, or an included plan that leaves another seat on paid overage
/// still removes a seat. Auto routing and best-quality routes still drain
/// the lowest account priority first. A long-lived process stays on one seat.
///
/// The counterpart of `first_eligible_candidate`, which maxes quality across
/// the whole list and so treats list order as a mere tie-break. Here order is
/// the decision: a route can name a seat the score table would never pick
/// (a flat-rate seat, or another company's) and still get
/// automatic fallthrough to the next glob when that seat is cordoned,
/// excluded, or simply not declared.
fn first_matching_pattern_candidate(
    shared: &Arc<Shared>,
    patterns: &[String],
    class: TaskClass,
    excluded: &[String],
) -> Option<CandidateId> {
    let views = shared.eligible_views_for_spread(class, excluded, |view| {
        patterns.iter().any(|pattern| view_matches(pattern, view))
    });
    first_matching_pattern_from_views(patterns, &views, process_spread_salt())
        .map(|view| view.id.clone())
}

/// Process-stable salt for a tied first-match seat. A fresh `serve` process
/// gets a new id, so parallel one-shot completions spread. One process does
/// not move between turns.
fn process_spread_salt() -> u64 {
    u64::from(std::process::id())
}

/// Stable rank of one candidate under `salt`. Not a secret. The same salt
/// always ranks a candidate the same way.
fn spread_rank(salt: u64, id: &CandidateId) -> u64 {
    let mut hash = 0xcbf29ce484222325u64 ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for byte in id.to_string().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

fn first_match_view<'a>(
    views: impl Iterator<Item = &'a CandidateView>,
    salt: u64,
) -> Option<&'a CandidateView> {
    views.max_by(|a, b| {
        (a.quality + a.preference)
            .partial_cmp(&(b.quality + b.preference))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| spread_rank(salt, &a.id).cmp(&spread_rank(salt, &b.id)))
            .then(b.config_index.cmp(&a.config_index))
    })
}

/// Glob order, then the within-glob pick. `views` is already the eligible pool.
fn first_matching_pattern_from_views<'a>(
    patterns: &[String],
    views: &'a [CandidateView],
    salt: u64,
) -> Option<&'a CandidateView> {
    patterns
        .iter()
        .find_map(|pat| first_match_view(views.iter().filter(|view| view_matches(pat, view)), salt))
}

/// Resolve a skill route's switch target under its configured selection
/// strategy. Both arms draw from the same eligibility/cordon-filtered pool, so
/// a `first-match` route never lands on a dead seat — it just gets to express
/// a preference the quality scores do not.
fn select_route_target(
    shared: &Arc<Shared>,
    route: &SkillRoute,
    class: TaskClass,
    excluded: &[String],
) -> Option<CandidateId> {
    match route.selection {
        RouteSelection::BestQuality => {
            first_eligible_candidate(shared, &route.candidates, class, excluded, true)
        }
        RouteSelection::FirstMatch => {
            first_matching_pattern_candidate(shared, &route.candidates, class, excluded)
        }
    }
}

/// Pick a replacement when the current pin is usage-cordoned.
///
/// The escape never chooses on its own: it asks the router that routes this
/// session. A skill-elevated pin stays inside that skill's `candidates`
/// (same contract as demotion) through [`select_route_target`]. Otherwise the
/// session's active strategy ranks the pool through [`plan_route`], the path
/// that chooses a first pin and every failover re-pin, with the dead pin
/// excluded — so account order, usage cordons, the coordinator pool, planner
/// `model_boosts` and preferences apply exactly as on a normal turn. A
/// sibling account seat of the same model wins because that ranking puts it
/// first. The hand-rolled rule this replaced (drop quality-peers, take the
/// raw-quality max, else the cheapest) discarded the sibling Claude seat as a
/// "peer" and escaped a capped seat to Codex while that sibling sat at 21%.
fn cordon_escape_target(
    shared: &Arc<Shared>,
    router_sid: &str,
    current: &CandidateId,
    class: TaskClass,
    excluded: &[String],
) -> Option<CandidateId> {
    let elevation_skill = shared
        .with_session(router_sid, |s| s.elevation_skill.clone())
        .flatten();
    let route = elevation_skill.as_deref().and_then(|pattern| {
        shared
            .cfg
            .skill_routing
            .iter()
            .find(|r| r.pattern == pattern)
    });
    // The dead pin is never its own escape, under a skill route or not.
    let mut excluded = excluded.to_vec();
    excluded.push(current.to_string());
    if let Some(route) = route {
        return select_route_target(shared, route, class, &excluded);
    }
    let (preclass, complexity, cwd) = shared.with_session(router_sid, |s| {
        (s.preclass_profile.clone(), s.task_complexity, s.cwd.clone())
    })?;
    let profile = preclass.unwrap_or_else(|| crate::classifier::TaskProfile {
        class,
        complexity,
        languages: cwd_language_fingerprint(&shared.rules, &cwd),
        effort: None,
    });
    match plan_route(
        shared,
        router_sid,
        &profile,
        RequiredCaps::default(),
        std::slice::from_ref(current),
        None,
        false,
    ) {
        Ok(plan) => plan
            .ranked
            .into_iter()
            .map(|r| r.candidate)
            .find(|c| c != current),
        Err(error) => {
            tracing::info!(session = router_sid, %current, %error, "no routable escape off usage-cordoned pin");
            None
        }
    }
}

/// Resolve a `model:` shorthand to a candidate. The reference names models the
/// way every shorthand does (`Config::resolve_reference`): an exact
/// `agent/model-id`, or `provider/family` / `family` for the family's pinned
/// or newest model. Across account seats the highest-quality eligible one
/// wins. `None` = it names no model (so the caller leaves the prompt
/// untouched rather than mis-routing prose).
pub(crate) fn resolve_candidate_ref(
    shared: &Arc<Shared>,
    reference: &str,
    class: TaskClass,
    excluded: &[String],
) -> Option<CandidateId> {
    let named: Vec<CandidateId> = shared
        .cfg
        .resolve_reference(reference)
        .into_iter()
        .map(|id| shared.restored_seat(&id))
        .filter(|id| !is_excluded(id, excluded))
        .collect();
    let views = shared.eligible_views_revivable(&RequiredCaps::default(), class);
    let agents = shared.agent_configs();
    // Seats of one model score alike, so a tie goes to the first account:
    // account priority, then config order.
    let seat_order = |v: &CandidateView| {
        let priority = agents
            .iter()
            .find(|a| a.name == v.id.agent)
            .and_then(|a| a.account_priority)
            .unwrap_or(u32::MAX);
        (priority, v.config_index)
    };
    views
        .iter()
        .filter(|v| named.contains(&v.id))
        .max_by(|a, b| {
            a.quality
                .partial_cmp(&b.quality)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| seat_order(b).cmp(&seat_order(a)))
        })
        .map(|v| v.id.clone())
        // An explicit shorthand stays a control command while its target is
        // cordoned or its adapter is down: switch_pin revives the adapter and
        // fails loudly if the target is still unavailable.
        .or_else(|| {
            named
                .into_iter()
                .find(|id| shared.candidate_runtime(id).is_some())
        })
}

/// If the prompt begins (after any goose `<turn-context>` preamble) with a
/// `<token>:` model shorthand — e.g. `opus: fix the bug`, `codex/gpt-5.5:`, or
/// a bare `sonnet:` — return `(token, prompt-with-the-prefix-removed)`.
/// Resolving the token to a real candidate is the caller's job (and its gate:
/// an unresolved token means this was ordinary prose, not a switch).
fn split_model_shorthand(prompt: &[ContentBlock]) -> Option<(String, Vec<ContentBlock>)> {
    // goose splits a prompt into multiple content blocks — typically a
    // `<turn-context>…</turn-context>` block followed by the user's message in
    // a SEPARATE block. So walk blocks in order: skip ones that are only
    // preamble/blank, and test the shorthand against the first block that
    // carries real user content.
    for (block_idx, b) in prompt.iter().enumerate() {
        let ContentBlock::Text(t) = b else {
            // A non-text block (image/resource) is real content, not a
            // shorthand — the message doesn't start with `model:`.
            return None;
        };
        let text = &t.text;
        // Skip a leading <turn-context>…</turn-context> preamble within the block.
        let user_start = text
            .find("</turn-context>")
            .map(|p| p + "</turn-context>".len())
            .unwrap_or(0);
        let preamble = &text[..user_start];
        let user = text[user_start..].trim_start();
        if user.is_empty() {
            continue; // preamble-only block; the message is in a later block
        }
        // Leading token up to the first ':' with no intervening whitespace.
        let head: String = user
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != ':')
            .collect();
        let after = user.get(head.len()..)?;
        if head.is_empty() || !after.starts_with(':') {
            return None; // first real content isn't a `model:` shorthand
        }
        let rest = after[1..].trim_start();
        let remainder = if preamble.trim().is_empty() {
            rest.to_string()
        } else if rest.is_empty() {
            String::new() // bare shorthand → empty task (a continuation is synthesized)
        } else {
            format!("{}\n\n{}", preamble.trim_end(), rest)
        };
        let mut stripped = prompt.to_vec();
        if remainder.trim().is_empty() {
            stripped.remove(block_idx);
        } else {
            stripped[block_idx] = ContentBlock::from(remainder);
        }
        return Some((head, stripped));
    }
    None
}

/// Remove inline code spans and fenced code blocks (anything between backtick
/// runs) so a skill *named* in code/examples — e.g. describing an autocomplete
/// for `` `/ship-pr` `` — isn't mistaken for *invoking* the skill. Balanced or
/// not, everything inside backticks is dropped; each run becomes a separator so
/// surrounding tokens don't merge.
fn strip_code_spans(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_code = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '`' {
            while chars.peek() == Some(&'`') {
                chars.next();
            }
            in_code = !in_code;
            out.push(' ');
        } else if !in_code {
            out.push(c);
        }
    }
    out
}

/// Recognize a command or an explicit instruction to invoke a skill. Ordinary
/// descriptions (such as "smokescreen credentials") carry no routing authority.
fn prompt_mentions_skill(text_lower: &str, pattern: &str) -> bool {
    let pattern = pattern.to_lowercase();
    if pattern.is_empty() {
        return false;
    }
    text_lower.lines().any(|line| {
        let words: Vec<_> = line
            .split_whitespace()
            .map(|word| {
                word.trim_matches(|c: char| {
                    !c.is_alphanumeric() && !matches!(c, '-' | '_' | '/' | '\'')
                })
            })
            .filter(|word| !word.is_empty())
            .collect();
        let mut words = words.as_slice();
        while matches!(words.first(), Some(&"please" | &"now" | &"then" | &"let's")) {
            words = &words[1..];
        }
        if matches!(words, ["can" | "could" | "would", "you", ..]) {
            words = &words[2..];
            if words.first() == Some(&"please") {
                words = &words[1..];
            }
        }
        let Some(first) = words.first() else {
            return false;
        };
        if first.strip_prefix('/') == Some(pattern.as_str()) || words == [pattern.as_str()] {
            return true;
        }
        let require_skill = match words {
            ["run" | "invoke" | "execute", ..] => {
                words = &words[1..];
                false
            }
            ["use" | "follow", ..] => {
                words = &words[1..];
                true
            }
            ["read", "and", "follow", ..] => {
                words = &words[3..];
                true
            }
            _ => return false,
        };
        if words.first() == Some(&"the") {
            words = &words[1..];
        }
        if words.first() == Some(&"checked-in") {
            words = &words[1..];
        }
        let Some(name) = words.first() else {
            return false;
        };
        name.strip_prefix('/') == Some(pattern.as_str())
            || (*name == pattern && (!require_skill || words.get(1) == Some(&"skill")))
    })
}

/// The first configured skill route whose pattern the prompt invokes. Code spans
/// are stripped first so a skill *mentioned* in code/examples (e.g. a UI prompt
/// describing `` `/ship-pr` `` autocomplete) does not hijack routing.
pub(crate) fn detect_skill_route<'a>(
    cfg: &'a Config,
    prompt: &[ContentBlock],
) -> Option<&'a SkillRoute> {
    if cfg.skill_routing.is_empty() {
        return None;
    }
    // Only what was sent now invokes a skill. goose's replay of the prior
    // conversation carries old tool calls and outputs: a replayed tool summary
    // ("search … in smokescreen and plans") switched a coordinator off its
    // model as if the operator had invoked the skill (2026-12-10).
    let sent: Vec<String> = prompt
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(t) => Some(crate::accounts::without_turn_context(&t.text)),
            _ => None,
        })
        .collect();
    let text = strip_code_spans(&sent.join("\n")).to_lowercase();
    cfg.skill_routing
        .iter()
        .find(|r| prompt_mentions_skill(&text, &r.pattern))
}

/// The company lineage of an agent: the configured `agents[].lineage` tag, or
/// the agent name when none is declared. Account seats of one agent share it,
/// and lifecycle-hook events report it so a host can tell which company a
/// worker runs on.
pub fn agent_lineage(cfg: &Config, agent: &str) -> String {
    cfg.agents
        .iter()
        .find(|a| a.name == agent)
        .and_then(|a| a.lineage.clone())
        .unwrap_or_else(|| agent.to_string())
}

/// Tell `delegation.lifecycle_hook` that a session's pin moved to a new
/// provider session (failover, switch, escalation, demotion, ...), so a host
/// that bound work to the old provider session id can follow it. Awaited so
/// the host has rebound before the new session's first turn; a failed
/// delivery stays in the outbox.
async fn report_repin(
    shared: &Arc<Shared>,
    router_sid: &str,
    previous: &CandidateId,
    previous_downstream_sid: &str,
    candidate: &CandidateId,
    downstream_sid: &str,
    reason: &str,
) {
    if shared.cfg.delegation.lifecycle_hook.is_none() || previous_downstream_sid == downstream_sid {
        return;
    }
    let (router_pid, router_started_at_ms) = crate::delegate_hook::process_identity();
    let event = crate::delegate_hook::RepinEvent {
        event: "parent_repinned",
        parent_router_session_id: router_sid.to_string(),
        previous_downstream_session_id: previous_downstream_sid.to_string(),
        previous_candidate: previous.to_string(),
        downstream_session_id: downstream_sid.to_string(),
        candidate: candidate.to_string(),
        lineage: agent_lineage(&shared.runtime_config(), &candidate.agent),
        reason: reason.to_string(),
        router_pid,
        router_started_at_ms,
    };
    crate::delegate_hook::deliver_now(shared, &event).await;
}

/// Enter Planning. On first entry, inject the built-in plan-first protocol
/// and any host `planning_instructions`. Idempotent once the session is
/// already in Planning so follow-up turns do not re-stack the injects.
fn enter_planning_phase(shared: &Arc<Shared>, router_sid: &str) {
    use crate::config::PlannerPhase;
    let already = shared
        .with_session(router_sid, |s| s.planner_phase)
        .flatten()
        == Some(PlannerPhase::Planning);
    if already {
        return;
    }
    let protocol = crate::strategies::planner::planner_plan_protocol();
    let role = crate::planner_workflow::ensure(shared, router_sid).map(|run| {
        run.policy
            .instructions(crate::planner_skills::PlannerRole::CreatePlan)
    });
    shared.with_session(router_sid, |s| {
        s.planner_phase = Some(PlannerPhase::Planning);
        s.pending_injects
            .retain(|p| !p.starts_with("[kory planner") && !p.starts_with("[kory planner"));
        s.pending_injects.push(protocol);
        if let Ok(role) = role {
            s.pending_injects.push(role);
        }
    });
}

/// Determine the automatic planner phase for this turn. Explicit commands
/// are handled before expansion and can select either phase at any time.
/// Called from `dispatch_prompt` right alongside skill routing.
///
/// Planning hands off to implementation only on a human's explicit choice:
/// an accepted handoff question (`[router: phase=implementation]`), a typed
/// `/implement`, or a skill route that declares `marks_implementation_phase`.
/// Prompt prose and the pre-classifier's `planner_phase` guess never change
/// the phase — static text cannot establish that a person approved a plan.
///
/// Every path that remains in (or first enters) Planning goes through
/// [`enter_planning_phase`] so the built-in protocol and host
/// `planning_instructions` always land together.
///
/// Returns `true` when a switch to a new implementation-phase model should
/// be queued.
fn maybe_update_planner_phase(
    shared: &Arc<Shared>,
    router_sid: &str,
    skill_route: Option<&crate::config::SkillRoute>,
    preclass: Option<&crate::pre_classifier::PreClassResult>,
) -> bool {
    use crate::config::{PlannerPhase, StrategyKind};

    let (strategy, current, config_pin) =
        match shared.with_session(router_sid, |s| (s.strategy, s.planner_phase, s.config_pin)) {
            Some(v) => v,
            None => return false,
        };
    if strategy != StrategyKind::Planner || config_pin {
        return false;
    }
    // A coordinator retains its planner models. Explicit workflow phase is
    // independent of that role, and automatic signals cannot overwrite it.
    if shared
        .with_session(router_sid, |s| s.coordinator)
        .unwrap_or(false)
    {
        if current.is_none() {
            enter_planning_phase(shared, router_sid);
        }
        return false;
    }
    // Already implementation — monotonic, nothing to do.
    if current == Some(PlannerPhase::Implementation) {
        return false;
    }

    // Skill signal: a typed skill command that declares an implementation phase.
    if let Some(route) = skill_route
        && route.marks_implementation_phase
    {
        let was_none = current.is_none();
        shared.with_session(router_sid, |s| {
            s.planner_phase = Some(PlannerPhase::Implementation);
        });
        notify_user(
            shared,
            router_sid,
            format!(
                "kory · planner: skill `{}` → implementation phase",
                route.pattern
            ),
        );
        // If the session already has a pin, we need a mid-session switch.
        return !was_none;
    }

    // The pre-classifier may judge the work implementation-shaped, but only
    // the human's handoff answer or `/implement` leaves planning.
    if let Some(pre) = preclass
        && let Some(ref dec) = pre.planner_phase
        && dec.phase == PlannerPhase::Implementation
    {
        enter_planning_phase(shared, router_sid);
        notify_user(
            shared,
            router_sid,
            "kory · planner: staying in planning — present a plan before handoff",
        );
        return false;
    }

    // Default: stay in / enter planning.
    enter_planning_phase(shared, router_sid);
    false
}

/// Pick the best candidate for a planner phase via the planner strategy.
/// Used for mid-session switches when the phase upgrades post-pin.
pub(crate) fn select_planner_target(
    shared: &Arc<Shared>,
    phase: crate::config::PlannerPhase,
    class: crate::candidate::TaskClass,
    excluded: &[String],
    planner_difficulty: Option<crate::config::PlannerDifficulty>,
) -> Option<CandidateId> {
    let profile = crate::classifier::TaskProfile {
        class,
        complexity: 0.5, // neutral default
        languages: vec![],
        effort: None,
    };
    let ctx = RouteContext {
        profile,
        required_caps: RequiredCaps::default(),
        explicit_candidate: None,
        explicit_source: None,
        planner_phase: Some(phase),
        planner_difficulty,
        planner_explicit: false,
    };
    let mut pool = shared.eligible_views(&RequiredCaps::default(), class);
    if !excluded.is_empty() {
        pool.retain(|v| !view_excluded(v, excluded));
    }
    let strategy = crate::strategies::make_strategy(StrategyKind::Planner, &shared.cfg);
    strategy
        .rank(&ctx, &pool)
        .ok()?
        .into_iter()
        .next()
        .map(|r| r.candidate)
}

/// Estimate a session's confidence in [0, 1]: how fully the pinned model's
/// benchmark quality meets classified task demand, minus accumulated struggle.
fn session_confidence(shared: &Arc<Shared>, router_sid: &str) -> f64 {
    shared
        .with_session(router_sid, |s| {
            let class = s.task_class.unwrap_or(TaskClass::CodingGeneral);
            (crate::candidate::quality_confidence(s.pinned_quality, class, s.task_complexity)
                - s.struggle)
                .clamp(0.0, 1.0)
        })
        .unwrap_or(1.0)
}

/// The best eligible candidate strictly more capable (higher quality for the
/// session's task class) than the current pin — the auto-upgrade target.
///
/// The +0.05 normalized-quality margin filters out noise-level "upgrades"
/// that would forfeit a warm cache for no real capability gain. But two
/// peers can score within a hair of each other, and a session pinned on the
/// lower one whose confidence keeps dropping (a fix surviving round after
/// round) must still be able to climb onto the higher one.
/// So when nothing clears the margin, fall back to the best strictly-better
/// candidate instead of returning nothing.
/// For a planner parent whose current delegate token never connected (its
/// provider session has no router tools), the best other eligible candidate.
fn toolless_parent_target(shared: &Arc<Shared>, router_sid: &str) -> Option<CandidateId> {
    let (planner, token, current, class, excluded, pending) =
        shared.with_session(router_sid, |s| {
            (
                s.strategy == StrategyKind::Planner,
                s.delegate_token.clone(),
                s.pin.as_ref().map(|p| p.candidate.clone()),
                s.task_class.unwrap_or(TaskClass::CodingGeneral),
                s.excluded.clone(),
                s.pending_switch.is_some(),
            )
        })?;
    let (token, current) = (token?, current?);
    {
        // Only where helpers demonstrably connect in this process (every live worker
        // uses one); a host or fixture where none ever connects proves nothing.
        let connected = shared.delegate_connected.lock().unwrap();
        if !planner || pending || connected.is_empty() || connected.contains(&token) {
            return None;
        }
    }
    shared
        .eligible_views(&RequiredCaps::default(), class)
        .into_iter()
        .filter(|v| {
            v.id != current
                && !view_excluded(v, &excluded)
                && !shared.coordinator_blocks(router_sid, &v.id)
        })
        .max_by(|a, b| {
            a.quality
                .partial_cmp(&b.quality)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|v| v.id)
}

/// The candidate a failover moved this session away from, when it is eligible
/// again (not cordoned, quarantined or excluded) and no switch is already
/// pending. None while the session still sits on it or it remains unavailable.
fn failback_target(shared: &Arc<Shared>, router_sid: &str) -> Option<CandidateId> {
    let (origin, current, class, excluded, pending) = shared.with_session(router_sid, |s| {
        (
            s.failover_from.clone(),
            s.pin.as_ref().map(|p| p.candidate.clone()),
            s.task_class.unwrap_or(TaskClass::CodingGeneral),
            s.excluded.clone(),
            s.pending_switch.is_some(),
        )
    })?;
    let origin = origin?;
    if pending || current.is_none() || current.as_ref() == Some(&origin) {
        return None;
    }
    let eligible = shared
        .eligible_views(&RequiredCaps::default(), class)
        .iter()
        .any(|v| v.id == origin && !view_excluded(v, &excluded));
    (eligible && !shared.coordinator_blocks(router_sid, &origin)).then_some(origin)
}

fn upgrade_target(shared: &Arc<Shared>, router_sid: &str) -> Option<CandidateId> {
    ranked_upgrade_target(shared, router_sid).filter(|t| !shared.coordinator_blocks(router_sid, t))
}

fn ranked_upgrade_target(shared: &Arc<Shared>, router_sid: &str) -> Option<CandidateId> {
    let (class, current, current_q, excluded, elevation_skill) =
        shared.with_session(router_sid, |s| {
            (
                s.task_class.unwrap_or(TaskClass::CodingGeneral),
                s.pin.as_ref().map(|p| p.candidate.clone()),
                s.pinned_quality,
                s.excluded.clone(),
                s.elevation_skill.clone(),
            )
        })?;
    let current = current?;
    let mut pool = shared.eligible_views(&RequiredCaps::default(), class);
    pool.retain(|v| v.id != current && !view_excluded(v, &excluded));
    // A skill pin's switch-target contract is `candidates`, not the global
    // quality ladder. Without this, auto-upgrade from a grok ship-pr pin
    // crowned Sol (highest score, `also_acceptable` only) the moment
    // confidence dipped.
    if let Some(pattern) = elevation_skill.as_deref()
        && let Some(route) = shared
            .cfg
            .skill_routing
            .iter()
            .find(|r| r.pattern == pattern)
    {
        pool.retain(|v| route.candidates.iter().any(|rc| view_matches(rc, v)));
    }
    let best_above = |margin: f64| {
        pool.iter()
            .filter(|v| {
                crate::candidate::quality_utility(v.quality)
                    > crate::candidate::quality_utility(current_q) + margin
            })
            .max_by(|a, b| {
                a.quality
                    .partial_cmp(&b.quality)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|v| v.id.clone())
    };
    best_above(0.05).or_else(|| best_above(f64::EPSILON))
}

/// The strongest eligible candidate strictly cheaper than the current pin —
/// the demotion target. Guarded so the landing spot won't immediately
/// re-trigger an auto-upgrade: when auto-upgrade is enabled, the target's
/// quality (minus current struggle) must clear the upgrade threshold.
///
/// When the expiring elevation is a skill route (`elevation_skill`), the
/// pool is further restricted to that route's own `candidates` — otherwise
/// demotion picks by raw cost/quality alone,
/// which can land OUTSIDE the skill's approved pool (e.g. `ship-pr` pins
/// `grok` but demotion, unaware of that contract, switched a live ship to
/// `codex/gpt-5.6-terra` because it scored higher than grok at lower cost).
fn demotion_target(shared: &Arc<Shared>, router_sid: &str) -> Option<CandidateId> {
    ranked_demotion_target(shared, router_sid).filter(|t| !shared.coordinator_blocks(router_sid, t))
}

fn ranked_demotion_target(shared: &Arc<Shared>, router_sid: &str) -> Option<CandidateId> {
    let (class, complexity, current, excluded, struggle, strategy, elevation_skill) = shared
        .with_session(router_sid, |s| {
            (
                s.task_class.unwrap_or(TaskClass::CodingGeneral),
                s.task_complexity,
                s.pin.as_ref().map(|p| p.candidate.clone()),
                s.excluded.clone(),
                s.struggle,
                s.strategy,
                s.elevation_skill.clone(),
            )
        })?;
    let current = current?;
    let current_cost = shared.candidate_runtime(&current).map(|c| c.cost_rank)?;
    let mut pool = shared.eligible_views(&RequiredCaps::default(), class);
    pool.retain(|v| v.id != current && !view_excluded(v, &excluded) && v.cost_rank < current_cost);
    if let Some(pattern) = elevation_skill.as_deref()
        && let Some(route) = shared
            .cfg
            .skill_routing
            .iter()
            .find(|r| r.pattern == pattern)
    {
        pool.retain(|v| route.candidates.iter().any(|rc| view_matches(rc, v)));
    }
    // Escalation sessions re-escalate only on fresh struggle signals, so a
    // quiet-turn demotion can't ping-pong there; the threshold guard applies
    // only where the confidence-based auto-upgrade could immediately undo
    // the demotion.
    if shared.cfg.auto_upgrade.enabled && strategy != StrategyKind::Escalation {
        let threshold = shared.cfg.auto_upgrade.confidence_threshold;
        pool.retain(|v| {
            crate::candidate::quality_confidence(v.quality, class, complexity) - struggle
                >= threshold
        });
    }
    pool.into_iter()
        .max_by(|a, b| {
            a.quality
                .partial_cmp(&b.quality)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|v| v.id)
}

/// Expire an elevated pin (escalation / auto-upgrade / skill pin) after the
/// configured run of quiet turns: queue a switch down to the strongest
/// cheaper candidate — the counterpart of escalation, so one hard patch (or
/// one ship-skill turn) doesn't pin a long session to frontier pricing
/// forever. Explicit user picks never set `elevation`, so they are never
/// demoted; re-escalation on fresh difficulty still applies (bounded by
/// `max_escalations`).
fn maybe_demote(shared: &Arc<Shared>, router_sid: &str) {
    let quiet_needed = shared.cfg.demotion.after_quiet_turns;
    if quiet_needed == 0 {
        return;
    }
    let ready = shared
        .with_session(router_sid, |s| {
            s.pin.is_some()
                && s.pending_switch.is_none()
                && s.escalation_requested.is_none()
                && s.elevation.is_some()
                && s.quiet_turns >= quiet_needed
        })
        .unwrap_or(false);
    if !ready {
        return;
    }
    let Some(target) = demotion_target(shared, router_sid) else {
        return;
    };
    let cause = shared
        .with_session(router_sid, |s| s.elevation.clone())
        .flatten()
        .unwrap_or_else(|| "elevation".to_string());
    let reason = format!("demotion: {quiet_needed} quiet turns since {cause} — verdict expired");
    shared.with_session(router_sid, |s| {
        s.pending_switch = Some(SwitchRequest {
            target: target.clone(),
            reason: reason.clone(),
            handoff: HandoffStyle::Full,
            user_pick: false,
        });
        s.elevation = None;
        s.elevation_skill = None;
        s.quiet_turns = 0;
    });
    notify_user(
        shared,
        router_sid,
        format!("kory · demoting to {target} for the next turn — {reason}"),
    );
    tracing::info!(session = router_sid, %target, reason, "demotion queued (verdict expired)");
}

/// After a turn, fold its outcome into the session's `struggle` score and, if
/// auto-upgrade is enabled and confidence has dropped below the configured
/// threshold, queue a switch to the best more-capable candidate for the next
/// prompt. Deterministic: struggle rises on token exhaustion, refusals, and
/// repeated tool failures within a turn.
fn update_confidence_and_maybe_upgrade(
    shared: &Arc<Shared>,
    router_sid: &str,
    resp: &PromptResponse,
) {
    let tool_failures = shared
        .with_session(router_sid, |s| std::mem::take(&mut s.turn_tool_failures))
        .unwrap_or(0);
    let mut delta = 0.0;
    match resp.stop_reason {
        StopReason::MaxTokens => delta += 0.3,
        StopReason::Refusal => delta += 0.5,
        _ => {}
    }
    if tool_failures >= 3 {
        delta += 0.2;
    }
    let struggled = delta > 0.0 || tool_failures > 0;
    shared.with_session(router_sid, |s| {
        if delta > 0.0 {
            s.struggle = (s.struggle + delta).min(1.0);
        }
        // Quiet-turn bookkeeping for demotion: an elevated pin expires after
        // enough turns without struggle signals. Struggle itself decays on
        // quiet turns, so one hard patch stops holding confidence down (and
        // re-triggering upgrades) long after the work turned routine.
        if s.elevation.is_some() {
            if struggled {
                s.quiet_turns = 0;
            } else {
                s.quiet_turns += 1;
                s.struggle = (s.struggle - 0.05).max(0.0);
            }
        }
    });
    maybe_demote(shared, router_sid);

    // Failback (Chordzy, 2026-11-19): a five-minute Opus `session/new` timeout
    // failed the implement-all parent over to grok-4.7, and the pin held for
    // over 90 minutes after Opus recovered (229 Opus requests by other sessions
    // in the next half hour). The coordinator then misread its own release
    // rules and malformed planner_workflow calls. Return to the candidate the
    // failover left as soon as it is eligible again, at this turn boundary.
    if let Some(target) = failback_target(shared, router_sid) {
        shared.with_session(router_sid, |s| {
            s.pending_switch = Some(SwitchRequest {
                target: target.clone(),
                reason: "failback: the candidate a failover left is eligible again".to_string(),
                handoff: HandoffStyle::Full,
                user_pick: false,
            });
            s.failover_from = None;
        });
        return;
    }

    // Toolless parent (Chordzy, 2026-11-19): after a 15:07Z re-pin the implement-all
    // parent's provider session never connected its router-delegate helper, so for
    // 30+ minutes it had no planner_workflow or delegate_task and 45 of 50 worker
    // slots sat empty. A planner parent whose current token never connected moves to
    // a fresh provider session on another eligible candidate (the failback above
    // brings it home once its original is eligible).
    if let Some(target) = toolless_parent_target(shared, router_sid) {
        shared.with_session(router_sid, |s| {
            if s.failover_from.is_none() {
                s.failover_from = s.pin.as_ref().map(|p| p.candidate.clone());
            }
            s.pending_switch = Some(SwitchRequest {
                target: target.clone(),
                reason: "re-open: this provider session never connected its router tools"
                    .to_string(),
                handoff: HandoffStyle::Full,
                user_pick: false,
            });
        });
        return;
    }

    // The `escalation` router uses its own post-turn triggers instead of the
    // confidence-threshold auto-upgrade.
    let strategy = shared
        .with_session(router_sid, |s| s.strategy)
        .unwrap_or(StrategyKind::Auto);
    if strategy == StrategyKind::Escalation {
        escalation_post_turn(shared, router_sid, resp, tool_failures);
        return;
    }

    if !shared.cfg.auto_upgrade.enabled {
        return;
    }
    // Only pinned sessions can be upgraded, and only once per pending switch.
    let can_upgrade = shared
        .with_session(router_sid, |s| {
            s.pin.is_some() && s.pending_switch.is_none()
        })
        .unwrap_or(false);
    if !can_upgrade {
        return;
    }
    let confidence = session_confidence(shared, router_sid);
    if confidence >= shared.cfg.auto_upgrade.confidence_threshold {
        return;
    }
    if let Some(target) = upgrade_target(shared, router_sid) {
        let threshold = shared.cfg.auto_upgrade.confidence_threshold;
        shared.with_session(router_sid, |s| {
            s.pending_switch = Some(SwitchRequest {
                target: target.clone(),
                reason: format!(
                    "auto-upgrade: confidence {confidence:.2} below threshold {threshold:.2}"
                ),
                handoff: HandoffStyle::Full,
                user_pick: false,
            });
            s.elevation = Some("auto-upgrade".to_string());
            s.elevation_skill = None;
            s.quiet_turns = 0;
        });
        notify_user(
            shared,
            router_sid,
            format!(
                "kory · confidence {confidence:.2} below threshold {threshold:.2}; \
                 upgrading to {target} for the next turn"
            ),
        );
        tracing::info!(
            session = router_sid,
            %target,
            confidence,
            "auto-upgrade queued"
        );
    }
}

/// Post-turn escalation for the `escalation` router: if the completed turn's
/// outcome trips a configured trigger (max-tokens/refusal stop, or tool-failure
/// churn), queue an escalation to a stronger model for the next prompt. This
/// complements the mid-turn read-volume trigger, which fires during the turn.
fn escalation_post_turn(
    shared: &Arc<Shared>,
    router_sid: &str,
    resp: &PromptResponse,
    tool_failures: u32,
) {
    let cfg = shared.cfg.routers.escalation.clone();
    let eligible = shared
        .with_session(router_sid, |s| {
            s.pin.is_some()
                && s.pending_switch.is_none()
                && s.escalations_done < cfg.max_escalations
        })
        .unwrap_or(false);
    if !eligible {
        return;
    }
    let mut reasons = Vec::new();
    if cfg.escalate_on_max_tokens && matches!(resp.stop_reason, StopReason::MaxTokens) {
        reasons.push("hit the token ceiling".to_string());
    }
    if cfg.escalate_on_refusal && matches!(resp.stop_reason, StopReason::Refusal) {
        reasons.push("refused".to_string());
    }
    if cfg.escalate_after_tool_failures > 0 && tool_failures >= cfg.escalate_after_tool_failures {
        reasons.push(format!("{tool_failures} tool failures"));
    }
    if reasons.is_empty() {
        return;
    }
    let Some(target) = escalation_target(shared, router_sid, cfg.escalation_path) else {
        return;
    };
    let reason = format!("escalation: {}", reasons.join(", "));
    shared.with_session(router_sid, |s| {
        s.pending_switch = Some(SwitchRequest {
            target: target.clone(),
            reason: reason.clone(),
            handoff: HandoffStyle::Full,
            user_pick: false,
        });
        s.escalations_done += 1;
        s.elevation = Some("escalation".to_string());
        s.elevation_skill = None;
        s.quiet_turns = 0;
    });
    notify_user(
        shared,
        router_sid,
        format!("kory · escalating to {target} for the next turn — {reason}"),
    );
    tracing::info!(session = router_sid, %target, reason, "escalation queued (post-turn)");
}

/// The instruction sent to the outgoing model asking it to summarize the
/// session before a handoff.
const HANDOFF_SUMMARY_INSTRUCTION: &str = "You are about to hand this conversation off to a different model. \
     Write a concise but complete handoff summary: the task, key decisions \
     and findings so far, the current state of the work (files changed, \
     commands run), and exactly what remains to be done. Do not continue the \
     task — only summarize.";

/// The terse counterpart, used by a `terse_handoff` skill route. The incoming
/// model is about to run a named workflow that re-derives its own state, so a
/// narrative summary is not just unnecessary — it is a liability: a long
/// session may mention several identifiers and abandoned approaches, and the
/// briefing is where the wrong one gets picked up. Ask for one referent, not a
/// story, and make "unknown" an explicitly allowed answer so the outgoing
/// model does not fill the slot with a guess.
const HANDOFF_TERSE_INSTRUCTION: &str = "You are about to hand this conversation off to a different model, \
     which will CONTINUE this work by running a named skill/workflow from the \
     start. Do not summarize the conversation. Write at most three short \
     lines:\n\
     1. TASK: the work to be done, in one line, naming the skill or workflow \
     if one is in play.\n\
     2. SUBJECT: the single concrete identifier it operates on — write \
     `unknown` if none is established. Never guess, \
     and never list more than one; if several came up, name only the one this \
     work is on.\n\
     3. NOT RE-DERIVABLE: any decision already made that the new model could \
     NOT rediscover from authoritative host state — e.g. a review finding \
     judged a false positive, or a flaky test agreed to be re-run. Write `none` if there is \
     nothing.\n\
     Omit files changed, commands run, and findings — the new model re-derives \
     those. Do not continue the task.";

/// The command the incoming model can run to read the full prior transcript.
///
/// Resolved at switch time from this process's own binary path and the live
/// state-file path, so the pointer is runnable as printed — no config path to
/// discover, no `sqlite3` binary required (dev boxes do not ship one), and no
/// assumption that `router-acp` is on the downstream agent's `PATH`.
pub(crate) fn transcript_command(shared: &Arc<Shared>, router_sid: &str) -> String {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(str::to_string))
        .unwrap_or_else(|| "kory".to_string());
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    format!(
        "{} transcript --state {} --session {}",
        quote(&exe),
        quote(&shared.cfg.state_file.to_string_lossy()),
        quote(router_sid)
    )
}

/// Frame a model-written handoff summary as a context block.
fn frame_summary(from: &CandidateId, summary: &str) -> String {
    format!(
        "[Handoff context — a summary of the conversation so far, written by the previous model \
         ({from}). You are picking up this work; treat it as established context.]\n\n{summary}\n\n\
         [End of handoff context. The user's message follows.]"
    )
}

/// Provide a SQLite history lookup when the previous model cannot summarize.
pub(crate) fn frame_lookup(shared: &Arc<Shared>, router_sid: &str) -> String {
    crate::restoration::lookup_context(shared, router_sid)
        .into_iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect()
}

/// Frame a terse briefing as a context block.
///
/// Deliberately unlike `frame_summary`: it tells the incoming model that the
/// briefing is INCOMPLETE by design, that concrete state must be re-derived
/// from the repository rather than inferred from the words above, and where to
/// get the full record if it needs one. The "verify before you act on an
/// identifier" line is the load-bearing part — the failure mode this whole
/// path exists to avoid is a confident model acting on the wrong PR.
fn frame_terse(from: &CandidateId, briefing: &str, transcript_cmd: &str) -> String {
    format!(
        "[Handoff context — you are picking up work in progress from {from}. This is a \
         deliberately TERSE briefing, not a summary: it carries the task, its subject, and \
         anything not re-derivable from authoritative host state, and nothing else.\n\
         Re-derive concrete state from the host context and available tools rather than assuming \
         it. Verify any identifier below before you act on it, and if it reads `unknown`, resolve \
         it from authoritative host state — do not guess.\n\
         The full prior transcript, including tool calls, is available if you need detail this \
         briefing omits:\n\
         \x20   {transcript_cmd}\n\
         ]\n\n{briefing}\n\n\
         [End of handoff context. The user's message follows.]"
    )
}

/// Switch a pinned session to `target` mid-conversation: ask the current
/// model to brief its successor, open a fresh downstream session on the
/// target, seed it with that briefing (prepended to the next prompt), re-pin,
/// and close the old session. Context does not transfer via ACP, so the
/// briefing IS the handoff. `style` chooses how much of it to carry — see
/// `HandoffStyle`. Returns the switch disclosure lines.
/// Name the candidate's actual status instead of the generic
/// "not verified, quarantined, or lacking a required capability" + re-auth
/// hint. Auth failures are handled before rank; this is the Invalid / Down path.
fn static_unrouteable_message(
    shared: &Shared,
    err: &str,
    override_: Option<&CandidateId>,
) -> String {
    let chosen = override_.cloned().or_else(|| {
        shared
            .cfg
            .routers
            .static_
            .candidate
            .as_deref()
            .and_then(CandidateId::parse)
    });
    let Some(id) = chosen else {
        return err.to_string();
    };
    match shared.candidate_status(&id) {
        Some(CandidateStatus::Invalid(reason)) => {
            format!("static candidate `{id}` is not routeable ({reason})")
        }
        Some(CandidateStatus::Down(reason)) => {
            format!("static candidate `{id}` is not routeable (downstream down: {reason})")
        }
        Some(CandidateStatus::AuthPending) => {
            format!("static candidate `{id}` is not routeable (authentication pending)")
        }
        Some(CandidateStatus::Unverified) => {
            format!("static candidate `{id}` is not routeable (not yet verified)")
        }
        Some(CandidateStatus::Routeable) | None => err.to_string(),
    }
}

/// Queue the switch that returns a coordinator's automatic off-pool pin to
/// `planning_candidates`. A human pick stays where it is.
fn queue_coordinator_return(shared: &Arc<Shared>, router_sid: &str) {
    let Some((pin, user_pick, class, mut excluded)) = shared
        .with_session(router_sid, |s| {
            s.coordinator.then(|| {
                (
                    s.pin.as_ref().map(|p| p.candidate.clone()),
                    s.pin_user_pick,
                    s.task_class.unwrap_or(TaskClass::CodingGeneral),
                    s.excluded.clone(),
                )
            })
        })
        .flatten()
    else {
        return;
    };
    excluded.extend(
        shared
            .agent_configs()
            .into_iter()
            .filter(|agent| agent.interactive_only)
            .map(|agent| format!("{}/{}", agent.name, "*")),
    );
    if let Some(pin) = pin
        && (shared.interactive_only(&pin) || (!user_pick && !shared.in_planning_pool(&pin)))
        && shared
            .with_session(router_sid, |s| s.pending_switch.is_none())
            .unwrap_or(false)
        && let Some(target) = select_planner_target(
            shared,
            crate::config::PlannerPhase::Planning,
            class,
            &excluded,
            None,
        )
        .filter(|t| shared.in_planning_pool(t))
    {
        shared.with_session(router_sid, |s| {
            s.pending_switch = Some(SwitchRequest {
                target,
                reason: format!("coordinator returns from {pin} to planning_candidates"),
                handoff: HandoffStyle::Full,
                user_pick: false,
            });
        });
    }
}

/// The session became a planner run's durable parent: it selects, assigns and
/// reviews work on `planning_candidates`, and only its children use
/// `implementation_candidates`. Disclosed on every admission.
fn enter_planner_parent(shared: &Arc<Shared>, router_sid: &str, coordinator: &mut bool) {
    shared.with_session(router_sid, |s| s.coordinator = true);
    if !*coordinator {
        *coordinator = true;
        // A directive parsed earlier in the prompt already chose the switch.
        if shared
            .with_session(router_sid, |s| s.pending_switch.is_none())
            .unwrap_or(false)
        {
            queue_coordinator_return(shared, router_sid);
        }
    }
    notify_user(
        shared,
        router_sid,
        "kory · planner parent: planning_candidates — this session selects, \
         assigns and reviews work; its children use implementation_candidates",
    );
}

/// A coordinator only leaves `planning_candidates` on a human pick. Anything
/// else (planner upgrade, skill route, escalation, demotion) is
/// refused and disclosed; the session stays on its current model.
fn refuse_coordinator_switch(shared: &Arc<Shared>, router_sid: &str, sw: &SwitchRequest) -> bool {
    if sw.user_pick || !shared.coordinator_blocks(router_sid, &sw.target) {
        return false;
    }
    notify_user(
        shared,
        router_sid,
        format!(
            "kory · coordinator: refused switch to {} ({}) — coordinator sessions stay \
             on planning_candidates unless a human picks the model",
            sw.target, sw.reason
        ),
    );
    true
}

fn interactive_route_error(candidate: &CandidateId, use_case: &str) -> AcpError {
    AcpError::invalid_params().data(format!(
        "{candidate}: interactive_only excludes this provider from {use_case}"
    ))
}

pub(crate) async fn switch_pin(
    shared: &Arc<Shared>,
    router_sid: &str,
    target: &CandidateId,
    reason: &str,
    style: HandoffStyle,
    user_pick: bool,
) -> Result<Vec<String>, AcpError> {
    handoff_pin(shared, router_sid, target, reason, style, user_pick, false).await
}

// The watchdog may drop the switch future while the adapter is summarizing.
struct SummaryCapture<'a> {
    shared: &'a Shared,
    sid: &'a str,
    buffer: Arc<Mutex<String>>,
}

impl<'a> SummaryCapture<'a> {
    fn begin(shared: &'a Shared, sid: &'a str) -> Self {
        let buffer = Arc::new(Mutex::new(String::new()));
        shared.with_session(sid, |s| s.capturing_summary = Some(buffer.clone()));
        Self {
            shared,
            sid,
            buffer,
        }
    }
}

// A summary is optional. Leave time for history fallback within the cutover deadline.
async fn bounded_summary<T>(
    request: impl std::future::Future<Output = T>,
    cancel: impl FnOnce(),
) -> Option<T> {
    match tokio::time::timeout(std::time::Duration::from_secs(30), request).await {
        Ok(reply) => Some(reply),
        Err(_) => {
            cancel();
            None
        }
    }
}

impl Drop for SummaryCapture<'_> {
    fn drop(&mut self) {
        self.shared.with_session(self.sid, |s| {
            if s.capturing_summary
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &self.buffer))
            {
                s.capturing_summary = None;
            }
        });
    }
}

async fn handoff_pin(
    shared: &Arc<Shared>,
    router_sid: &str,
    target: &CandidateId,
    reason: &str,
    style: HandoffStyle,
    user_pick: bool,
    allow_same_target: bool,
) -> Result<Vec<String>, AcpError> {
    let automated = shared
        .with_session(router_sid, |s| s.coordinator || s.external_worker)
        .unwrap_or(false);
    if automated && shared.interactive_only(target) {
        return Err(interactive_route_error(
            target,
            "coordinator or worker routing",
        ));
    }
    // Read the pin directly (not `pinned_route`, which requires a *live*
    // downstream): an outage may have killed the old process, and we still
    // want to switch away from it using the SQLite lookup fallback.
    let Some((old_candidate, old_down_sid, old_process_key)) = shared
        .with_session(router_sid, |s| {
            s.pin.as_ref().map(|p| {
                (
                    p.candidate.clone(),
                    p.downstream_sid.clone(),
                    p.process_key.clone(),
                )
            })
        })
        .flatten()
    else {
        return Err(AcpError::internal_error().data("cannot switch: session is not pinned"));
    };
    if !allow_same_target
        && target == &old_candidate
        && shared.route_for(&old_process_key, &old_down_sid).is_some()
    {
        return Ok(vec![]); // already there
    }
    // Validate the target BEFORE summarizing, so an unknown/dead candidate
    // (e.g. `switch=claude/opus` when only `opus[1m]` is declared) fails fast
    // and the session stays put without a wasted summary turn.
    if shared.candidate_runtime(target).is_none() {
        return Err(AcpError::invalid_params().data(format!(
            "cannot switch to {target}: not a routeable candidate (check the exact `agent/model` \
             id, including any `[1m]` suffix)"
        )));
    }

    // A target whose process is missing (died, or never spawned because the
    // boot auth probe said logged out) is started here, before the summary:
    // the routing pool drops such targets, so without this a switch onto one
    // could never succeed and the session stayed on the model it was leaving.
    if let Some(key) = shared.candidate_runtime(target).map(|r| r.process_key) {
        ensure_target_ready(shared, target, &key).await?;
    }
    if shared
        .candidate_view_serving(target, TaskClass::CodingGeneral)
        .is_none()
    {
        return Err(AcpError::internal_error().data(format!(
            "cannot switch to {target}: the model is currently unavailable (cordoned, \
             unauthenticated, or still starting)"
        )));
    }

    // 1. Build the handoff. Preferred path: ask the outgoing model to
    //    summarize (capturing its text instead of relaying it). If that model
    //    is offline/rate-limited/crashed, or refuses, or produces nothing,
    //    fall back to a SQLite history lookup reference — which
    //    needs nothing from the old model. A model that cannot serve right now
    //    (cordoned, quarantined, exhausted, dead) is not asked at all.
    let class = shared
        .with_session(router_sid, |session| session.task_class)
        .flatten()
        .unwrap_or(TaskClass::CodingGeneral);
    // Usage/reserve cordons also exclude summary requests: use saved history.
    let live_conn = (!automated || !shared.interactive_only(&old_candidate))
        .then(|| shared.candidate_view_serving(&old_candidate, class))
        .flatten()
        .and_then(|_| shared.route_for(&old_process_key, &old_down_sid))
        .and_then(|_| shared.target_conn(&old_process_key));
    let summary = if let Some(conn) = &live_conn {
        let capture = SummaryCapture::begin(shared, router_sid);
        let buffer = capture.buffer.clone();
        let instruction = match style {
            HandoffStyle::Full => HANDOFF_SUMMARY_INSTRUCTION,
            HandoffStyle::Terse => HANDOFF_TERSE_INSTRUCTION,
        };
        let summary_prompt = PromptRequest::new(
            old_down_sid.clone(),
            vec![ContentBlock::from(instruction.to_string())],
        );
        let _llm_turn = shared.llm_proxy.begin_turn(
            old_process_key.clone(),
            router_sid.to_string(),
            router_sid.to_string(),
            old_down_sid.clone(),
            old_candidate.clone(),
            class,
        );
        let request = send_primary_prompt(
            shared,
            router_sid,
            &old_candidate,
            Some(conn.clone()),
            summary_prompt,
            None,
        );
        let reply = bounded_summary(request, || {
            let _ = conn.send_notification(CancelNotification::new(old_down_sid.clone()));
        })
        .await;
        drop(capture);
        // A refused summary is still a real failure of the outgoing model
        // (a spend cap, a usage limit): record it so the model is cordoned.
        if let Some((Err(err), _)) = &reply {
            let failure = crate::limits::classify_failure(err);
            apply_failure(shared, &old_candidate, err, &failure);
        }
        let ok = matches!(reply, Some((Ok(_), _)));
        let captured = buffer.lock().unwrap().clone();
        // A capacity notice in place of the summary is the same failure.
        let at_capacity = ok && crate::limits::response_is_model_capacity(&captured);
        if at_capacity {
            let err = AcpError::internal_error().data(captured.trim().to_string());
            apply_failure(
                shared,
                &old_candidate,
                &err,
                &crate::limits::FailureClass::ModelAtCapacity,
            );
        }
        // Accept only a real summary; a too-short/empty capture or an error
        // means the model didn't actually summarize.
        if ok && !at_capacity && captured.trim().len() >= 20 {
            Some(captured)
        } else {
            tracing::warn!(
                session = router_sid,
                from = %old_candidate,
                ok,
                timed_out = reply.is_none(),
                len = captured.trim().len(),
                "handoff summary failed; providing SQLite history lookup"
            );
            None
        }
    } else {
        tracing::warn!(
            session = router_sid,
            from = %old_candidate,
            "outgoing model cannot serve; providing SQLite history lookup"
        );
        None
    };

    // Framed handoff block + a kind tag for the disclosure.
    let transcript_cmd = transcript_command(shared, router_sid);
    let (handoff, handoff_note): (Option<String>, &str) = match (summary, style) {
        (Some(s), HandoffStyle::Terse) => (
            Some(frame_terse(&old_candidate, &s, &transcript_cmd)),
            "briefed by the previous model (terse; state re-derived from the repo)",
        ),
        (Some(s), HandoffStyle::Full) => (
            Some(frame_summary(&old_candidate, &s)),
            "summarized by the previous model",
        ),
        (None, _) => (
            Some(frame_lookup(shared, router_sid)),
            "previous model unavailable — saved conversation available through SQLite lookup",
        ),
    };

    // 2. Open a fresh session on the target with the same workspace + MCP.
    let (cwd, dirs, client_mcp, applied_mode) = shared
        .with_session(router_sid, |s| {
            (
                s.cwd.clone(),
                s.additional_directories.clone(),
                s.mcp_servers.clone(),
                s.applied_mode.clone(),
            )
        })
        .ok_or_else(|| AcpError::invalid_params().data("unknown session"))?;
    let (mcp_servers, delegate_attached) =
        mcp_servers_for_pin(shared, router_sid, target, &client_mcp)?;
    let opening = open_downstream_session(
        shared,
        target,
        cwd,
        dirs,
        mcp_servers,
        DownstreamRoute::Primary {
            router_sid: router_sid.to_string(),
        },
    )
    .await;
    let opened = match opening {
        Ok(opened) => opened,
        Err(error) => {
            crate::delegate_mcp::drop_parent_tokens(shared, router_sid);
            return Err(error);
        }
    };

    // 3. Re-pin, seed the summary as context for the next prompt, reset the
    //    confidence baseline to the new (more capable) model.
    let pin_quality = shared
        .with_session(router_sid, |s| s.task_class)
        .flatten()
        .map(|class| shared.scores_for(router_sid, target).quality(class))
        .unwrap_or(0.5);
    shared.with_session(router_sid, |s| {
        s.pin = Some(PinInfo {
            candidate: target.clone(),
            process_key: opened.process_key.clone(),
            downstream_sid: opened.downstream_sid.clone(),
            available_modes: opened
                .modes
                .as_ref()
                .map(|m| {
                    m.available_modes
                        .iter()
                        .map(|md| md.id.0.to_string())
                        .collect()
                })
                .unwrap_or_default(),
        });
        s.pinned_quality = pin_quality;
        s.struggle = 0.0;
        s.pending_switch = None;
        s.pending_context = handoff.clone();
        s.pending_delegation_directive = None;
        s.delegation_directive_active = false;
        s.native_effort_options = opened.config_options.clone();
        refresh_pinned_effort(&shared.runtime_config(), &shared.scores(), s);
        if delegate_attached && shared.cfg.delegation.inject_prompt {
            s.pending_delegation_directive = Some(target.clone());
        }
    });
    republish_session_title(shared, router_sid);
    disclose_provisional_pin(shared, router_sid, target);
    report_repin(
        shared,
        router_sid,
        &old_candidate,
        &old_down_sid,
        target,
        &opened.downstream_sid,
        reason,
    )
    .await;

    // 4. Re-apply the session mode on the new downstream (best effort).
    if let Some(requested) = applied_mode {
        let modes: Vec<String> = opened
            .modes
            .as_ref()
            .map(|m| {
                m.available_modes
                    .iter()
                    .map(|md| md.id.0.to_string())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(mode_id) = resolve_mode_id(shared, &target.agent, &requested, &modes) {
            let set = SetSessionModeRequest::new(opened.downstream_sid.clone(), mode_id);
            let _ = opened.conn.send_request(set).block_task().await;
        }
    }

    shared.with_session(router_sid, |s| {
        s.pin_user_pick = user_pick;
        // Outage recovery reads the human pick from the override, so a human
        // switch must land there too.
        if user_pick {
            s.candidate_override = Some(target.clone());
            s.candidate_override_source = Some(OverrideSource::UserPick);
        }
    });

    // 5. Persist + close the old session. Keep classification and explicit
    // effort provenance through the switch so resume resolves the same policy.
    let mut routing = shared
        .state
        .lock()
        .unwrap()
        .get(router_sid)
        .and_then(|s| s.routing)
        .and_then(|r| r.as_object().cloned())
        .unwrap_or_default();
    routing.extend(
        json!({
            "strategy": "switch", "candidate": target.to_string(),
            "from": old_candidate.to_string(), "reason": reason, "user_pick": user_pick,
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    shared.state.lock().unwrap().upsert(
        router_sid.to_string(),
        PersistedSession {
            agent: target.agent.clone(),
            model: target.model.clone(),
            downstream_session_id: opened.downstream_sid.clone(),
            cwd: shared
                .with_session(router_sid, |s| s.cwd.clone())
                .unwrap_or_default(),
            additional_directories: shared
                .with_session(router_sid, |s| s.additional_directories.clone())
                .unwrap_or_default(),
            // Record the switch lineage: the downstream session this router
            // session was pinned to before this switch.
            prior_session_id: Some(old_down_sid.clone()),
            routing: Some(serde_json::Value::Object(routing)),
            ..Default::default()
        },
    );
    crate::restoration::checkpoint(shared, router_sid)?;
    // A restarted adapter may reuse its session ids from the beginning. In
    // that case the replacement route has the same process key and session id
    // as the stale pin. Closing the stale tuple would unregister the fresh
    // route we just installed.
    if old_process_key != opened.process_key || old_down_sid != opened.downstream_sid {
        close_downstream_session(shared, &old_process_key, &old_down_sid);
    }
    {
        let mut headroom = shared.headroom.lock().unwrap();
        headroom.record_session(&target.agent);
    }
    tracing::info!(session = router_sid, from = %old_candidate, to = %target, reason, handoff = handoff_note, "session model switched");

    if allow_same_target && target == &old_candidate {
        shared.state.lock().unwrap().set_context_used(router_sid, 0);
        Ok(vec![
            format!("kory · parent context refreshed — {reason}; model {target}; {handoff_note}"),
            "note: conversation compacted into a fresh downstream context".to_string(),
        ])
    } else {
        Ok(vec![
            format!("kory · switched {old_candidate} → {target} — {reason}"),
            format!(
                "note: {handoff_note}; the new model does not see the earlier transcript verbatim"
            ),
        ])
    }
}

fn is_compact_prompt(prompt: &[ContentBlock]) -> bool {
    let mut typed = String::new();
    for block in prompt {
        let ContentBlock::Text(t) = block else {
            return false;
        };
        typed.push_str(&crate::accounts::without_turn_context(&t.text));
        typed.push('\n');
    }
    let trimmed = typed.trim();
    trimmed.eq_ignore_ascii_case("/compact")
        || trimmed
            .get(..9)
            .is_some_and(|head| head.eq_ignore_ascii_case("/compact "))
        || trimmed.eq_ignore_ascii_case("/summarize")
}

fn emit_context_reset_update(shared: &Arc<Shared>, router_sid: &str) {
    let raw_size = shared
        .with_session(router_sid, |s| {
            s.parent_handoff.used = 0;
            s.parent_handoff.raw_size
        })
        .unwrap_or(0);
    if raw_size > 0
        && let Some(upstream) = shared.upstream()
    {
        let _ = upstream.send_notification(SessionNotification::new(
            router_sid.to_string(),
            SessionUpdate::UsageUpdate(agent_client_protocol::schema::v1::UsageUpdate::new(
                0, raw_size,
            )),
        ));
    }
}

async fn handle_compact_command(
    shared: Arc<Shared>,
    router_sid: String,
    responder: Responder<PromptResponse>,
) -> Result<(), AcpError> {
    if crate::planner_preempt::router_turn_in_flight(&shared, &router_sid) {
        let _ = crate::planner_preempt::preempt(
            &shared,
            &router_sid,
            crate::planner_preempt::Reason::ContextHandoff,
        )
        .await;
    }

    match crate::planner_handoff::compact_now(&shared, &router_sid).await {
        Ok(true) => {
            emit_context_reset_update(&shared, &router_sid);
            flush_pending_disclosure(&shared, &router_sid);
            crate::accounts::emit(
                &shared,
                &router_sid,
                "Context compacted via live planner handoff.",
            );
            return responder.respond(PromptResponse::new(StopReason::EndTurn));
        }
        Ok(false) => {}
        Err(err) => {
            crate::accounts::emit(&shared, &router_sid, &format!("Could not compact: {err}"));
            return responder.respond(PromptResponse::new(StopReason::EndTurn));
        }
    }

    let pin_state = shared
        .with_session(&router_sid, |s| {
            s.pin
                .as_ref()
                .map(|pin| (pin.candidate.clone(), s.pin_user_pick))
        })
        .flatten();
    let Some((target, user_pick)) = pin_state else {
        crate::accounts::emit(
            &shared,
            &router_sid,
            "Nothing to compact yet — this session has no active model context.",
        );
        return responder.respond(PromptResponse::new(StopReason::EndTurn));
    };

    match handoff_pin(
        &shared,
        &router_sid,
        &target,
        "operator /compact",
        HandoffStyle::Full,
        user_pick,
        true,
    )
    .await
    {
        Ok(notices) => {
            if !notices.is_empty() {
                queue_notice(&shared, &router_sid, notices);
            }
            emit_context_reset_update(&shared, &router_sid);
            flush_pending_disclosure(&shared, &router_sid);
            crate::accounts::emit(&shared, &router_sid, "Context compacted.");
        }
        Err(err) => {
            let detail = err
                .data
                .as_ref()
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&err.message);
            crate::accounts::emit(
                &shared,
                &router_sid,
                &format!("Could not compact: {detail}"),
            );
        }
    }
    responder.respond(PromptResponse::new(StopReason::EndTurn))
}

/// True when a prompt is goose's session-title/name meta-request rather than
/// real conversational work.
pub fn is_title_generation(prompt: &[ContentBlock]) -> bool {
    let text = prompt_display_text(prompt).to_lowercase();
    text.contains("generate a short title")
        || text.contains("generate a title")
        || text.contains("short title for the above")
}

/// Answer a meta prompt (e.g. goose's title generation) on the cheapest
/// routeable candidate in a throwaway downstream session, WITHOUT pinning the
/// router session. The real first prompt then pins normally with its
/// directive intact. Falls back to a trivial synthesized reply if no
/// candidate can serve it, so goose never blocks on a title.
async fn handle_meta_prompt(
    shared: Arc<Shared>,
    router_sid: String,
    req: PromptRequest,
    responder: Responder<PromptResponse>,
) -> Result<(), AcpError> {
    // Cheapest routeable candidate (title generation is trivial).
    let mut pool = shared.eligible_views(&RequiredCaps::default(), TaskClass::Writing);
    pool.sort_by(|a, b| {
        a.cost_rank
            .cmp(&b.cost_rank)
            .then_with(|| a.config_index.cmp(&b.config_index))
    });
    let (cwd, dirs) = shared
        .with_session(&router_sid, |s| {
            (s.cwd.clone(), s.additional_directories.clone())
        })
        .unwrap_or_default();

    for view in pool {
        match open_downstream_session(
            &shared,
            &view.id,
            cwd.clone(),
            dirs.clone(),
            Vec::new(), // no MCP servers for a title
            DownstreamRoute::Primary {
                router_sid: router_sid.clone(),
            },
        )
        .await
        {
            Ok(opened) => {
                let fwd = PromptRequest::new(opened.downstream_sid.clone(), req.prompt.clone());
                let _llm_turn = shared.llm_proxy.begin_turn(
                    opened.process_key.clone(),
                    router_sid.clone(),
                    router_sid.clone(),
                    opened.downstream_sid.clone(),
                    view.id.clone(),
                    TaskClass::Writing,
                );
                let result = opened.conn.send_request(fwd).block_task().await;
                close_downstream_session(&shared, &opened.process_key, &opened.downstream_sid);
                tracing::debug!(
                    session = router_sid,
                    candidate = %view.id,
                    "title/meta prompt served without pinning"
                );
                return match result {
                    Ok(resp) => responder.respond(resp),
                    Err(err) => responder.respond_with_error(err),
                };
            }
            Err(err) => {
                tracing::debug!(candidate = %view.id, %err, "meta prompt candidate failed");
            }
        }
    }
    // No candidate served it: end the turn cleanly so goose just skips the
    // auto-title (harmless) rather than blocking.
    responder.respond(PromptResponse::new(StopReason::EndTurn))
}

// Only the prompt that acquired the initial route may release it, including
// when checkpointing fails or the routing future is cancelled.
struct InitialPin(Arc<Shared>, String);

impl Drop for InitialPin {
    fn drop(&mut self) {
        self.0.with_session(&self.1, |s| s.pinning = false);
    }
}

async fn route_and_pin(
    pin: InitialPin,
    shared: Arc<Shared>,
    router_sid: String,
    req: PromptRequest,
    responder: Responder<PromptResponse>,
) -> Result<(), AcpError> {
    let cancellation = responder.cancellation();
    let mut guard = None;
    let outcome = loop {
        let outcome = pin_session(
            &shared,
            &router_sid,
            &req.prompt,
            Some(&cancellation),
            None,
            false,
            None,
        )
        .await;
        let Err(err) = outcome else {
            break outcome;
        };
        if crate::pause::confirm_offline_after(&shared, &err).await {
            if !hold_offline(&shared, &router_sid, Some(&cancellation)).await {
                break Ok(PinOutcome::Cancelled);
            }
            continue;
        }
        match hold_unroutable(&shared, &router_sid, Some(&cancellation), &mut guard).await {
            Some(true) => {}
            Some(false) => break Ok(PinOutcome::Cancelled),
            None => break Err(err),
        }
    };
    end_hold(&shared, &router_sid, &mut guard);
    drop(pin);
    match outcome {
        Ok(PinOutcome::Pinned) => {
            send_prompt_with_failover(shared, router_sid, req, responder).await
        }
        Ok(PinOutcome::Cancelled) => responder.respond(PromptResponse::new(StopReason::Cancelled)),
        Err(err) => responder.respond_with_error(err),
    }
}

// ----------------------------------------------------------------------
// Initialize
// ----------------------------------------------------------------------

fn build_initialize_response(shared: &Arc<Shared>) -> InitializeResponse {
    let keys = shared.target_keys();
    let targets = shared.targets.lock().unwrap();
    let mut prompt = PromptCapabilities::new();
    let mut mcp = McpCapabilities::new();
    let mut any_dirs = false;
    let mut auth_methods: Vec<AuthMethod> = Vec::new();

    // Conservative union across targets that initialized (routeable or
    // auth-pending agents).
    let mut seen_agents: Vec<String> = Vec::new();
    for key in keys {
        let Some(t) = targets.get(&key) else { continue };
        let Some(init) = &t.init else { continue };
        let caps = &init.agent_capabilities;
        prompt.image |= caps.prompt_capabilities.image;
        prompt.audio |= caps.prompt_capabilities.audio;
        prompt.embedded_context |= caps.prompt_capabilities.embedded_context;
        mcp.http |= caps.mcp_capabilities.http;
        mcp.sse |= caps.mcp_capabilities.sse;
        any_dirs |= caps.session_capabilities.additional_directories.is_some();

        // Namespace downstream auth methods as `<agent>/<methodId>`. Only
        // one target per agent contributes (config-option agents have one
        // target; spawn-config targets share the same auth methods).
        if !seen_agents.contains(&t.spec.agent_name) {
            seen_agents.push(t.spec.agent_name.clone());
            for method in &init.auth_methods {
                match method {
                    AuthMethod::Agent(m) => {
                        let namespaced = AuthMethodAgent::new(
                            format!("{}/{}", t.spec.agent_name, m.id.0),
                            format!("{}: {}", t.spec.agent_name, m.name),
                        )
                        .description(m.description.clone());
                        auth_methods.push(AuthMethod::Agent(namespaced));
                    }
                    other => {
                        tracing::debug!(
                            agent = t.spec.agent_name,
                            "skipping unsupported auth method shape: {other:?}"
                        );
                    }
                }
            }
        }
    }

    let mut session_caps = SessionCapabilities::new()
        .list(Some(Default::default()))
        .delete(Some(Default::default()))
        .resume(Some(Default::default()))
        .close(Some(Default::default()));
    if any_dirs {
        session_caps = session_caps.additional_directories(Some(Default::default()));
    }

    let capabilities = AgentCapabilities::new()
        .load_session(true)
        .prompt_capabilities(prompt)
        .mcp_capabilities(mcp)
        .session_capabilities(session_caps);

    InitializeResponse::new(ProtocolVersion::V1)
        .agent_capabilities(capabilities)
        .auth_methods(auth_methods)
        .agent_info(Implementation::new("kory", env!("CARGO_PKG_VERSION")))
}

// ----------------------------------------------------------------------
// The upstream agent surface
// ----------------------------------------------------------------------

/// Serve the router as an ACP agent over the given transport (stdio in
/// production, an in-process channel in tests).
pub async fn serve(
    cfg: Config,
    transport: impl ConnectTo<AgentPeer> + 'static,
) -> Result<(), AcpError> {
    let shared = Shared::new(cfg)?;
    serve_shared(shared, transport).await
}

pub async fn serve_shared(
    shared: Arc<Shared>,
    transport: impl ConnectTo<AgentPeer> + 'static,
) -> Result<(), AcpError> {
    struct InstanceShutdownGuard(Arc<Shared>);
    impl Drop for InstanceShutdownGuard {
        fn drop(&mut self) {
            crate::accounts::cancel_all(&self.0);
            self.0.kill_downstreams();
            if let Err(err) = self.0.state.lock().unwrap().flush_log_final() {
                tracing::warn!(%err, "session_log rows lost at shutdown");
            }
        }
    }
    let _shutdown_guard = InstanceShutdownGuard(shared.clone());

    // Bind before downstream adapters spawn so their base-URL environment can
    // point at the actual ephemeral port. Failure is transparent: no env is
    // changed and ACP-turn routing continues.
    let llm_proxy_task = if shared.llm_proxy.enabled() {
        match shared.llm_proxy.bind(shared.clone()).await {
            Ok(task) => Some(task),
            Err(err) => {
                tracing::warn!(%err, "per-request LLM proxy disabled; using adapter upstreams");
                None
            }
        }
    } else {
        None
    };
    // The MCP OAuth broker's loopback listener. It serves only the project
    // servers the router is signed in to; with none, sessions are unchanged.
    let mcp_broker_task = match shared.mcp_broker.bind().await {
        Ok(task) => Some(task),
        Err(err) => {
            tracing::warn!(%err, "MCP broker disabled; sessions receive client MCP servers only");
            None
        }
    };

    // Router-owned MCP listener (Unix socket) runs independently of the ACP
    // connection; it serves delegation when configured and managed-background
    // terminals when the upstream client advertises them. Bind eagerly because
    // client capabilities arrive later during initialize.
    let listener_task = match crate::delegate_mcp::bind_listener(&shared) {
        Ok(task) => Some(task),
        Err(err) => {
            tracing::warn!(%err, "router-owned MCP tools disabled: cannot bind socket");
            None
        }
    };

    // Proactive usage-cap cordoning: poll each usage-source agent's provider
    // usage API on an interval and cordon exhausted candidates.
    let usage_task = crate::usage::spawn_usage_poller(&shared);
    let catalog_task = crate::model_catalog::spawn(&shared);

    // Lifecycle-hook events carry this process's identity; fix it now so the
    // reported start time is the router's own. Then redeliver anything a
    // previous router left in the outbox.
    crate::delegate_hook::process_identity();
    let outbox_task =
        crate::delegate_hook::spawn_outbox_flusher(&shared, std::time::Duration::from_secs(30));
    let log_task = spawn_log_flusher(&shared, std::time::Duration::from_secs(1));
    let maintenance_task = crate::maintenance::spawn(
        shared.cfg.state_file.clone(),
        shared.cfg.retention(),
        crate::maintenance::TICK_EVERY,
    );
    let planner_wake_task = crate::planner_wake::spawn(&shared);
    let agent_network_task = crate::agent_network::spawn(&shared);

    let result = build_agent(shared.clone()).connect_to(transport).await;
    crate::accounts::cancel_all(&shared);
    if let Some(task) = agent_network_task {
        task.abort();
        crate::agent_network::shutdown(&shared, std::time::Duration::from_secs(5)).await;
    }

    if let Some(task) = listener_task {
        task.abort();
    }
    if let Some(task) = usage_task {
        task.abort();
    }
    catalog_task.abort();
    if let Some(task) = outbox_task {
        task.abort();
    }
    planner_wake_task.abort();
    if let Some(task) = llm_proxy_task {
        task.abort();
    }
    if let Some(task) = mcp_broker_task {
        task.abort();
    }
    log_task.abort();
    maintenance_task.abort();
    shared.kill_downstreams();
    if let Err(err) = shared.state.lock().unwrap().flush_log_final() {
        tracing::warn!(%err, "session_log rows lost at shutdown");
    }
    result
}

fn build_agent(
    shared: Arc<Shared>,
) -> agent_client_protocol::Builder<
    AgentPeer,
    impl agent_client_protocol::HandleDispatchFrom<ClientPeer> + 'static,
    impl agent_client_protocol::RunWithConnectionTo<ClientPeer> + 'static,
> {
    let s_init = shared.clone();
    let s_auth = shared.clone();
    let s_new = shared.clone();
    let s_cfg = shared.clone();
    let s_mode = shared.clone();
    let s_prompt = shared.clone();
    let s_cancel = shared.clone();
    let s_list = shared.clone();
    let s_load = shared.clone();
    let s_resume = shared.clone();
    let s_delete = shared.clone();
    let s_close = shared.clone();
    let s_catch = shared.clone();

    AgentPeer
        .builder()
        .name("kory")
        // -------------------------------------------------- initialize
        .on_receive_request(
            move |req: InitializeRequest, responder: Responder<InitializeResponse>, cx| {
                let shared = s_init.clone();
                async move { on_initialize(shared, req, responder, cx) }
            },
            on_receive_request!(),
        )
        // -------------------------------------------------- authenticate
        .on_receive_request(
            move |req: AuthenticateRequest, responder: Responder<AuthenticateResponse>, cx| {
                let shared = s_auth.clone();
                async move { on_authenticate(shared, req, responder, cx) }
            },
            on_receive_request!(),
        )
        // -------------------------------------------------- session/new
        .on_receive_request(
            move |req: NewSessionRequest, responder: Responder<NewSessionResponse>, cx| {
                let shared = s_new.clone();
                async move { on_session_new(shared, req, responder, cx) }
            },
            on_receive_request!(),
        )
        // -------------------------------------- session/set_config_option
        .on_receive_request(
            move |req: SetSessionConfigOptionRequest,
                  responder: Responder<SetSessionConfigOptionResponse>,
                  _cx| {
                let shared = s_cfg.clone();
                async move { on_set_config_option(shared, req, responder).await }
            },
            on_receive_request!(),
        )
        // -------------------------------------------------- session/set_mode
        .on_receive_request(
            move |req: SetSessionModeRequest,
                  responder: Responder<
                agent_client_protocol::schema::v1::SetSessionModeResponse,
            >,
                  _cx| {
                let shared = s_mode.clone();
                async move {
                    let sid = sid_str(&req.session_id);
                    let requested = req.mode_id.0.to_string();
                    match shared.pinned_route(&sid) {
                        Some((conn, down_sid, candidate)) => {
                            let available = shared
                                .with_session(&sid, |s| {
                                    s.pin.as_ref().map(|p| p.available_modes.clone())
                                })
                                .flatten()
                                .unwrap_or_default();
                            match resolve_mode_id(&shared, &candidate.agent, &requested, &available)
                            {
                                Some(mode_id) => {
                                    let fwd = SetSessionModeRequest::new(down_sid, mode_id)
                                        .meta(req.meta.clone());
                                    let task_shared = shared.clone();
                                    let task_conn = conn.clone();
                                    conn.spawn(async move {
                                        match task_conn.send_request(fwd).block_task().await {
                                            Ok(resp) => {
                                                task_shared.with_session(&sid, |s| s.applied_mode = Some(requested));
                                                match crate::restoration::checkpoint(&task_shared, &sid) {
                                                    Ok(()) => { let _ = responder.respond(resp); }
                                                    Err(err) => { let _ = responder.respond_with_error(err); }
                                                }
                                            }
                                            Err(err) => { let _ = responder.respond_with_error(err); }
                                        }
                                        Ok(())
                                    })
                                }
                                None => {
                                    // Lenient: report success so mode-eager
                                    // clients (goose) keep the session alive;
                                    // the downstream stays in its own mode.
                                    tracing::warn!(
                                        session = sid,
                                        requested,
                                        ?available,
                                        "requested session mode has no equivalent on the pinned \
                                         candidate; leaving downstream mode unchanged"
                                    );
                                    responder.respond(
                                        agent_client_protocol::schema::v1::SetSessionModeResponse::new(),
                                    )
                                }
                            }
                        }
                        None => {
                            // Defer: clients like goose set their mode right
                            // after session/new, before any prompt exists.
                            let known = shared
                                .with_session(&sid, |s| {
                                    s.pending_mode = Some(requested.clone());
                                })
                                .is_some();
                            if known {
                                if let Err(err) = crate::restoration::checkpoint(&shared, &sid) {
                                    return responder.respond_with_error(err);
                                }
                                tracing::debug!(
                                    session = sid,
                                    mode = requested,
                                    "session mode deferred until the first prompt pins a candidate"
                                );
                                responder.respond(
                                    agent_client_protocol::schema::v1::SetSessionModeResponse::new(),
                                )
                            } else {
                                responder.respond_with_error(
                                    AcpError::invalid_params().data("unknown session id"),
                                )
                            }
                        }
                    }
                }
            },
            on_receive_request!(),
        )
        // -------------------------------------------------- session/prompt
        .on_receive_request(
            move |req: PromptRequest, responder: Responder<PromptResponse>, cx| {
                let shared = s_prompt.clone();
                async move { on_prompt(shared, req, responder, cx) }
            },
            on_receive_request!(),
        )
        // -------------------------------------------------- session/cancel
        .on_receive_notification(
            move |notif: CancelNotification, _cx| {
                let shared = s_cancel.clone();
                async move { on_cancel(shared, notif) }
            },
            on_receive_notification!(),
        )
        // -------------------------------------------------- session/list
        .on_receive_request(
            move |req: ListSessionsRequest, responder: Responder<ListSessionsResponse>, cx| {
                let shared = s_list.clone();
                async move { on_session_list(shared, req, responder, cx) }
            },
            on_receive_request!(),
        )
        // -------------------------------------------------- session/load
        .on_receive_request(
            move |req: LoadSessionRequest,
                  responder: Responder<agent_client_protocol::schema::v1::LoadSessionResponse>,
                  cx| {
                let shared = s_load.clone();
                async move { crate::lifecycle::on_session_load(shared, req, responder, cx) }
            },
            on_receive_request!(),
        )
        // -------------------------------------------------- session/resume
        .on_receive_request(
            move |req: ResumeSessionRequest,
                  responder: Responder<
                agent_client_protocol::schema::v1::ResumeSessionResponse,
            >,
                  cx| {
                let shared = s_resume.clone();
                async move { crate::lifecycle::on_session_resume(shared, req, responder, cx) }
            },
            on_receive_request!(),
        )
        // -------------------------------------------------- session/delete
        .on_receive_request(
            move |req: DeleteSessionRequest,
                  responder: Responder<
                agent_client_protocol::schema::v1::DeleteSessionResponse,
            >,
                  cx| {
                let shared = s_delete.clone();
                async move { crate::lifecycle::on_session_delete(shared, req, responder, cx) }
            },
            on_receive_request!(),
        )
        // -------------------------------------------------- session/close
        .on_receive_request(
            move |req: CloseSessionRequest, responder: Responder<CloseSessionResponse>, _cx| {
                let shared = s_close.clone();
                async move { crate::lifecycle::on_session_close(shared, req, responder) }
            },
            on_receive_request!(),
        )
        // ------------------------------------------ catch-all (extensions)
        // Relay extension requests/notifications carrying a pinned router
        // session id; everything else falls through to default handling.
        .on_receive_dispatch(
            move |message: Dispatch, _cx| {
                let shared = s_catch.clone();
                async move { on_catch_all(shared, message) }
            },
            on_receive_dispatch!(),
        )
}

fn on_initialize(
    shared: Arc<Shared>,
    req: InitializeRequest,
    responder: Responder<InitializeResponse>,
    cx: ConnectionTo<ClientPeer>,
) -> Result<(), AcpError> {
    if shared.initialized.swap(true, Ordering::SeqCst) {
        // Repeat initialize: answer from current state.
        return responder.respond(build_initialize_response(&shared));
    }
    let _ = shared.upstream.set(cx.clone());
    let _ = shared.client_caps.set(req.client_capabilities.clone());

    let task_shared = shared.clone();
    cx.spawn(async move {
        crate::auth::refresh_before_selection(&task_shared).await;
        let keys = task_shared.target_keys();
        // Spawn every downstream process, then probe them concurrently.
        for key in &keys {
            if task_shared.target_spec(key).is_some_and(|s| {
                task_shared
                    .agent_configs()
                    .iter()
                    .any(|a| a.name == s.agent_name && a.account_disabled)
            }) {
                continue;
            }
            if task_shared
                .target_spec(key)
                .and_then(|spec| task_shared.auth_rejection(&spec.agent_name))
                .is_some()
            {
                continue;
            }
            // An account never signed in has nothing to start with. It stays
            // down until `/login`, which starts and probes it on success.
            if task_shared
                .target_spec(key)
                .is_some_and(|spec| task_shared.never_signed_in(&spec.agent_name))
            {
                task_shared.set_target_auth_pending(key);
                continue;
            }
            if let Err(err) = start_downstream(&task_shared, key).await {
                task_shared.set_target_failed(key, &format!("failed to start: {err}"));
            }
        }
        let live: Vec<ProcessKey> = keys
            .iter()
            .filter(|k| task_shared.target_conn(k).is_some())
            .cloned()
            .collect();
        futures::future::join_all(live.iter().map(|k| probe_target(&task_shared, k))).await;
        let sweep_shared = task_shared.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SIGNED_IN_SWEEP).await;
                refresh_signed_in_targets(&sweep_shared).await;
            }
        });

        let routeable = task_shared.routeable_candidates();
        let auth_pending = task_shared.has_auth_pending();
        if routeable.is_empty()
            && !auth_pending
            && !task_shared
                .agent_configs()
                .iter()
                .any(|a| crate::accounts::provider(a).is_some())
        {
            let _ = responder.respond_with_error(AcpError::invalid_params().data(
                "kory has zero routeable candidates after config/auth/catalog validation; \
                 check agent commands and declared model ids",
            ));
            return Ok(());
        }
        if routeable.len() == 1 {
            tracing::warn!(
                "single routeable candidate: routing and delegation are inert; all sessions pin \
                 to {}",
                routeable[0].id
            );
        }
        let _ = responder.respond(build_initialize_response(&task_shared));
        Ok(())
    })
}

fn on_authenticate(
    shared: Arc<Shared>,
    req: AuthenticateRequest,
    responder: Responder<AuthenticateResponse>,
    cx: ConnectionTo<ClientPeer>,
) -> Result<(), AcpError> {
    let method = req.method_id.0.to_string();
    let Some((agent, downstream_method)) = method.split_once('/') else {
        return responder.respond_with_error(AcpError::invalid_params().data(format!(
            "auth method id `{method}` is not namespaced; expected `<agent>/<methodId>`"
        )));
    };
    if shared
        .agent_configs()
        .iter()
        .any(|a| a.name == agent && crate::accounts::provider(a).is_some())
    {
        return responder
            .respond_with_error(AcpError::invalid_params().data(
                "Use /login to authenticate this account through kory's credential manager.",
            ));
    }
    let keys = shared.target_keys_for_agent(agent);
    if keys.is_empty() {
        return responder.respond_with_error(
            AcpError::invalid_params().data(format!("unknown agent `{agent}` in auth method id")),
        );
    }
    let agent = agent.to_string();
    let downstream_method = downstream_method.to_string();
    let meta = req.meta.clone();
    cx.spawn(async move {
        let mut succeeded = false;
        let mut last_err: Option<AcpError> = None;
        for key in &keys {
            // Startup skips spawning targets whose agent is known logged out —
            // which is exactly the agent someone calls `authenticate` for. Bring
            // the process up on demand so signing in is still possible.
            if shared.target_conn(key).is_none()
                && let Err(err) = start_downstream(&shared, key).await
            {
                tracing::warn!(target = %key, error = %err, "cannot start target to authenticate");
                last_err = Some(err);
            }
            let Some(conn) = shared.target_conn(key) else {
                continue;
            };
            let fwd = AuthenticateRequest::new(downstream_method.clone()).meta(meta.clone());
            match conn.send_request(fwd).block_task().await {
                Ok(_) => succeeded = true,
                Err(err) => {
                    tracing::warn!(target = %key, error = %err, "downstream authenticate failed");
                    last_err = Some(err);
                }
            }
        }
        if !succeeded {
            let _ = responder.respond_with_error(
                last_err.unwrap_or_else(|| AcpError::internal_error().data("no live targets")),
            );
            return Ok(());
        }
        // A successful sign-in is the most authoritative positive evidence
        // there is; clear any prior rejection before re-probing so the agent's
        // candidates can become routeable again.
        crate::auth::note_authenticated(&shared.auth, &agent);
        // Re-run probe verification for this agent; success may create the
        // first routeable candidate.
        futures::future::join_all(keys.iter().map(|k| probe_target(&shared, k))).await;
        let _ = responder.respond(AuthenticateResponse::new());
        Ok(())
    })
}

fn on_session_new(
    shared: Arc<Shared>,
    req: NewSessionRequest,
    responder: Responder<NewSessionResponse>,
    cx: ConnectionTo<ClientPeer>,
) -> Result<(), AcpError> {
    if !shared.is_initialized() {
        return responder
            .respond_with_error(AcpError::invalid_request().data("initialize the router first"));
    }
    cx.spawn(async move {
        crate::auth::refresh_before_selection(&shared).await;
        // Management commands must remain accessible when every login is
        // expired. Normal prompts still enforce eligibility at pin time.
        // The id names this checkout's shard.
        let minted = shared.state.lock().unwrap().new_session_id(&req.cwd);
        let router_sid = match minted {
            Ok(sid) => sid,
            Err(e) => {
                return responder.respond_with_error(AcpError::internal_error().data(format!(
                    "cannot open router state for {}: {e}",
                    req.cwd.display()
                )));
            }
        };
        let created = (|| -> Result<(), AcpError> {
            let mut session = RouterSession::new(&shared.cfg, &req);
            let mut inherited_context = None;
            let source = req
                .meta
                .as_ref()
                .and_then(|m| m.get("router_acp"))
                .and_then(|m| m.get("continue_from"));
            if let Some(source) = source {
                let source = source.as_str().ok_or_else(|| {
                    AcpError::invalid_params().data("continue_from must be a router session id")
                })?;
                let saved = shared.state.lock().unwrap().get(source).ok_or_else(|| {
                    AcpError::invalid_params().data(format!("unknown router session id `{source}`"))
                })?;
                crate::restoration::restore_continued_config(&mut session, &saved)?;
                crate::restoration::migrate_seats(&shared, &mut session);
                session.coordinator |= meta_marks_coordinator(req.meta.as_ref());
                session.host_coordinator |= meta_marks_coordinator(req.meta.as_ref());
                session.external_worker |= meta_marks_worker(req.meta.as_ref());
                inherited_context = Some(crate::restoration::snapshot(&shared, source)?);
                session.pending_history = crate::restoration::lookup_context(&shared, &router_sid);
            }
            let config = serde_json::to_value(crate::restoration::SessionConfig::capture(&session))
                .map_err(|e| AcpError::internal_error().data(e.to_string()))?;
            let state = shared.state.lock().unwrap();
            state
                .upsert_checked(
                    router_sid.clone(),
                    PersistedSession {
                        cwd: req.cwd.clone(),
                        additional_directories: req.additional_directories.clone(),
                        session_config: Some(config),
                        ..Default::default()
                    },
                )
                .map_err(|e| {
                    AcpError::internal_error().data(format!("cannot save new router session: {e}"))
                })?;
            if let Some(inherited_context) = inherited_context
                && let Err(e) = state.log_checked(
                    &router_sid,
                    &crate::state::LogEntry {
                        kind: "inherited_context".into(),
                        role: "router".into(),
                        detail: Some(json!({"prompt": inherited_context})),
                        ..Default::default()
                    },
                )
            {
                state.remove(&router_sid);
                return Err(AcpError::internal_error()
                    .data(format!("cannot save continued conversation: {e}")));
            }
            drop(state);
            shared
                .sessions
                .lock()
                .unwrap()
                .insert(router_sid.clone(), session);
            Ok(())
        })();
        if let Err(err) = created {
            return responder.respond_with_error(err);
        }
        let options = shared.router_config_options(&router_sid);
        let _ = responder.respond(
            NewSessionResponse::new(router_sid.clone())
                .config_options(options)
                .meta(crate::restoration::response_meta(&shared, &router_sid)),
        );
        crate::accounts::advertise(&shared, &router_sid);
        Ok(())
    })
}

async fn refresh_provider_targets(shared: &Arc<Shared>, provider: &str) {
    let keys: Vec<ProcessKey> = shared
        .target_keys()
        .into_iter()
        .filter(|key| {
            let Some(spec) = shared.target_spec(key) else {
                return false;
            };
            let Some(agent) = shared
                .agent_configs()
                .into_iter()
                .find(|agent| agent.name == spec.agent_name)
            else {
                return false;
            };
            if crate::accounts::provider(&agent) != Some(provider) {
                return false;
            }
            shared.candidates.lock().unwrap().iter().any(|candidate| {
                candidate.process_key == *key
                    && matches!(
                        candidate.status,
                        CandidateStatus::AuthPending
                            | CandidateStatus::Unverified
                            | CandidateStatus::Down(_)
                    )
            })
        })
        .collect();
    for key in keys {
        if let Err(err) = crate::downstream::restart_after_repair(shared, &key).await {
            tracing::warn!(target = %key, %err, "signed-in target did not refresh");
        }
    }
}

/// How often a running router looks for accounts signed in since it started.
const SIGNED_IN_SWEEP: std::time::Duration = std::time::Duration::from_secs(60);

/// Start and probe every target whose account is now signed in but still unroutable.
/// Startup skips a rejected or never-signed-in account, and only a client asking for
/// `refresh_provider` re-probed one afterwards. On Chordzy 2026-11-19, a sign-in made in
/// another session left the running router routing only to one account while two
/// others were signed in and available.
pub(crate) async fn refresh_signed_in_targets(shared: &Arc<Shared>) {
    let in_login: HashSet<String> = shared.account_login.lock().unwrap().clone();
    let agents = shared.agent_configs();
    let keys: Vec<ProcessKey> = shared
        .target_keys()
        .into_iter()
        .filter(|key| {
            let Some(spec) = shared.target_spec(key) else {
                return false;
            };
            let Some(agent) = agents.iter().find(|a| a.name == spec.agent_name) else {
                return false;
            };
            if agent.account_disabled || in_login.contains(&agent.name) {
                return false;
            }
            if crate::accounts::provider(agent).is_none()
                || !matches!(
                    crate::credentials::availability(agent),
                    crate::auth::AuthAvailability::Authenticated
                )
            {
                return false;
            }
            shared.candidates.lock().unwrap().iter().any(|candidate| {
                candidate.process_key == *key
                    && matches!(
                        candidate.status,
                        CandidateStatus::AuthPending
                            | CandidateStatus::Unverified
                            | CandidateStatus::Down(_)
                    )
            })
        })
        .collect();
    for key in keys {
        tracing::info!(target = %key, "account signed in since startup: starting its target");
        if let Err(err) = crate::downstream::restart_after_repair(shared, &key).await {
            tracing::warn!(target = %key, %err, "signed-in target did not refresh");
        }
    }
}

async fn on_set_config_option(
    shared: Arc<Shared>,
    req: SetSessionConfigOptionRequest,
    responder: Responder<SetSessionConfigOptionResponse>,
) -> Result<(), AcpError> {
    let router_sid = sid_str(&req.session_id);
    let config_id = req.config_id.0.to_string();
    let is_router_option = config_id.starts_with("router.");

    // Connected Tools signs providers in through a short-lived router process.
    // A live chat asks for its current router options after that flow finishes.
    // Re-probe only targets whose credential store now proves authenticated so
    // the returned candidate list reflects the completed sign-in immediately.
    let refresh_provider = serde_json::to_value(&req.meta).ok().and_then(|meta| {
        meta.pointer("/router_acp/refresh_provider")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    if is_router_option && let Some(provider) = refresh_provider {
        refresh_provider_targets(&shared, &provider).await;
    }

    enum Action {
        RouterUpdated,
        AlreadyPinned,
        UnknownSession,
        UnknownConfig,
        BadValue(String),
        Forward(ConnectionTo<AgentPeer>, String),
    }

    let action = {
        let mut sessions = shared.sessions.lock().unwrap();
        match sessions.get_mut(&router_sid) {
            None => Action::UnknownSession,
            Some(session) => {
                if is_router_option {
                    let value = match &req.value {
                        SessionConfigOptionValue::ValueId { value } => value.0.to_string(),
                        _ => String::new(),
                    };
                    if config_id == "router.worker_limit" {
                        match value
                            .parse::<usize>()
                            .map_err(|_| "worker limit must be a positive integer".to_string())
                            .and_then(|limit| shared.increase_delegate_limit(limit))
                        {
                            Ok(()) => Action::RouterUpdated,
                            Err(error) => Action::BadValue(error),
                        }
                    } else if config_id == "router.effort" {
                        match EffortLevel::parse(&value) {
                            Some(EffortLevel::Auto) => {
                                session.effort_request = None;
                                refresh_pinned_effort(
                                    &shared.runtime_config(),
                                    &shared.scores(),
                                    session,
                                );
                                Action::RouterUpdated
                            }
                            Some(level) => {
                                session.effort_request = Some(level);
                                refresh_pinned_effort(
                                    &shared.runtime_config(),
                                    &shared.scores(),
                                    session,
                                );
                                Action::RouterUpdated
                            }
                            None => Action::BadValue(format!(
                                "unknown effort `{value}`; expected auto, low, medium, high, xhigh, or max"
                            )),
                        }
                    } else if session.pin.is_some() || session.pinning {
                        Action::AlreadyPinned
                    } else {
                        match config_id.as_str() {
                            "router.strategy" => match StrategyKind::parse(&value) {
                                Some(kind) => {
                                    session.strategy = kind;
                                    Action::RouterUpdated
                                }
                                None => Action::BadValue(format!(
                                    "unknown strategy `{value}`; expected auto, pareto-code, \
                                     or static"
                                )),
                            },
                            "router.candidate" => {
                                if value == "auto" {
                                    session.candidate_override = None;
                                    session.candidate_override_source = None;
                                    session.config_pin = false;
                                    Action::RouterUpdated
                                } else {
                                    match shared.cfg.resolve_reference(&value).into_iter().next() {
                                        Some(id) => {
                                            session.candidate_override = Some(id);
                                            session.candidate_override_source =
                                                Some(OverrideSource::UserPick);
                                            session.config_pin = true;
                                            Action::RouterUpdated
                                        }
                                        None => Action::BadValue(format!(
                                            "`{value}` is not `auto` or an `agent/model` \
                                             candidate id"
                                        )),
                                    }
                                }
                            }
                            _ => Action::UnknownConfig,
                        }
                    }
                } else if config_id == "model" && session.pin.is_none() && !session.pinning {
                    // ACP clients set their configured model on the session
                    // before the first prompt (goose does this unconditionally,
                    // and errors the whole run if the set is refused). router-acp
                    // picks the model itself, so the `default`/`auto` placeholder
                    // carries no preference and is accepted as a no-op. A real
                    // candidate IS a preference and must not be silently dropped —
                    // the same invariant we enforce on downstream agents that
                    // no-op our own set_config_option.
                    let value = match &req.value {
                        SessionConfigOptionValue::ValueId { value } => value.0.to_string(),
                        _ => String::new(),
                    };
                    if value.eq_ignore_ascii_case("default") || value.eq_ignore_ascii_case("auto") {
                        Action::RouterUpdated
                    } else {
                        match shared.cfg.resolve_reference(&value).into_iter().next() {
                            Some(id) => {
                                session.candidate_override = Some(id);
                                session.candidate_override_source = Some(OverrideSource::UserPick);
                                Action::RouterUpdated
                            }
                            None => Action::BadValue(format!(
                                "`{value}` is not `default` or an `agent/model` candidate id"
                            )),
                        }
                    }
                } else {
                    match &session.pin {
                        Some(pin) => {
                            let conn = shared.target_conn(&pin.process_key);
                            match conn {
                                Some(conn) => Action::Forward(conn, pin.downstream_sid.clone()),
                                None => Action::BadValue(
                                    "downstream process is no longer running".into(),
                                ),
                            }
                        }
                        None => Action::UnknownConfig,
                    }
                }
            }
        }
    };

    match action {
        Action::RouterUpdated => {
            if let Err(err) = crate::restoration::checkpoint(&shared, &router_sid) {
                return responder.respond_with_error(err);
            }
            let options = shared.router_config_options(&router_sid);
            responder.respond(SetSessionConfigOptionResponse::new(options))
        }
        Action::AlreadyPinned => responder.respond_with_error(AcpError::invalid_request().data(
            "session already pinned: router strategy/candidate cannot change after the first \
             prompt (ACP has no transcript handoff)",
        )),
        Action::UnknownSession => {
            responder.respond_with_error(AcpError::invalid_params().data("unknown session id"))
        }
        Action::UnknownConfig => responder.respond_with_error(
            AcpError::invalid_params().data(format!("unknown config option id `{config_id}`")),
        ),
        Action::BadValue(msg) => responder.respond_with_error(AcpError::invalid_params().data(msg)),
        Action::Forward(conn, down_sid) => {
            let fwd = SetSessionConfigOptionRequest::new(
                down_sid,
                req.config_id.clone(),
                req.value.clone(),
            )
            .meta(req.meta.clone());
            relay_request_to_downstream(&shared, conn, fwd, responder)
        }
    }
}

fn on_prompt(
    shared: Arc<Shared>,
    req: PromptRequest,
    responder: Responder<PromptResponse>,
    cx: ConnectionTo<ClientPeer>,
) -> Result<(), AcpError> {
    let router_sid = sid_str(&req.session_id);
    let routing_control = prompt_requests_model_switch(&shared, &router_sid, &req.prompt);
    let activity = crate::planner_wake::PromptActivity::client(&shared, &router_sid);
    let responder = responder.wrap_params(move |_, result| {
        drop(activity);
        result
    });
    match crate::goals::handle_command(&shared, &router_sid, &req.prompt) {
        Some(crate::goals::Handling::Answered) => {
            persist_runtime_context(&shared, &router_sid)?;
            return responder.respond(PromptResponse::new(StopReason::EndTurn));
        }
        Some(crate::goals::Handling::Dispatch) | None => {}
    }
    if crate::accounts::intercepts(&shared, &router_sid, &req.prompt) {
        return cx.spawn(async move {
            crate::accounts::handle_prompt(shared, router_sid, req, responder).await
        });
    }
    if is_compact_prompt(&req.prompt) {
        shared.account_menus.lock().unwrap().remove(&router_sid);
        shared.mcp_menus.lock().unwrap().remove(&router_sid);
        crate::model_menu::cancel(&shared, &router_sid);
        return cx
            .spawn(async move { handle_compact_command(shared, router_sid, responder).await });
    }
    if shared
        .with_session(&router_sid, |s| s.parent_handoff.cutting_over)
        .unwrap_or(false)
    {
        return queue_parent_prompt(&shared, &router_sid, req, responder);
    }
    // A turn parked on its managed terminals has an idle downstream and may
    // wait for hours. Queued behind it, this prompt answered at once with an
    // empty turn and waited for the watcher to exit. Hand it to the parked
    // turn, as `_session/steering` does. A mode command or model switch must
    // run as its own turn and keeps the paths below.
    if !routing_control
        && (crate::planner_workflow::human_prompt(&req)
            || shared.interactive_pin(&router_sid).is_none())
        && crate::planner_workflow::command(&req).is_none()
    {
        let parked = shared
            .background_interrupts
            .lock()
            .unwrap()
            .remove(&router_sid);
        // A wait that ended as this prompt arrived has dropped its receiver;
        // the prompt then takes the ordinary paths below.
        if let Some(interrupt) = parked
            && interrupt
                .send(BackgroundInterrupt::Steer(req.prompt.clone()))
                .is_ok()
        {
            let recorded =
                crate::planner_workflow::record_steered_input(&shared, &router_sid, &req)
                    .and_then(|()| log_user_steer(&shared, &router_sid, &req.prompt));
            if let Err(error) = recorded {
                tracing::warn!(session = router_sid, %error, "input handed to a parked turn not recorded");
            }
            tracing::info!(
                session = router_sid,
                "prompt handed to the turn parked on managed terminals"
            );
            notify_user(
                &shared,
                &router_sid,
                "kory · your message was handed to the turn waiting on its background terminals",
            );
            flush_pending_disclosure(&shared, &router_sid);
            return responder.respond(PromptResponse::new(StopReason::EndTurn));
        }
    }
    // Try live steering first. Ordinary input the adapter cannot take retains
    // its place ahead of router wakes at the next natural turn boundary.
    if crate::planner_workflow::human_prompt(&req)
        && crate::planner_preempt::router_turn_in_flight(&shared, &router_sid)
        && shared
            .with_session(&router_sid, |s| s.prompt_activity > 1)
            .unwrap_or(false)
    {
        let task_cx = cx.clone();
        return cx.spawn(async move {
            let mut req = req;
            // Either delivery aborts running tools, which the adapter reports
            // to the model as a user refusal (`planner_preempt`).
            let note = crate::planner_preempt::settle_tools(&shared, &router_sid)
                .await
                .then(|| {
                    ContentBlock::from(crate::planner_preempt::INTERRUPTED_TOOLS_NOTE.to_string())
                });
            let steered: Vec<ContentBlock> =
                note.iter().cloned().chain(req.prompt.iter().cloned()).collect();
            // A mode command must run as its own turn; anything else may be
            // steered.
            if !routing_control
                && crate::planner_workflow::command(&req).is_none()
                && crate::planner_preempt::steer_interrupting(&shared, &router_sid, &steered).await
            {
                let recorded = crate::planner_workflow::record_steered_input(
                    &shared,
                    &router_sid,
                    &req,
                )
                .and_then(|()| log_user_steer(&shared, &router_sid, &req.prompt));
                if let Err(error) = recorded {
                    tracing::warn!(session = router_sid, %error, "steered operator input not recorded");
                }
                notify_user(
                    &shared,
                    &router_sid,
                    "kory · your message was steered into the running router-owned turn",
                );
                return responder.respond(PromptResponse::new(StopReason::EndTurn));
            }
            if (routing_control || crate::planner_workflow::command(&req).is_some())
                && crate::planner_preempt::preempt(&shared, &router_sid, crate::planner_preempt::Reason::QueuedInput).await {
                // After the operator's words: a leading command must stay the
                // first block.
                if let Some(note) = note {
                    req.prompt.push(note);
                }
                return continue_prompt(shared, router_sid, req, responder, task_cx);
            }
            // Declined guidance and controls whose cancellation did not settle
            // retain their original content and priority in the parent queue.
            queue_parent_prompt(&shared, &router_sid, req, responder)
        });
    }
    if shared
        .with_session(&router_sid, |s| {
            s.strategy == StrategyKind::Planner && s.prompt_activity > 1
        })
        .unwrap_or(false)
    {
        return queue_parent_prompt(&shared, &router_sid, req, responder);
    }
    continue_prompt(shared, router_sid, req, responder, cx)
}

/// A model control must reach the router even while a router-owned planner
/// turn is active. Ordinary prose remains eligible for native steering.
fn prompt_requests_model_switch(
    shared: &Arc<Shared>,
    router_sid: &str,
    prompt: &[ContentBlock],
) -> bool {
    if shared
        .with_session(router_sid, |s| s.config_pin)
        .unwrap_or(false)
    {
        return false;
    }
    if let Ok(Some((directives, stripped))) = parse_prompt_directives(prompt) {
        return directives.switch.is_some()
            || (directives.phase.is_some()
                && directives.candidate.is_none()
                && directives.skill.is_none()
                && resolve_prompt_model_shorthand(shared, router_sid, &stripped).is_some());
    }
    let Some((reference, _)) = split_model_shorthand(prompt) else {
        return false;
    };
    if matches!(reference.to_lowercase().as_str(), "hard" | "easy") {
        return true;
    }
    resolve_session_model_ref(shared, router_sid, &reference).is_some()
}

fn resolve_prompt_model_shorthand(
    shared: &Arc<Shared>,
    router_sid: &str,
    prompt: &[ContentBlock],
) -> Option<(CandidateId, Vec<ContentBlock>)> {
    let (reference, stripped) = split_model_shorthand(prompt)?;
    let target = resolve_session_model_ref(shared, router_sid, &reference)?;
    Some((target, stripped))
}

fn resolve_session_model_ref(
    shared: &Arc<Shared>,
    router_sid: &str,
    reference: &str,
) -> Option<CandidateId> {
    let (class, excluded) = shared
        .with_session(router_sid, |session| {
            (
                session.task_class.unwrap_or(TaskClass::CodingGeneral),
                session.excluded.clone(),
            )
        })
        .unwrap_or((TaskClass::CodingGeneral, Vec::new()));
    resolve_candidate_ref(shared, reference, class, &excluded)
}

/// An operator prompt that arrives while an operator turn holds a planner
/// parent waits, with its controls, for the next parent turn.
fn queue_parent_prompt(
    shared: &Arc<Shared>,
    router_sid: &str,
    mut req: PromptRequest,
    responder: Responder<PromptResponse>,
) -> Result<(), AcpError> {
    let meta = req.meta.get_or_insert_with(Default::default);
    let router = meta.entry("router_acp").or_insert_with(|| json!({}));
    if router.get("input_id").is_none() {
        router["input_id"] = json!(uuid::Uuid::new_v4().to_string());
    }
    if let Err(error) = crate::planner_workflow::enqueue_parent_input(shared, router_sid, &req) {
        return responder.respond_with_error(AcpError::invalid_params().data(error));
    }
    notify_user(
        shared,
        router_sid,
        "kory · original input and controls retained for the next parent turn",
    );
    // Shown with this prompt's own answer. Left queued, every retained input's
    // notice waited for the next streamed text and arrived there as one burst.
    flush_pending_disclosure(shared, router_sid);
    responder.respond(PromptResponse::new(StopReason::EndTurn))
}

/// The ordinary prompt path, once the turn is this prompt's own.
fn continue_prompt(
    shared: Arc<Shared>,
    router_sid: String,
    req: PromptRequest,
    responder: Responder<PromptResponse>,
    cx: ConnectionTo<ClientPeer>,
) -> Result<(), AcpError> {
    // A client turn starts the goal's continuation count over, and its words are the
    // guidance a stalled goal was waiting for.
    shared.with_session(&router_sid, |s| {
        s.cancelled = false;
        if let Some(goal) = s.goal.as_mut() {
            goal.continuations = 0;
            if goal.status == crate::goals::Status::Stalled {
                goal.status = crate::goals::Status::Active;
            }
        }
    });
    match crate::goals::handle_command(&shared, &router_sid, &req.prompt) {
        Some(crate::goals::Handling::Answered) => {
            persist_runtime_context(&shared, &router_sid)?;
            return responder.respond(PromptResponse::new(StopReason::EndTurn));
        }
        Some(crate::goals::Handling::Dispatch) | None => {}
    }
    if crate::accounts::intercepts(&shared, &router_sid, &req.prompt) {
        return cx.spawn(async move {
            crate::accounts::handle_prompt(shared, router_sid, req, responder).await
        });
    }
    if is_compact_prompt(&req.prompt) {
        shared.account_menus.lock().unwrap().remove(&router_sid);
        shared.mcp_menus.lock().unwrap().remove(&router_sid);
        crate::model_menu::cancel(&shared, &router_sid);
        return cx
            .spawn(async move { handle_compact_command(shared, router_sid, responder).await });
    }

    // goose auto-generates a session title by sending a "Generate a short
    // title…" meta-prompt — with NO routing directive — often as the very
    // first prompt. Letting it pin the session would hijack the pin (to the
    // default strategy) before the recipe's directive-bearing prompt arrives.
    // So while the session is unpinned, answer title-gen on the cheapest
    // candidate as a throwaway that does NOT commit the pin.
    let already_pinned = shared
        .with_session(&router_sid, |s| s.pin.is_some())
        .unwrap_or(false);
    if !already_pinned && is_title_generation(&req.prompt) {
        return cx.spawn(handle_meta_prompt(
            shared.clone(),
            router_sid,
            req,
            responder,
        ));
    }

    let (req, explicit_routing, planner_needs_switch) =
        match prepare_parent_prompt(shared.clone(), router_sid.clone(), req) {
            Ok(prepared) => prepared,
            Err(error) => return responder.respond_with_error(error),
        };

    // The rest of prompt handling runs in a spawned task: ticket-context
    // enrichment shells out (async), and classification must see the ENRICHED
    // prompt — "Fix HAI-1234" routes on the ticket's real content.
    cx.spawn(async move {
        let original_blocks = req.prompt.len();
        let req = crate::tickets::enrich_prompt(&shared, &router_sid, req).await;
        if req.prompt.len() > original_blocks {
            shared.state.lock().unwrap().log(
                &router_sid,
                &crate::state::LogEntry {
                    kind: "context_injection".into(),
                    role: "router".into(),
                    detail: Some(
                        json!({"prompt": req.prompt[..req.prompt.len() - original_blocks]}),
                    ),
                    ..Default::default()
                },
            );
        }
        dispatch_prompt(
            shared,
            router_sid,
            req,
            responder,
            explicit_routing,
            planner_needs_switch,
        )
        .await
    })
}

fn queue_planner_phase_switch(shared: &Arc<Shared>, router_sid: &str) {
    // A phase changes the workflow, not model authority: a human-picked pin
    // holds until the human picks again or availability forces a failover.
    if let Some(Some(pin)) = shared.with_session(router_sid, |s| {
        s.pin_user_pick
            .then(|| s.pin.as_ref().map(|p| p.candidate.to_string()))
            .flatten()
    }) {
        notify_user(
            shared,
            router_sid,
            format!("kory · planner: phase changed · keeping your picked model {pin}"),
        );
        return;
    }
    let (class, excluded) = shared
        .with_session(router_sid, |s| {
            (
                s.task_class.unwrap_or(TaskClass::CodingGeneral),
                s.excluded.clone(),
            )
        })
        .unwrap_or((TaskClass::CodingGeneral, Vec::new()));
    if let Some(target) = select_planner_target(
        shared,
        shared
            .with_session(router_sid, |s| s.planner_phase)
            .flatten()
            .unwrap_or(crate::config::PlannerPhase::Planning),
        class,
        &excluded,
        None,
    ) {
        shared.with_session(router_sid, |s| {
            if s.pending_switch.is_none() {
                s.pending_switch = Some(SwitchRequest {
                    target,
                    reason: "planner phase change (handoff answer, /implement, or skill)"
                        .to_string(),
                    handoff: HandoffStyle::Full,
                    user_pick: false,
                });
            }
        });
    }
}

pub(crate) fn prepare_parent_prompt(
    shared: Arc<Shared>,
    router_sid: String,
    req: PromptRequest,
) -> Result<(PromptRequest, bool, bool), AcpError> {
    prepare_parent_prompt_inner(shared, router_sid, req, false)
}

pub(crate) fn prepare_queued_parent_prompt(
    shared: Arc<Shared>,
    router_sid: String,
    req: PromptRequest,
) -> Result<PromptRequest, AcpError> {
    let (req, _, needs_switch) =
        prepare_parent_prompt_inner(shared.clone(), router_sid.clone(), req, true)?;
    if needs_switch {
        queue_planner_phase_switch(&shared, &router_sid);
    }
    Ok(req)
}

fn prepare_parent_prompt_inner(
    shared: Arc<Shared>,
    router_sid: String,
    mut req: PromptRequest,
    queued: bool,
) -> Result<(PromptRequest, bool, bool), AcpError> {
    let already_pinned = shared
        .with_session(&router_sid, |s| s.pin.is_some())
        .unwrap_or(false);
    let prompt_is_data = shared
        .with_session(&router_sid, |s| s.config_pin)
        .unwrap_or(false);
    // An explicit `/plan` or `/implement` opts this session into the planner
    // workflow whatever the configured router, so `router: auto` sessions keep
    // ordinary routing until the operator asks for a plan or a run.
    if !prompt_is_data {
        let mut undirected = req.clone();
        if let Ok(Some((_, stripped))) = parse_prompt_directives(&req.prompt) {
            undirected.prompt = stripped;
        }
        if crate::planner_workflow::explicit_command(&undirected) {
            shared.with_session(&router_sid, |s| s.strategy = StrategyKind::Planner);
        }
    }
    if !prompt_is_data
        && shared
            .with_session(&router_sid, |s| s.strategy == StrategyKind::Planner)
            .unwrap_or(false)
    {
        let meta = req.meta.get_or_insert_with(Default::default);
        let router = meta.entry("router_acp").or_insert_with(|| json!({}));
        if router.get("input_id").is_none() && router.get("planner_input_id").is_none() {
            router["input_id"] = json!(uuid::Uuid::new_v4().to_string());
        }
    }
    let mut original_req = req.clone();
    if shared.with_session(&router_sid, |_| ()).is_none() {
        return Err(AcpError::invalid_params().data("unknown session id"));
    }
    let prompt_text = prompt_display_text(&req.prompt);
    shared
        .state
        .lock()
        .unwrap()
        .log_checked(
            &router_sid,
            &crate::state::LogEntry {
                kind: "user_prompt".into(),
                role: "user".into(),
                summary: prompt_text.clone(),
                detail: Some(json!({"prompt": req.prompt})),
                tokens_input: crate::state::estimate_tokens(&prompt_text),
                tokens_estimated: true,
                ..Default::default()
            },
        )
        .map_err(|err| {
            AcpError::internal_error().data(format!("cannot save router conversation: {err}"))
        })?;
    // Tracks whether the user steered routing explicitly (a `[router: …]`
    // directive or a `model:` shorthand). Either suppresses the pre-classifier
    // and planner-phase heuristics for this prompt.
    let mut explicit_routing = false;
    // Per-prompt `hard:` / `easy:` — reset so a prior prefix cannot stick.
    shared.with_session(&router_sid, |s| s.planner_difficulty = None);
    // Coordinator role is sticky: a tagged prompt sets it, an untagged one
    // never clears it. A coordinator found in Implementation (tagged late, or
    // upgraded before this guard existed) is pulled back to Planning.
    let (mut coordinator, planner_session) = shared
        .with_session(&router_sid, |s| {
            s.coordinator |= meta_marks_coordinator(req.meta.as_ref());
            s.host_coordinator |= meta_marks_coordinator(req.meta.as_ref());
            s.external_worker |= meta_marks_worker(req.meta.as_ref());
            (
                s.coordinator,
                s.strategy == StrategyKind::Planner && !s.config_pin,
            )
        })
        .unwrap_or((false, false));
    if coordinator
        && planner_session
        && shared
            .with_session(&router_sid, |s| s.planner_phase.is_none())
            .unwrap_or(false)
    {
        enter_planning_phase(&shared, &router_sid);
    }
    // An off-pool pin that no human chose (an automatic upgrade before the
    // role arrived, or a pre-guard session) goes back to the planning pool.
    // A directive or shorthand parsed below replaces this queued switch.
    if coordinator {
        queue_coordinator_return(&shared, &router_sid);
    }
    // Set when a `[router: phase=implementation]` directive upgrades a pinned
    // planning session — the same summarize-and-re-pin as a detected upgrade.
    let mut planner_needs_switch = false;

    // Routing directives: `[router: ...]` anywhere in the prompt. Always
    // stripped (the downstream model never sees them); only applied before
    // the pin.
    let directives = if prompt_is_data {
        Ok(None)
    } else {
        parse_prompt_directives(&req.prompt)
    };
    match directives {
        Ok(None) if prompt_is_data => {}
        Ok(None) => {
            // Model shorthand: a prompt beginning with `model:` (e.g. `opus:`,
            // `codex/gpt-5.5:`, `sonnet: fix this`) is a switch (post-pin) or a
            // pin steer (pre-pin) to the referenced candidate. Resolution gates
            // it — a token that doesn't name an eligible candidate is left as
            // ordinary prose. Reserved tokens: `hard:`/`easy:` subset the
            // planner pool (astra/fable vs opus/sol) without pinning a named
            // model.
            if let Some((ref_str, stripped)) = split_model_shorthand(&req.prompt) {
                let lower_ref = ref_str.to_lowercase();
                if let Some(diff) = match lower_ref.as_str() {
                    "hard" => Some(crate::config::PlannerDifficulty::Hard),
                    "easy" => Some(crate::config::PlannerDifficulty::Easy),
                    _ => None,
                } {
                    req =
                        PromptRequest::new(req.session_id.clone(), stripped).meta(req.meta.clone());
                    shared.with_session(&router_sid, |s| s.planner_difficulty = Some(diff));
                    let pool_label = match diff {
                        crate::config::PlannerDifficulty::Hard => "astra/fable",
                        crate::config::PlannerDifficulty::Easy => "opus/sol",
                    };
                    notify_user(
                        &shared,
                        &router_sid,
                        format!("kory · planner: `{lower_ref}:` prefix → {pool_label} pool"),
                    );
                    tracing::info!(
                        session = router_sid,
                        prefix = %lower_ref,
                        "planner difficulty prefix"
                    );
                    // Mid-session, still in planning: switch if the current
                    // pin is outside the requested pool.
                    let (pinned, phase, class, excluded, current) = shared
                        .with_session(&router_sid, |s| {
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
                        && phase != Some(crate::config::PlannerPhase::Implementation)
                        && let Some(target) = select_planner_target(
                            &shared,
                            crate::config::PlannerPhase::Planning,
                            class,
                            &excluded,
                            Some(diff),
                        )
                        && current.as_ref() != Some(&target)
                    {
                        shared.with_session(&router_sid, |s| {
                            s.pending_switch = Some(SwitchRequest {
                                target: target.clone(),
                                reason: format!("requested via `{lower_ref}:` prefix"),
                                handoff: HandoffStyle::Full,
                                user_pick: false,
                            });
                        });
                    }
                } else if let Some(target) =
                    resolve_session_model_ref(&shared, &router_sid, &ref_str)
                {
                    let pinned = shared
                        .with_session(&router_sid, |s| s.pin.is_some() || s.pinning)
                        .unwrap_or(false);
                    explicit_routing = true;
                    req =
                        PromptRequest::new(req.session_id.clone(), stripped).meta(req.meta.clone());
                    if pinned {
                        let target = target.clone();
                        shared.with_session(&router_sid, |s| {
                            s.usage_recovery_target = None;
                            s.pending_switch = Some(SwitchRequest {
                                target: target.clone(),
                                reason: format!("requested via `{ref_str}:` shorthand"),
                                handoff: HandoffStyle::Full,
                                user_pick: true,
                            });
                        });
                    } else {
                        let target = target.clone();
                        shared.with_session(&router_sid, |s| {
                            s.candidate_override = Some(target);
                            s.candidate_override_source = Some(OverrideSource::UserPick);
                        });
                    }
                    tracing::info!(
                        session = router_sid,
                        %target,
                        shorthand = %ref_str,
                        pinned,
                        "model shorthand routing"
                    );
                }
            }
        }
        Ok(Some((mut directives, mut stripped))) => {
            // Shorthand (`claude/haiku`, `haiku`) names the family's pinned or newest model.
            let canonical = |id: CandidateId| shared.cfg.canonical_candidate(&id);
            directives.candidate = directives.candidate.map(canonical);
            directives.switch = directives.switch.map(canonical);
            // `candidate=claude/opus` names that agent's account seats.
            directives.candidate = directives.candidate.map(|id| shared.seat_for(&id));
            directives.switch = directives.switch.map(|id| shared.seat_for(&id));
            // The host can prepend the phase to a human's model shorthand.
            if directives.phase.is_some()
                && directives.switch.is_none()
                && directives.candidate.is_none()
                && directives.skill.is_none()
                && let Some((target, remainder)) =
                    resolve_prompt_model_shorthand(&shared, &router_sid, &stripped)
            {
                directives.switch = Some(target);
                stripped = remainder;
            }
            explicit_routing = true;
            req = PromptRequest::new(req.session_id.clone(), stripped).meta(req.meta.clone());
            // Fail a bad skill route before other directive writes. The commit
            // runs after `candidate=`, so this route's order replaces that pick.
            let route_error =
                |msg| AcpError::invalid_params().data(format!("invalid routing directive: {msg}"));
            let skill_preference = match directives.skill.as_deref() {
                Some(pattern)
                    if !directives.prefer.is_empty() || !directives.exclude.is_empty() =>
                {
                    let route = lookup_skill_route(&shared.cfg.skill_routing, pattern)
                        .map_err(route_error)?;
                    Some(NamedSkillPreference {
                        route: route.clone(),
                        prefer: directives.prefer.clone(),
                        exclude: directives.exclude.clone(),
                    })
                }
                _ => None,
            };
            let named_skill = match directives.skill.as_deref() {
                Some(pattern) if skill_preference.is_none() => Some(
                    resolve_named_skill_route(&shared, &router_sid, pattern)
                        .map_err(route_error)?,
                ),
                _ => None,
            };
            let pinned_now = shared
                .with_session(&router_sid, |s| s.pin.is_some() || s.pinning)
                .unwrap_or(false);
            // `switch=` is the one directive valid mid-session: it re-pins a
            // live session onto a new candidate (summarize + hand off). Before
            // the pin it degrades to `candidate=`.
            if let Some(target) = directives.switch.clone() {
                if pinned_now {
                    shared.with_session(&router_sid, |s| {
                        s.usage_recovery_target = None;
                        s.pending_switch = Some(SwitchRequest {
                            target: target.clone(),
                            reason: "requested via [router: switch=…]".to_string(),
                            handoff: HandoffStyle::Full,
                            user_pick: true,
                        });
                    });
                    tracing::info!(session = router_sid, %target, "mid-session switch requested");
                } else {
                    shared.with_session(&router_sid, |s| {
                        s.candidate_override = Some(target);
                        s.candidate_override_source = Some(OverrideSource::UserPick);
                    });
                }
            }
            // `phase=` sets the planner phase (valid pre- and post-pin).
            // Explicit commands are reversible. Automatic detection below
            // remains monotonic and cannot undo a user's phase selection.
            // Entering Planning injects the plan-first protocol. Upgrading a
            // pinned session to Implementation queues a summarize-and-re-pin
            // so the configured implementation candidate actually takes over
            // (the elicitation answer itself never leaves the planning turn).
            if let Some(phase) = directives.phase {
                use crate::config::PlannerPhase;
                let current = shared
                    .with_session(&router_sid, |s| s.planner_phase)
                    .unwrap_or(None);
                let pinned = shared
                    .with_session(&router_sid, |s| s.pin.is_some() || s.pinning)
                    .unwrap_or(false);
                match (current, phase) {
                    (_, PlannerPhase::Planning) => {
                        enter_planning_phase(&shared, &router_sid);
                        planner_needs_switch |=
                            pinned && current != Some(PlannerPhase::Planning) && !coordinator;
                    }
                    (_, PlannerPhase::Implementation) => {
                        shared.with_session(&router_sid, |s| {
                            s.planner_phase = Some(PlannerPhase::Implementation);
                        });
                        // The accepted-plan handoff makes this session the
                        // run's durable parent, like an implementation command.
                        if planner_session && crate::planner_workflow::parent_handoff(&original_req)
                        {
                            enter_planner_parent(&shared, &router_sid, &mut coordinator);
                        }
                        if pinned && current != Some(PlannerPhase::Implementation) && !coordinator {
                            planner_needs_switch = true;
                            notify_user(
                                &shared,
                                &router_sid,
                                "kory · planner: [router: phase=implementation] → \
                                 implementation phase",
                            );
                        }
                    }
                }
            }
            // Effort and version may change on a live pin; the remaining
            // routing directives only shape the still-unmade routing decision.
            let has_pre_pin_directives = directives.strategy.is_some()
                || directives.candidate.is_some()
                || (skill_preference.is_none()
                    && (!directives.prefer.is_empty() || !directives.exclude.is_empty()))
                || directives.label.is_some();
            let applied = shared
                .with_session(&router_sid, |s| {
                    if directives.version.is_some() {
                        s.version_request = directives.version.clone();
                    }
                    if s.pin.is_some() || s.pinning {
                        if let Some(effort) = directives.effort {
                            s.effort_request = (effort != EffortLevel::Auto).then_some(effort);
                        }
                        if directives.effort.is_some() || directives.version.is_some() {
                            refresh_pinned_effort(&shared.runtime_config(), &shared.scores(), s);
                            true
                        } else {
                            false
                        }
                    } else {
                        if let Some(strategy) = directives.strategy {
                            s.strategy = strategy;
                        }
                        if let Some(candidate) = directives.candidate.clone() {
                            s.candidate_override = Some(candidate);
                            s.candidate_override_source = Some(OverrideSource::UserPick);
                        }
                        if let Some(preference) = skill_preference.clone() {
                            // Choose at pin time from the live eligible pool. The skill's
                            // exclusions are best-effort and belong only to this ranking.
                            s.candidate_override = None;
                            s.candidate_override_source = None;
                            s.preferred_candidate = None;
                            s.named_skill_preference = Some(preference);
                        } else {
                            if let Some(prefer) = directives.prefer.first() {
                                s.preferred_candidate = Some(canonical(prefer.clone()));
                            }
                            s.excluded.extend(directives.exclude.clone());
                        }
                        if directives.label.is_some() {
                            s.run_label = directives.label.clone();
                        }
                        if let Some(effort) = directives.effort {
                            s.effort_request = (effort != EffortLevel::Auto).then_some(effort);
                        }
                        true
                    }
                })
                .unwrap_or(false);
            if let Some(pin) = named_skill {
                commit_named_skill_route(&shared, &router_sid, pin);
            }
            if applied {
                tracing::info!(
                    session = router_sid,
                    ?directives,
                    "routing directives applied from prompt"
                );
            } else if has_pre_pin_directives && !restates_pin(&shared, &router_sid, &directives) {
                notify_user(
                    &shared,
                    &router_sid,
                    "kory · note: routing directive ignored (session already pinned; \
                     use switch= to change models mid-session)",
                );
            }
            // On a live pin, say which version the next request runs. A
            // version the pinned model does not declare is named, not hidden.
            let pinned = shared
                .with_session(&router_sid, |s| s.pin.as_ref().map(|p| p.candidate.clone()))
                .flatten();
            if let (Some(requested), Some(candidate)) = (directives.version.as_deref(), pinned) {
                let running = shared
                    .version_for(&router_sid, &candidate)
                    .map(|v| v.api_model)
                    .unwrap_or_else(|| shared.runtime_config().wire_api_model_unpinned(&candidate));
                let declared = requested == crate::config::DEFAULT_VERSION
                    || shared
                        .runtime_config()
                        .declared_version(&candidate, requested)
                        .is_some();
                let note = if declared {
                    format!("kory · version: {candidate} runs {running}")
                } else {
                    format!(
                        "kory · version: {requested} is not a version of {candidate}; \
                         it runs {running}"
                    )
                };
                notify_user(&shared, &router_sid, &note);
            }
        }
        Err(msg) => {
            return Err(
                AcpError::invalid_params().data(format!("invalid routing directive: {msg}"))
            );
        }
    }

    // Parse control directives from the authentic request before expanding
    // repository guidance. Bracketed examples in skills are never controls.
    if !prompt_is_data
        && shared
            .with_session(&router_sid, |s| s.strategy == StrategyKind::Planner)
            .unwrap_or(false)
    {
        if let Err(err) = crate::planner_workflow::ensure(&shared, &router_sid) {
            return Err(AcpError::invalid_params().data(err));
        }
        let current = shared
            .with_session(&router_sid, |s| s.planner_phase)
            .flatten();
        let mut admitted_command = req.clone();
        match crate::planner_workflow::user_command_from_original(
            &shared,
            &router_sid,
            &original_req,
            &mut req,
            queued,
        ) {
            Ok(Some(phase)) => {
                explicit_routing = true;
                // An implementation command makes this session a durable
                // parent: it selects, assigns and reviews work on the planning
                // pool, and only its children use implementation_candidates.
                if phase == crate::config::PlannerPhase::Implementation
                    && shared
                        .with_session(&router_sid, |s| s.coordinator)
                        .unwrap_or(false)
                {
                    enter_planner_parent(&shared, &router_sid, &mut coordinator);
                }
                planner_needs_switch |= already_pinned && current != Some(phase) && !coordinator;
                shared.with_session(&router_sid, |s| {
                    s.planner_phase = Some(phase);
                    s.pending_injects.retain(|p| {
                        !p.starts_with("[kory planner") && !p.starts_with("[kory planner")
                    });
                });
                notify_user(
                    &shared,
                    &router_sid,
                    format!("kory · explicit workflow phase: {phase:?}"),
                );
                if phase == crate::config::PlannerPhase::Implementation {
                    crate::planner_guard::with_runtime(&shared, &router_sid, |rt| {
                        rt.command_turn = true;
                    });
                }
                // A restarted client's `/implement` resumes the checkout's
                // ownerless run instead of starting an empty one.
                if phase == crate::config::PlannerPhase::Implementation
                    && !queued
                    && let Some(report) =
                        crate::planner_adopt::adopt_on_implement(shared.as_ref(), &router_sid)
                {
                    // The first shaping saw an empty destination. Replay only
                    // that admitted command's shaping against the adopted state,
                    // retaining its input identity and authentic scope. Otherwise
                    // the first real turn still carries SelectPlan while every
                    // later wake correctly prioritizes the failed deployment.
                    let input_id = crate::planner_workflow::prompt_input_id(&req)
                        .ok_or_else(|| {
                            AcpError::internal_error()
                                .data("admitted command has no input identity")
                        })?
                        .to_string();
                    admitted_command
                        .meta
                        .get_or_insert_with(Default::default)
                        .entry("router_acp")
                        .or_insert_with(|| json!({}))["input_id"] = json!(input_id);
                    crate::planner_workflow::reshape_admitted_command(
                        &shared,
                        &router_sid,
                        &original_req,
                        &mut admitted_command,
                    )
                    .map_err(|error| AcpError::internal_error().data(error))?;
                    req = admitted_command;
                    let summary = report.summary();
                    tracing::warn!(session = router_sid, from = report.from, "{summary}");
                    notify_user(&shared, &router_sid, format!("kory · {summary}"));
                    let note = crate::planner_workflow::load(&shared, &router_sid)
                        .ok()
                        .flatten()
                        .as_ref()
                        .and_then(crate::planner_workflow::continuation_brief);
                    if let Some(note) = note {
                        req.prompt
                            .push(ContentBlock::from(format!("[kory · {note}]")));
                    }
                    req.prompt.push(ContentBlock::from(format!(
                        "[kory · {summary}. Those works are now this run's. Follow the selected \
                         parent role's priority; reconcile each assignment through planner_workflow \
                         before resuming that work. Unrelated assignment reconciliation is not a \
                         prerequisite for the selected role's next action. The earlier parent's unacknowledged operator \
                         input is delivered to you right after this turn, before any other wake.]"
                    )));
                }
            }
            Ok(None) => {}
            Err(err) => return Err(AcpError::invalid_params().data(err)),
        }
    }
    // A directive in this prompt (`phase=planning`, `strategy=planner`) can
    // open the run after the early assignment above. The receipt
    // `observe_input` records from `original_req` and the id this turn
    // reconciles must then be the same one.
    if crate::planner_workflow::load(&shared, &router_sid)
        .ok()
        .flatten()
        .is_some()
        && crate::planner_workflow::prompt_input_id(&req).is_none()
    {
        let id = json!(uuid::Uuid::new_v4().to_string());
        for request in [&mut req, &mut original_req] {
            request
                .meta
                .get_or_insert_with(Default::default)
                .entry("router_acp")
                .or_insert_with(|| json!({}))["input_id"] = id.clone();
        }
    }
    if let Err(err) = crate::planner_workflow::observe_input(&shared, &router_sid, &original_req) {
        return Err(AcpError::internal_error().data(err));
    }

    // A prompt that carried only a directive (empty after stripping) is valid
    // mid-session — e.g. a bare `[router: switch=…]`. Post-pin, synthesize a
    // minimal continuation so the (possibly just-switched) model has something
    // to answer; pre-pin there is nothing to route, so it stays an error.
    if prompt_is_empty(&req.prompt) {
        if already_pinned {
            req = PromptRequest::new(
                req.session_id.clone(),
                vec![ContentBlock::from(
                    "(The user sent only a router directive, with no message. If you just took \
                     over this conversation via a model switch, briefly confirm which model you \
                     are and that you have the handoff context, then wait for their next \
                     instruction. Otherwise, ask what they'd like to do next.)"
                        .to_string(),
                )],
            )
            .meta(req.meta.clone());
        } else {
            return Err(AcpError::invalid_params()
                .data("prompt contains only a routing directive and no actual task"));
        }
    }

    crate::restoration::checkpoint(&shared, &router_sid)?;
    Ok((req, explicit_routing, planner_needs_switch))
}

/// Post-directive prompt handling: pre-classifier, skill routing, and the
/// relay/pin dispatch. Runs inside a spawned task (never on the dispatch loop);
/// the prompt has already been ticket-enriched.
async fn dispatch_prompt(
    shared: Arc<Shared>,
    router_sid: String,
    req: PromptRequest,
    responder: Responder<PromptResponse>,
    explicit_routing: bool,
    mut planner_needs_switch: bool,
) -> Result<(), AcpError> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while shared
        .with_session(&router_sid, |s| s.planner_wake_active)
        .unwrap_or(false)
    {
        if tokio::time::Instant::now() >= deadline {
            return responder.respond_with_error(AcpError::internal_error().data("previous automatic planner turn did not stop; original input is retained, retry with the same input identity"));
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    crate::auth::refresh_before_selection(&shared).await;
    // Mid-session routing (cordon escapes, skill and planner switches) picks
    // from live targets only; give dead ones their cooldown-gated respawn
    // first, as the initial pin does.
    revive_dead_targets(&shared).await;
    if shared
        .with_session(&router_sid, |s| {
            s.strategy == StrategyKind::Planner && !s.config_pin
        })
        .unwrap_or(false)
        && let Err(err) = crate::planner_workflow::ensure(&shared, &router_sid)
    {
        return responder.respond_with_error(AcpError::invalid_params().data(err));
    }
    // Pre-classifier (when enabled): one cheap ACP evaluation covering task
    // class, complexity and host dimensions. v1 = first eligible turn per
    // session. Fail-open. Explicit `[router:…]` / `model:` suppress it.
    let eligible_preclass = !explicit_routing;
    let already = shared
        .with_session(&router_sid, |s| s.preclass_done)
        .unwrap_or(true);
    let preclass = if crate::pre_classifier::should_run(
        &shared.cfg.pre_classifier,
        already,
        eligible_preclass,
    ) {
        if shared.cfg.pre_classifier.disclose {
            notify_user(
                &shared,
                &router_sid,
                "kory · pre-class start · evaluating prompt…",
            );
        }
        let result = crate::pre_classifier::evaluate(
            &shared,
            &router_sid,
            &req.prompt,
            &responder.cancellation(),
        )
        .await;

        // Backstop: `evaluate()` already falls back to the static keyword
        // classifier when the LLM walk produces no routing. If routing is
        // *still* missing (client cancel, or a future path that returns
        // `routing: None`), refuse to pin rather than invent a class here.
        // `preclass_done` stays false so a later client retry re-attempts
        // classification; there is exactly one bounded classification attempt
        // per prompt, so a failing classifier can never cascade into an
        // unbounded router-side retry loop.
        if result.routing.is_none() {
            crate::pre_classifier::disclose(&shared, &router_sid, &result);
            let msg = format!(
                "kory · pre-classifier could not classify this prompt on any evaluator \
                 ({}). Refusing to route without a classification.",
                result
                    .skip_reason
                    .as_deref()
                    .unwrap_or("no classification result")
            );
            notify_user(&shared, &router_sid, msg.clone());
            flush_pending_disclosure(&shared, &router_sid);
            return responder.respond_with_error(AcpError::internal_error().data(msg));
        }

        // Authoritative decision note MUST reach the model — UI disclosures are
        // peeled into a classify tool card and never enter the agent prompt.
        let decision_note = crate::pre_classifier::agent_decision_note(&shared.cfg, &result);
        let preclass_profile = result.routing.as_ref().map(|routing| {
            let cwd = shared
                .with_session(&router_sid, |s| s.cwd.clone())
                .unwrap_or_else(std::env::temp_dir);
            crate::classifier::TaskProfile {
                class: routing.task_class,
                complexity: routing.complexity,
                languages: cwd_language_fingerprint(&shared.rules, &cwd),
                effort: routing
                    .effort
                    .or_else(|| Some(automatic_effort(routing.task_class, routing.complexity))),
            }
        });
        shared.with_session(&router_sid, |s| {
            s.preclass_done = true;
            s.required_mcp_capabilities = result
                .routing
                .as_ref()
                .map(|routing| routing.required_capabilities.clone())
                .unwrap_or_default();
            if preclass_profile.is_some() {
                s.preclass_profile = preclass_profile;
            }
            s.pending_injects.push(decision_note);
            if !result.injects.is_empty() {
                s.pending_injects.extend(result.injects.iter().cloned());
            }
        });
        crate::pre_classifier::disclose(&shared, &router_sid, &result);
        Some(result)
    } else {
        None
    };

    let detected_skill = detect_prompt_skill_route(&shared, &router_sid, &req);

    // Planner phase (when router == planner): update the automatic phase,
    // potentially queuing a mid-session switch to an implementation model.
    // A `[router: phase=…]` directive already ran above (`explicit_routing`);
    // skip the classifier/heuristic pass so it cannot fight the directive,
    // but keep a directive-driven implementation upgrade on `planner_needs_switch`.
    if !explicit_routing {
        planner_needs_switch |=
            maybe_update_planner_phase(&shared, &router_sid, detected_skill, preclass.as_ref());
    }
    if planner_needs_switch {
        queue_planner_phase_switch(&shared, &router_sid);
    }

    if let Some(route) = detected_skill {
        apply_skill_route(&shared, &router_sid, route);
    }

    // The proactive switch off a usage-cordoned pin runs in
    // `run_primary_turn`, which router-owned turns enter too.

    enum Action {
        Relay,
        Pin(InitialPin),
        Unknown,
        Busy,
    }

    let action = {
        let mut sessions = shared.sessions.lock().unwrap();
        match sessions.get_mut(&router_sid) {
            None => Action::Unknown,
            Some(session) => match &session.pin {
                Some(_) => Action::Relay,
                None if session.pinning => Action::Busy,
                None => {
                    session.pinning = true;
                    session.cancelled = false;
                    Action::Pin(InitialPin(shared.clone(), router_sid.clone()))
                }
            },
        }
    };

    if let Err(err) = crate::restoration::checkpoint(&shared, &router_sid) {
        return responder.respond_with_error(err);
    }
    match action {
        Action::Relay => {
            // A new turn starts: clear the previous turn's cancel flag so it
            // cannot suppress failover for this prompt. Prompt accounting and
            // forwarding happen inside the failover-aware sender.
            shared.with_session(&router_sid, |s| s.cancelled = false);
            send_prompt_with_failover(shared.clone(), router_sid, req, responder).await
        }
        Action::Pin(pin) => route_and_pin(pin, shared.clone(), router_sid, req, responder).await,
        Action::Busy => responder.respond_with_error(AcpError::invalid_request().data(
            "a routing decision for this session is already in flight; await the first prompt's \
             response",
        )),
        Action::Unknown => responder.respond_with_error(
            AcpError::invalid_params().data("unknown session id (or its downstream process died)"),
        ),
    }
}

fn detect_prompt_skill_route<'a>(
    shared: &'a Arc<Shared>,
    router_sid: &str,
    req: &PromptRequest,
) -> Option<&'a SkillRoute> {
    if shared
        .with_session(router_sid, |s| s.config_pin)
        .unwrap_or(false)
    {
        return None;
    }
    let internal_role = req
        .meta
        .as_ref()
        .and_then(|m| m.get("router_acp"))
        .and_then(|m| m.get("planner_role"))
        .is_some();
    if internal_role {
        let role = req
            .meta
            .as_ref()
            .and_then(|m| m.get("router_acp"))
            .and_then(|m| m.get("planner_role"))
            .and_then(|v| {
                serde_json::from_value::<crate::planner_skills::PlannerRole>(v.clone()).ok()
            });
        let skill = role.and_then(|role| {
            crate::planner_workflow::load(shared, router_sid)
                .ok()
                .flatten()
                .and_then(|run| run.policy.roles.get(&role).map(|s| s.name.clone()))
        });
        skill.and_then(|skill| {
            shared
                .cfg
                .skill_routing
                .iter()
                .find(|r| prompt_mentions_skill(&format!("/{skill}"), &r.pattern))
        })
    } else if shared
        .with_session(router_sid, |s| s.coordinator)
        .unwrap_or(false)
        || !crate::planner_workflow::human_prompt(req)
    {
        // A coordinator follows its assigned planner role, never arbitrary
        // skill names in operator guidance, monitor messages, or wake payloads.
        None
    } else {
        detect_skill_route(&shared.cfg, &req.prompt)
    }
}

#[derive(Debug, Clone)]
struct NamedSkillPreference {
    route: SkillRoute,
    prefer: Vec<CandidateId>,
    exclude: Vec<String>,
}

impl NamedSkillPreference {
    fn rank(&self, config: &Config, pool: &[CandidateView]) -> Vec<RankedCandidate> {
        let preferred: Vec<Vec<CandidateId>> = self
            .prefer
            .iter()
            .map(|reference| {
                let text = if reference.agent.is_empty() {
                    reference.model.clone()
                } else {
                    reference.to_string()
                };
                let mut candidates = config.resolve_reference(&text);
                if candidates.is_empty() {
                    candidates.push(reference.clone());
                }
                candidates
            })
            .collect();

        let mut ranked: Vec<_> = pool
            .iter()
            .map(|view| {
                let preference = preferred
                    .iter()
                    .position(|models| models.contains(&view.id));
                let pattern = self
                    .route
                    .candidates
                    .iter()
                    .position(|pat| view_matches(pat, view));
                let tier = if view_excluded(view, &self.exclude) {
                    3
                } else if pattern.is_none() {
                    2
                } else if preference.is_none() {
                    1
                } else {
                    0
                };
                let position = match (tier, self.route.selection) {
                    (0, _) => preference.unwrap_or_default(),
                    (1, RouteSelection::FirstMatch) => pattern.unwrap_or_default(),
                    _ => 0,
                };
                (tier, position, view)
            })
            .collect();
        ranked.sort_by(|(a_tier, a_pos, a), (b_tier, b_pos, b)| {
            (a_tier, a_pos)
                .cmp(&(b_tier, b_pos))
                .then_with(|| (b.quality + b.preference).total_cmp(&(a.quality + a.preference)))
                .then_with(|| a.config_index.cmp(&b.config_index))
        });
        ranked
            .into_iter()
            .map(|(tier, position, view)| RankedCandidate {
                candidate: view.id.clone(),
                score: view.quality + view.preference,
                weights: json!({ "skill": self.route.pattern, "tier": tier, "position": position }),
                reason: format!("steered by skill `{}` routing", self.route.pattern),
                note: (!self.prefer.is_empty() && (tier != 0 || position != 0)).then(|| {
                    "preferred skill model unavailable; using the next eligible model".into()
                }),
            })
            .collect()
    }
}

/// The seat a `[router: skill=…]` directive will pin, resolved before any
/// session write. `pattern` on the result is the configured spelling.
#[derive(Debug)]
struct NamedSkillPin {
    pattern: String,
    target: CandidateId,
    handoff: HandoffStyle,
}

fn lookup_skill_route<'a>(
    routes: &'a [SkillRoute],
    pattern: &str,
) -> Result<&'a SkillRoute, String> {
    routes
        .iter()
        .find(|route| route.pattern.eq_ignore_ascii_case(pattern))
        .ok_or_else(|| format!("unknown skill route `{pattern}`"))
}

/// Resolve `pattern` to that rule's [`select_route_target`]. An unknown
/// pattern fails. A known pattern with no eligible seat fails too: keeping
/// the classifier would pick a model outside the rule.
fn resolve_named_skill_route(
    shared: &Arc<Shared>,
    router_sid: &str,
    pattern: &str,
) -> Result<NamedSkillPin, String> {
    let route = lookup_skill_route(&shared.cfg.skill_routing, pattern)?;
    let configured = route.pattern.clone();
    let (class, excluded) = shared
        .with_session(router_sid, |s| {
            (
                s.task_class.unwrap_or(TaskClass::CodingGeneral),
                s.excluded.clone(),
            )
        })
        .unwrap_or((TaskClass::CodingGeneral, Vec::new()));
    let Some(target) = select_route_target(shared, route, class, &excluded) else {
        return Err(format!("skill route `{configured}` has no available model"));
    };
    let handoff = if route.terse_handoff {
        HandoffStyle::Terse
    } else {
        HandoffStyle::Full
    };
    Ok(NamedSkillPin {
        pattern: configured,
        target,
        handoff,
    })
}

/// Apply a resolved skill pin. A live pin that is not already the route's
/// target switches to that target. An unpinned session takes the target as
/// a skill override, replacing a same-prompt `candidate=` user pick.
fn commit_named_skill_route(shared: &Arc<Shared>, router_sid: &str, pin: NamedSkillPin) {
    let current = shared
        .with_session(router_sid, |s| {
            s.named_skill_preference = None;
            s.pin.as_ref().map(|p| p.candidate.clone())
        })
        .flatten();
    let pattern = pin.pattern;
    let target = pin.target;
    if current.as_ref() == Some(&target) {
        shared.with_session(router_sid, |s| {
            s.elevation = Some(format!("skill `{pattern}`"));
            s.elevation_skill = Some(pattern);
            s.quiet_turns = 0;
            s.pending_switch = None;
        });
        return;
    }
    if current.is_some() {
        shared.with_session(router_sid, |s| {
            s.pending_switch = Some(SwitchRequest {
                target: target.clone(),
                reason: format!("skill `{pattern}` requires a {target}-class model"),
                handoff: pin.handoff,
                user_pick: false,
            });
            s.elevation = Some(format!("skill `{pattern}`"));
            s.elevation_skill = Some(pattern.clone());
            s.quiet_turns = 0;
        });
        tracing::info!(
            session = router_sid,
            skill = %pattern,
            %target,
            "skill directive switch queued"
        );
        return;
    }
    shared.with_session(router_sid, |s| {
        s.candidate_override = Some(target.clone());
        s.candidate_override_source = Some(OverrideSource::Skill(pattern.clone()));
        s.elevation = Some(format!("skill `{pattern}`"));
        s.elevation_skill = Some(pattern.clone());
        s.quiet_turns = 0;
    });
    notify_user(
        shared,
        router_sid,
        format!("kory · skill `{pattern}` steering this session to {target}"),
    );
    tracing::info!(
        session = router_sid,
        skill = %pattern,
        %target,
        "skill directive pin steered"
    );
}

fn apply_skill_route(shared: &Arc<Shared>, router_sid: &str, route: &SkillRoute) {
    // A skill mentioned in this prompt cannot replace the human's pending switch.
    if shared
        .with_session(router_sid, |s| {
            s.pending_switch
                .as_ref()
                .is_some_and(|switch| switch.user_pick)
        })
        .unwrap_or(false)
    {
        return;
    }
    // Skill routing: certain skills (e.g. ship-pr) demand a capable model class.
    // If the prompt invokes a skill, steer routing to its preferred candidates —
    // pre-pin via candidate_override, mid-session via a switch.
    //
    // "Already ok" requires the pin to still be *routeable*, not just glob-
    // matching. A pin that matches `*opus*` but is usage-cordoned (plan at
    // 100%, no overage) must fall through to the next eligible skill
    // candidate (e.g. grok) instead of staying on the dead seat.
    //
    // Acceptability and switch targets are DIFFERENT sets: the pin is fine if
    // it matches `candidates` OR `also_acceptable`, but a switch may only
    // target `candidates`. Collapsing the two (the pre-`also_acceptable`
    // behaviour) force-switches an already-better pin onto a lesser model for
    // no reason other than its absence from the target pool.
    let (class, excluded, current) = shared
        .with_session(router_sid, |s| {
            (
                s.task_class.unwrap_or(TaskClass::CodingGeneral),
                s.excluded.clone(),
                s.pin.as_ref().map(|p| p.candidate.clone()),
            )
        })
        .unwrap_or((TaskClass::CodingGeneral, Vec::new(), None));
    let already_ok = current.as_ref().is_some_and(|c| {
        route
            .candidates
            .iter()
            .chain(route.also_acceptable.iter())
            .any(|rc| candidate_matches(rc, c))
            && !is_excluded(c, &excluded)
            // "Is the CURRENT pin still serviceable?", not "would auto
            // pick it?" — an explicitly pinned legacy version satisfies
            // an approved skill pool and must not be switched away from.
            && shared
                .candidate_view(c, &RequiredCaps::default(), class)
                .is_some()
    });
    if already_ok {
        // Re-invoking the skill on an already-compliant pin is an
        // explicit restatement of the verdict, not a no-op: without this,
        // the demotion clock kept counting from the FIRST invocation, so
        // a second `/ship-pr` mid-flow did nothing to stop an elevated
        // pin expiring under it.
        //
        // Also drop a queued switch (auto-upgrade / demotion / cordon
        // escape) that would leave this pin. Observed: grok was the
        // session pin, `/finalize-pr` matched `already_ok` (grok is in
        // `candidates`), then `send_prompt_with_failover` consumed a
        // leftover auto-upgrade to Sol — `also_acceptable`, never a
        // switch target — and the skill's pin was discarded.
        let pattern = route.pattern.clone();
        shared.with_session(router_sid, |s| {
            s.elevation = Some(format!("skill `{pattern}`"));
            s.elevation_skill = Some(pattern.clone());
            s.quiet_turns = 0;
            s.pending_switch = None;
        });
    } else {
        match select_route_target(shared, route, class, &excluded) {
            Some(target) => {
                let pattern = route.pattern.clone();
                let handoff = if route.terse_handoff {
                    HandoffStyle::Terse
                } else {
                    HandoffStyle::Full
                };
                // No-op if somehow already on the picked target (e.g. pin
                // was outside the skill set but equal by coincidence).
                if current.as_ref() == Some(&target) {
                    shared.with_session(router_sid, |s| {
                        s.elevation = Some(format!("skill `{pattern}`"));
                        s.elevation_skill = Some(pattern.clone());
                        s.quiet_turns = 0;
                    });
                } else if current.is_some() {
                    shared.with_session(router_sid, |s| {
                        s.pending_switch = Some(SwitchRequest {
                            target: target.clone(),
                            reason: format!("skill `{pattern}` requires a {target}-class model"),
                            handoff,
                            user_pick: false,
                        });
                        s.elevation = Some(format!("skill `{pattern}`"));
                        s.elevation_skill = Some(pattern.clone());
                        s.quiet_turns = 0;
                    });
                    tracing::info!(session = router_sid, skill = %pattern, %target, "skill switch queued");
                } else {
                    // Pre-pin: an explicit UserPick (`[router: candidate=…]`,
                    // `model:` shorthand, `router.candidate` config) already
                    // chose the seat. Skill routing used to overwrite that
                    // override because `already_ok` is false when `current`
                    // pin is None, so spawn `model: claude/sonnet` plus a
                    // brief that names ship-pr/finalize-pr silently pinned
                    // grok. A later `/ship-pr` on a pinned session still
                    // switches via the `current.is_some()` arm above; a
                    // plain unpinned `/ship-pr` with no UserPick still
                    // steers (this skip is UserPick-only).
                    let keep_user_pick = shared
                        .with_session(router_sid, |s| {
                            matches!(s.candidate_override_source, Some(OverrideSource::UserPick))
                        })
                        .unwrap_or(false);
                    if keep_user_pick {
                        tracing::info!(
                            session = router_sid,
                            skill = %pattern,
                            "skill steer skipped: user pick already set"
                        );
                    } else {
                        shared.with_session(router_sid, |s| {
                            s.candidate_override = Some(target.clone());
                            s.candidate_override_source =
                                Some(OverrideSource::Skill(pattern.clone()));
                            s.elevation = Some(format!("skill `{pattern}`"));
                            s.elevation_skill = Some(pattern.clone());
                            s.quiet_turns = 0;
                        });
                        notify_user(
                            shared,
                            router_sid,
                            format!("kory · skill `{pattern}` steering this session to {target}"),
                        );
                        tracing::info!(session = router_sid, skill = %pattern, %target, "skill pin steered");
                    }
                }
            }
            None => notify_user(
                shared,
                router_sid,
                format!(
                    "kory · skill `{}` prefers {:?} but none are available; \
                     keeping current routing",
                    route.pattern, route.candidates
                ),
            ),
        }
    }
}

fn on_cancel(shared: Arc<Shared>, notif: CancelNotification) -> Result<(), AcpError> {
    let router_sid = sid_str(&notif.session_id);
    crate::accounts::cancel_login(&shared, &router_sid);
    let run = crate::planner_workflow::load(&shared, &router_sid)
        .map_err(|e| AcpError::internal_error().data(e))?;
    let planner = run.is_some();
    let cancel = notif.meta.as_ref().and_then(|meta| meta.get("router_acp"));
    let origin = cancel
        .and_then(|meta| meta.get("cancel_origin"))
        .and_then(Value::as_str);
    // Older ACP clients send a bare cancel for Stop. Only an explicitly
    // identified human Stop can carry the relay's live Auto-ship state.
    let human_stop = !matches!(origin, Some("agent" | "lifecycle"));
    let auto_ship = origin == Some("human_stop")
        && cancel
            .and_then(|meta| meta.get("auto_ship_armed"))
            .and_then(Value::as_bool)
            == Some(true);
    let hold = human_stop && !auto_ship && run.as_ref().is_some_and(|run| run.parent_role());
    let release_hold = auto_ship && run.as_ref().is_some_and(|run| run.stopped_by_client());
    // Write the hold before interrupting the turn so its next wake sees it.
    let held = if hold || release_hold {
        crate::planner_workflow::mutate(&shared, &router_sid, |run| {
            run.client_stop_at = hold.then(|| chrono::Utc::now().timestamp());
            Ok(())
        })
        .map(drop)
    } else {
        Ok(())
    };
    shared.state.lock().unwrap().log(
        &router_sid,
        &crate::state::LogEntry {
            kind: "client_turn_cancel".into(),
            role: "client".into(),
            summary: match (&held, hold, planner) {
                (Err(error), ..) => format!(
                    "Client cancelled the current turn; the Stop hold could not be updated: {error}"
                ),
                (Ok(()), true, _) => {
                    "Client cancelled the current turn; router-started turns wait for \
                                      the human's next message while workers continue"
                        .into()
                }
                (Ok(()), false, true) => {
                    "Client cancelled the current turn; planner run and workers continue".into()
                }
                (Ok(()), false, false) => {
                    "Client cancelled the current turn and its delegates".into()
                }
            },
            ..Default::default()
        },
    );
    let (pin, delegates) = shared
        .with_session(&router_sid, |s| {
            s.cancelled = true;
            (s.pin.clone(), s.delegates.clone())
        })
        .unwrap_or((None, Vec::new()));
    // A turn parked on managed terminals has no downstream turn to cancel.
    if let Some(interrupt) = shared
        .background_interrupts
        .lock()
        .unwrap()
        .remove(&router_sid)
    {
        let _ = interrupt.send(BackgroundInterrupt::Cancel);
    }
    if let Some(pin) = pin
        && let Some(conn) = shared.target_conn(&pin.process_key)
    {
        let _ = conn.send_notification(
            CancelNotification::new(pin.downstream_sid.clone()).meta(notif.meta.clone()),
        );
    }
    if planner {
        return held.map_err(|e| AcpError::internal_error().data(e));
    }
    // An ordinary parent's cancel propagates to its delegated sub-sessions.
    for d in delegates {
        if let Some(conn) = shared.target_conn(&d.process_key) {
            let _ = conn.send_notification(CancelNotification::new(d.downstream_sid.clone()));
        }
    }
    Ok(())
}

fn on_session_list(
    shared: Arc<Shared>,
    req: ListSessionsRequest,
    responder: Responder<ListSessionsResponse>,
    _cx: ConnectionTo<ClientPeer>,
) -> Result<(), AcpError> {
    let sessions = shared
        .state
        .lock()
        .unwrap()
        .all()
        .into_iter()
        .filter(|(_, s)| s.kind != "delegate" && req.cwd.as_ref().is_none_or(|cwd| *cwd == s.cwd))
        .map(|(id, s)| {
            agent_client_protocol::schema::v1::SessionInfo::new(id, s.cwd)
                .additional_directories(s.additional_directories)
                .title(s.title)
                .updated_at(
                    s.updated_at
                        .and_then(|ts| chrono::DateTime::from_timestamp(ts as i64, 0))
                        .map(|ts| ts.to_rfc3339()),
                )
        })
        .collect();
    responder.respond(ListSessionsResponse::new(sessions))
}

/// Persist a user message steered into a running turn. On failure, record
/// the persistence error on the session and return it.
fn log_user_steer(
    shared: &Arc<Shared>,
    router_sid: &str,
    prompt: &[ContentBlock],
) -> Result<(), String> {
    let saved = shared.state.lock().unwrap().log_checked(
        router_sid,
        &crate::state::LogEntry {
            kind: "user_steer".into(),
            role: "user".into(),
            summary: prompt_display_text(prompt),
            detail: Some(json!({"prompt": prompt})),
            ..Default::default()
        },
    );
    saved.map_err(|err| {
        let message = format!("cannot save injected user message: {err}");
        shared.with_session(router_sid, |s| s.persistence_error = Some(message.clone()));
        message
    })
}

fn on_catch_all(shared: Arc<Shared>, message: Dispatch) -> Result<Handled<Dispatch>, AcpError> {
    if let Dispatch::Request(msg, responder) = message {
        // kory's run census and `/shutdown`. Both read the whole planner document under the
        // state lock, and this handler runs on the task that also reads and answers everything
        // else on the client connection, so the wait happens on a blocking thread. `/shutdown`
        // answers at once otherwise; its drain reports itself as `_router/shutdown_progress`.
        let method = msg.method();
        if method == crate::planner_shutdown::STATUS_METHOD
            || method == crate::planner_shutdown::METHOD
        {
            let is_status = method == crate::planner_shutdown::STATUS_METHOD;
            let params = msg.params().clone();
            tokio::spawn(async move {
                let result = tokio::task::spawn_blocking(move || {
                    if is_status {
                        crate::planner_shutdown::status(&shared, &params)
                    } else {
                        crate::planner_shutdown::request(&shared, &params)
                    }
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
                .map_err(|e| AcpError::invalid_params().data(e));
                let _ = responder.respond_with_result(result);
            });
            return Ok(Handled::Yes);
        }
        // A goal edited or removed from the client's goal row, also mid-turn.
        if msg.method() == crate::goals::METHOD {
            let result = crate::goals::control(&shared, msg.params())
                .map_err(|e| AcpError::invalid_params().data(e));
            if let Some(sid) = msg.params().get("sessionId").and_then(|v| v.as_str()) {
                let _ = persist_runtime_context(&shared, sid);
            }
            let _ = responder.respond_with_result(result);
            return Ok(Handled::Yes);
        }
        // The operator's message typed into a child session in the client.
        if msg.method() == crate::delegate_message::METHOD {
            let params = msg.params().clone();
            if let Some(upstream) = shared.upstream() {
                upstream.spawn(async move {
                    let result = crate::delegate_message::send(&shared, &params)
                        .await
                        .map_err(|e| AcpError::invalid_params().data(e));
                    let _ = responder.respond_with_result(result);
                    Ok(())
                })?;
                return Ok(Handled::Yes);
            }
            return Ok(Handled::No {
                message: Dispatch::Request(msg, responder),
                retry: false,
            });
        }
        if matches!(
            msg.method(),
            "kory/planner-child" | "router-acp/planner-child"
        ) {
            let params = msg.params().clone();
            if let Some(upstream) = shared.upstream() {
                upstream.spawn(async move {
                    let result = crate::planner_client::control(&shared, params)
                        .await
                        .map_err(|e| AcpError::invalid_params().data(e));
                    let _ = responder.respond_with_result(result);
                    Ok(())
                })?;
                return Ok(Handled::Yes);
            }
            return Ok(Handled::No {
                message: Dispatch::Request(msg, responder),
                retry: false,
            });
        }
        return relay_catch_all(shared, Dispatch::Request(msg, responder));
    }
    relay_catch_all(shared, message)
}

fn relay_catch_all(shared: Arc<Shared>, message: Dispatch) -> Result<Handled<Dispatch>, AcpError> {
    if matches!(message, Dispatch::Response(..)) {
        return Ok(Handled::No {
            message,
            retry: false,
        });
    }
    // Router-owned extension: a client's seat-availability hint (session-less;
    // consumed here, never relayed downstream).
    if let Dispatch::Notification(msg) = &message
        && matches!(
            msg.method(),
            "kory/availability_hint" | crate::usage::AVAILABILITY_HINT_METHOD
        )
    {
        crate::usage::apply_availability_hint(&shared, msg.params());
        return Ok(Handled::Yes);
    }
    // Host-owned delegate MCP catalogs are registered against a router session
    // and remain inert until that session explicitly asks a delegate to use a
    // named bundle. This is intentionally generic: router-acp never knows the
    // integration, URL, or credential behind a catalog entry.
    if let Dispatch::Notification(msg) = &message
        && matches!(
            msg.method(),
            "kory/delegate_mcp_catalogs" | "router-acp/delegate_mcp_catalogs"
        )
    {
        if shared.cfg.delegation.mcp_catalogs.is_empty() {
            return Ok(Handled::Yes);
        }
        let Some(router_sid) = msg.params().get("sessionId").and_then(|v| v.as_str()) else {
            return Ok(Handled::Yes);
        };
        let catalogs = msg
            .params()
            .get("catalogs")
            .cloned()
            .and_then(|v| serde_json::from_value::<HashMap<String, Vec<McpServer>>>(v).ok())
            .unwrap_or_default();
        shared.with_session(router_sid, |s| s.delegate_mcp_catalogs = catalogs);
        return Ok(Handled::Yes);
    }
    let Some(router_sid) = message.message().and_then(relay::session_id_of) else {
        return Ok(Handled::No {
            message,
            retry: false,
        });
    };
    let Some((conn, down_sid, _)) = shared.pinned_route(&router_sid) else {
        // A client may type during first-prompt routing. Method-not-found would
        // make it cache steering as unsupported for this entire router session.
        return match message {
            Dispatch::Request(msg, responder) if msg.method() == "_session/steering" => responder
                .respond(json!({"outcome": "declined"}))
                .map(|_| Handled::Yes),
            message => Ok(Handled::No {
                message,
                retry: false,
            }),
        };
    };
    match message {
        Dispatch::Request(msg, responder) => {
            let fwd = relay::with_session_id(&msg, &down_sid)?;
            if msg.method() == "_session/steering" {
                let prompt: Vec<ContentBlock> = match serde_json::from_value(
                    msg.params().get("prompt").cloned().unwrap_or(Value::Null),
                ) {
                    Ok(prompt) => prompt,
                    Err(err) => {
                        return responder
                            .respond_with_error(AcpError::invalid_params().data(err.to_string()))
                            .map(|_| Handled::Yes);
                    }
                };
                // A turn parked on managed terminals has an idle downstream
                // that would decline the steer, leaving the user queued until
                // a watcher exits. Hand the message to the parked turn instead.
                let parked = shared
                    .background_interrupts
                    .lock()
                    .unwrap()
                    .remove(&router_sid);
                if let Some(interrupt) = parked {
                    if let Err(message) = log_user_steer(&shared, &router_sid, &prompt) {
                        let _ = interrupt.send(BackgroundInterrupt::Cancel);
                        return responder
                            .respond_with_error(AcpError::internal_error().data(message))
                            .map(|_| Handled::Yes);
                    }
                    if interrupt.send(BackgroundInterrupt::Steer(prompt)).is_ok() {
                        return responder
                            .respond(json!({"outcome": "injected"}))
                            .map(|_| Handled::Yes);
                    }
                    return responder
                        .respond(json!({"outcome": "declined"}))
                        .map(|_| Handled::Yes);
                }
                let task_shared = shared.clone();
                let key = shared
                    .with_session(&router_sid, |s| {
                        s.pin
                            .as_ref()
                            .filter(|p| p.downstream_sid == down_sid)
                            .map(|p| p.process_key.clone())
                    })
                    .flatten();
                shared
                    .upstream()
                    .ok_or_else(AcpError::internal_error)?
                    .spawn(async move {
                        let result = match key {
                            Some(key) => {
                                let cancellation = responder.cancellation();
                                tokio::select! {
                                    result = crate::steering::send(
                                        &task_shared, &router_sid, &key, &conn, fwd.params().clone(),
                                    ) => result,
                                    _ = cancellation.cancelled() => Ok(json!({"outcome": "declined"})),
                                }
                            }
                            None => Ok(json!({"outcome": "declined"})),
                        };
                        let injected = result
                            .as_ref()
                            .ok()
                            .and_then(|v| v.get("outcome"))
                            .and_then(Value::as_str)
                            == Some("injected");
                        if injected
                            && let Err(message) = log_user_steer(&task_shared, &router_sid, &prompt)
                        {
                            let _ = responder
                                .respond_with_error(AcpError::internal_error().data(message));
                            return Ok(());
                        }
                        let _ = responder.respond_with_result(result);
                        Ok(())
                    })?;
            } else {
                relay_request_to_downstream(&shared, conn, fwd, responder)?;
            }
            Ok(Handled::Yes)
        }
        Dispatch::Notification(msg) => {
            let fwd = relay::with_session_id(&msg, &down_sid)?;
            conn.send_notification(fwd)?;
            Ok(Handled::Yes)
        }
        Dispatch::Response(..) => unreachable!(),
    }
}

#[cfg(test)]
mod planner_permission_tests {
    use super::*;

    #[test]
    fn permission_uses_authoritative_tool_identity_not_a_title_substring() {
        assert!(planner_tool_permission(&json!({"toolCall": {
            "title": "Update planner run", "_meta": {"claudeCode": {
                "toolName": "mcp__router-delegate__planner_workflow"
            }}
        }})));
        assert!(!planner_tool_permission(&json!({"toolCall": {
            "title": "planner_workflow", "_meta": {"claudeCode": {"toolName": "Bash"}}
        }})));
        assert!(!planner_tool_permission(
            &json!({"toolCall": {"title": "echo delegate_task"}})
        ));
    }
}

#[cfg(test)]
mod xai_gate_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn open_gate_is_routable() {
        // The normal frame grok emits at session start: access allowed.
        assert!(
            xai_gate_reason(&json!({
                "allow_access": true,
                "gate_message": null,
                "subscription_tier_display": "Free"
            }))
            .is_none()
        );
        // Absent fields (a settings frame that isn't about access) → routable.
        assert!(xai_gate_reason(&json!({"show_resolved_model": false})).is_none());
        // Empty gate message with allow true → routable.
        assert!(xai_gate_reason(&json!({"allow_access": true, "gate_message": "  "})).is_none());
    }

    #[test]
    fn closed_gate_cordons_with_reason() {
        // allow_access:false with no message → default reason.
        let r = xai_gate_reason(&json!({"allow_access": false, "gate_message": null})).unwrap();
        assert!(r.contains("access gate closed"), "{r}");
        // A populated gate message is surfaced (and bounded).
        let r = xai_gate_reason(&json!({
            "allow_access": false,
            "gate_message": "You've reached your Grok usage limit. Upgrade to continue."
        }))
        .unwrap();
        assert!(
            r.starts_with("xAI subscription gate: You've reached"),
            "{r}"
        );
        // A gate_message alone (allow_access absent) still closes the gate.
        let r = xai_gate_reason(&json!({"gate_message": "rate limited"})).unwrap();
        assert!(r.contains("rate limited"), "{r}");
    }
}

#[cfg(test)]
mod downstream_generation_tests {
    use super::*;

    #[test]
    fn late_exit_from_replaced_process_does_not_mark_successor_dead() {
        // A private state file: the default path is the machine's live DB.
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::from_yaml(&format!(
            r#"
state_file: {}
agents:
  - name: grok
    command: {{type: stdio, command: mock-agent}}
    model_selection: {{type: config-option}}
    models: [{{id: grok-4.7, cost_rank: 5}}]
"#,
            dir.path().join("state.db").display()
        ))
        .unwrap();
        let shared = Shared::new(cfg).unwrap();
        let key = shared.target_keys().into_iter().next().unwrap();
        let old_process = shared.targets.lock().unwrap()[&key].stopped.clone();
        shared
            .targets
            .lock()
            .unwrap()
            .get_mut(&key)
            .unwrap()
            .stopped = Arc::default();
        shared.set_models_routeable(&key, vec!["grok-4.7".into()]);

        shared.mark_target_dead_if_current(&key, &old_process, "old process exited");

        assert_eq!(
            shared.candidate_status(&CandidateId::new("grok", "grok-4.7")),
            Some(CandidateStatus::Routeable)
        );
        assert!(shared.targets.lock().unwrap()[&key].dead.is_none());
    }
}

#[cfg(test)]
mod escalation_signal_tests {
    use super::*;

    #[test]
    fn read_only_commands_are_investigation() {
        for cmd in [
            "git status",
            "git log --oneline -20",
            "ls -la src",
            "grep -rn foo src",
            "rg 'fn main'",
            "find . -type f -name '*.py' | grep profile | head -20",
            "cat Cargo.toml",
            "git diff HEAD~1",
            // stderr / dev-null redirects are harmless (the hickory-ai6 bug):
            "ls -la /some/dir 2>/dev/null || echo \"not found\"",
            "grep -r foo . 2>/dev/null",
            "cat missing 2>&1",
        ] {
            assert!(is_read_only_command(cmd), "should be read-only: {cmd}");
        }
    }

    #[test]
    fn mutating_commands_are_side_effects() {
        for cmd in [
            "rm -rf build",
            "git commit -m x",
            "git push",
            "cargo build --release",
            "echo hi > file.txt",
            "sed -i 's/a/b/' f",
            "mkdir out",
            "npm run build",
            "cat a > b",
        ] {
            assert!(!is_read_only_command(cmd), "should be a side effect: {cmd}");
        }
    }

    #[test]
    fn mcp_read_vs_write_tools() {
        for t in [
            "ToolSearch",
            "mcp__slack__search_channels",
            "mcp__gmail__get_thread",
            "list_files",
        ] {
            assert!(is_read_only_mcp(t), "read-only MCP: {t}");
        }
        for t in [
            "mcp__slack__send_message",
            "create_draft",
            "mcp__x__update_canvas",
            "delete_label",
        ] {
            assert!(!is_read_only_mcp(t), "write MCP: {t}");
        }
    }

    #[test]
    fn classify_tool_covers_kinds_and_deferral() {
        let inv = serde_json::json!({"kind": "read", "toolCallId": "t1"});
        assert!(matches!(classify_tool(&inv), ToolClass::Investigation));

        let ro_bash = serde_json::json!({
            "kind": "execute", "rawInput": {"command": "grep -rn foo ."}, "toolCallId": "t2"
        });
        assert!(matches!(classify_tool(&ro_bash), ToolClass::Investigation));

        let mut_bash = serde_json::json!({
            "kind": "execute", "rawInput": {"command": "git commit -m x"}, "toolCallId": "t3"
        });
        assert!(matches!(classify_tool(&mut_bash), ToolClass::SideEffect));

        // execute with no command yet (initial pending frame) → defer.
        let pending = serde_json::json!({"kind": "execute", "rawInput": {}, "toolCallId": "t4"});
        assert!(matches!(classify_tool(&pending), ToolClass::Defer));

        let edit = serde_json::json!({"kind": "edit", "toolCallId": "t5"});
        assert!(matches!(classify_tool(&edit), ToolClass::SideEffect));

        let ro_mcp = serde_json::json!({
            "kind": "other", "_meta": {"claudeCode": {"toolName": "ToolSearch"}}, "toolCallId": "t6"
        });
        assert!(matches!(classify_tool(&ro_mcp), ToolClass::Investigation));

        // status-only frame (no kind) → defer, never a spurious side effect.
        let status_only = serde_json::json!({"toolCallId": "t7", "status": "completed"});
        assert!(matches!(classify_tool(&status_only), ToolClass::Defer));
    }
}

#[cfg(test)]
mod prompt_framing_tests {
    use super::build_background_instructions;
    use super::build_question_instructions;
    use super::frame_terse;
    use super::is_native_subagent_tool;
    use crate::candidate::CandidateId;
    use serde_json::json;

    #[test]
    fn terse_handoff_does_not_assume_repository_tools() {
        let from = CandidateId::new("agent", "model");
        let text = frame_terse(&from, "TASK: continue", "kory transcript");
        for forbidden in ["git status", "gh pr", "current branch", "the ticket"] {
            assert!(
                !text.contains(forbidden),
                "{forbidden:?} leaked into: {text}"
            );
        }
    }

    #[test]
    fn managed_backgrounds_forbid_provider_private_shells() {
        let text = build_background_instructions();
        assert!(text.contains("background_start"), "{text}");
        assert!(text.contains("run_in_background"), "{text}");
        assert!(text.contains("exit when its condition fires"), "{text}");
        assert!(text.contains("kory keeps the upstream prompt"), "{text}");
        assert!(
            text.contains("visible, inspectable, and cancellable"),
            "{text}"
        );
    }

    #[test]
    fn question_guidance_requires_the_structured_agent_mechanism() {
        let text = build_question_instructions();
        assert!(text.contains("[kory questions]"), "{text}");
        assert!(text.contains("structured question-asking"), "{text}");
        assert!(text.contains("ACP client"), "{text}");
        assert!(text.contains("Do not ask the user only in prose"), "{text}");
    }

    #[test]
    fn native_subagent_tool_detected_by_name_not_delegate() {
        // Claude's built-in Task tool (via _meta.claudeCode.toolName).
        assert!(is_native_subagent_tool(
            &json!({"_meta": {"claudeCode": {"toolName": "Task"}}})
        ));
        // Fallback to title.
        assert!(is_native_subagent_tool(&json!({"title": "Task"})));
        assert!(is_native_subagent_tool(&json!({"title": "dispatch_agent"})));
        // The router's own tools must NOT match.
        assert!(!is_native_subagent_tool(
            &json!({"_meta": {"claudeCode": {"toolName": "delegate_task"}}})
        ));
        assert!(!is_native_subagent_tool(
            &json!({"title": "delegate_followup"})
        ));
        // Ordinary tools don't match.
        assert!(!is_native_subagent_tool(&json!({"title": "Read File"})));
        assert!(!is_native_subagent_tool(&json!({"kind": "execute"})));
    }
}

#[cfg(test)]
mod directive_tests {
    use super::*;

    #[test]
    fn a_candidate_restating_the_pinned_model_ignores_the_account_seat() {
        let pin = CandidateId::new("claude@03b9b881", "claude-fable-5-2[1m]");
        let same_model_other_seat = CandidateId::new("claude@7c1d0e22", "claude-fable-5-2[1m]");
        assert!(names_pinned_model(&pin, &same_model_other_seat));
        assert!(names_pinned_model(
            &pin,
            &CandidateId::new("claude", "claude-fable-5-2[1m]")
        ));
        assert!(!names_pinned_model(
            &pin,
            &CandidateId::new("claude", "claude-fable-5-2")
        ));
        assert!(!names_pinned_model(
            &pin,
            &CandidateId::new("claude", "opus[1m]")
        ));
        assert!(!names_pinned_model(
            &pin,
            &CandidateId::new("codex", "claude-fable-5-2[1m]")
        ));
    }

    fn text(blocks: &[ContentBlock]) -> String {
        blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn directive_on_first_line() {
        let prompt = vec![ContentBlock::from(
            "[router: candidate=claude/sonnet]\ndo the thing".to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.candidate.unwrap().to_string(), "claude/sonnet");
        assert_eq!(text(&stripped), "do the thing");
    }

    #[test]
    fn several_directive_tags_merge() {
        // Two tags on one line, the second without a space after `router:` —
        // both apply, and neither reaches the model.
        let prompt = vec![ContentBlock::from(
            "[router: candidate=codex/gpt-6.1-sol] [router:effort=medium] implement-all"
                .to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.candidate.unwrap().to_string(), "codex/gpt-6.1-sol");
        assert_eq!(dir.effort, Some(EffortLevel::Medium));
        assert_eq!(text(&stripped), "implement-all");

        // A later tag overrides an earlier key; exclusions combine.
        let prompt = vec![ContentBlock::from(
            "[router: effort=high, exclude=grok]\ntask\n[router: effort=low, exclude=kimi]"
                .to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.effort, Some(EffortLevel::Low));
        assert_eq!(dir.exclude, vec!["grok".to_string(), "kimi".to_string()]);
        assert_eq!(text(&stripped), "task");
    }

    #[test]
    fn quoted_directive_examples_are_preserved() {
        for example in [
            "Explain `[router: candidate=…]` without running it.",
            "Explain ``a `backtick` and [router: candidate=…]``.",
            "```text\n`a backtick`\n[router: candidate=…]\n```\nExplain it.",
            "~~~~text\n[router: candidate=…]\n~~~\n~~~~\nExplain it.",
            "> [router: candidate=…]\nExplain the quote.",
            "Explain `an unfinished [router: candidate=…]",
            r"An escaped \[router: candidate=…] is literal text.",
        ] {
            let prompt = vec![ContentBlock::from(example.to_string())];
            assert!(
                parse_prompt_directives(&prompt).unwrap().is_none(),
                "example became a command: {example}"
            );
        }
    }

    #[test]
    fn history_directives_do_not_override_current_commands() {
        for frame in [
            "resumed-conversation-context",
            "continued-work-handoff",
            "turn-context",
        ] {
            let history = format!(
                "<{frame}>\n[router: candidate=…]\n\
                 [router: candidate=mock/other, switch=mock/other, effort=low, \
                 version=old, phase=implementation, exclude=mock/current]\n</{frame}>"
            );
            let prompt = vec![ContentBlock::from(format!(
                "[router: candidate=mock/current, effort=high, version=default, \
                 phase=planning, exclude=grok]\n{history}\nResume [router: label=live]"
            ))];
            let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
            assert_eq!(dir.candidate.unwrap().to_string(), "mock/current");
            assert!(dir.switch.is_none());
            assert_eq!(dir.effort, Some(EffortLevel::High));
            assert_eq!(dir.version.as_deref(), Some("default"));
            assert_eq!(dir.phase, Some(crate::config::PlannerPhase::Planning));
            assert_eq!(dir.exclude, vec!["grok".to_string()]);
            assert_eq!(dir.label.as_deref(), Some("live"));
            assert_eq!(text(&stripped), format!("{history}\nResume"));
        }
    }

    #[test]
    fn history_frames_can_nest_and_cross_text_blocks() {
        let prompt = vec![
            ContentBlock::from("<resumed-conversation-context>".to_string()),
            ContentBlock::from(
                "<continued-work-handoff>[router: candidate=…]</continued-work-handoff>\n\
                 [router: switch=mock/old]"
                    .to_string(),
            ),
            ContentBlock::from(
                "</resumed-conversation-context>\n[router: candidate=mock/current] Resume"
                    .to_string(),
            ),
        ];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.candidate.unwrap().to_string(), "mock/current");
        assert!(dir.switch.is_none());
        assert!(text(&stripped).contains("[router: candidate=…]"));
        assert!(text(&stripped).contains("[router: switch=mock/old]"));
        assert!(text(&stripped).ends_with("Resume"));
    }

    #[test]
    fn quoted_frame_markers_do_not_hide_commands_after_history() {
        let history = "<resumed-conversation-context>\n\
                       ```xml\n<continued-work-handoff>\n```\n\
                       `</resumed-conversation-context>`\n\
                       > <continued-work-handoff>\n\
                       </resumed-conversation-context>";
        let prompt = vec![
            ContentBlock::from("[router: candidate=mock/current]".to_string()),
            ContentBlock::from(history.to_string()),
            ContentBlock::from("[router: effort=high] Resume".to_string()),
        ];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.candidate.unwrap().to_string(), "mock/current");
        assert_eq!(dir.effort, Some(EffortLevel::High));
        assert_eq!(text(&stripped), format!("{history}\nResume"));
    }

    #[test]
    fn live_commands_after_unicode_and_code_keep_offsets_and_precedence() {
        let prompt = vec![ContentBlock::from(
            "é `[router: candidate=…]`\n[RoUtEr: candidate=mock/current, effort=high]\n\
             ```\n[router: effort=low]\n```\n[router: effort=medium] Resume"
                .to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.candidate.unwrap().to_string(), "mock/current");
        assert_eq!(dir.effort, Some(EffortLevel::Medium));
        let out = text(&stripped);
        assert!(out.contains("é `[router: candidate=…]`"));
        assert!(out.contains("```\n[router: effort=low]\n```"));
        assert!(out.ends_with("Resume"));
    }

    #[test]
    fn malformed_live_commands_still_fail_after_examples() {
        let prompt = vec![ContentBlock::from(
            "Example: `[router: candidate=…]`\n[router: candidate=invalid/] Resume".to_string(),
        )];
        let error = parse_prompt_directives(&prompt).unwrap_err();
        assert!(error.contains("candidate `invalid/`"), "{error}");
    }

    #[test]
    fn escaped_backticks_do_not_hide_live_commands() {
        let prompt = vec![ContentBlock::from(
            r"A literal \` before [router: candidate=mock/current] Resume".to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.candidate.unwrap().to_string(), "mock/current");
        assert_eq!(text(&stripped), r"A literal \` before  Resume");
    }

    #[test]
    fn directive_survives_goose_turn_context_preamble() {
        // goose prepends a <turn-context> block, pushing the directive off
        // line 1. The parser must still find and strip exactly that line —
        // and a bracketed model id like `claude-fable-5[1m]` must parse.
        let prompt = vec![ContentBlock::from(
            "<turn-context>\n<current-time>2026-07-10</current-time>\n</turn-context>\n\
             [router: candidate=claude/claude-fable-5[1m], label=nightly]\n\n\
             Run the nightly task."
                .to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(
            dir.candidate.unwrap().to_string(),
            "claude/claude-fable-5[1m]"
        );
        assert_eq!(dir.label.as_deref(), Some("nightly"));
        let out = text(&stripped);
        assert!(!out.contains("[router:"), "directive stripped: {out}");
        assert!(out.contains("<turn-context>"), "preamble preserved: {out}");
        assert!(
            out.contains("Run the nightly task."),
            "task preserved: {out}"
        );
    }

    #[test]
    fn detects_goose_title_generation() {
        assert!(is_title_generation(&[ContentBlock::from(
            "---BEGIN USER MESSAGES--- hi ---END USER MESSAGES---  Generate a short title for the \
             above messages."
                .to_string()
        )]));
        assert!(!is_title_generation(&[ContentBlock::from(
            "Fix the bug in main.rs".to_string()
        )]));
    }

    #[test]
    fn no_directive_returns_none() {
        let prompt = vec![ContentBlock::from("just a normal prompt".to_string())];
        assert!(parse_prompt_directives(&prompt).unwrap().is_none());
    }

    #[test]
    fn invalid_key_errors() {
        let prompt = vec![ContentBlock::from("[router: bogus=x]\nhi".to_string())];
        assert!(parse_prompt_directives(&prompt).is_err());
    }

    #[test]
    fn parses_prefer_and_switch_directives() {
        let prompt = vec![ContentBlock::from(
            "[router: prefer=codex/gpt-5.5, switch=claude/opus[1m]]\ngo".to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.prefer[0].to_string(), "codex/gpt-5.5");
        assert_eq!(dir.switch.unwrap().to_string(), "claude/opus[1m]");
        assert_eq!(text(&stripped), "go");
    }

    #[test]
    fn parses_and_strips_a_skill_directive() {
        let prompt = vec![ContentBlock::from(
            "[router: skill=review-opinion]\nReview the diff.".to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.skill.as_deref(), Some("review-opinion"));
        let out = text(&stripped);
        assert_eq!(out, "Review the diff.");
        assert!(!out.contains("[router:"), "directive stripped: {out}");
    }

    #[test]
    fn named_skill_preferences_rank_available_seats_and_keep_a_fallback() {
        use crate::candidate::CodingTier;
        use crate::strategies::test_util::view;

        let dir = tempfile::tempdir().unwrap();
        let shared = skill_route_shared(dir.path());
        let route = lookup_skill_route(&shared.cfg.skill_routing, "review-gate").unwrap();
        let prompt = vec![ContentBlock::from(
            "[router: skill=review-gate, prefer=claude@seat/opus|grok/grok-4.7, exclude=claude*]\ngo"
                .to_string(),
        )];
        let (directives, _) = parse_prompt_directives(&prompt).unwrap().unwrap();
        let preference = NamedSkillPreference {
            route: route.clone(),
            prefer: directives.prefer,
            exclude: directives.exclude,
        };
        let opus = view("claude@seat", "opus", 3, 0, 0.9, CodingTier::High, 1.0);
        let grok = view("grok", "grok-4.7", 2, 1, 0.8, CodingTier::High, 1.0);
        let other = view("other", "model", 1, 2, 0.7, CodingTier::High, 1.0);
        let pool = [opus, grok, other];
        let ranked = preference.rank(&shared.cfg, &pool);
        assert_eq!(ranked[0].candidate, pool[1].id);
        assert!(ranked[0].note.is_some());
        assert_eq!(ranked[1].candidate, pool[2].id);
        assert_eq!(ranked[2].candidate, pool[0].id);

        let mut preference = preference;
        preference.exclude.clear();
        let ranked = preference.rank(&shared.cfg, &pool);
        assert_eq!(ranked[0].candidate, pool[0].id);
        assert!(ranked[0].note.is_none());
        let ranked = preference.rank(&shared.cfg, &pool[2..]);
        assert_eq!(ranked[0].candidate, pool[2].id);
        assert!(ranked[0].note.is_some());
    }

    #[test]
    fn skill_directive_keeps_the_written_pattern() {
        let prompt = vec![ContentBlock::from(
            "[router: skill=Review-Opinion]\ngo".to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        // Stored as written. Lookup folds case against the configured rule.
        assert_eq!(dir.skill.as_deref(), Some("Review-Opinion"));
        assert!(!text(&stripped).contains("[router:"));
        let later = vec![ContentBlock::from(
            "[router: skill=Review-Opinion] [router: skill=review-gate]\ngo".to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&later).unwrap().unwrap();
        assert_eq!(dir.skill.as_deref(), Some("review-gate"));
        assert!(!text(&stripped).contains("[router:"));
    }

    #[test]
    fn rejects_an_empty_or_invalid_skill_directive() {
        for body in [
            "[router: skill=]\ngo",
            "[router: skill=review opinion]\ngo",
            "[router: skill=review/opinion]\ngo",
        ] {
            let prompt = vec![ContentBlock::from(body.to_string())];
            assert!(parse_prompt_directives(&prompt).is_err(), "{body}");
        }
    }

    #[test]
    fn lookup_skill_route_matches_the_configured_pattern() {
        let cfg = Config::from_yaml(
            "router: auto\n\
             skill_routing:\n\
             \x20 - pattern: review-opinion\n\
             \x20   selection: first-match\n\
             \x20   candidates: [\"*grok*\", \"*opus*\"]\n\
             agents:\n\
             \x20 - name: grok\n\
             \x20   command: { type: stdio, command: /bin/true }\n\
             \x20   model_selection: { type: config-option }\n\
             \x20   models:\n\
             \x20     - { id: grok-4.7, display_name: Grok, cost_rank: 3 }\n",
        )
        .expect("valid config");
        let route = lookup_skill_route(&cfg.skill_routing, "Review-Opinion").unwrap();
        assert_eq!(route.pattern, "review-opinion");
        assert_eq!(route.selection, RouteSelection::FirstMatch);
        let err = lookup_skill_route(&cfg.skill_routing, "missing").unwrap_err();
        assert!(err.contains("unknown skill route `missing`"), "{err}");
    }

    fn skill_route_shared(dir: &std::path::Path) -> Arc<Shared> {
        let cfg = Config::from_yaml(&format!(
            r#"
state_file: {}
router: auto
skill_routing:
  - pattern: review-gate
    selection: first-match
    candidates: ["*opus*", "*sol*", "*grok*"]
agents:
  - name: claude
    command: {{type: stdio, command: /bin/true}}
    model_selection: {{type: config-option}}
    models: [{{id: opus, display_name: Opus, cost_rank: 5}}]
"#,
            dir.join("state.db").display()
        ))
        .unwrap();
        Shared::new(cfg).unwrap()
    }

    #[test]
    fn named_skill_route_fails_when_no_model_is_available() {
        // The seat is declared but not connected, so select_route_target
        // (first-match) has nobody eligible. The call fails closed.
        let dir = tempfile::tempdir().unwrap();
        let shared = skill_route_shared(dir.path());
        let err = resolve_named_skill_route(&shared, "missing-session", "review-gate").unwrap_err();
        assert!(
            err.contains("skill route `review-gate` has no available model"),
            "{err}"
        );
        let unknown = resolve_named_skill_route(&shared, "missing-session", "nope").unwrap_err();
        assert!(unknown.contains("unknown skill route `nope`"), "{unknown}");
    }

    fn session_for(shared: &Shared, id: &str) {
        let req = NewSessionRequest::new(std::path::PathBuf::from("/tmp"));
        let session = RouterSession::new(&shared.cfg, &req);
        shared
            .sessions
            .lock()
            .unwrap()
            .insert(id.to_string(), session);
    }

    #[tokio::test(start_paused = true)]
    async fn silent_summary_cancels_and_releases_parent_for_history_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let shared = skill_route_shared(dir.path());
        let sid = "silent";
        session_for(&shared, sid);
        let mut cancelled = false;
        let capture = SummaryCapture::begin(&shared, sid);
        let reply = bounded_summary(std::future::pending::<()>(), || cancelled = true).await;
        drop(capture);
        assert!(reply.is_none() && cancelled);
        assert_eq!(
            shared.with_session(sid, |s| s.capturing_summary.is_none()),
            Some(true)
        );
        assert_eq!(
            bounded_summary(async { 7 }, || panic!("cancelled completed summary")).await,
            Some(7)
        );
    }

    #[tokio::test]
    async fn initial_pin_released_on_early_return() {
        let dir = tempfile::tempdir().unwrap();
        let shared = skill_route_shared(dir.path());
        let sid = "initial";
        session_for(&shared, sid);
        shared.with_session(sid, |s| s.pinning = true);
        let route = async {
            let _pin = InitialPin(shared.clone(), sid.into());
            Err::<(), _>("checkpoint")?;
            Ok::<(), &str>(())
        };
        assert_eq!(route.await, Err("checkpoint"));
        assert_eq!(shared.with_session(sid, |s| s.pinning), Some(false));
    }

    #[tokio::test]
    async fn idle_wake_recovers_after_cancelled_summary_and_respects_live_activity() {
        use crate::planner_wake::PromptActivity;
        let dir = tempfile::tempdir().unwrap();
        let shared = skill_route_shared(dir.path());
        let sid = "wake";
        let refusal = || PromptActivity::try_idle(&shared, sid).err();
        assert_eq!(refusal(), Some("missing-session"));
        session_for(&shared, sid);
        assert_eq!(refusal(), Some("missing-pin"));
        shared.with_session(sid, |s| s.pinning = true);
        assert_eq!(refusal(), Some("pinning"));
        shared.with_session(sid, |s| {
            s.pinning = false;
            s.pin = Some(PinInfo {
                candidate: CandidateId::new("grok", "grok-4.7"),
                process_key: ProcessKey("grok".into()),
                downstream_sid: "down".into(),
                available_modes: Vec::new(),
            });
            s.parent_handoff.cutting_over = true;
        });
        assert_eq!(refusal(), Some("context-handoff"));
        shared.with_session(sid, |s| s.parent_handoff.cutting_over = false);
        let client = PromptActivity::client(&shared, sid);
        assert_eq!(refusal(), Some("prompt-activity"));
        shared.with_session(sid, |s| s.activity_busy = true);
        assert_eq!(refusal(), Some("protected-turn"));
        let stale = SummaryCapture::begin(&shared, sid);
        let current = SummaryCapture::begin(&shared, sid);
        drop(stale);
        assert_eq!(refusal(), Some("summary-capture"));
        drop(current);
        assert_eq!(refusal(), Some("protected-turn"));
        shared.with_session(sid, |s| s.activity_busy = false);
        drop(client);
        let wake = PromptActivity::try_idle(&shared, sid).unwrap();
        assert!(PromptActivity::idle(&shared, sid).is_none());
        drop(wake);
        assert!(PromptActivity::idle(&shared, sid).is_some());
    }

    #[test]
    fn skill_directive_commit_replaces_a_user_pick_and_switches_off_route() {
        let dir = tempfile::tempdir().unwrap();
        let shared = skill_route_shared(dir.path());
        session_for(&shared, "open");
        shared.with_session("open", |s| {
            s.candidate_override = Some(CandidateId::new("claude", "opus"));
            s.candidate_override_source = Some(OverrideSource::UserPick);
        });
        commit_named_skill_route(
            &shared,
            "open",
            NamedSkillPin {
                pattern: "review-opinion".into(),
                target: CandidateId::new("grok", "grok-4.7"),
                handoff: HandoffStyle::Full,
            },
        );
        shared
            .with_session("open", |s| {
                assert_eq!(
                    s.candidate_override.as_ref().unwrap().to_string(),
                    "grok/grok-4.7"
                );
                assert_eq!(
                    s.candidate_override_source,
                    Some(OverrideSource::Skill("review-opinion".into()))
                );
                assert_eq!(s.elevation_skill.as_deref(), Some("review-opinion"));
                assert!(s.pending_switch.is_none());
            })
            .unwrap();

        session_for(&shared, "same");
        shared.with_session("same", |s| {
            s.pin = Some(PinInfo {
                candidate: CandidateId::new("grok", "grok-4.7"),
                process_key: ProcessKey("grok".into()),
                downstream_sid: "down".into(),
                available_modes: Vec::new(),
            });
            s.pending_switch = Some(SwitchRequest {
                target: CandidateId::new("claude", "opus"),
                reason: "leave".into(),
                handoff: HandoffStyle::Full,
                user_pick: true,
            });
        });
        commit_named_skill_route(
            &shared,
            "same",
            NamedSkillPin {
                pattern: "review-opinion".into(),
                target: CandidateId::new("grok", "grok-4.7"),
                handoff: HandoffStyle::Full,
            },
        );
        shared
            .with_session("same", |s| {
                assert_eq!(s.elevation_skill.as_deref(), Some("review-opinion"));
                assert!(s.pending_switch.is_none(), "stay on the route target");
            })
            .unwrap();

        session_for(&shared, "other");
        shared.with_session("other", |s| {
            s.pin = Some(PinInfo {
                candidate: CandidateId::new("claude", "opus"),
                process_key: ProcessKey("claude".into()),
                downstream_sid: "down".into(),
                available_modes: Vec::new(),
            });
        });
        commit_named_skill_route(
            &shared,
            "other",
            NamedSkillPin {
                pattern: "review-gate".into(),
                target: CandidateId::new("codex", "gpt-6.1-sol"),
                handoff: HandoffStyle::Terse,
            },
        );
        shared
            .with_session("other", |s| {
                let switch = s.pending_switch.as_ref().unwrap();
                assert_eq!(switch.target.to_string(), "codex/gpt-6.1-sol");
                assert!(!switch.user_pick);
                assert_eq!(switch.handoff, HandoffStyle::Terse);
                assert_eq!(s.elevation_skill.as_deref(), Some("review-gate"));
                assert!(s.candidate_override.is_none());
            })
            .unwrap();
    }

    #[test]
    fn parses_a_version_directive() {
        let prompt = vec![ContentBlock::from(
            "[router: switch=claude/opus, version=claude-opus-4-6]\ngo".to_string(),
        )];
        let (dir, _) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.version.as_deref(), Some("claude-opus-4-6"));
        let empty = vec![ContentBlock::from("[router: version=]\ngo".to_string())];
        assert!(parse_prompt_directives(&empty).is_err());
    }

    #[test]
    fn directive_and_task_on_the_same_line() {
        // The model id has a nested `[1m]` bracket AND the task follows on the
        // same line — both must be handled by depth-matching the directive.
        let prompt = vec![ContentBlock::from(
            "[router: switch=claude/opus[1m]] now what model are you?".to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.switch.unwrap().to_string(), "claude/opus[1m]");
        assert_eq!(text(&stripped), "now what model are you?");
    }

    #[test]
    fn directive_only_prompt_is_allowed_and_strips_to_empty() {
        let prompt = vec![ContentBlock::from(
            "[router: switch=claude/opus]".to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.switch.unwrap().to_string(), "claude/opus");
        assert!(prompt_is_empty(&stripped), "task is empty: {:?}", stripped);
    }

    #[test]
    fn directive_with_trailing_text_after_bracket() {
        // goose can append its own text after the user's directive line.
        let prompt = vec![ContentBlock::from(
            "[router: candidate=claude/sonnet] please continue\nand also this".to_string(),
        )];
        let (dir, stripped) = parse_prompt_directives(&prompt).unwrap().unwrap();
        assert_eq!(dir.candidate.unwrap().to_string(), "claude/sonnet");
        let out = text(&stripped);
        assert!(out.contains("please continue"), "got: {out}");
        assert!(out.contains("and also this"), "got: {out}");
        assert!(!out.contains("[router:"), "directive stripped: {out}");
    }

    #[test]
    fn model_shorthand_splits_token_and_task() {
        // bare model + task
        let (r, s) =
            split_model_shorthand(&[ContentBlock::from("opus: fix the bug".to_string())]).unwrap();
        assert_eq!(r, "opus");
        assert_eq!(text(&s), "fix the bug");

        // full id with a nested suffix, no task
        let (r, s) =
            split_model_shorthand(&[ContentBlock::from("claude/opus[1m]:".to_string())]).unwrap();
        assert_eq!(r, "claude/opus[1m]");
        assert!(prompt_is_empty(&s));

        // survives a goose turn-context preamble
        let (r, s) = split_model_shorthand(&[ContentBlock::from(
            "<turn-context>\n<t>2026</t>\n</turn-context>\n\ngpt-5.5: ship it".to_string(),
        )])
        .unwrap();
        assert_eq!(r, "gpt-5.5");
        let out = text(&s);
        assert!(out.contains("<turn-context>"), "preamble kept: {out}");
        assert!(out.contains("ship it"), "task kept: {out}");
        assert!(!out.contains("gpt-5.5:"), "shorthand stripped: {out}");

        // no colon-token → not a shorthand
        assert!(
            split_model_shorthand(&[ContentBlock::from("just do the thing".to_string())]).is_none()
        );

        // goose layout: preamble in one block, the user's message in the NEXT
        // block. The shorthand must be found in the second block.
        let (r, s) = split_model_shorthand(&[
            ContentBlock::from("<turn-context>\n<t>2026</t>\n</turn-context>".to_string()),
            ContentBlock::from("gpt: what now?".to_string()),
        ])
        .unwrap();
        assert_eq!(r, "gpt");
        let out = text(&s);
        assert!(out.contains("<turn-context>"), "preamble kept: {out}");
        assert!(
            out.contains("what now?") && !out.contains("gpt:"),
            "stripped: {out}"
        );

        let (r, s) =
            split_model_shorthand(&[ContentBlock::from("hard: redesign auth".to_string())])
                .unwrap();
        assert_eq!(r, "hard");
        assert_eq!(text(&s), "redesign auth");
        let (r, s) =
            split_model_shorthand(&[ContentBlock::from("easy: list the endpoints".to_string())])
                .unwrap();
        assert_eq!(r, "easy");
        assert_eq!(text(&s), "list the endpoints");
    }

    /// The note the Kory Code client appends to the first prompt of every
    /// session (abridged from ~50 paths).
    const KORY_SKILL_CATALOG_NOTE: &str = "[kory-code] skills are available in this checkout. \
         use the skill workflow, not memory or an improvised substitute: read the relevant file \
         before acting. skill files: .claude/skills/agentic-coding-norms/skill.md, \
         .claude/skills/ship-pr/skill.md, .claude/skills/testing/skill.md";

    #[test]
    fn skill_pattern_matches_slash_and_token_not_substring() {
        // slash-command form
        assert!(prompt_mentions_skill("please run /ship-pr now", "ship-pr"));
        // standalone token
        assert!(prompt_mentions_skill("invoke the ship-pr skill", "ship-pr"));
        // caller lowercases the prompt; pattern casing does not matter
        assert!(prompt_mentions_skill("run ship-pr", "SHIP-PR"));
        // not a loose substring
        assert!(!prompt_mentions_skill(
            "this is a membership-provider thing",
            "ship-pr"
        ));
        assert!(!prompt_mentions_skill("unrelated prompt", "ship-pr"));
    }

    #[test]
    fn skill_pattern_matches_slash_form_with_punctuation() {
        for text in ["/ship-pr", "then /ship-pr?", "(/ship-pr)", "use /ship-pr."] {
            assert!(
                prompt_mentions_skill(text, "ship-pr"),
                "slash form must invoke: {text}"
            );
        }
        // A bare token standing alone still invokes (code spans already gone).
        assert!(prompt_mentions_skill(
            "read and follow the checked-in ship-pr skill at ",
            "ship-pr"
        ));
    }

    #[test]
    fn skill_descriptions_and_negated_commands_do_not_invoke_a_route() {
        for text in [
            "the agents.env file has the smokescreen credentials",
            "smokescreen credentials are missing",
            "use smokescreen credentials from the file",
            "do not run smokescreen",
            "never invoke the smokescreen skill",
            "the smokescreen skill is available",
            "document /smokescreen and its arguments",
            "search smokescreen in plans",
        ] {
            assert!(!prompt_mentions_skill(text, "smokescreen"), "{text}");
        }
        for text in [
            "/smokescreen development",
            "run smokescreen development",
            "please use the smokescreen skill",
            "could you invoke smokescreen",
        ] {
            assert!(prompt_mentions_skill(text, "smokescreen"), "{text}");
        }
    }

    #[test]
    fn skill_named_as_path_segment_is_not_an_invocation() {
        assert!(!prompt_mentions_skill(
            ".claude/skills/ship-pr/skill.md",
            "ship-pr"
        ));
        // The Kory Code client appends this catalog to every first prompt; it
        // names ~50 skills and must steer nothing.
        assert!(!prompt_mentions_skill(KORY_SKILL_CATALOG_NOTE, "ship-pr"));
        assert!(!prompt_mentions_skill(KORY_SKILL_CATALOG_NOTE, "testing"));
    }

    #[test]
    fn candidate_matches_exact_glob_and_agent() {
        let id = CandidateId::parse("claude/opus[1m]").unwrap();
        assert!(candidate_matches("claude/opus[1m]", &id)); // exact
        assert!(candidate_matches("*opus*", &id)); // glob / model class
        assert!(candidate_matches("claude", &id)); // bare agent
        assert!(!candidate_matches("*gpt-5.5*", &id));
        assert!(!candidate_matches("codex", &id));
        let gemini = CandidateId::new("gemini@work", "gemini-4-neon");
        assert!(candidate_matches("antigravity@work/gemini-4-neon", &gemini));
        assert!(candidate_matches("antigravity@*/*", &gemini));
        assert!(!candidate_matches("antigravity@other/*", &gemini));
    }

    #[test]
    fn detect_skill_route_finds_configured_pattern() {
        let cfg = Config::from_yaml(
            "router: auto\n\
             skill_routing:\n\
             \x20 - pattern: ship-pr\n\
             \x20   candidates: [\"*opus*\", \"*gpt-5.5*\"]\n\
             agents:\n\
             \x20 - name: claude\n\
             \x20   command: { type: stdio, command: /bin/true }\n\
             \x20   model_selection: { type: config-option }\n\
             \x20   models:\n\
             \x20     - { id: opus, display_name: Opus, cost_rank: 4 }\n",
        )
        .expect("valid config");
        let hit = vec![ContentBlock::from("let's run ship-pr on this".to_string())];
        let miss = vec![ContentBlock::from("just refactor this".to_string())];
        assert!(detect_skill_route(&cfg, &hit).is_some());
        assert!(detect_skill_route(&cfg, &miss).is_none());

        // The client's skill-file catalog rides along on the first prompt of
        // EVERY session: it must not hijack routing, and must not mask a real
        // invocation in the same prompt.
        let catalog = vec![ContentBlock::from(format!(
            "user task text\n\n{KORY_SKILL_CATALOG_NOTE}"
        ))];
        assert!(
            detect_skill_route(&cfg, &catalog).is_none(),
            "a skill listed as a file path must not resolve a route"
        );
        let both = vec![ContentBlock::from(format!(
            "let's run ship-pr on this\n\n{KORY_SKILL_CATALOG_NOTE}"
        ))];
        assert!(detect_skill_route(&cfg, &both).is_some());

        // A skill NAMED inside backticks (a UI/example mention) must NOT count
        // as invoking it — this is the hickory-ai6 false positive.
        let mention = vec![ContentBlock::from(
            "Add an autocomplete: typing `/` should suggest skills like `/ship-pr`.".to_string(),
        )];
        assert!(
            detect_skill_route(&cfg, &mention).is_none(),
            "a backticked skill mention must not trigger skill routing"
        );

        // goose replays the prior conversation as its own block when a new
        // provider session starts. Its old tool summaries name the skill as a
        // plain word; that history is not an invocation.
        let memo = format!(
            "{}\n\n[assistant]: tool_request(grep): {{\"toolSummary\":\"search ship-pr in plans\"}}\n\n\
             Current user request follows.",
            crate::accounts::GOOSE_HISTORY_MEMO
        );
        let replayed = vec![
            ContentBlock::from(memo.clone()),
            ContentBlock::from("please keep going with the release".to_string()),
        ];
        assert!(
            detect_skill_route(&cfg, &replayed).is_none(),
            "a skill word in goose's replayed history must not route the session"
        );
        let invoked_after_memo = vec![
            ContentBlock::from(memo),
            ContentBlock::from("now run ship-pr".to_string()),
        ];
        assert!(detect_skill_route(&cfg, &invoked_after_memo).is_some());
    }

    #[test]
    fn replayed_goose_history_carries_no_routing_directive() {
        let replayed = vec![
            ContentBlock::from(format!(
                "{}\n\n[user]: [router: switch=claude/opus] hi",
                crate::accounts::GOOSE_HISTORY_MEMO
            )),
            ContentBlock::from("continue".to_string()),
        ];
        assert!(parse_prompt_directives(&replayed).unwrap().is_none());
        let current = vec![
            ContentBlock::from(format!(
                "{}\n\n[user]: hi",
                crate::accounts::GOOSE_HISTORY_MEMO
            )),
            ContentBlock::from("[router: switch=claude/opus] continue".to_string()),
        ];
        let (directives, _) = parse_prompt_directives(&current).unwrap().unwrap();
        assert!(directives.switch.is_some());
    }

    #[test]
    fn only_a_switch_directive_holds_input_for_its_own_turn() {
        assert!(requests_model_switch(
            "[router: switch=antigravity/gemini-4-neon]\n\nReturn to neon now."
        ));
        assert!(!requests_model_switch("[router: effort=high] keep going"));
        assert!(!requests_model_switch(
            "please switch to neon when convenient"
        ));
        assert!(!requests_model_switch(
            "a quoted example: `[router: switch=claude/opus]`"
        ));
    }

    /// `SkillRoute` is `deny_unknown_fields`, so a fleet whose binary predates
    /// `also_acceptable` hard-fails on a config that uses it — the field and
    /// the config that sets it must ship together. The converse must stay
    /// true forever: an existing config that omits it keeps parsing.
    #[test]
    fn skill_route_also_acceptable_is_optional_and_parses() {
        let agents = "agents:\n\
             \x20 - name: claude\n\
             \x20   command: { type: stdio, command: /bin/true }\n\
             \x20   model_selection: { type: config-option }\n\
             \x20   models:\n\
             \x20     - { id: opus, display_name: Opus, cost_rank: 4 }\n";
        let without = Config::from_yaml(&format!(
            "router: auto\n\
             skill_routing:\n\
             \x20 - pattern: ship-pr\n\
             \x20   candidates: [\"*opus*\"]\n\
             {agents}"
        ))
        .expect("config without also_acceptable still parses");
        assert!(
            without.skill_routing[0].also_acceptable.is_empty(),
            "omitted also_acceptable defaults to empty"
        );

        let with = Config::from_yaml(&format!(
            "router: auto\n\
             skill_routing:\n\
             \x20 - pattern: ship-pr\n\
             \x20   candidates: [\"*opus*\"]\n\
             \x20   also_acceptable: [\"*fable*\", \"*sol*\"]\n\
             {agents}"
        ))
        .expect("config with also_acceptable parses");
        assert_eq!(
            with.skill_routing[0].also_acceptable,
            vec!["*fable*".to_string(), "*sol*".to_string()]
        );
    }

    /// `selection` and `terse_handoff` are additive keys: an existing route
    /// that predates them must still parse, defaulting to today's behaviour
    /// (`best-quality`, full summary) rather than failing to load.
    #[test]
    fn skill_route_selection_and_terse_handoff_default_and_parse() {
        let agents = "agents:\n\
             \x20 - name: claude\n\
             \x20   command: { type: stdio, command: /bin/true }\n\
             \x20   model_selection: { type: config-option }\n\
             \x20   models:\n\
             \x20     - { id: opus, display_name: Opus, cost_rank: 4 }\n";
        let without = Config::from_yaml(&format!(
            "router: auto\n\
             skill_routing:\n\
             \x20 - pattern: ship-pr\n\
             \x20   candidates: [\"*opus*\"]\n\
             {agents}"
        ))
        .expect("config without selection/terse_handoff still parses");
        assert_eq!(
            without.skill_routing[0].selection,
            RouteSelection::BestQuality,
            "omitted selection defaults to best-quality (today's behaviour)"
        );
        assert!(
            !without.skill_routing[0].terse_handoff,
            "omitted terse_handoff defaults to false (full summary, today's behaviour)"
        );

        let with = Config::from_yaml(&format!(
            "router: auto\n\
             skill_routing:\n\
             \x20 - pattern: ship-pr\n\
             \x20   candidates: [\"*grok*\", \"*opus*\"]\n\
             \x20   selection: first-match\n\
             \x20   terse_handoff: true\n\
             {agents}"
        ))
        .expect("config with selection/terse_handoff parses");
        assert_eq!(with.skill_routing[0].selection, RouteSelection::FirstMatch);
        assert!(with.skill_routing[0].terse_handoff);
    }

    #[test]
    fn strip_code_spans_removes_inline_and_fenced() {
        let s = strip_code_spans("a `code` b");
        assert!(!s.contains("code") && s.contains('a') && s.contains('b'));
        assert!(!strip_code_spans("see `/ship-pr` here").contains("ship-pr"));
        assert!(
            !strip_code_spans("```\n/ship-pr\n```\ndone").contains("ship-pr"),
            "fenced blocks are stripped too"
        );
        // Text outside code is preserved.
        assert!(strip_code_spans("run ship-pr now").contains("ship-pr"));
    }
}

#[cfg(test)]
mod first_match_spread_tests {
    use super::{first_matching_pattern_from_views, process_spread_salt};
    use crate::candidate::{CandidateId, CodingTier};
    use crate::strategies::CandidateView;
    use std::collections::BTreeSet;

    fn seat(
        agent: &str,
        model: &str,
        index: usize,
        quality: f64,
        preference: f64,
    ) -> CandidateView {
        CandidateView {
            id: CandidateId::new(agent, model),
            cost_rank: 3,
            config_index: index,
            quality,
            coding_tier: CodingTier::High,
            headroom: 1.0,
            plan_headroom: None,
            on_overage: false,
            preference,
        }
    }

    fn patterns(globs: &[&str]) -> Vec<String> {
        globs.iter().map(|glob| (*glob).to_string()).collect()
    }

    #[test]
    fn equal_accounts_spread_across_salts_and_one_salt_is_stable() {
        let views = vec![
            seat("grok@aaa", "grok-4.7", 0, 2.0, 0.0),
            seat("grok@bbb", "grok-4.7", 1, 2.0, 0.0),
            seat("grok@ccc", "grok-4.7", 2, 2.0, 0.0),
        ];
        let pats = patterns(&["*grok*"]);
        let mut seen = BTreeSet::new();
        for salt in 0..256u64 {
            let first = first_matching_pattern_from_views(&pats, &views, salt)
                .unwrap()
                .id
                .clone();
            let again = first_matching_pattern_from_views(&pats, &views, salt)
                .unwrap()
                .id
                .clone();
            assert_eq!(first, again, "salt {salt} moved");
            seen.insert(first.to_string());
        }
        assert_eq!(seen.len(), 3, "salts only reached {seen:?}");
    }

    #[test]
    fn higher_quality_beats_every_salt() {
        let views = vec![
            seat("grok@aaa", "grok-4.6", 0, 1.5, 0.0),
            seat("grok@bbb", "grok-4.7", 1, 2.0, 0.0),
            seat("grok@ccc", "grok-4.7", 9, 2.0, 0.0),
        ];
        let pats = patterns(&["*grok*"]);
        for salt in 0..32u64 {
            let id = &first_matching_pattern_from_views(&pats, &views, salt)
                .unwrap()
                .id;
            assert_eq!(id.model, "grok-4.7", "{salt} picked {id}");
        }
    }

    #[test]
    fn higher_preference_beats_every_salt() {
        let views = vec![
            seat("grok@aaa", "grok-4.7", 0, 2.0, 0.2),
            seat("grok@bbb", "grok-4.7", 5, 2.0, 0.0),
        ];
        let pats = patterns(&["*grok*"]);
        for salt in 0..32u64 {
            let id = &first_matching_pattern_from_views(&pats, &views, salt)
                .unwrap()
                .id;
            assert_eq!(id.agent, "grok@aaa", "{salt} picked {id}");
        }
    }

    #[test]
    fn first_glob_wins_when_a_later_glob_scores_higher() {
        let views = vec![
            seat("grok@aaa", "grok-4.7", 0, 1.0, 0.0),
            seat("claude", "opus", 1, 3.0, 0.0),
        ];
        let pats = patterns(&["*grok*", "*opus*"]);
        let id = &first_matching_pattern_from_views(&pats, &views, 7)
            .unwrap()
            .id;
        assert_eq!(id.agent, "grok@aaa");
    }

    #[test]
    fn empty_glob_falls_through() {
        let views = vec![seat("claude", "opus", 0, 3.0, 0.0)];
        let pats = patterns(&["*grok*", "*opus*"]);
        let id = &first_matching_pattern_from_views(&pats, &views, 1)
            .unwrap()
            .id;
        assert_eq!(id.agent, "claude");
    }

    #[test]
    fn tied_pick_is_not_always_the_last_config_index() {
        let views = vec![
            seat("grok@aaa", "grok-4.7", 0, 2.0, 0.0),
            seat("grok@zzz", "grok-4.7", 99, 2.0, 0.0),
        ];
        let pats = patterns(&["*grok*"]);
        let mut low_index_won = false;
        for salt in 0..64u64 {
            let id = &first_matching_pattern_from_views(&pats, &views, salt)
                .unwrap()
                .id;
            if id.agent == "grok@aaa" {
                low_index_won = true;
            }
        }
        assert!(low_index_won, "config index 0 never won a tie");
    }

    #[test]
    fn process_salt_stays_put_for_this_process() {
        assert_eq!(process_spread_salt(), process_spread_salt());
        assert_eq!(process_spread_salt(), u64::from(std::process::id()));
    }

    fn account(name: &str, priority: u32) -> crate::config::AgentConfig {
        serde_yaml::from_str(&format!(
            "name: {name}\n\
             account_priority: {priority}\n\
             command:\n  type: stdio\n  command: mock\n\
             model_selection:\n  type: config-option\n\
             models:\n  - {{id: grok-4.7, cost_rank: 1}}\n"
        ))
        .expect("agent")
    }

    #[test]
    fn drain_order_keeps_one_account_and_spread_keeps_every_healthy_sibling() {
        let agents = vec![
            account("grok@aaa", 1),
            account("grok@bbb", 2),
            account("grok@ccc", 3),
        ];
        let views = vec![
            seat("grok@aaa", "grok-4.7", 0, 2.0, 0.0),
            seat("grok@bbb", "grok-4.7", 1, 2.0, 0.0),
            seat("grok@ccc", "grok-4.7", 2, 2.0, 0.0),
        ];
        let mut drained = views.clone();
        crate::accounts::prioritize(&mut drained, &agents, None, true);
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].id.agent, "grok@aaa");

        let mut spread = views.clone();
        crate::accounts::prioritize(&mut spread, &agents, None, false);
        assert_eq!(spread.len(), 3);
        let pats = patterns(&["*grok*"]);
        let mut seen = BTreeSet::new();
        for salt in 0..256u64 {
            seen.insert(
                first_matching_pattern_from_views(&pats, &spread, salt)
                    .unwrap()
                    .id
                    .agent
                    .clone(),
            );
        }
        assert_eq!(seen.len(), 3, "{seen:?}");
    }

    #[test]
    fn spread_still_skips_overage_while_an_included_plan_remains() {
        let agents = vec![
            account("grok@aaa", 1),
            account("grok@bbb", 2),
            account("grok@ccc", 3),
        ];
        let mut included = seat("grok@aaa", "grok-4.7", 0, 2.0, 0.0);
        included.plan_headroom = Some(0.4);
        let mut later = seat("grok@bbb", "grok-4.7", 1, 2.0, 0.0);
        later.on_overage = true;
        later.plan_headroom = Some(0.0);
        let mut last = seat("grok@ccc", "grok-4.7", 2, 2.0, 0.0);
        last.on_overage = true;
        let mut views = vec![included, later, last];
        crate::accounts::prioritize(&mut views, &agents, None, false);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].id.agent, "grok@aaa");
    }

    #[test]
    fn recognizes_compact_prompts_even_with_turn_context_or_memo() {
        use super::{ContentBlock, is_compact_prompt};
        assert!(is_compact_prompt(&[ContentBlock::from(
            "/compact".to_string()
        )]));
        assert!(is_compact_prompt(&[ContentBlock::from(
            "/summarize".to_string()
        )]));
        assert!(is_compact_prompt(&[
            ContentBlock::from(
                "Conversation context from goose before this ACP provider session was created:\n\n[user]: hi"
                    .to_string(),
            ),
            ContentBlock::from("<turn-context>cwd=/tmp</turn-context>\n/compact".to_string()),
        ]));
        assert!(!is_compact_prompt(&[ContentBlock::from(
            "please compact this struct".to_string()
        )]));
    }
}
