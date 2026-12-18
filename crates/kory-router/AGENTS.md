# AGENTS.md — context for coding agents working on `crates/kory-router`

`kory-router` (formerly `router-acp`) is Kory's built-in ACP (Agent Client Protocol) session router: run in-process by `kory` (`crates/goose/src/providers/router_acp.rs`), and also exposed over stdio via `kory router serve` for external ACP hosts such as Kory Code desktop. It connects downstream to seat-authenticated adapters
(`claude-agent-acp`, `codex-acp`, xAI's `@xai-official/grok`, and Moonshot's
`kimi-cli` — the last two are CLIs that are themselves ACP agents via `grok
agent stdio` / `kimi acp`, both wired as `spawn-config` agents with
`--model ${model_id}` (`lineage: xai` / `lineage: moonshot`; `grok login` /
`kimi login` for auth) — plus Google's Antigravity CLI `agy` (`agy acp`, a
`config-option` agent, `lineage: google`, `agy acp --login`). It routes each new conversation to the
best `(agent, model)` candidate, pins it, relays everything, and offers a
`delegate_task` MCP tool for cheaper sub-sessions. Built against
`agent-client-protocol` **1.2.0** (Rust SDK). The original build spec
(HAI-6345) was completed and deleted. User-facing docs: `README.md`,
`ROUTERS.md`, `GOOSE.md`.

## Build / test

```sh
cargo test -p kory-router             # unit + protocol + planner + CLI tests
cargo clippy -p kory-router --all-targets -- -D warnings
cargo fmt
```

The protocol tests spawn real `mock-agent` subprocesses and complete in a
few seconds. If a test hangs, something is genuinely deadlocked — see the
SDK traps below, which were all discovered the hard way.

## Module map

| file | owns |
| --- | --- |
| `src/session.rs` | the hub: `Shared` state, upstream agent surface (all ACP handlers), pin/failover engine (`pin_session`, `send_prompt_with_failover`), downstream→upstream relay (`handle_downstream_dispatch`), disclosures (`notify_user`), failure accounting (`apply_failure`), respawn (`revive_dead_targets`) |
| `src/downstream.rs` | process targets from config (`config-option` = 1 process/agent; `spawn-config` = 1 process/model with `${model_id}` templating), spawn+contain (`start_downstream`), probe/verify (`probe_target`, model-selector discovery, `verify_model_selected`) |
| `src/transport.rs` | flushing stdio + child-process transports (replaces broken SDK ones); **downstream teardown**: each agent process is spawned in its own process group (`process_group(0)`) and its PID tracked in a global registry; `kill_all_downstreams()` SIGKILLs every group (agent + grandchildren like a Bash mid-`git commit`). `serve` calls it on disconnect AND from a SIGINT/SIGTERM handler — because `kill_on_drop` does NOT run on signal-death or runtime teardown, which once let a Ctrl+C'd agent keep running and commit broken code to `main` |
| `src/strategies/` | `RouterStrategy` trait; `static_`, `auto`, `pareto_code`, `escalation`; each `RankedCandidate` carries `reason` (human) + `weights` (json) for disclosure/state. `escalation::rank` only picks the cheap start + fallback chain; its escalation is runtime (`session::escalation_target`/`note_investigation`/`escalation_post_turn`) |
| `src/classifier.rs` | heuristic task class + complexity (data-driven), cwd language fingerprint, optional Ollama backend (own mini HTTP client; never uses seat agents) |
| `src/pre_classifier.rs` | composable **LLM pre-classifier** (`pre_classifier.*`): one cheap tool-less ACP evaluation returns structured `routing` (task class/complexity, supersedes the static classifier, plus recommended `effort`) + the `planner` router's phase + host dimensions. No wall-clock timeout on the LLM call; a failed evaluator is cordoned (`classify_failure`+`apply_failure`) and failed over. Mode-less tool use is not cordoned. If none classify, fall back to the static keyword classifier (confidence 0); `dispatch_prompt` still refuses to pin if routing is missing (client cancel). Never loops. Interrupt is client cancellation, not a timer |
| `src/planner_capacity.rs` | router-enforced planner worker capacity (`routers.planner.capacity`, `docs/planner-capacity.md`): capacity-host query (failure = unknown, never "no work"), the `hold` action's three reasons, `capacity:` wakes every `wake_after_secs` with no give-up, auto-admission through `delegate_mcp::start_planner_worker` (normal admit/allocate/delegate routing; a refused start becomes a hold), the `complete` host check, backed-off resumption of workers that stopped without a receipt, `inflight:` wakes, and the `status` `capacity` block. Ticked each second from `planner_wake::spawn`. **An `awaiting-human` hold parks admission only** (slot filling, auto-admission, the gate's candidate demand, the held plan's own resumption); audits, in-flight wakes and other recovery keep running under it, and `planner_workflow::record_input` lifts it on every human-origin path (own turn, steer, queue). **LESSON (2026-10-27):** the hold used to return the whole tick early and only the own-turn path cleared it, so a steered "continue" left `rtr-…-3f20c076` parked for 10 h once its child wakes ran dry: no audit, in-flight wake, heartbeat, worker resumption, watchdog (no turn to watch) or notice. `planner_wake::parked_reason`/`parked_notice` now disclose any idle parent no wake can reach (human hold, unanswered permission, undelivered queued input) after 10 idle minutes and every 30 after, flushed immediately since no turn is coming. Tests: `an_awaiting_human_hold_*`, `a_parked_idle_parent_is_disclosed_with_its_reason` |
| `src/planner_watchdog.rs` | turns that end downstream but never return: the **folded-result settle** (claude-agent-acp files a turn's last result under an autonomous `_claude/origin` such as `task-notification` and never answers `session/prompt`; after a short silence the router cancels the orphan and ends the turn `end_turn`) and the **stuck-turn watchdog** for every planner parent and child turn (`routers.planner.stuck_turn_secs`, default 600, `0` off): no session update, callback, tool update or LLM request/response for that long → ERROR log + notice + `session/cancel`; not ended within `stuck_turn_cancel_secs` (60) → released as `cancelled`, adapter restarted, session reopened on the same model; queued operator input then wakes. Turns parked on managed background terminals or awaiting an operator permission are exempt, and the quiet window restarts when that wait ends. **LESSON (2026-11-12):** the park only exempted the turn while the quiet clock kept counting from the last frame before it, so the tick after a long watcher exited cancelled the turn that was just resuming (702 such cancels on one workstation, 10 to 121 min). An adapter that answers the stall cancel but keeps streaming (claude-agent-acp finishing its started cycle) counts as ignoring it: adapter restarted. Tests: `a_turn_resuming_from_a_long_background_wait_is_not_a_stall`, `a_stalled_turn_that_keeps_running_after_its_cancel_restarts_its_adapter` |
| `src/planner_adopt.rs` | resume a planner run whose coordinator is gone: the implement command adopts the checkout's latest earlier run when it is `running`/`draining`/`paused` with no live owner; `router-acp adopt-run --from --into` does the same from the CLI against the state DB, safe beside a live router. **Ownership is a lease, not a process**: the wake loop renews `owner` + `owner_heartbeat_at` (`heartbeat`, 30 s), `lifecycle::close` releases it (`release`), and `live_owner` counts an owner as living only while loaded here, or process alive AND lease < 180 s (or session activity that recent), or a live attempt/wake claim; a pre-heartbeat stamp (`0`) stays live while its process exists (unknown activity never authorizes takeover). **LESSON (2026-10-26):** `owner.alive()` alone blocked `rtr-…-56d975bf` forever on a surviving host while audits demanded admissions the pending adoption refused. `adopt_at` is claim-first (source marked `superseded` on the revision that passed the liveness check → merge → retire; `operate` refuses non-`Status` on a superseded run; a crash between phases resumes from the claim). `pending_notice` feeds `audit:`/`gate:` text, `admission_refusal`/`dispatch_refusal` and `status.capacity.pending_adoption_reason`. Works (new-run ids win), releases, holds, unacknowledged wakes and queued/unacknowledged operator input move over (input first). Tests: `a_surviving_host_*`, `closing_the_parent_*`, `a_living_coordinator_*`, `an_owner_renewing_*`, `an_adoption_interrupted_*`, `pending_adoption_audits_*` in `tests/planner_workflow.rs`; `closing_a_planner_parent_releases_its_run_for_adoption` in `tests/protocol.rs` |
| `src/candidate.rs` | `CandidateId`, `TaskClass`, `CodingTier`, `RequiredCaps`, model catalog and scores (`data/providers/<name>.yaml`, exact ids); `Provisional` rows (scored from a family predecessor). `Shared` holds the table behind `scores()` because discovery replaces it at runtime |
| `src/model_catalog.rs` | daily GitHub provider-catalog snapshots, compatibility and staleness checks, cache, and metadata overlay for locally admitted models. Discovery uses the local catalog; downloaded rows cannot admit targets or change wire settings. |
| `src/model_discovery.rs` | automatic new model versions (`docs/model-updater.md`, decision `dec_ea74fc44fd3e`): per-family id shapes from catalogued ids (`shapes`/`fit`; dated, `-preview` and variant ids logged once and ignored), provisional rows (`ScoreTable::provisional_row`: newest catalogued version's settings, quality +`PROVISIONAL_BUMP` 0.05 capped at 3.5, `provisional.inherited_from`), `observe` (a successful read adds newer versions and removes ones no longer offered; every source fails open) and `install` (swaps the score table, runtime config, candidates and targets; spawn-config targets registered dead so the next routing decision starts them), the `discovered-models.json` cache beside the state DB (`startup` before the first probe; catalog wins), `pin_notice`. Sources: probe selector values (codex, agy; kimi if it has one, else its saved `config.toml` ids) in `downstream::probe_target_inner`, the Anthropic models list via router-managed OAuth (claude), the `grok models` auth-probe output (`auth::refresh_before_selection`). A catalogued row with no evidence is scored the same way at table load (`candidate::score_unscored_from_predecessors`). Runtime config replacements go through `Shared::install_runtime_config` so discoveries survive reloads. Tests: `model_discovery::tests`, `candidate::tests::an_unscored_version_inherits_*`, `a_probe_offering_a_new_family_version_makes_it_routeable_at_once` |
| `src/limits.rs` | failure classification (RateLimited/Outage/ModelAtCapacity/ContextOverflow/Other) + reset-time parsing (regex, every format unit-tested) + `humanize` |
| `src/pause.rs` | graceful pause and resume: measured offline detection (TCP probes, one confirmation, a recovery task that forgives the outage cordons the loss caused), `Guard` holds published as `_meta.routerAcp.paused`, `until_online`/`until_routable`, `unroutable_reason` (only conditions that end by themselves). Chokepoints: `run_primary_turn_inner` (hold on its own pin; capped seats spend no attempt), `route_and_pin`, the proxy's `hold_request`, `delegate_mcp::prompt_unless_stalled` and the empty worker pool. **LESSON (2026-11-25):** a four-hour sleep ended every in-flight turn at `API Error: 503` printed as the reply and cordoned healthy models as outages. Tests: `a_turn_waits_while_every_model_is_capped_*`, `a_request_the_network_refuses_is_held_*`, `a_turn_that_ended_at_a_network_error_*`, `a_worker_the_network_interrupted_*` |
| `src/headroom.rs` | sliding-window seat budgets, candidate quarantine, per-agent **cordons** (reactive, error-driven, monotonic `Instant`), per-candidate **usage cordons** (`UsageCordon`/`usage_cordons`, proactive, absolute wall-clock `resets_at`, reconciled per account with a usable reading via `reconcile_usage_cordons`) AND per-candidate **seat availability** (`SeatAvailability`: `plan_headroom` + `on_overage`, poll snapshot via `set_polled_availability` + per-agent TTL'd client hints via `set_hinted_availability`; fresh hint outranks poll in `availability()`) |
| `src/usage.rs` | proactive usage-cap poller: `anthropic-oauth` uses router-managed credentials to call `GET /api/oauth/usage`; `codex-rollout` uses one `codex app-server` `account/rateLimits/read` round-trip and falls back to its snapshot cache. Both fail open, never hardcode a model list, and feed cordons and seat availability. `spawn_usage_poller` installs those results. |
| `src/llm_proxy.rs` | optional loopback provider proxy: process base-URL injection, Anthropic Messages + OpenAI Responses/Chat forwarding, auth/SSE pass-through, per-active-prompt attribution, out-of-budget pin failover to the strongest same-agent model (context-guarded), request disclosure, usage/cache/cost capture |
| `src/state.rs` | **StateStore** owns SQLite state (rusqlite, bundled) and is the only boundary for router callers. New sessions always go to their cwd shard; pre-sharding `rtr-<uuid>` ids stay in the legacy file. Routing is by id shape; only `new_session_id(cwd)` creates a shard. Box-wide reads fan out over every file; `hook_outbox` and the maintenance tables stay in the legacy file. `StateFile` is the private one-file implementation with its own streaming queue. `sessions` stores pins, lineage, titles, token counters and observability metrics. `session_log` records ACP interactions and buffers streaming rows. `state-query --config … v1` is the stable read-only JSON boundary for hosts: metadata/title, batched delegate panels, timestamped selected logs, Kory-compatible analytics and savings rows, health, delegation report, and transcript. Delegates use two SQL queries total and retain detail only for `delegate_task`, `delegate_followup`, and `agent_response`. Analytics range-scans `idx_log_ts`, then applies a small attribution map. Health reports file and maintenance metadata without table-wide row counts. It opens read-only and never creates shards, initializes, imports, flushes, prunes, vacuums, or checkpoints. v1 shapes match for legacy and sharded sessions (health sums bytes across files); per-shard detail is only in `state-stats`. |
| `src/state_layout.rs` / `src/state_bench.rs` | shard ids and paths (`rtr-<sha256 cwd tag>-<uuid>`, `shards/sessions-<tag>.db`); hidden `state-bench` multi-process writer benchmark |
| `src/maintenance.rs` | elected state-DB upkeep: every serve process ticks every 5 min, only the holder of a nonblocking flock on `maintenance.lock` works; `maintenance_lease` only reports. Legacy file, then shards oldest-swept first (`shard_maintenance`), ≤250 ms each. Own connection (never the state mutex), 200 ms lock wait, 2 s budget, a busy file is deferred and the tick moves on. Batched `history`-window prune across every per-session table (children before the `sessions` row, each batch re-checking the session is still expired), finished `tool_calls.detail` backfill, `incremental_vacuum` (only once `state-compact` switched `auto_vacuum`), PASSIVE/quiet-TRUNCATE WAL checkpoint. `stats`/`compact` back the `state-stats`/`state-compact` subcommands. Writes never prune inline |
| `src/lifecycle.rs` | router-owned session/list,load,resume,delete,close from SQLite; provider lifecycle support and provider session files are optional |
| `src/restoration.rs` | durable router configuration, SQLite history lookup references, and Continue snapshots |
| `src/delegate_mcp.rs` | delegate tools: unix-socket listener, token→binding map (`DelegateBinding.worker` marks a `router-worker` connection: `worker_whoami`/`worker_handoff` only), minimal MCP server on the SDK's JSON-RPC layer, `run_delegate_task` (cheaper-only pool, same agent first — except with `delegation.candidate_hints: exact`, where `hints.candidate` names any eligible model or fails without substituting; `agents[].max_delegates` slots in `Shared.agent_delegate_slots` beside the global semaphore; `hints.effort` → `Shared.delegate_effort`, read by `llm_proxy::request_effort` by state-session id; `gate_turns` runs `delegate_turn_end` and re-prompts on exit 2), multi-turn `delegate_task keep_open` → `run_delegate_followup` (optionally a background job)/`run_delegate_close` over a `Shared.live_delegates` registry, `delegate_result` (re-reads the state DB by `worker_id`/`background_id` in the delegate row's routing JSON), `mcp-delegate` helper bridge. **The delegate's `sessions` row is upserted the moment its downstream session opens**, before the auto mode is applied and `delegate_start` runs: the opened session streams updates at once (codex sends `current_mode_update`/`available_commands_update` immediately), and a `session_log` row whose session has no row fails its foreign key and is dropped. **LESSON (2026-10-27):** the upsert used to come after the mode/hook step, and the 1 s log flusher landed inside that window on every worker start, so every delegate lost its first 4-5 rows (`session_log row dropped err=FOREIGN KEY constraint failed`). An abort after the row exists (mode rejected, no auto mode, hook refusal) removes it again. Regression: `delegate_subagent_gets_linked_state_row` (mock `MOCK_MODE_UPDATE=1` + a 1.5 s start hook) |
| `src/mcp_oauth.rs` | project `.mcp.json` discovery (nearest file up to the git root; which entries are brokered), OAuth 2.1 + PKCE sign-in for remote MCP servers (RFC 9728/8414 discovery, DCR as `router-acp`, RFC 8707 resource), the URL-keyed 0700/0600 atomic token store, `TokenSource` (single-flight, locked refresh; a refused refresh or replacement marks "reconnect needed"), `mcp-login`/`mcp-logout`/`mcp-status`/`mcp-call` and the `account-status` `mcpServers` rows. Never logs token material |
| `src/mcp_broker.rs` | the loopback MCP broker `serve` binds: per-session broker entries (`session_servers(cwd)`, merged authoritatively in `mcp_servers_for_pin` and the delegate path), the bearer-checked streamable-HTTP proxy with refresh-and-retry on auth rejection, the pinned candidate's model as `X-Kory-Agent-Model` on every upstream request (router-set; a session's own value is never forwarded), local `server/discover`, the HTTP-capability gate and Claude `disabledMcpjsonServers` suppression in `open_downstream_session_at`; strips session-sent `_meta` in the `decision_evidence.meta_key` namespace from every request (nothing without the config) |
| `src/decision_evidence.rs` | person evidence for Kory Source's human/agent decision label: a `put_decision`, `supersede_decision`, `resolve_conflict`, `link_work` or `link_anchor` call sent through the broker to exactly one of the config's `decision_evidence.gateways` (compared as normalized URLs) gets `params._meta[<decision_evidence.meta_key>]` `{session, events:[{session,event,text}]}`, read from `$KORY_CODE_ROOT/sessions` (owner by `routerIds`, then each `spawnedBy` parent on this box). The gateway URLs and the key are runtime config only: the binary carries no organization's values, because Kory Source builds this CLI into an organization-neutral reviewer image. Without a `decision_evidence` block nothing is attached or stripped, and Kory Source records an agent decision. Person events only: `user` with `origin: human` and an `inputId` (not a spawned session's brief), and accepted human `elicitation_answered` picks. Any unsafe read or `spawnedBy` cycle attaches nothing, so Kory Source records an agent decision; evidence is never capped or truncated, since a dropped person event mislabels that person's decision. Never logs transcript text. Tests: `decision_evidence::tests`, `config::tests::parses_and_validates_decision_evidence`, `mcp_broker::tests::{no_session_sent_reserved_metadata_reaches_any_upstream, a_gateway_{put_decision,supersede_decision,resolve_conflict,link_work,link_anchor}_carries_the_sessions_person_evidence, without_evidence_config_a_put_decision_goes_through_untouched, a_body_this_parser_refuses_never_reaches_the_gateway}` |
| `src/agent_network.rs` | cross-workstation messaging through a Kory Source agent network (Kory Source `docs/agent-network.md`; config `agent_networks`, runtime only, no organization values in the binary). `spawn` supervises one `Link` per loaded session (and per delegate this router runs, registered with `parent_session` = its parent's address) whose `origin` matches a network's `repositories` and whose `.mcp.json` names its `server`; each link owns its own state (no cross-session lock): `register_agent_session` with metadata (never the owner, which Source takes from the token), the issued address kept per network in `AddressBook` (beside the state file) so a restart re-registers it and Source fences the old lease, one WebSocket receive stream (`4401` fresh token same lease, `4410` register again, `4409`/`4403` stop; network drops back off to 60 s), renew + `receive_agent_messages` polling while the stream is down or refused, metadata renewal on change (fields cut to Source's 300 characters; `pr_command` re-run each minute on an unchanged branch, a failed run keeping the branch's last number; a delegate whose parent joins the same network registers only while the parent's link in this process holds a lease (`AddressBook::live`, retired when that lease ends; never a file left by an earlier process); a non-file-safe id's `AddressBook` file is `=` + the SHA-256 of the id), a held address forgotten only when Source refuses the address itself, `close_agent_session` when the session closes or `serve` exits. `queue_message` turns a message into `send-input` under id `agent-network:<message id>` (planner sessions through `planner_input`), so a redelivered interrupt is applied once; only a durable input is acknowledged. `send_remote`/`remote_status` back `send-input --to-agent`. Tests: `agent_network::tests` (fake Source: MCP tools + stream with leases, epochs, redelivery and close codes), `an_idle_session_receives_a_message_from_another_workstation` |
| `src/delegate_hook.rs` | `delegation.lifecycle_hook`: `delegate_start` (awaited after the delegate session opens, before its prompt; a failure refuses the delegate and queues an `aborted` stop), `delegate_turn_end` (`TurnVerdict`: only exit 2 + stderr continues), and durable `delegate_stop`/`parent_repinned` (`deliver`/`deliver_now` through the state DB `hook_outbox`, flushed every 30 s by `spawn_outbox_flusher`); `process_identity` (pid + start ms on every event); the delegate identity line. `parent_repinned` is emitted by `session::report_repin` from both pin sites (`pin_session` and `switch_pin`) |
| `src/headless.rs` | `router-acp prompt`: in-process client that resumes/loads a session (by router id or pinned provider id) or opens one, applies a mode, sends one message and streams text to stdout; first-allow permissions, no fs/terminal capability. `serve`/`prompt` export `ROUTER_ACP_CONFIG`/`ROUTER_ACP_BIN` to every adapter (`transport::set_router_env`) |
| `src/tickets.rs` | ticket-context loading: `find_ticket_refs` (configured `prefix` at word start + digits), `fetch_ticket` (rule's argv with `$TICKET` substituted, no shell, 20s timeout, output capped), `enrich_prompt` (prepends framed ticket content BEFORE classification; per-session dedup via `injected_tickets`, 5-min global `ticket_cache`, fail-open, disclosed). Pluggable across ticketing systems (linear/jira/gh CLIs) |
| `src/relay.rs` | raw `UntypedMessage` sessionId rewriting + `_meta.router_acp` attachment (`with_router_notices` adds `notices[]`) |
| `src/notice.rs` | typed router notices: reason → label (`GPT-6.1 Sol outage`, `Reserve reached`), hard/soft cordon, the `_meta.router_acp.notices[]` JSON shape |
| `src/xai_questions.rs` | Grok `_x.ai/ask_user_question` ↔ ACP `elicitation/create` translation (pure; `session.rs` intercepts) |
| `src/config_admin.rs` | host configuration commands (`config-show`, `config-apply`, `account-reserve`, `account-order`): JSON in and out, the accounts lock, revision checks, and `keep_router_accounts` (live account entries keep their router-owned fields; a proposal under a seat's former name supplies its settings; unknown proposed accounts are dropped). A non-dry-run apply then runs `adopt_seat_directories`. Exit status 3 = conflict |
| `src/usage_view.rs` | normalized per-account usage for `account-status` (`usage`): Claude limits/legacy windows/extra usage and Codex pools/member limits as host-ready windows with `reserveKind` and measured `capacityDollars` |
| `src/config.rs` | YAML config, env interpolation (`${VAR}`; unknown names left intact for later `${model_id}` substitution), validation |
| `src/bin/mock_agent.rs` | scripted downstream for tests (below) |
| `data/*.yaml` | score table + classifier rules, embedded via `include_str!`, overridable by config path |

## SDK traps (agent-client-protocol 1.2.0) — do not relearn these

1. **Built-in transports never flush.** `Stdio`, `AcpAgent`, `ByteStreams`
   write lines without flushing, and their writers (`blocking::Unblock`,
   `async_process::ChildStdin`) buffer — every small exchange deadlocks.
   Always use `transport::{stdio_lines, lines_transport, ProcessTransport}`
   (they flush per line, report reader EOF as a disconnect error so
   connections actually terminate, and monitor child exit). If you bump the
   SDK, re-test before touching this.
2. **`forward_response_to` onto a downstream connection can strand the
   upstream request.** Its consuming task runs on the *downstream's* task
   actor; if that process dies, the task is dropped and the upstream request
   hangs forever. Relay downstream-bound requests with
   `session::relay_request_to_downstream` (or `block_task` in an
   upstream-spawned task). `forward_response_to` is fine in the other
   direction (downstream request → upstream), because if upstream dies
   everything dies.
3. **`Shared` uses non-reentrant `std::sync::Mutex`.** Never call another
   `Shared` accessor while holding one of its locks (build_initialize_response
   once self-deadlocked on exactly this), and never hold a lock across
   `await`.
4. **Ordering matters when registering session routes.** Register the
   sid_map entry inside `SentRequest::on_receiving_result` of the
   `session/new` call (the dispatch loop waits for that callback's ack, so
   no `session/update` can race past), or before sending for load/resume
   where the downstream sid is already known. `block_task` acks immediately
   and does NOT give this guarantee.
5. **Handler/`consume_with` callbacks must return `Ok`** — a returned `Err`
   tears down the whole connection.
6. **In `ProcessTransport`, side channels must not win the select.** The
   stderr-drain future ends in `pending()`: on child death stderr EOFs too,
   and if it completed the select with `Ok` the connection would linger
   half-dead (was a real flaky test).
7. **Schema structs are `#[non_exhaustive]`** — construct via `::new(...)` +
   builder methods, never struct literals. Unhandled `Dispatch::Response`
   must be returned as `Handled::No` so the SDK routes it to its awaiter;
   unhandled requests get `method_not_found` automatically. Chained handlers
   run in registration order — the untyped catch-all must be registered
   last.
8. **MCP request/notification params are often `null` or omitted.** The
   hand-typed `delegate_mcp` wire structs (`McpToolsListRequest`, `McpPingRequest`,
   `McpInitializedNotification`, `McpInitializeRequest`) must deserialize from
   `null`/missing/`{}` — serde's derived struct impl rejects `null` ("invalid
   type: null, expected struct"). Real adapters (claude-agent-acp) send
   `tools/list`/`ping`/`notifications/initialized` with `params: null`; when
   `tools/list` errored, the adapter saw **zero** delegate tools and
   `delegate_task` silently never appeared — so **delegation never worked live at
   all** (0 rows in the state DB, undetected until a live workflow relied on it).
   The mock's delegate path didn't exercise `tools/list`, so unit/protocol tests
   were green while production was broken. Fix: `lenient_params!` macro impls a
   `Deserialize` via `IgnoredAny` → `Default` for those types (handlers ignore
   the params anyway). Regression: `mcp_request_params_accept_null_and_missing`.
   **To verify MCP-exposure changes, drive the REAL adapter** (see
   `scratchpad/probe_delegate.py` pattern) and watch for the
   `delegate MCP helper connected` log with no `Handler errored … tools/list`;
   the mock cannot catch this class of bug.

## Architectural invariants (from PLAN.md; do not break casually)

- Never call provider model APIs; everything goes through ACP adapters.
- **Credential authority:** `src/credentials.rs` is the only canonical writer
  for Claude, Codex, Grok, Kimi, and Antigravity credentials. Native adapters receive
  private access-only runtime stores. Antigravity alone gets its refresh token:
  the router cannot refresh it (that needs agy's client secret), so agy renews
  its private runtime copy itself; Google's refresh token does not rotate. Kory and other hosts consume native
  `account-status` JSON and delegate native ACP `/login`; they never parse
  error strings or probes as logout evidence, or read, write, refresh, swap,
  or remove LLM tokens. A per-credential OS lock is allowed only for
  login, automatic repair, or removal. Never hold it during a
  session or turn. Waiters re-read and reuse a completed repair. Generation
  and router-epoch guards discard stale completions. Only a definitive refresh
  rejection for the current generation durably marks unauthenticated. A 401,
  probe, network error, or unknown result keeps the account eligible.
- **Session and conversation authority:** Every LLM conversation goes through
  router-acp. The router persists complete user content blocks, downstream ACP
  updates, tool results, and routing configuration in SQLite. Native Resume and
  Continue restore routing settings and open fresh adapter runtimes lazily. The
  incoming agent receives the session id and a runnable router lookup command
  and retrieves relevant history itself. Never replay saved conversation into
  its prompt. Continue snapshots stay in SQLite even after source deletion.
  Hosts retain router ids and UI state only. They never launch provider binaries,
  read provider session files, inject lossy recaps for router-owned sessions, or
  depend on provider lifecycle support.
- Model selection: `session/set_config_option` on the `category: model`
  select option; the **response** is authoritative (silent no-ops must fail
  the pin). No `session/set_model`. No assumed CLI model flags —
  `spawn-config` exists for per-model argv/env.
- Route once per session; pin for life. The deliberate exception (added at
  user request, post-plan): failover when the pinned model is rate-limited
  or down, or its account/model becomes cordoned, and the client hasn't
  cancelled. The replacement looks up partial text and tool statuses in SQLite
  with continuation instructions; completed actions must not be blindly replayed.
  The continuation flag survives silent failures between replacements: always
  supply the history lookup while continuing, even without an `agent_response` row
  (a tools-only interrupted turn has none). A process death invalidates its
  session routes; respawning the adapter does not revive old downstream IDs.
  Tests: `chained_hot_failover_*`, `downstream_death_between_turns_*`.
- Relaying is raw-JSON with only `sessionId` rewritten; `_meta` is
  preserved; router metadata lives under `_meta.router_acp` only.
- **Live steering** (`src/steering.rs`): keep ordinary declined/unsupported
  input in the client or durable parent queue; never cancel merely to deliver
  it. Antigravity identifies itself as `Antigravity ACP Server` and steers via
  concurrent `session/prompt`: acceptance settles the previous request, while
  the newest carries the remaining output and final usage. Primary and delegate
  turns must retain that replacement request before acknowledging injection.
  Idle sessions decline steering so the caller retains custody. Other adapters
  use `_session/steering` with `idleBehavior: promptRequired`. Explicit user
  interrupts remain separate from unsupported steering.
- Delegation: strictly lower `cost_rank` than the parent, depth capped at 1
  (the delegate MCP server is stripped from sub-sessions), concurrency
  bounded by a semaphore, parent cancel propagates.
- **Every routing decision must be visible**: console line (chunk) with the
  strategy math + skipped candidates + cordons, mirrored into
  `_meta.router_acp` and persisted into the state file (`routing` field).
  If you add a decision point, disclose it.
- Deterministic routing: no randomness; tie-breaks are score → effective
  cost → preference → config order.
- **Coordinator sessions never leave the planning pool automatically.**
  `_meta.router_acp.session_role: "coordinator"` (sticky, `session/new` or
  any `session/prompt`) sets `RouterSession.coordinator`, and so does an
  admitted implementation command (`/implement`, bare `Implement …`) or a
  human accepted-plan handoff (`[router: phase=implementation]` followed by
  `[planner-handoff]`; `planner_workflow::parent_handoff`): the
  durable planner parent only selects, assigns and reviews, so workflow
  phase Implementation never makes it a worker. `PlannerRun.coordinator`
  stores it; `PlannerRun::parent_role` restores it on resume/adoption (also
  for runs saved before it was stored). The chokepoints are
  `Shared::coordinator_blocks` / `in_planning_pool` (planning_candidates),
  checked in `maybe_update_planner_phase`, the `phase=implementation`
  directive, `refuse_coordinator_switch` (every queued `pending_switch` and
  mid-turn escalation), the escalation/upgrade/demotion targets, the
  `pin_session` pool (initial pin, failover; empty → error), and
  `llm_proxy::select_request_model`. Only
  `SwitchRequest.user_pick` / `OverrideSource::UserPick` pass, and
  `pin_user_pick` (persisted as `routing.user_pick`) keeps a human's pick in
  place. A new routing path that can move a pin must go through the same
  check. Tests: `coordinator_*` and `epic_parent_*` in `tests/protocol.rs`.
- **Proactive usage cordons** (`cordon.*` + per-agent `usage_source`;
  `src/usage.rs`): a periodic poll (`spawn_usage_poller` in `serve_shared`,
  aborted on return) reads the provider usage API and marks exhausted candidates
  unroutable *before* they're tried. Enforcement seams: `eligible_views`
  excludes them (so `auto`/failover never pick them); an explicit pin to a
  cordoned candidate is refused in `pin_session` (`cordon_redirect` clears the
  override → best non-cordoned candidate, disclosed in the failover-line format
  + `details.cordon_redirect`); an empty eligible pool returns an unavailable
  error, never a bypass of usage cordons or reserves; `router_config_options`
  keeps cordoned candidates in the `router.candidate` picker but tags them
  `_meta.router_acp.{available:false,unavailable_reason,resets_at}`; and every
  turn's routing metadata carries `details.usage_cordons`
  (`[{candidate,reason,resets_at}]`, the whole `active_usage_cordons()` set) so a
  client that cached the candidate list at `session/new` can refresh
  availability mid-session — the picker option is only re-advertised at
  session creation, but cordons can appear/lift during a long session. **Invariants:**
  generic (models discovered from the API, never hardcoded — the cordon gate is
  a *scoped weekly cap ≥100%* AND *overage/credit pool has no headroom*, or
  a configured positive `reserve_capacity` ceiling regardless of overage);
  **fail-open on unknown state** (an error cannot establish a new cordon; it
  retains a previously confirmed cordon until a usable reading or its reset,
  so overlapping refreshes cannot erase a reserve); the reactive per-agent
  cordon is the safety net; self-lifts at absolute `resets_at`. Codex has no
  third-party-pollable endpoint (limits arrive in response headers;
  Cloudflare 403s non-Codex clients), so `codex-rollout` polls via Codex's own
  binary — a `codex app-server` RPC (`account/rateLimits/read`), cached
  box-wide — falling back to its on-disk rollout-JSONL snapshot (last-known,
  undocumented → parse fails open; the reactive cordon backstops both). Codex writes one
  snapshot per limit pool (`limit_id`: "codex", "premium", …), so the reader
  keeps the newest snapshot PER POOL — taking only the newest line let a
  windowless "premium" snapshot mask the "codex" pool sitting at 100% (live
  2026-07-21). Its credits gate requires *usable* credits (`unlimited` or a
  positive `balance`) — a bare `has_credits: true` with `balance: null` is
  reported on team plans whose seat is hard-blocked, and failing open on it
  routed four consecutive conversations to a dead seat.
  Hosts that also run provider adapters directly supervise
  `router-acp usage-monitor --config …`. That router-owned process reloads the
  config before each poll and keeps the same account-isolated shared caches
  current without an active ACP router conversation. The host is a process
  supervisor and reads usage only through `account-status` (`usage_view.rs`);
  it never opens the caches or performs provider usage requests.
  Tests: `usage::tests` (pure, both providers) +
  `usage_cordon_excludes_advertises_and_redirects` (enforcement, via
  `run_test_shared`).
- **Grok `ask_user_question`** (`src/xai_questions.rs`): Grok emits vendor
  `_x.ai/ask_user_question` instead of `elicitation/create`. When the upstream
  client advertises form elicitation, `handle_downstream_dispatch` translates
  the request (pinned and delegate) and maps the form result back to Grok's
  `{outcome, answers}` shape; otherwise the raw method is forwarded.
- **Grok subscription-gate cordon** (`note_xai_gate`/`xai_gate_reason` in
  `src/session.rs`): xAI Grok's ACP stream carries no numeric usage meter — a live-frame capture
  (July 2026) found no used-percent/reset/quota anywhere in its ACP stream
  (methods are `_x.ai/{announcements,models,settings,session_notification,
  sessions}/update`; the prompt-response `_meta.usage` carries per-turn *tokens*
  only). Its only limit signal is a **binary access gate** in the session-less
  `_x.ai/settings/update` notification (`allow_access: false` and/or a populated
  `gate_message`). So there's no `codex-rollout`-style `usage_source` to poll;
  instead `handle_downstream_dispatch` taps that frame *before* the sessionId
  lookup (it has no sessionId → would otherwise drop unseen), resolves the
  owning agent via `target_spec(key)`, and `headroom.cordon`s it (per-agent
  reactive cordon; `cordon_default_secs` since grok reports no reset time),
  gated on `cordon.enabled`. Fail-open: a `true`/absent flag with empty
  `gate_message` never cordons. The cordon is automatic. Pure decision is
  `xai_gate_reason` (tested, `xai_gate_tests`). The provider default
  `usage_source: grok-billing` is **display only**: `poll_all` refreshes the
  `grok-billing.json` snapshot from the CLI chat proxy's
  `billing?format=credits` (stored browser login, 401 → `credentials::repair`)
  and `continue`s before any cordon, availability or `observed_agents` work,
  so the access gate stays the only routing stop. `usage_view::grok` publishes
  `creditUsagePercent` over `currentPeriod` as one window (≤ 8 days weekly,
  else monthly); no percent → no window, never one derived from budgets.
  Tests: `grok_credit_percent_becomes_one_window_with_its_reset`,
  `grok_payload_without_a_percent_has_no_windows`,
  `a_full_grok_allowance_never_cordons_the_seat`.
- **Plan-aware effective cost, in real dollars** (`availability_preference.*`;
  same poll + client hints): `eligible_views` uses the lower of local
  sliding-window headroom and `SeatAvailability::seat_budget` in the quota
  term. **Formula A (cheap plan ≫ expensive overage):** while free plan
  remains, `budget = plan_headroom + overage_budget_weight × overage_signal`
  — the cheap signal is the weekly/included **fraction**, never
  `plan_remaining_dollars` (that estimate saturates at
  `headroom_scale_dollars` and made a 6% weekly seat look fully free next to
  a 100% weekly seat). Overage still ranks in real DOLLARS across
  differently-sized caps (a $9k pool at 3% free ($270) vs a $3k pool at 3%
  free ($90) must not tie); when plan is empty the overage signal is used at
  full scale. It also scales the static `agents[].preference` base the same
  way, then subtracts `cost_aversion × (1 - task complexity)` when the seat
  is past its cap but routable via overage/credits. Model-scoped windows
  affect only matching models. A saturated seat with no overage headroom is
  a cordon, never a penalty.
  - **Overage/credit pools report real dollars directly from the provider
    API**: `SeatAvailability::overage_remaining_dollars` — Anthropic prefers
    `spend.limit.amount_minor − spend.used.amount_minor` (scaled by
    `exponent`), falling back to `extra_usage.monthly_limit − used_credits`
    (scaled by `decimal_places`); Codex prefers the per-member spend limit's
    `individual_limit.limit − used` (string OR numeric JSON — the live API
    sends strings), falling back to a positive credit `balance`.
    `overage_headroom` (the pre-dollar fraction) remains as fallback +
    disclosure only.
  - **Included plan windows are ESTIMATED**, because neither provider reports
    them in dollars (`limit_dollars`/`used_dollars` are always null on the
    live Anthropic payload; Codex's `primary`/`secondary` carry only a
    percent). `SeatAvailability::plan_remaining_dollars` comes from
    `window_remaining_dollars(spent, percent) = spent × (100 − p) / p`, where
    `spent` is the router's OWN metered spend into that window
    (`StateFile::llm_cost_since`, over the box-shared `llm_requests` table —
    covers every `router-acp serve` process, not just this one) since the
    window's start (`resets_at − duration`; Anthropic infers `duration` from
    `kind`: `session`→5h, `weekly_*`→7d via `anthropic_window_duration`; Codex
    reads `windowDurationMins` directly). A model-scoped window (e.g. Claude
    Fable's own weekly cap) restricts the spend lookup to that scope's
    candidate models (`window_scope_models`) so sibling-model spend doesn't
    dilute or inflate the estimate. Guarded (`window_remaining_dollars`
    returns `None` below `MIN_ESTIMATE_PERCENT` (15%, below which
    integer-rounded percents make the extrapolation swing wildly) or
    `MIN_ESTIMATE_SPENT_DOLLARS` ($0.50, too little router-visible spend to
    extrapolate from) — the percent fraction then stands in. Known skew:
    spend outside the router (a different client on the same account) raises
    the provider's percent without raising router-metered spend, which
    UNDER-estimates remaining — the conservative direction; pricing-table vs
    provider-internal window weighting can skew either way.
  - `seat_budget` (formula A): plan fraction is primary; overage dollars
    (scale `headroom_scale_dollars`, default `$200`) are secondary at
    `overage_budget_weight` (default 0.2) while plan remains, full scale when
    plan is empty. Falls back to the overage percent fraction when no dollar
    figure is obtainable, and to `0` when a paying seat's pool is wholly
    unknown. `cap_overage_headroom` mirrors `cap_unmetered_headroom` so a
    paying seat never outranks free metered plan, and unmetered Grok never
    keeps a fake 100% while free plan remains. **LESSON (shipped bug, plan
    dollars):** using `plan_remaining_dollars / scale` for free-plan ranking
    made Claude at 6% weekly + $202 estimated remaining score headroom 100%
    next to Codex at 100% weekly (`rtr-ed57c6a2…`). **LESSON (shipped bug,
    overage fractions):** grading overage as a FRACTION of each seat's own
    cap inverted across differently-sized caps — only real dollars, normalized
    by a fixed scale, compare correctly. Availability sources: the usage poller
    (`set_polled_availability`, wholesale per cycle, spend closure built
    fresh per agent in `poll_all`) and the `router-acp/availability_hint`
    extension notification (`apply_availability_hint` — session-less,
    consumed in `on_catch_all`, per-agent TTL `hint_ttl_secs`; a fresh hint
    outranks the poll, e.g. Kory Code's live per-minute view; hints may
    optionally carry `remaining_dollars` per window/overage for a client
    that already knows real dollars). Disclosure: signed `pref` term in the
    `auto` reason string and `details.availability`
    (`[{candidate,plan_headroom,plan_remaining_dollars,on_overage,
    overage_headroom,overage_remaining_dollars,source}]`) on the pin
    metadata. Tests: `usage::tests` (availability + hints + dollar parsing,
    incl. `overage_headroom_distinguishes_nearly_spent_from_plenty_left`,
    `anthropic_overage_dollars_prefers_spend_over_extra_usage`,
    `codex_overage_dollars_from_individual_limit_and_credits`,
    `window_remaining_dollars_estimates_from_spend_and_percent`/
    `_guards_low_signal`, `*_availability_with_spend_estimates_plan_window_dollars`),
    `headroom::tests` (hint TTL/fallback,
    `seat_budget_grades_the_overage_pool_…`,
    `seat_budget_compares_real_dollars_not_fractions_of_different_caps`,
    `seat_budget_uses_plan_fraction_not_plan_dollars`),
    `state::tests::llm_cost_since_sums_by_agent_model_and_time`,
    `strategies::test_util` (`overage_headroom_capped_…`,
    `overage_headroom_keeps_its_grading_…`),
    `auto::tests::cost_aversion_raises_the_paid_frontier_difficulty_bar`,
    `overage_seat_with_more_dollars_left_beats_higher_fraction_smaller_cap`
    (protocol E2E — a HIGHER fraction with FEWER dollars must still lose).
  - Client `overage_allowed` permissions are separate from quota hints and
    apply to exact account agents, including windowless entries and disabled
    availability scaling. Denial persists until replaced. Grants expire at the
    explicit `overage_expires_at`, using hint TTL only when none is supplied,
    then deny. Malformed explicit deadlines deny. Null clears the client policy.
    Native polls retain independent quota numbers and reserve cordons. Test
    policy through ACP with native readings, sibling accounts and grant expiry.
- **Per-request LLM proxy** (`llm_proxy.*` + `agents[].llm_proxy`, off by
  default): bind the loopback listener before spawning adapters, then inject
  their process-level base URL. Forward paths, query strings, and SSE;
  managed Claude accounts read canonical authorization per request and retry
  one HTTP 401 through the credential manager. Other targets pass auth through.
  A 401 must never cordon a pinned model or trigger alternate-model retries.
  normalize upstream `Accept-Encoding` to `identity` so usage can be accounted;
  only rewrite the inference body's top-level `model`. `models[].
  api_model` maps ACP aliases to provider ids. Requests stay on the session
  pin; the only reroute is an out-of-budget pin → strongest compatible
  candidate in the same agent/auth/wire.
  Codex ChatGPT OAuth normally prefers WebSocket and bypasses
  `OPENAI_BASE_URL`; `codex_chatgpt_provider: true` installs a custom HTTP
  Responses provider so those requests are actually intercepted. A repin
  resets request attribution immediately, before the first intercepted
  inference, so tool history can never combine a new agent with a stale model;
  known context windows, cordons, and quarantines constrain the failover
  target. Register EVERY
  downstream `session/prompt` path with `LlmProxyRuntime::begin_turn`.
  Process-scoped base URLs make attribution ambiguous when one config-option
  process serves concurrent prompts: use adapter session hints when present,
  otherwise pass through unchanged. Listener bind failure leaves environments
  untouched. Provider calls live in `llm_requests`; in-flight tools and their
  selected model live in the `active_tool_calls` SQLite view.
  **LESSON (removed feature):** the proxy used to run a per-request cost
  policy — routine-streak demotion to the cheapest model, difficulty/stagnation
  escalation, verdict expiry, dwell, and a cache re-prime break-even gate. It
  was removed: on 30 days of live Kory Code traffic it saved +$9.85 and lost
  $68.60 at list price (net −1.0%). Escalation ranked by score-table quality,
  then `cost_rank`, then id, so equal-quality, equal-rank Sol versions tied
  and the alphabetical tie-break moved 6.1 Sol requests onto 2.5× pricier
  5.6 Sol. Anthropic prompt caching is per-model, so every switch also
  re-primed the prefix at the target's cache-write rate. Do not reintroduce
  automatic per-request model switching for cost without a measured,
  session-wide net saving. The four config keys are accepted and ignored
  (`LlmProxyConfig::deprecated_keys`) so old configs still load.
- Don't advertise ACP capabilities (list/load/resume/close/delete) unless at
  least one downstream supports them and the router implements the full
  remap path.
- **Prompt directives**
  (`[router: candidate=…|prefer=…|switch=…|strategy=…|exclude=…|label=…]`)
  are located in active text across all text blocks by finding `[router:` and
  **bracket-matching** to the closing `]` (depth-tracked, so nested `[1m]`
  model ids work) — NOT a per-line/ends-in-`]` parse, which broke on goose's
  `<turn-context>` preamble, on inline `[router: …] task` (directive + task on
  one line), and on goose appending text after the tag (all regression-tested
  in `directive_tests`). Only the `[router:…]` span is stripped (surrounding
  preamble + task preserved, outer whitespace trimmed); a bare directive with
  no task is allowed (post-pin `on_prompt` synthesizes a continuation prompt so
  the switched model responds; pre-pin it errors). Fail loudly when invalid.
  `candidate`/`prefer`/`strategy`/`exclude`/`label` are pre-pin only
  (ignored-with-notice post-pin); `exclude`/`label` persist on the session
  (incl. failover). `prefer` is a *soft* candidate (front of the ranked chain
  if eligible, else graceful fallback — see `pin_session`). `switch` is the
  one **mid-session** directive: it re-pins a live session onto another model
  via `switch_pin` (summarize on the current model → open fresh downstream →
  seed the summary into the next prompt → close old). They exist because CLI
  clients can't set ACP config options. Several tags in one prompt
  (`[router: candidate=…] [router: effort=…]`) merge as if they were one
  comma-separated tag — a later key overrides an earlier one, `exclude` lists
  combine, every tag is stripped (`several_directive_tags_merge`).
  `find_prompt_directive` skips inline backtick code, backtick/tilde fences,
  Markdown blockquote lines, escaped brackets, and the nested history frames
  `<resumed-conversation-context>`, `<continued-work-handoff>`, `<turn-context>`.
  Keep frame/code state across text blocks and scan code inside frames: a
  quoted frame marker must not open or close a real frame. Preserve original
  byte offsets and literal history bytes. Invalid active commands still fail.
  Regressions: `directive_tests` and
  `concurrent_resumes_keep_history_examples_and_current_model_choices`.
- **Exhausted prompt pins** — `pin_session` drops an explicit/saved candidate
  override when either `usage_cordon` or `seat_exhausted` excludes it. Paid-usage
  denial can exhaust a seat without installing a usage cordon. Keep both gates,
  release the headroom lock before disclosure/selection, and record the redirect
  without inventing a reset timestamp. The normal session strategy resumes;
  a configured static strategy still obeys its own `allow_fallback` policy.
  Protocol regression: `explicit_pin_to_spent_account_fails_over_to_available_sibling`.
- **`model:` shorthand** — a prompt beginning (after any `<turn-context>`
  preamble) with `<ref>:` is sugar for `switch=`/`candidate=`.
  `split_model_shorthand` extracts the leading token; `resolve_candidate_ref`
  maps it to the best eligible candidate (exact `agent/model`, bare model id,
  family/prefix glob, or suffix-less id → highest quality on ambiguity).
  **Resolution is the gate**: an unresolved token (`Note:`, `http:`) is left as
  prose, never stripped. Runs only when no `[router:]` directive is present
  (mutually exclusive). Post-pin → `pending_switch`; pre-pin → `candidate_override`.
  Regression-tested in `model_shorthand_switches_mid_session_…` and
  `model_shorthand_splits_token_and_task`.
- **Mid-session model switching** (`switch_pin`) has three triggers, all
  going through the same summarize-and-re-pin primitive: the explicit `switch=`
  directive; **auto-upgrade** (post-turn `update_confidence_and_maybe_upgrade`
  computes `confidence = pinned_quality − struggle`; below
  `auto_upgrade.confidence_threshold` it queues an upgrade to the best
  strictly-more-capable eligible candidate, `auto_upgrade.enabled` gates it);
  and **`skill_routing`** (a prompt invoking a configured skill pattern forces
  the session onto that skill's candidate globs). **`candidates` vs
  `also_acceptable`:** acceptance and switch-target are deliberately two sets —
  `already_ok` tests the pin against `candidates ∪ also_acceptable`, but
  `first_eligible_candidate` only ever searches `candidates`. **LESSON
  (downgrade-on-skill):** they used to be one list, so a session pinned to a
  model *better* than anything in `candidates` was force-switched (summarize +
  re-pin, live context lost) onto a *lesser* one purely for being absent from
  the list — 19 of 26 skill-forced switches in a 7-day Kory Code sample.
  Widening `candidates` can't fix it: targets are picked by highest quality, so
  the added entry becomes the target for every genuine switch instead.
  Regression-tested in `skill_routing_leaves_also_acceptable_pin_alone` and
  `skill_routing_never_switches_to_an_also_acceptable_model`.
  Coordinator prompts never infer a skill route from their text: only an
  explicit internal planner role can select that role's configured skill policy,
  even if the unrelated skill targets another model inside the planning pool.
  Ordinary skill routing requires a command or explicit invocation; descriptions
  such as "smokescreen credentials" and agent-origin prose carry no authority.
  `detect_skill_route` strips
  code spans (`strip_code_spans`) before matching so a skill *named* in
  backticks/examples doesn't count as invoking it — **LESSON (hickory-ai6):** a
  feature-list prompt describing an autocomplete for `` `/ship-pr` `` matched the
  raw substring and silently pinned opus via skill_routing (the disclosure only
  said "explicitly selected via router.candidate", hiding that skill_routing did
  it — now a skill steer emits its own `notify_user` line). Struggle accrues from
  MaxTokens/Refusal stop reasons and ≥3 in-turn tool failures (counted in the
  Primary relay). The summary turn is captured (`capturing_summary`) and not
  relayed; the fully-framed handoff block is prepended once via
  `pending_context` (the send side no longer wraps it). **Handoff fallback**:
  `switch_pin` reads the pin directly (not `pinned_route`, so a dead old
  process doesn't abort the switch); if the outgoing model has no live conn, or
  the summary request errors / returns <20 chars, it falls back to
  `frame_lookup` (session id and runnable router lookup command). The
  incoming agent retrieves history itself. The disclosure states which path was used. Regression-tested
  in `switch_directive_hands_off_…`, `switch_falls_back_to_sqlite_lookup_when_summary_fails`,
  `low_confidence_pin_auto_upgrades_…`, `auto_upgrade_disabled_…`, `skill_routing_switches_…`.
- **Auto-orchestration was removed** (superseded by `router: planner`). Config
  load rejects any `orchestration:` block with "`orchestration` was removed:
  auto-orchestration is superseded by the `planner` router (`router: planner`,
  ROUTERS.md). Delete the `orchestration:` block." Do not reintroduce list
  detection, an `orchestrate:` prefix, peer delegation or router-run review.
- **Ticket enrichment runs first**: the prompt tail runs in an async
  `dispatch_prompt` task (spawned from `on_prompt`) so `tickets::enrich_prompt`
  executes BEFORE classification ("Fix HAI-1234" routes on the ticket's real
  content).
- **Delegation pool**: `run_delegate_task` / `delegate_server_entry` are
  strictly cheaper-than-parent, first restricted to the primary candidate's
  agent (for example Sol → Terra/Luna), falling back to other agents only when
  no cheaper sibling exists. `delegation.candidate_hints: exact` is the only
  widening: `hints.candidate` names any eligible model (any tier, agent or
  account) and fails rather than substituting. `close_live_delegates_for` reaps
  kept-open sub-sessions on session/close|delete. **Lineage = company, not
  agent name**: `agent_lineage` reads `agents[].lineage` (default: the agent
  name); account seats share their base agent's lineage, and lifecycle-hook
  events report it. Nothing routes on it.
- **Delegation bypass detection**: the router cannot remove an adapter's
  built-in sub-agent tool (Claude's `Task` is native, not a router-injected MCP
  server, and ACP `NewSessionRequest` has no tool-suppression field), so the
  injected delegation directive (`delegation.inject_prompt`) is the only lever.
  `is_native_subagent_tool` (matches `_meta.claudeCode.toolName`/title against
  `Task`/`dispatch_agent`/…, never `delegate_*`) fires in
  `handle_downstream_dispatch` only while `s.delegation_directive_active` and
  `delegation.native_subagents` is `forbid` (the default); it warns once per
  turn (`turn_native_subagent_warned`, `router-acp · delegation bypassed: …`)
  and increments the persisted `native_subagent_calls`. With `allow` it does
  not fire. Regression: `ordinary_native_subagent_bypass_is_reported`,
  `native_subagent_tool_detected_by_name_not_delegate`.
- **Observability**: real `cost_usd` is captured from `usage_update.cost`
  (primary in `log_downstream_event`; delegate in the
  `DownstreamRoute::Delegate` arm, attributed to the `{parent}::delegate-{sid}`
  row); `compute_ms` times each model turn; `git_head` tags the session at pin.
  `router-acp delegation-report` summarizes delegation adoption. Token
  *counters* (`tokens_*`) remain text-estimates and under-count badly — prefer
  `cost_usd` and `context_used` for cost, `compute_ms` for time (never
  `updated_at − created_at`, which is dominated by user idle).
- **Reasoning effort** (`session::session_effort`): an explicit request (the
  `router.effort` option or `[router: effort=…]`) is used as given and never
  capped; otherwise top-level `effort.default` or the automatic class/complexity
  recommendation, capped at `effort.max_automatic`. `default` above
  `max_automatic` fails config load. The cap exists because a long detailed
  prompt (a whole skill's instructions) classifies at max complexity and would
  otherwise run at max/xhigh effort.
- **`escalation` router** (start cheap, escalate on *observed* difficulty — not
  a prompt guess): `EscalationStrategy::rank` pins the cheapest capable candidate
  (or, if `initial_router` is set, delegates the starting pick to that strategy —
  built via `make_strategy` recursion in `mod.rs`, guarded against `escalation`
  by config validation). Escalation is runtime via `switch_pin`. Relay-side
  signals (all in `handle_downstream_dispatch`, deduped per turn by
  `turn_counted_tools`/`turn_failed_tools`; `classify_tool` maps each tool frame
  to Investigation/SideEffect/Defer using kind + `is_read_only_command`
  (denylist; strips `2>/dev/null`-style redirects) + `is_read_only_mcp`):
  **read-volume** (`note_investigation`, gated on `!turn_side_effect` — a clean
  pre-side-effect replay), **tool-call volume** (`note_tool_activity` on
  `turn_tool_calls ≥ escalate_after_tool_calls`, NOT side-effect-gated — the
  robust signal for edit/Bash-heavy turns), **tool-failure churn**
  (`note_tool_failure`, not gated). All three set `escalation_requested` + cancel
  the in-flight turn; the failover loop `switch_pin`s and replays (transcript
  handoff = *continue*, not blind replay, which is why the post-side-effect
  triggers are safe). **post-turn** (`escalation_post_turn`) handles
  max-tokens/refusal stops via `pending_switch`. `escalation_path` = `ladder`
  (`min`-quality candidate above current) or `leap` (`max`); one-way, capped by
  `max_escalations`; loop budget `max(failover.max_attempts, max_escalations+1)`.
  **LESSON (a shipped bug):** the read-volume trigger under-fired in production
  because real adapters do investigation via Bash (`execute`) and MCP (`other`),
  not `read`-kind tools, and the first side-effecting tool latched the window.
  The volume/failure triggers + read-only-command classification fix it. Tests
  MUST drive the real `tool_call` `session/update` path (mock `TOOL:` directive),
  not `fs/read_text_file` requests — an fs-only test passed while production
  failed. Tests: `escalation_*` in `tests/protocol.rs` (incl.
  `…on_tool_call_volume_despite_side_effects`, `…read_only_bash_counts…`) +
  `escalation_signal_tests` + `strategies::escalation` units.
- goose sends `session/set_mode` immediately after `session/new` (pre-pin)
  and treats an error as fatal: pre-pin modes are deferred and applied at
  pin (via per-agent `mode_map` translation, then exact id match); post-pin
  unknown modes are answered OK-with-warning, never errored.

## Decision-evidence config

Organization-specific values reach `decision_evidence` only through router.yaml
(`KORY_ROUTER_CONFIG`), never as compiled constants or test fixtures that ship
in the build: Kory Source audits its reviewer image for organization
references.

```yaml
decision_evidence:
  gateways:                         # exact URLs; normalized before comparison
    - https://gateway.example/mcp
  meta_key: example/decisionEvidence  # `<namespace>/<name>`; `<namespace>/` is reserved
```

- `gateways` (required, non-empty, each a URL): the only upstreams whose
  `tools/call` of `put_decision`, `supersede_decision`, `resolve_conflict`, `link_work` or `link_anchor` gets person evidence.
- `meta_key` (required, `<namespace>/<name>`): the `params._meta` key the
  evidence travels under. Every session-sent `_meta` key starting with
  `<namespace>/` is stripped from every brokered request, whatever the server.
- Absent block: no gateway, nothing attached, nothing stripped; Kory Source
  records an agent decision. Kory Code's router config supplies the real values.

## Test infrastructure

`tests/protocol.rs` drives the real router in-process (`serve_shared` over a
`Channel::duplex()`) against `mock-agent` subprocesses; the harness
(`run_test`) provides a scripted ACP client (auto-approves permissions,
serves fs reads, collects `session/update`s). Mock behavior is env-driven:

- `MOCK_NAME`, `MOCK_MODELS` (model-selector values; first = current)
- `MOCK_AUTH_REQUIRED`, `MOCK_FAIL_NEW_AFTER=<n>`, `MOCK_IGNORE_SET_CONFIG`
- `MOCK_EXIT_AFTER_INIT`, `MOCK_EXIT_ON_PROMPT`
- `MOCK_FAIL_PROMPT_MSG` (+ `MOCK_FAIL_PROMPT_TIMES`, `MOCK_FAIL_PROMPT_AFTER=<n successes first>`)
- `MOCK_CAPS_IMAGE`, `MOCK_SUPPORTS_LIFECYCLE`, `MOCK_SESSION_MODES`, `MOCK_MODE_UPDATE` (stream `current_mode_update` on `session/set_mode`, as codex does)
- `MOCK_LOG=<path>` — JSONL event log tests assert against
- `MOCK_MCP_HTTP` — advertise HTTP MCP; `session_new` logs `mcpHttp` and `configDir`

Prompt-text directives the mock obeys: `PERM`, `READFILE:<path>`,
`SLEEP:<ms>` (cancel-aware), `TITLE:<t>` (emits session_info_update),
`DELEGATE:<task>` (spawns and drives the delegate MCP server),
`CHUNK_THEN_EXIT` (output then crash — exercises hot failover). Delegation tests
set `ROUTER_ACP_HELPER_EXE=env!("CARGO_BIN_EXE_router-acp")` because
`current_exe()` is the test binary.

Model ids in tests are chosen to hit score-table patterns (`haiku`,
`sonnet`, `opus`, `claude-fable-5`, `gpt-5.4-mini`, `gpt-5.5`) — renaming
them changes routing outcomes. When asserting on state timestamps remember
they have **second** resolution; `StateFile::upsert` stamps `updated_at` from
the real clock, so unit tests that backdate entries must update
`sessions.updated_at` directly.

Handlers must stay thin (they block the connection's dispatch loop): spawn
real work via `cx.spawn`, await with `block_task` only inside spawned
tasks. Plain closures returning `async move` blocks satisfy the SDK's
`AsyncFnMut` bounds; annotate the `cx` parameter's type when inference
fails.

## The user's live deployment (this machine)

- goose ≥ 1.41 consumes the router through the **`pi-acp` provider slot**: a
  shim at `~/.config/router-acp/bin/pi-acp` (found via `GOOSE_SEARCH_PATHS`
  in `~/.config/goose/config.yaml`) execs
  `~/.cargo/bin/router-acp serve --config ~/.config/router-acp/router.yaml`.
  goose's ACP slots spawn fixed binary names; `pi-acp` takes no args (why it
  was chosen), `codex-acp` takes `-c` flags (why it can't be shimmed).
  Kory starts new and resumed work through the router, with legacy transcript
  handoff for resumed work. After code changes run
  `cargo install --path . --force --locked` or goose keeps the old binary.
- Real adapters live at `~/nvm/versions/node/v24.16.0/bin/{claude-agent-acp,codex-acp,grok}`
  (nvm-versioned paths — they move on node upgrades) and `~/.local/bin/kimi`
  (uv tool). Verified model ids (July 2026): claude offers `default, haiku,
  sonnet, sonnet[1m], opus[1m], claude-fable-5[1m]`; codex offers `gpt-5.4-mini,
  gpt-5.4, gpt-5.5`, and the shipped codex preset also carries `gpt-5.6-{luna,terra,sol}`,
  `gpt-6-{luna,sol}`, `gpt-6.1-sol`, `gpt-6.2-sol`, `gpt-6-astra` and `gpt-6.2-astra` (OpenAI's flagship above the Sol
  family, scored from its own DeepSWE v1.1 evidence under `*gpt-6-astra*`; a model
  enabled in a preset needs its full `data/` contract or `tests/model_contract.rs` and
  `scripts/update_models.py --validate-only` fail). **grok** (`@xai-official/grok` v0.2.106): `grok agent stdio`
  is a native ACP agent (verified — valid `initialize`, `authMethods:[grok.com]`);
  model fixed per process via `grok agent --model <id> stdio` (spawn-config, args
  `["agent"]` + template `["--model","${model_id}","stdio"]`); `grok login`, only
  native router ACP `/login`; only `grok-4.6` is confirmed. Its `grok-billing`
  usage_source is display only —
  its subscription **access gate** drives the cordon (see the grok-gate
  invariant above). **kimi** (Moonshot `kimi-cli` v1.49.0, `uv tool install
  kimi-cli` → `~/.local/bin/kimi`): `kimi acp` is a native ACP agent (verified —
  valid `initialize` `{name:"Kimi Code CLI"}`, `sessionCapabilities:{list,resume}`,
  `authMethods:[login]`; `session/new` requests native router ACP `/login`
  until browser OAuth configures account model ids. `--model` is a
  **global** flag so it precedes the subcommand: `kimi --model <id> acp`
  (spawn-config, NO base args + template `["--model","${model_id}","acp"]`).
  `lineage: moonshot`; only `kimi-k2` configured. No usage_source → reactive
  cordon only. Every model's quality comes only from its own published
  evidence in `data/providers/<name>.yaml` (2026-11-12: Kimi's current model
  list no longer names `kimi-k2`; its evidence is K2 Instruct's). Claude modes: `auto,
  default, acceptEdits, plan, dontAsk, bypassPermissions`; codex modes:
  `read-only, agent, agent-full-access`. To re-discover ids, declare a bogus model and
  read the `available=[…]` warning under `RUST_LOG=router_acp=debug`.
- **antigravity** (Google `agy` 1.5.19): `agy acp` is a native ACP agent
  (loadSession, session resume/close/load/list; Google OAuth auth methods).
  `session/new` returns config options `model` (`gemini-4-neon`, `-carbon`,
  `-argon`, `-hydrogen`, `gemini-3.8-flash`), `thought_level`
  (low|medium|high|xhigh; matched by `apply_native_effort`) and `mode`
  (default|accept-edits|auto|plan). State lives under `--gemini-dir <abs>`
  (after `acp`; default `~/.gemini`, no env var): the router's
  `ANTIGRAVITY_GEMINI_DIR` becomes that flag at every spawn
  (`credentials::gemini_dir_args`), and every agy process runs with
  `AGY_CLI_DISABLE_AUTO_UPDATE=1` (set in code: a configured `env` list
  replaces the preset's). Token: `<dir>/antigravity-cli/antigravity-oauth-token`
  (`{"token":{access_token,refresh_token,expiry,…},"id_token_email"}`, 0600).
  Login `agy acp --gemini-dir <dir> --login` prints a Google URL, reads one
  line (code like `4/0A…` or the landing URL), prints `Logged in as <email>.`
  Signed out, `session/new` fails "Authentication required"; no
  `auth_probe` (`agy models` rejects `--gemini-dir`). No usage meter or
  llm_proxy.
- The user prefers Claude (bigger plan): `preference: 0.05` on the claude
  agent, `cost_quality_tradeoff: 3`. History: routing once sent an hour-long
  investigation to `gpt-5.4-mini` because a broad `*gpt-5*` score pattern
  shadowed `*mini*`. Scores are now keyed by exact model id (no patterns), and
  the golden test keeps hard investigations off the small models.

## When you change behavior, update the docs

- `README.md` — feature overview + config reference table
- `ROUTERS.md` — user-facing strategy explanations
- `GOOSE.md` — the user's actual install/runbook (mode handling, failover
  visibility, tuning table)
- `examples/router-full.yaml`, `examples/router-preferred.yaml` — annotated configs
- `PLAN.md` — the active follow-on plan (the original build spec was
  completed and removed); post-spec deviations (failover, complexity-scaled
  tradeoff, preference, directives) are documented in README/AGENTS.
