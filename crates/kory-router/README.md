# router-acp

## What & Why

You have a subscription account for claude, codex, etc... you want to get the most out of each model while keeping cost low.

> Tools like `OpenRouter` would require pay-per-token API calls. router-acp drives the CLIs you already pay for, so requests spend seat quota instead.

This repo:

- Automatically selects the best starting model
- Hot-switches between models (even between different companies' models)
- Changes models automatically (when out of tokens, during a downtime, or when a task is too complex)
- Works right from the command line (delegating to your existing `claude` / `codex` CLI tools)
- Hands small subtasks to cheaper models, and can run whole task lists itself (plan → parallel subtasks → review by a different company's model)
- Tells you what it picked, why, and what it skipped

Planner selection audits retain decision-time eligibility alongside ranking. Each
configured runtime candidate has a fixed exclusion disposition or `eligible`,
with known plan headroom, overage status and usage-cordon reset time. These fields
come from the selection's own capacity snapshot and share its owner and timestamp.
Hot parent handoff persists the cutover decision's audit, replacing prewarm and
previous-route evidence; later account status does not reconstruct old decisions.

Native account quota warnings also interrupt handoff summaries and delegate turns.
After 30 seconds the router cancels an unanswered summary request and uses saved conversation history, as it does for an unavailable summary.
A failed checkpoint or cancelled initial route releases its pin reservation so the next prompt can retry. Fresh and kept-open
delegates use the existing account failover route and preserve their continuation
history; quota warning text is never treated as a summary or successful worker result.

Machine-local credential, MCP, configuration and runtime-allocation locks use
the selected state root. A workstation with only `router-acp` keeps using that
root, and a fresh installation uses `kory`. When both roots exist, the router
takes the Kory lock first and the legacy lock second so older clients remain
coordinated. Existing lock files and active runtime directories stay in place.

## Contents

- [How it fits together](#how-it-fits-together)
- [Install & quick start](#install--quick-start)
- [How routing works](#how-routing-works)
  - [Strategies](#strategies)
  - [Token limits, outages, and failover](#token-limits-outages-and-failover)
  - [Headroom, quarantine, and availability-aware preference](#headroom-quarantine-and-availability-aware-preference)
  - [Task classification](#task-classification)
  - [Quality data](#quality-data)
- [Per-request LLM routing](#per-request-llm-routing)
- [Prompt routing directives](#prompt-routing-directives)
- [Switching models mid-session](#switching-models-mid-session)
- [In-session delegation](#in-session-delegation)
- [Project MCP servers: one sign-in for every agent](#project-mcp-servers-one-sign-in-for-every-agent)
- [Configuration reference](#configuration-reference)
- [Session modes](#session-modes)
- [First-run authentication](#first-run-authentication)
- [Session lifecycle](#session-lifecycle)
- [Troubleshooting](#troubleshooting)
- [Integration matrix](#integration-matrix)
- [Development](#development)

## How it fits together

`router-acp` is a single ACP-compatible agent process — an ACP session router over `(agent, model)` **candidates**, with bounded in-session delegation. Your ACP client connects to it as if it were any coding agent; downstream, the router holds connections open to one or more seat-authenticated ACP adapters: [`@agentclientprotocol/claude-agent-acp`](https://github.com/agentclientprotocol/claude-agent-acp), [`@agentclientprotocol/codex-acp`](https://github.com/agentclientprotocol/codex-acp), xAI's own CLI [`@xai-official/grok`](https://www.npmjs.com/package/@xai-official/grok) (it speaks ACP natively via `grok agent stdio` — no separate adapter needed; Grok's `_x.ai/ask_user_question` is translated to ACP `elicitation/create` when the client advertises form elicitation, and Grok's `terminal/create` with `/bin/bash -lc '…'` stuffed into `command` is split into executable + args before the client `spawn()`s it), Moonshot's [`kimi-cli`](https://github.com/MoonshotAI/kimi-cli) (likewise native via `kimi acp`), and Google's Antigravity CLI `agy` (native via `agy acp`):

```
goose / Zed ──ACP──▶ router-acp ──ACP──▶ claude-agent-acp     (claude/sonnet, claude/opus)
                          │
                          ├──────ACP──▶ codex-acp             (codex/gpt-5.5, codex/gpt-5.6-sol)
                          │
                          ├──────ACP──▶ grok agent stdio      (grok/grok-4.7 or grok-4.6)
                          │
                          ├──────ACP──▶ kimi acp              (kimi/kimi-k2)
                          │
                          └──────ACP──▶ agy acp               (gemini/gemini-4-neon)
```

Every new conversation is pinned to the best **candidate** — an `(agent, model)` pair like `claude/sonnet`. Candidates don't have to span providers (one adapter exposing several models yields several candidates), and a single-candidate config is a valid passthrough, with routing and delegation simply inert.

This is intentionally **not** a token-router/LiteLLM architecture. Subscription seats are accessed through vendor agent CLIs/adapters speaking ACP over stdio; the router never calls provider model APIs directly. (The optional [per-request proxy](#per-request-llm-routing) only rewrites the model name on requests the CLI was already making.)

## Install & quick start

Stdio adapters start in their own Unix session and process group. They retain
group-wide teardown, but inherit no controlling terminal from Kory or another
client. A shell's terminal operation therefore cannot stop the adapter and all
its tools with a background-terminal `SIGTTOU` signal during a failover.

```sh
cargo install --path . --locked     # or: cargo build --release --locked
router-acp check-config --config router.yaml
router-acp serve --config router.yaml
```

### Hickory dev workstation release

Hickory dev workstations install a pinned binary from GitHub Releases. They do
not clone or compile router-acp during an upgrade.

After testing a pushed commit, publish its Linux x86-64 binary from a clean
checkout:

```sh
scripts/release-dev-workstation.sh
```

The script builds the current commit, then creates the prerelease tag
`dev-workstation-<full-git-sha>`. It uploads
`kory-x86_64-unknown-linux-gnu.tar.gz` and its SHA-256 file. The archive
contains both `kory` and `router-resource-run` from that build; a missing
companion stops publication. Re-running the script succeeds only when the
existing release has the same checksum. Run `bash crates/kory-router/scripts/test-release-dev-workstation.sh`
for the offline build-to-archive regression (no Rust compilation or publication).

Copy the printed revision and checksum into Hickory's router pin files before
updating Kory Code. Keep source builds for development and testing.

1. Copy [`examples/router-preferred.yaml`](examples/router-preferred.yaml) to `~/.config/router-acp/router.yaml` as a starting point, and fill in the adapters you actually have installed (see the [integration matrix](#integration-matrix)).
2. Point your ACP client at `router-acp serve --config ~/.config/router-acp/router.yaml`:
   - **goose** has no generic "point at any ACP command" slot — see [`GOOSE.md`](GOOSE.md) for the exact (small) shim-based hookup, still current for goose ≥ 1.41.
   - **Zed** — add it as a custom agent server:
     ```json
     {
       "agent_servers": {
         "router-acp": {
           "command": "router-acp",
           "args": ["serve", "--config", "/path/to/router.yaml"]
         }
       }
     }
     ```
3. Send a prompt. The first reply opens with a routing disclosure line, e.g. `[router-acp] auto → claude/sonnet · task BugFix (complexity 0.35) · …` — that line is your proof the router is serving the session.
4. From there: let it auto-decide what model to use for any given task, hot switch via a prompt (`gpt: continue this work`), or set `router: planner` ([ROUTERS.md](ROUTERS.md#planner--two-phase-routing-plan--implement)) to plan on a frontier model and implement on a cheaper one.

Logging goes to stderr (stdout carries the ACP protocol): set `RUST_LOG=router_acp=debug` for verbose routing/model-discovery logs.

Mid-turn client input uses `_session/steering` for adapters such as Claude and
Codex. Antigravity's ACP server (including Gemini Neon) receives a concurrent
`session/prompt`; the router keeps the original client turn open through its
replacement requests, so output and final usage remain attached to that turn.
Unsupported or declined steering leaves the message with the client's queue.
Ordinary operator prompts arriving during router-owned planner work use the
durable parent queue if steering is unavailable, ahead of later wakes. Neither
fallback cancels the current turn. Explicit cancellation, model controls and
`send-input --interrupt` retain their existing behavior.

Verified retirement settles the exact work's branch CI wake, including a
late audit result or a pending notice restored from an older run. The wake
retains `retired_ci_at_ms` and the original build verdict. Environment
observations and unrelated delegate failures still require reconciliation.

Planner health readers can inspect `planner_wake_observation` session-log events.
They report the wake loop's current decision, owning process identity, observation
time and the time the selected wake became continuously eligible for steering.
Outside router and command turns, a busy primary prompt reports `protected-turn`.
Other activity reports `prompt-activity`. The loop distinguishes `pinning`,
`missing-pin`, `summary-capture`, `context-handoff` and `missing-session`.
Tool waits, protected turns and items already steered are deferred work, not
delivery failures. The loop refreshes unchanged decisions every 30 seconds;
missing or stale observations mean eligibility is unknown. Wake bodies and
operator messages are excluded from this evidence.

Audit hosts can attach `unstarted_correction` to a dispatch finding. Give each
correction its own finding with its exact work ID. When that work starts or
leaves corrections, the router removes its request from late audit replies and
refreshes pending audit and gate previews. Other findings remain actionable.
Claimed deliveries keep their original evidence until the claim is released.

Audit and gate wakes use bounded finding previews, including the first wake after
a hot handoff. Status also bounds audit details and retained audit/gate wake text;
it reports the total and whether its preview is complete. Complete findings remain
in durable audit state. Read them with `planner_workflow` action `audit-findings`,
starting at `offset: 0`. Follow `next_offset`, `next_detail_offset` and the returned
`revision` until `complete` is true. Offsets within a finding count Unicode characters;
changed findings reject an old cursor, while an unchanged host refresh preserves it.
These reads do not acknowledge findings or change release and completion gates.

A model parked on a managed background terminal can receive due ordinary worker
and observation wakes through the existing terminal-preserving continuation.
Automatic wakes wait for a parked or ended model turn; adapter steering can
cancel tools that start after the router's latest tool update. Explicit operator
input and interrupting messages retain steering authority. A planner's agent-origin
interrupting input resumes a parked parent immediately while retaining its managed
terminals and their eventual results; it does not cancel a running proof or install.
Explicit user cancellation still stops those terminals. Backoff, live delivery custody,
dormant recovery exclusions and per-turn deduplication still apply. If the terminal
finishes before delivery, an ordinary wake remains queued for the next boundary;
it does not interrupt the newly active model or restart the terminal.

`managed_background_wait` session-log events expose the owning process, wait
identity, terminal identities and parked/woken/completed/interrupted/unavailable
phases. An automatic woken event carries the delivered wake identity; a later
wait or completion of the same terminal establishes retained custody. Commands,
terminal output and prompts are excluded. Missing events or a different owner
cannot establish continuity.

### Worker command resource protection

Router commands (`serve`, `prompt` and `usage-monitor`) do not run a resource
watchdog. The router has no resource-guard authority over Kory/goose or the
supervisor's process tree.

`cargo install --path . --locked` also installs `router-resource-run`. Explicitly wrap a
worker build/tool with `router-resource-run -- <command> [arguments]` to contain
that command and its descendants. Its detached watcher follows process birth
identities and owned groups across reparenting; its root is always the runner
itself, never its parent or the enclosing supervisor. Chordzy's worker wrapper
combines this with cross-worker RAM reservations and per-job budgets.

Every 250ms, native OS calls check the tree's footprint, host memory/pressure,
swap and free space on the working, startup and temporary filesystems. Keep at
least 8GiB memory headroom and 10GiB free disk; warning memory pressure, swap above
8GiB, or tree footprint above physical RAM minus headroom stops the owned tree.
macOS accounting includes compressed memory; Linux includes resident and swapped
memory. Unknown telemetry fails closed. During an active run, a permission-denied
sample is retried once at the next 250ms interval to allow short setuid transitions
such as macOS `ps`. The guard retains ownership, reports the denied sample, and
requires fresh complete telemetry; a second denied sample stops the tree. Other
errors and unavailable startup telemetry stop immediately. Tracked processes, retained group leaders and
the launcher's identity are reread even when absent from a process listing; denied
reads preserve the tracked tree for cleanup instead of reporting an exit. Unreadable
unrelated processes do not block a sample. Footprint becomes zero only after confirmed
disappearance or PID reuse; failed identity reads remain unavailable telemetry.
Available memory uses `memorystatus_get_level`,
the same percentage read by Apple's `memory_pressure`; the private sysctl alias is
not required. Pressure, swap and all resource floors remain independently enforced.
Failures identify the fixed read-only API or kernel metric and either
`category=syscall` with its numeric errno or
`category=size-mismatch` with expected and returned byte counts. The watchdog
preserves those details both before launch and during sampling. Diagnostics contain
resource counters, never command arguments or credentials. Process identity,
footprint, process enumeration, control and disk failures also identify a fixed
`phase`, native `operation`, process `role`, error category and numeric errno
when available. Required identities distinguish the launcher, owner/root,
tracked descendants and retained group leaders; footprint diagnostics distinguish
counter reads from identity rechecks. Custom error messages are excluded.
On macOS, a denied identity read also retains its PID and byte count, plus numeric
status, flags and user IDs from a diagnostic short BSD read when available. That
second read never substitutes for the required birth identity or changes enforcement.
Source/worktrees are
never deleted.
An ancestry chain of 32 processes also stops the tree before a recursive launcher
can exhaust the host. This backstop covers legacy tools without their own call guard.
This is sampled protection, not a kernel cgroup or a guarantee against allocations
between samples. A process that escapes both ancestry and its group between
samples cannot be attributed reliably; use a VM/cgroup for kernel containment.

`--inherit-group -- <command>` preserves a verified enclosing reservation's group
for nested worker commands; ordinary standalone callers use the default isolated group.

Set **`AGENT_GUARD_RESOURCES=false`** in the launching environment when a container
or VM owns resource containment. This skips watchdog creation, resource probes
and polling entirely; the standalone runner directly execs the command. Chordzy's
worker launcher likewise directly execs before looking up git, its guard cache,
the .NET runtime or this helper. Its RAM admission and RouterHost disk checks are
disabled too. Other repository checks still apply. Unset or any value other than
the literal `false` keeps resource protection enabled. Existing processes need a
new launch to inherit a changed environment or binary.

Resource guard regression tests inject readings into the production watchdog loop;
they do not require native telemetry permissions, free host memory, or timing sleeps.
Run them with `cargo test --bin router-resource-run resource_guard::tests` and
`cargo test --test resource_guard`. The default results explicitly report the native
capability checks as ignored, including their host prerequisites.

Native probes and process cleanup remain separate activation smoke checks. Run
`cargo test --bin router-resource-run host_ -- --ignored --nocapture` and
`cargo test --test resource_guard host_ -- --ignored --nocapture` on each supported
host before accepting a native guard installation. These commands require allowed
process/memory/disk probes and at least the resource floors above. A failed probe
means host activation is unverified; a skipped/default regression run is never
native activation evidence. Record the source revision, host, command, and result.
The subprocess-only `detached_fixture` is ignored separately and is invoked by its
owning smoke; do not run every ignored test indiscriminately.

## How routing works

1. **`session/new`** creates a router-owned session; no downstream session exists yet. The response includes router-owned config options (`router.strategy`, `router.candidate`) so a client with a model picker gets a useful control.
2. **The first `session/prompt`** classifies the task (class, complexity, languages, image/audio/embedded-resource needs), filters candidates by routeability, capability, quarantine, and allow-globs, ranks what's left with the chosen strategy, and walks the ranked chain until one candidate opens a downstream session and its model selection verifies.
3. **The pin is committed** only after that verification succeeds. It's persisted to the state file and disclosed to the client — what was picked, why, and every candidate that was skipped and why:

   ```
   [router-acp] auto → claude/sonnet · task BugFix (complexity 0.35) · utility 0.63 = 0.3×quality 1.38→0.29 (BugFix) + 0.7×quota (headroom 100%, cost rank 2)
   [router-acp] skipped codex/gpt-5.5: token/usage limit (model reports reset in ~2h05m)
   ```

   (a visible message chunk by default, or `_meta.router_acp` metadata under `disclosure: meta`; delegated-task routing is disclosed the same way.)
4. **Every later prompt and callback** for that session relays to the same downstream session. ACP has no transcript-handoff primitive, so a model change is never silent — it only happens through [failover](#token-limits-outages-and-failover) or an explicit/automatic [switch](#switching-models-mid-session), which summarizes the work and re-pins onto a fresh session.

Every forwarded prompt also carries a short router policy telling the selected
agent to use its structured question mechanism whenever user input is required.
That lets ACP clients render their native question UI instead of relying on a
question embedded only in prose; clients should still keep their own fallback
for agents that do not follow the instruction.

### Strategies

Four routers ("strategies") decide the initial pick. Whichever runs, candidates go through the same eligibility filter first (verified, capability-matched, not cordoned, not quarantined), ties break by higher score → lower effective cost → preference → config order, and the decision is deterministic — identical inputs and state always produce the same pin. Plain-language walkthroughs, the exact formulas, and tuning guidance live in [`ROUTERS.md`](ROUTERS.md); here's the map:

- **`static`** — always use one named candidate (`router.candidate`, or config's `routers.static.candidate`). A signed-out target returns ACP `auth_required`; another unroutable target is an actionable error. Neither silently substitutes unless `allow_fallback: true`, which never applies to a `router.candidate` pin.
- **`auto`** (the default) — score every candidate on *quality for this task* versus *how cheap/plentiful it is*, blended by one dial, `cost_quality_tradeoff` (`0` = pure quality, `10` = cheapest survivor — the same 0–10 scale and default `7` as OpenRouter's Auto Router, the one thing `auto` actually borrows from it, since OpenRouter's own scoring function is closed). The blend shifts toward quality automatically as classified difficulty rises, and a hard-complexity carve-out goes pure-quality at genuine extremes.
- **`pareto-code`** — pick a coding-capability tier first (high/medium/low, from `min_coding_score`), then the cheapest available candidate inside it. Blunter and more predictable than `auto`; good for uniformly-hard coding sessions, not for research or writing.
- **`escalation`** — start on the cheapest capable candidate and escalate to a stronger one only when *observed execution* (too many investigation reads, too many tool calls without finishing, repeated tool failures, or a token-ceiling/refusal stop) shows the task was harder than it looked. Trivial tasks finish cheap; "looks easy, turns out hard" tasks earn a mid-turn hand-off to a stronger model that carries a transcript forward, so nothing is redone.

Set the default with the top-level `router:` key, override per-session with the `router.strategy` config option, or steer any client with a prompt directive — see [Prompt routing directives](#prompt-routing-directives).

### Project configuration

`router-acp serve` and goose/Kory discover configuration from the session's
working directory. Selection order is an explicit `--config` path (or the
host's `ROUTER_ACP_CONFIG` setting), `ROUTER_ACP_CONFIG` in the environment,
the nearest `.router-acp/router.yaml`, then `~/.config/router-acp/router.yaml`.
Project discovery searches parents through the enclosing git root, inclusive.
`router-acp config-path --cwd <directory>` prints the selected absolute path;
hosts use this command rather than implementing their own discovery.
Explicit paths support `$HOME`, `${HOME}` and `~`.

A `.router-acp/router.yaml` overlays the user's default file. Mappings merge
recursively; `agents` and nested `accounts` merge by `name`, appending new
names. Other lists replace the inherited list. `null` removes an inherited
setting, restoring the router's default. For example:

```yaml
# <project>/.router-acp/router.yaml
router: auto
agents:
  - name: claude@existing-account-id
    reserve_capacity: {weekly: 40, session: 20}
  - name: codex@project-account-id
```

Use the actual IDs from `account-status`; the nested `accounts` form should
use the same provider/account structure as the user file. An explicit path
to another filename selects a standalone configuration. Explicitly selecting
a `.router-acp/router.yaml` still loads it as an overlay.

`config-show` returns the effective, uninterpolated configuration. Its revision
changes when either layer changes the effective values. Project edits write
only differences into the project file, preserving inherited user defaults.
The `/login` menus explicitly select System or Project for account membership
and reserves. Set `account_disabled: true` on an inherited agent
(or `disabled: true` on a nested account) to exclude it from this project.

Provider credentials stay in the user's existing account store. **Add Account**
asks whether the new account belongs to System or Project before sign-in.
**Change account scope** moves membership: moving to Project removes the
account from the system account list, while keeping its login and independent
reserve settings. Removing an account from a project disables its project
membership and retains shared credentials; other
projects remain signed in. Re-login repairs the selected shared account for
every project using its ID. To use a different identity, add a separate account.
Runtime files and locks stay in machine-local state, never in `.router-acp`.

### Multiple accounts

Type `/login` in any router session to manage your provider accounts. The router handles this command itself. If browser sign-in completes while the code prompt is open, the router returns the result immediately. The CLI restores keyboard controls when the prompt closes, even if no further message arrives.

```text
Manage logins
1. claude (1 account)
2. codex (2 accounts)
3. grok (0 accounts)
4. kimi (0 accounts)
5. gemini (0 accounts)
6. MCP accounts
```

Choose a provider, then an existing account or **Add Account**. An account shows its scope and status, **Re-login**, **Delete account**, **Set priority** (its position in the provider's drain order), **Reserve Capacity (System)**, **Reserve Capacity (Project)** and **Change account scope**.

Each reserve menu edits weekly and session percentages independently. Project
values override only the selected window; **Use system reserve** removes that
window's project override. Both menus offer **100% (disabled)**: either window
at 100% prevents routing to the account, including explicit model picks and
unknown usage. This works without a usage source or proactive cordoning.
Intermediate percentages require both. A 100% project reserve therefore
disables an inherited system account only in that project.

Hosts read the same metadata with `router-acp account-status --config <path>`,
which returns JSON without starting providers. `credentialPresent` distinguishes
a saved but unprobed login from a configured account with no credential. The
`routing` object reports `available`, a machine-readable `reason`
(`authentication`, `capacity` or `disabled`), and the capacity reset when known.
Each account includes `priority`, `reserveCapacity`, `sharedDirectory` and
`usage`: `{plan, windows, credits, updatedAt, error}`. Each window reports
`{id, label, percent, resetsAt, severity, active, scope, windowMinutes,
reserveKind}`, plus `capacityDollars` when measured. `active` means the limit
is reached. The top-level `revision` identifies the effective configuration.
Hosts display these outcomes rather than inferring eligibility from usage.
New accounts get router-owned canonical credentials and private access-only
runtime stores. An expired login remains registered for **Re-login**.

Clients with ACP form support show menus and Claude's code entry as forms. Other clients show numbered text menus. Reply with a number. For Claude, paste the browser code with `/login code <code>`. `/login cancel` stops a pending sign-in. Router or session closure cancels pending logins.

The provider's ACP adapter must be configured. The router validates and atomically saves membership in the selected configuration. It makes a new login available in the current router too. Deleting from a standalone configuration removes membership and the router-owned credential; deleting from a project overlay retains the shared credential. A deleted adapter template remains available for **Add Account**. Other router processes load configuration changes when they restart.

A host that generates this configuration never opens the file. It uses router commands, which print JSON:

- `router-acp config-show --config <path>` returns `{revision, config}`.
- `router-acp config-apply --config <path> [--expect-revision <revision>] [--dry-run]` replaces the configuration with the JSON document on stdin. Account entries stay as the router wrote them: their directories, membership, priority, reserves and login settings. A proposed entry under a seat's former name (`claude` for `claude@<id>`) supplies that account's models and other settings. A proposed account the router does not have is dropped, because accounts are added through `/login`. The write then runs the seat migration below, so account ids settle before any session or login starts.
- `router-acp account-reserve --config <path> --account <id> --weekly <percent> --session <percent>` sets one account's reserves.
- `router-acp account-order --config <path> --provider <provider> --account <id>…` orders every connected account of a provider, first drained first.

Exit status 3 means the configuration changed or another write holds its lock. Read it again and retry. Kory Code keeps its Connected Tools controls and delegates them to the router. Standalone clients use the router's file directly.

Type `/usage` for a deterministic account report with ASCII bars, percentages, reset times, reserve ceilings, credits, cache timestamps and errors. It reads router snapshots and never sends your command to a model or starts an upstream usage request. Grok reports its access gate because it has no numeric plan meter.

Hosts supervise `router-acp usage-monitor --config ~/.config/router-acp/router.yaml`
when account snapshots must stay current without a router conversation. Provider
requests, credential isolation, cache locking, and refresh cadence remain inside
router-acp. The host reads usage only through `account-status`.

Accounts use lower `priority` numbers first. For example, `priority: 0`, `priority: 1`, and `priority: 2` drain in that order. A configured `agents[].accounts` list defaults to its list order. The expanded standalone form uses `agents[].account_priority`. Auto routing and a `best-quality` route treat that order as an eligibility gate before model ranking. A later account becomes eligible when earlier accounts are cordoned, exhausted or unavailable. A `first-match` route does not use that gate: every healthy sibling in the winning glob stays eligible, and equal quality and preference spread across processes. Remaining included plans take precedence over paid overage on every route. Explicit account picks can override order, but cannot bypass reserves or cordons.

`reserve_capacity: {weekly: 10, session: 20}` keeps the last 10% weekly and 20% session capacity unused. The router switches at 90% weekly or 80% session usage. Each account keeps independent authentication, quota caches and reserves.

Every seat is an account named `<agent>@<id>`, with a directory `~/.config/router-acp/accounts/<agent>@<id>`. That directory holds its portable login and account identity. Usage snapshots, measured capacity, credential-repair records and locks live in the machine's local state directory. Hosts read the cache only through `account-status`. Skills, plugins and settings stay computer-wide. Every account's adapters read them from the CLI's own directory (`~/.claude`, `~/.codex`, `~/.grok`, `~/.kimi` or `~/.gemini`), so switching accounts never changes them. Antigravity has no directory variable: the router names an account's directory `ANTIGRAVITY_GEMINI_DIR` and passes it to every `agy` process as `--gemini-dir`. A reference written without the account, such as `claude/opus[1m]` in a routing directive or a delegate hint, names that agent's account seats. Auto routing and a `best-quality` route let account priority decide among them. A `first-match` route spreads equal seats in that glob across processes.

A seat configured with no directory of its own still shares its CLI's directory. The router's next start makes it an account once. It copies the login into the new directory (readable only by you), so the native CLI stays signed in, and renames the seat's exact references in the configuration. From then on each side refreshes its own copy. A provider that rotates refresh tokens may later ask one of them to sign in again. A seat that already names a directory, such as an added account or a mounted volume, stays where it is. A seat configured with a directory outside the accounts folder keeps using that directory for its configuration too.

A configuration directory may be shared between machines (a symlinked `~/.config/router-acp`) whose installed CLIs differ. Before starting a seat's adapter, the router checks that its program exists on this machine: a path that is an executable file, or a bare name found on the adapter's `PATH` (the router's own when the entry sets none). A seat whose program is missing is cordoned in this router process only, with the reason "`<program>` is not installed on this machine". Nothing is spawned, routing skips it, and nothing is written to the configuration or account state, so machines that have the CLI keep using the seat. Installing the CLI takes effect when the router restarts.

`/login` → provider → **Add Account** works for every provider router-acp ships a preset for, even one the configuration does not list yet. The first account is saved as a bare `<provider>@<id>` entry, and the preset supplies the rest.

One provider login is one account. An account's login is identified from its own directory: Grok's principal id (else its email), Claude's account and organization, Codex's subject and workspace, Antigravity's email. Kimi, and a seat on the CLI's shared default directory, have no identity and never group. If **Add Account** signs in to a login that is already connected, that account takes the new credential, and no second entry is added. If a configuration already lists one login in several directories with the same models, it loads as one account: the first in drain order. That account is the one shown in `account-status`, `/login`, `/usage` and `check-config`, and the only one routed or counted. The router's next start merges the duplicates on disk under the accounts lock. The survivor keeps the newest credential, and exact `<duplicate>/<model>` references point at it. The duplicate entries and their router-owned directories are removed only after the save. A limit or access-gate cordon that one directory of a login hits holds all of them.

See [the advanced configuration example](examples/router-accounts.yaml) if you need to edit these values directly.

**Moving accounts between machines.** For preset-backed accounts (`claude@…`, `codex@…`, `grok@…`),
copying `~/.config/router-acp/` to the same location under another user's home preserves the
logins, account identities, plan labels, priorities, reserves and router settings. Canonical
credentials (including refresh tokens) are ordinary private files in `accounts/`, not macOS
Keychain entries. Account paths derive from the destination's home, and preset executables
resolve through its `PATH`. Install router-acp and the provider adapters on the destination.
For example, once the destination directory exists:

```sh
rsync -a ~/.config/router-acp/ linux:~/.config/router-acp/
```

Stop source router sessions and its usage monitor while taking the copy so refresh/login writes
cannot race it. The configuration tree needs no runtime or lock exclusions.
`router-acp account-status --config ~/.config/router-acp/router.yaml` checks the copied
accounts without spawning adapters or refreshing tokens. The transfer test runs with a different
home and no provider executables or keychain, and compares all four accounts' status and settings.
Local authentication evidence and usage caches are rebuilt on the destination; their absence
means unknown, not logged out. A regression also copies the whole configuration tree with
live provider sockets, credential locks, configuration locks and a login in progress.
This is account portability: CLI-wide skills/plugins/settings in `~/.claude`, `~/.codex` and
`~/.grok`, explicit external credential directories, and absolute project-hook or custom executable
paths are separate machine configuration. OAuth expiry/revocation still belongs to the provider;
two machines independently rotating copies of one refresh token can invalidate the older copy.
An rsync is a snapshot, not distributed credential-refresh coordination.

**Machine-local storage.** Adapter and login runtimes live in
`$XDG_STATE_HOME/router-acp/runtimes/<account>-<uuid>/`, defaulting to
`~/.local/state/router-acp/runtimes/<account>-<uuid>/` when `XDG_STATE_HOME` is unset or relative.
Directories are private (`0700`) and runtimes are removed on exit; abandoned runtimes are
reclaimed on the next launch without removing a live process's locked directory.
The same state root holds `accounts/<path-hash>/` (repair records, usage caches and credential
locks), `config-locks/<path-hash>/` (configuration write locks), and `mcp/<path-hash>/`
(OAuth locks, pending sign-ins and connection health). Canonical paths identify owners so
symlink aliases share a lock. Native login commands run in disposable local directories;
only credentials and account identity are published back into configuration.
MCP client registrations and tokens remain portable in `~/.config/router-acp/mcp/`.

Legacy host helper scripts such as `pi-acp` and `repo-host` also belong outside
configuration. Move an old `~/.config/router-acp/bin/` into
`~/.local/state/router-acp/bin/` and update its command references and Goose's
`GOOSE_SEARCH_PATHS`. In synchronized router YAML, use
`command: $HOME/.local/state/router-acp/bin/repo-host` instead of a machine's
absolute home path. Both `$HOME` and `${HOME}` expand when that machine loads
the config; configuration saves preserve the variable reference. Install the
referenced helper on each machine. Expansion uses environment values, never
shell execution; unknown variables, model placeholders and `$$` stay intact.
This applies to every file loaded with `--config`, including `router.yaml`
and `implement-all.yaml`, and to all planner and delegation hook commands.
Archive old YAML backups and abandoned temporary writes
outside the configuration tree as well; only active settings and logins need syncing.

Restart all older router sessions and usage monitors when upgrading this storage layout.
Starting `serve`, `prompt` or `usage-monitor` migrates old account caches and repair records,
MCP pending/health state and unused locks, and reclaims old account-local runtime directories.
A live legacy runtime or held legacy lock refuses migration until its process exits.
Legacy runtimes without locks are retained for six hours after their last change.
Read-only commands such as `account-status` do not migrate files. Sync the configuration
directory, not the local state directory.

A saved account pin also yields when its included plan is exhausted and paid usage is unavailable or denied. The router announces the replacement and applies the session's normal strategy. An unavailable prompt pin cannot block an eligible sibling, even when static fallback is disabled. A configured static strategy retains its own fallback policy.

### Token limits, outages, and failover

The router degrades gracefully when seats run dry or adapters fall over, and it always tells the user what happened.

Antigravity's complete native `Individual quota reached` warning is also recognized
when it arrives as assistant text inside a still-running prompt. The router cancels
that downstream turn, cordons its account until the reported reset, and continues
through the normal eligible pool with saved progress. With no eligible seat it
publishes the existing cancellable usage-cap wait; it does not repeatedly send to
the exhausted account. Quoted diagnostics and ordinary quota discussion remain
assistant text.

- **Token/usage limits cordon the agent until reset.** When a downstream reports a rate/usage limit, the router parses the reset time out of the error — Claude Code's `usage limit reached|<epoch>`, Codex's `try again in 2 hours 30 minutes`, `retry-after: 120`, `resets_in_seconds`, epoch and ISO-8601 timestamps are all understood and unit-tested (`src/limits.rs`). The agent is cordoned off from routing until that reset (or `headroom.cordon_default_secs` when no time was reported), and later routing disclosures include the cordon and its remaining time.
- **Auth-aware availability.** A provider still advertises models from a static manifest when its account cannot serve work. The router tracks authentication per account as authenticated, unauthenticated, or unknown. Unknown fails open. A probe result, a 401 alone, a timeout, a parse error, or a network failure cannot prove logout. The first authentication rejection requests repair. The router uses a per-credential OS lock only while login, automatic repair, or removal changes that credential. It never holds the lock during a session or turn. Concurrent waiters re-read and reuse the completed repair result. Credential generation and router epoch guard every completion. Only a definitive refresh rejection for the current generation durably marks an account unauthenticated. A stale failure or success cannot alter a newer credential. Native adapters get private access-only runtime stores, so adapter refreshers cannot write canonical credentials. Different accounts remain eligible for concurrent sessions.
- **Proactive per-candidate usage cordons.** Beyond reacting to errors, the router can read a provider's own usage state and cordon an *exhausted model* before it's ever tried. Enable per-agent with `usage_source`: `anthropic-oauth` polls the Claude usage API (`GET /api/oauth/usage`); `codex-rollout` polls Codex live over one `codex app-server` JSON-RPC round-trip (`account/rateLimits/read`), sharing that result box-wide through a snapshot cache, and falls back to Codex's own on-disk rollout-file snapshots only if the RPC itself fails (no binary, signed out) — either way, the reactive cordon above is the backstop for staleness or a parse miss. A model-scoped weekly cap at 100% cordons just that candidate; an all-models or session cap cordons the whole agent — but only when the overage/credit pool has no *usable* headroom (Anthropic: overage/spend not exhausted; Codex: `unlimited` credits or a positive `balance` — a bare `has_credits` flag doesn't count). It's **generic** (which models are exhausted is read from the API, never hardcoded), **fails open** (a usage-endpoint hiccup never makes a model unroutable), and self-lifts at the reported reset. **Grok**'s ACP stream carries no usage meter, so for routing the router instead watches Grok's own subscription **access gate** in its ACP stream and cordons the agent the moment Grok reports the gate closed — the same effect, driven by the only signal Grok gives (no reset time, so it uses `cordon_default_secs`). Grok's default `usage_source: grok-billing` reads the signed-in seat's credit percent from the Grok CLI chat proxy (`GET /v1/billing?format=credits`) for `account-status` only: it never cordons or grades the seat. Cordoned candidates are excluded from `auto`, skipped by failover, and an explicit pin to one is refused with a fallback (disclosed as `router-acp · failover: cordon → claude/sonnet · task … (Weekly Fable limit reached, resets …)`). If every eligible candidate is unavailable, the router reports why it cannot continue; it never bypasses a cordon or reserve. Each candidate's cordon state rides the `router.candidate` picker option (`_meta.router_acp.available/unavailable_reason/resets_at`) at `session/new`, and the full current cordon set also rides every turn's routing metadata as `_meta.router_acp.usage_cordons` so a client that cached the candidate list can refresh availability mid-session. Gate the whole mechanism with `cordon.enabled`.
- **Cordon recovery.** When a usage cordon moves a session off its model (even one a human picked), the router remembers the displaced model and switches back as soon as it is routeable again, independently of `auto_upgrade`. A later explicit pick of a different model cancels the return. An explicit `opus:`-style shorthand still resolves while its target is cordoned or down; the switch then fails visibly instead of passing the prompt through as prose.
- **Client title and activity.** The router sends `session_info_update` with the title `<project> [<pinned model>]` at each turn's start and end and after every re-pin, with `_meta.routerAcp.busy` true while a primary turn (client prompt or router wake) runs. Kory shows it in the terminal title, behind a spinner while busy. Downstream titles are kept in router state for diagnostics.
- The shared usage snapshots are safe to consume across credential changes: `account` identifies the seat, while the additive optional `access_generation` identifies the access credential used for that fetch. Missing or legacy generation data, malformed credentials, and cache contention are unknown. A 401 or probe result alone is unknown. Only a definitive current-generation refresh rejection is durable authentication evidence.
- **Outage failover.** If the pinned model fails mid-session (process death, connection loss, provider overload) or hits a limit, the router fails the session over to the next best candidate: the failure and its reason are announced in the transcript, the strategy re-ranks the remaining pool, a fresh downstream session is opened (mode re-applied), and the prompt is retried there, given the same SQLite history lookup reference a switch falls back to (the failed model is in no state to summarize), so the replacement continues the work. Hot failover also works after partial output: the replacement looks up the partial response and tool statuses with continuation instructions to inspect uncertain effects and avoid repeating completed actions. Availability is watched during the turn, so an account or model cordon interrupts that session and triggers the same handoff. A model the provider reports at capacity is cordoned on its own and the session fails over to the eligible model nearest its quality; a human pick follows that substitute for the rest of the session, and a handoff never accepts the capacity notice as a summary (`failover.on_model_capacity`). Client cancellation never triggers failover. Configure with `failover.enabled` / `failover.max_attempts`.
- **Outage cordons and waits.** A provider outage (HTTP 5xx, overloaded, transport failure) cordons that exact model on every account of its lineage for `failover.outage_cordon_secs`: the same model on another account is down too, so failover moves to a different model, across families when needed, and a human pick is no exception. A local adapter failure (process exited, connection closed) only respawns that process. When nothing else can serve, the prompt stays open: the router announces the wait, retries the old model when its cordon ends (within `failover.max_wait_secs`), and announces the retry. A completed turn resets the per-prompt `max_attempts` budget, so a long prompt that runs through background waits does not inherit the failures of turns it already recovered from.
- **Hard and soft cordons.** A usage cordon is **soft** when the configured `reserve_capacity` is reached while plan or overage headroom remains; true exhaustion, a member limit, and error-driven cordons are **hard**. Both interrupt active parent and delegate requests as soon as the router observes the threshold, without waiting for a turn boundary. Each request continues on an eligible account with a SQLite history lookup, preserving partial work and checking uncertain tool effects. The reserved account is not asked for a summary. Idle delegates migrate before their next request. Worker identity, assignment, attempt, workspace and public `delegate_id` survive the handoff; cancellation never starts a replacement. Recovery honors `failover.enabled`, `failover.max_attempts`, model constraints and concurrency limits. `soft` describes the reason, not permission to consume the reserve.
- **Labeled notices.** Every failover, cordon switch, per-request fallback and retry leads its `router-acp ·` block with a labeled headline (`GPT-6.1 Sol outage: switching to Claude Opus 5.5`, `Reserve reached: switching to …`, `GPT-6.1 Sol outage: no other model can serve; retrying GPT-6.1 Sol in 5m (at …)`). The block starts on a fresh paragraph, never glued to the model's sentence. The same chunk carries a typed copy in `_meta.router_acp.notices[]`: `{kind: failover|switch|retry|retry_wait, reason: outage|account_limit|reserve|capacity|context_overflow|auth|rejected, cordon: hard|soft, label, headline, from, to, handoff: summary|lookup|null, retry_at, detail}`. Each delivered block is logged as a `router_notice` row, and `session/load` replays it with its typed copy. A Codex transport error printed as reply text is held out of the prose and carried in the notice detail (`provider: …`) when the turn fails over on it.
- **Automatic respawn.** A downstream process that died is respawned and re-probed at the next routing decision (subject to `failover.respawn_cooldown_secs`), so a recovered agent rejoins the pool without restarting the router. An explicit switch to a dead model revives it immediately, cooldown or not.

Codex can report an exhausted HTTP 5xx connection failure as assistant text and still mark the turn complete. The router recognizes that terminal error only when its proxy observed the matching failed HTTP response in that turn. It starts normal outage recovery, preserving partial work and the human's model pick when that model remains eligible. Quoted errors in successful replies and errors from earlier turns do not trigger recovery. Recovery uses the existing `failover.max_attempts` budget and cordons the model like any provider outage. With failover disabled, the turn returns an error instead of false success.

Codex hook denials appear in router notices with the adapter's reason. Repeated copies of the same denial within a turn share one notice. Failed commands also carry their exit code and up to 16 KiB of terminal output as standard ACP tool content. Both diagnostics are available live and on `session/load`.

When all eligible models are unavailable, the bounded retry wait also watches for newly available candidates. A recovered seat reruns the normal selector immediately; model pools, exclusions, effort requirements and reserves still apply. An availability change outside those constraints leaves the existing wait in place. The router treats this deliberate wait as progress, so the planner's stalled-adapter timer does not cancel it or restart a healthy adapter; client cancellation remains effective.

### Headroom, quarantine, and availability-aware preference

Without provider usage data, headroom falls back to a per-agent sliding-window counter (default 5 h) of prompts and sessions, normalized against `budget_prompts_5h`. A rate-limit/auth/quota error before the first prompt zeroes an agent's headroom; a candidate that keeps failing to open sessions is quarantined for a cool-off (`headroom.quarantine_*`). Limit, authentication and outage failures on a pinned session trigger hot failover when enabled. Other task errors are surfaced to the client.

`agents[].preference` is a static tie-break ("this seat has the bigger plan"). With `availability_preference` (on by default) it tracks reality instead of staying frozen:

- **Free plan headroom feeds the quota term directly** — each candidate's quota uses the lower of local sliding-window headroom and the seat's reported budget, and the static preference bonus fades the same way as free plan runs out.
- **Everything is compared in real dollars, not each seat's own percentage.** A $9k pool at 3% free ($270) and a $3k pool at 3% free ($90) are the same percentage but very different seats, so headroom is a *dollar* figure wherever one is obtainable: overage/credit pools report it directly from the provider API, while included-plan windows don't (on either provider), so the router estimates them from its own metered spend against the reported percentage — saturating at `availability_preference.headroom_scale_dollars` (default $200). Two real shipped bugs came from skipping this: grading two saturated seats by percentage alone tied them at zero even though one had ~$6,600 of paid headroom left and the other ~$100; and using an estimated plan-dollar figure for *free*-plan ranking made a 6%-remaining weekly seat look 100% free next to a seat that actually was 100% free on a smaller cap.
- **Paid overage raises the quality bar instead of being free.** Once a seat is past its included cap but still routable via overage or credits, its utility takes a `cost_aversion × (1 - task complexity)` penalty (default `cost_aversion: 0.1`) — cheap enough to still allow a materially stronger paid model on hard work, but enough to prefer an included-plan fallback for ordinary tasks. A seat with *no* overage headroom left is a cordon, not a surcharge.

Availability comes from the same usage polls that drive proactive cordons, plus **client availability hints** — the `router-acp/availability_hint` extension notification. A client with independent usage evidence can push that view directly. Kory Code's account integration reads router caches and leaves provider usage polling to the router:

```json
{
  "method": "router-acp/availability_hint",
  "params": {
    "ttl_secs": 300,
    "agents": [
      { "agent": "claude",
        "windows": [ { "percent": 72, "scope": null, "active": false },
                     { "percent": 100, "scope": "Fable", "active": true } ],
        "overage": { "enabled": true, "percent": 40, "remaining_dollars": 5400.0 } },
      { "agent": "codex",
        "windows": [ { "percent": 35, "scope": null } ] }
    ]
  }
}
```

A fresh hint outranks the router's own poll for that agent until it expires (`ttl_secs`, default `availability_preference.hint_ttl_secs`); hints are session-less (send once per connection, not per session), unknown agents and windowless entries are ignored, and `remaining_dollars` is optional — percent-only hints still work on the fraction fallback. Effective preferences show up right in the disclosure line (`+ pref 0.07` / `- pref 0.25 (seat on paid overage)`), and the full known set rides the pin metadata as `_meta.router_acp.availability`.

Clients that manage paid-usage consent can send a windowless entry for each exact account: `{"agent":"claude@personal","overage_allowed":false}`. The router applies this permission to its own account readings, even when availability preference scaling is disabled. Denial stays until replaced. `true` grants paid usage until the supplied `overage_expires_at` timestamp, or until the hint TTL when no timestamp is supplied. An expired grant denies paid usage. `null` removes the client policy. These entries never copy quota between accounts or bypass reserve cordons.

### Task classification

Every strategy except `static` needs to know what kind of task it's routing and how hard it looks. Two layers do that, and either can run alone:

- **The heuristic classifier** (`classifier.backend: heuristic`, the default) reads the first prompt with deterministic, data-driven rule tables — keyword hits, multi-step structure ("do X and Y, then Z"), mentioned files, and a scan of the project's languages — and produces a task class (`BugFix`, `Research`, `Architecture`, `UiTweak`, …) plus a complexity score from 0 (trivial) to 1 (very hard). Rules live in [`data/classifier.yaml`](data/classifier.yaml) (override with `classifier.rules_file`); updating them is a data edit, not a code change. An optional **local-model backend** (`classifier.backend: local-model`, e.g. `ollama:qwen3:4b`) can replace the heuristic with a small locally-run model (temperature 0, JSON output) — it never touches a paid seat, and falls back to the heuristic on timeout, a parse failure, or an unavailable runtime.
- **The pre-classifier** (`pre_classifier.enabled`, off by default) replaces the heuristic's guess with one cheap, tool-less ACP evaluation on a real model — a preferred cheap seat first (`pre_classifier.evaluator`, default `*haiku*`/`*mini*`/`*flash*` globs), widening to any available model if none of those are eligible. It returns the same task class and complexity, now model-derived instead of keyword-derived, plus the reasoning effort it recommends, the `router: planner` phase, and any host-registered `dimensions` (`pre_classifier.dimensions`) — all in the same call, so a host like Kory Code can add its own opaque decision (e.g. "does this need UI mockup-first planning?") without a second round-trip. A failing evaluator is cordoned and the router fails over to the next eligible one. A mode-less evaluator (Grok) that fires a tool call is cancelled but not cordoned. If no evaluator can classify, routing falls back to the static keyword classifier (confidence 0) so the session can still start, rather than hard-failing the turn. `stall_timeout_ms` (default 90s) bounds a *silent* evaluator, not total run time, so a slow-but-streaming model is still allowed to finish. Every pre-class decision is disclosed as `router-acp · pre-class …` (or suppressed with `disclose: false`).

**Ticket context** (`ticket_context`, pluggable) — when a prompt references a ticket id (e.g. "Fix ABC-1234"), the router runs the configured command (`linear issue view $TICKET`, `jira …`, `gh issue view …` — any CLI that prints the ticket) and prepends the ticket's content to the prompt **before** classification, so a bare ticket mention routes on the ticket's real scope. Fail-open (a bad fetch never blocks the turn), once per ticket per session, fetches cached ~5 min. The chars actually injected on a turn that enriches ride that turn's routing metadata as `_meta.router_acp.ticket_enrichment_chars` (absent when nothing was injected), so a host measuring fixed per-turn overhead can separate "the ticket was big" from an actual settings regression.

**Reasoning effort.** Explicit `router.effort` or `[router: effort=…]` requests remain uncapped. Routine automatic implementation uses Medium. Short, trivial UI or writing tasks may use Low. High requires concrete difficulty evidence. Task labels and long skill instructions alone do not raise effort. Delegates use their assigned scope rather than inheriting the parent's effort. `effort.default` replaces the recommendation and `effort.max_automatic` bounds automatic choices. Capability resolution never rounds an automatic choice up. Native settings require adapter confirmation. Proxy-backed sessions report the accepted request's effective wire effort through `router-acp/effort-update`, including clamps and fallback bodies. Missing metadata means unavailable evidence, never a confirmed Auto level.

### Quality data

Per-class quality scores, coding tiers/percentiles, and context windows live on each model's own entry in its provider's file, shipped with the binary ([`data/providers/<name>.yaml`](data/providers/)) — the one source of truth for every supported model — with scores overridable wholesale by `score_table`. Each provider file groups its models by family, one entry per exact version (no patterns or aliases: a model is found by its exact API `id`), and every entry is scored only from its own published benchmark `evidence`, recorded on that entry, through the fixed calibrations under `scoring` in [`data/classifier.yaml`](data/classifier.yaml); a model with none is unscored and is chosen only by an explicit pick. Quality sits on a benchmark-calibrated 0.5–3.5 scale (about 1 minimal, 2 standard, 3 frontier), mapped linearly to 0–1 before combining it with quota and preference, so a one-point quality difference always means the same thing to the router. Capability above what a task can actually use earns no extra utility — which is what stops routine work from spending frontier headroom it doesn't need — and a task-class override is only emitted when at least two relevant benchmarks agree on a difference of 0.15 or more. The classifier's own rule tables work the same way ([`data/classifier.yaml`](data/classifier.yaml), `classifier.rules_file`). To re-score a model, record its results under `evidence:` on its entry in `data/providers/<name>.yaml` and run `scripts/update_models.py --apply`, which rewrites that entry's quality and nothing else; the procedure — discovery, scoring, validation — is documented in [`docs/model-updater.md`](docs/model-updater.md).

## Per-request LLM routing

ACP routing normally sees one `session/prompt`; a coding agent may make hundreds of provider calls while executing it. The optional `llm_proxy` interposes those calls. router-acp binds a loopback-only HTTP listener before spawning adapters, replaces each configured adapter's inference base URL, and forwards the original method, path, application headers (including authorization), body, and streamed response. It requests an identity-encoded upstream response so usage can be accounted while streaming; only an inference request's top-level `model` field may change.

Large JSON inference requests use gzip for Claude (`ANTHROPIC_BASE_URL`), and zstd for Codex's ChatGPT provider and both Grok overrides (`GROK_CLI_CHAT_PROXY_BASE_URL`, `GROK_MODELS_BASE_URL`), when compression reduces the body size. Bodies below 4 KiB, already-encoded bodies, and non-inference calls pass through without added compression. If an upstream rejects a compressed request with HTTP 400 or 415, the proxy retries the same body uncompressed once. Only a successful plain retry disables compression for that upstream base URL until the router restarts; other upstreams retain compression. This preserves compatibility with endpoints that do not accept the encoding, but those endpoints receive no compression savings. Response streaming remains unchanged.

For transport verification, `RUST_LOG=off,router_acp::request_compression=debug` reports the agent, original and compressed byte counts, and upstream HTTP status for compressed attempts, without request content or credentials. Installing an updated binary affects newly started router processes; restart an existing client session to use it.

Requests stay on the ACP session's pinned candidate. The proxy moves a request to another model in one case: the pin is out of plan budget (cordoned, quarantined, or seat-exhausted). Then the request goes to the strongest compatible same-agent model that still has budget. If no such model exists, the pin stands. The proxy never switches models to save cost. The per-request cost policy (routine demotion, difficulty escalation, verdict expiry, dwell) was removed: measured on live traffic, it rarely saved money and sometimes moved requests sideways onto pricier models. `routine_streak`, `minimum_dwell_requests`, `verdict_ttl_requests` and `verdict_ttl_secs` are still accepted so old configs load, and a warning names any that are set; they have no effect.

A failover target must fit the estimated request plus requested output within `context_window_fraction` of its context window. An alternate whose window is unknown is never selected. `api_model` maps an ACP selector alias such as `opus[1m]` to the exact provider API model id used for rewrites.

```yaml
llm_proxy:
  enabled: true
  listen: 127.0.0.1:0
  context_window_fraction: 0.9

agents:
  - name: claude
    llm_proxy:
      protocol: anthropic
      base_url_env: ANTHROPIC_BASE_URL
      upstream_base_url: https://api.anthropic.com
    models:
      - id: opus
        api_model: claude-opus-5-5  # only if the ACP id is an API-invalid alias
        cost_rank: 3
      - { id: sonnet, cost_rank: 2 }
```

The explicit upstream must match the adapter's authentication mode:

| Adapter/auth | Override | Upstream | Wire |
| --- | --- | --- | --- |
| claude-agent-acp | `ANTHROPIC_BASE_URL` | `https://api.anthropic.com` | Anthropic Messages |
| codex-acp, ChatGPT OAuth | `OPENAI_BASE_URL` | `https://chatgpt.com/backend-api/codex` | OpenAI Responses |
| codex-acp, API key | `OPENAI_BASE_URL` | `https://api.openai.com/v1` | OpenAI Responses |
| grok, browser login | `GROK_CLI_CHAT_PROXY_BASE_URL` | `https://cli-chat-proxy.grok.com/v1` | OpenAI Chat |
| grok, API key/custom catalog | `GROK_MODELS_BASE_URL` | `https://api.x.ai/v1` (or custom) | OpenAI Chat |
| kimi, browser login | `KIMI_BASE_URL` | `https://api.kimi.com/coding/v1` | OpenAI Chat |

Antigravity (`agy`) has no proxy entry: its subscription traffic goes to Google directly.

This routes among models accepted by the same adapter/upstream/auth seat; it does not translate wire formats or credentials across providers. Future agents only need a base-URL environment variable, an explicit upstream, and either the `anthropic` or `openai` wire setting.

Attribution is exact for `spawn-config` processes and for a process with one active ACP prompt. If a shared `config-option` process serves concurrent prompts, an adapter session marker (`prompt_cache_key`, `session_id`, or equivalent) resolves the owner; otherwise the request passes through unchanged rather than risking a cross-session rewrite. Invalid JSON, non-inference endpoints, ambiguous traffic, or listener bind failure likewise degrade to transparent ACP-turn routing.

A host can mark a coordinator with `{"_meta":{"router_acp":{"session_role":"coordinator"}}}` on `session/new` or any `session/prompt`. Workflow phase remains reversible while the coordinator retains planner models. Proxy alternates remain limited to `routers.planner.planning_candidates`; explicit human picks are preserved. See ROUTERS.md § "Coordinator sessions" for failover and human-pick behavior.

Every attributed call is written to `llm_requests`, including pinned and selected model, reason/event, endpoint, latency, HTTP status, exact usage, cache read/write tokens, and API-equivalent cost. `tool_calls` tracks tool lifecycle and the `active_tool_calls` view exposes the model currently serving in-flight tools:

```sql
SELECT router_session_id, tool_call_id, title, model, started_at
FROM active_tool_calls;

SELECT model, routing_event, count(*) AS requests, sum(cost_usd) AS cost
FROM llm_requests
GROUP BY model, routing_event;
```

## Prompt routing directives

Recipes and scripts (or any client that can't set ACP session config options, like the goose CLI) can steer routing in-band with a `[router: …]` tag anywhere in the prompt — on its own line, after a `<turn-context>` preamble, or inline with the task on the same line (the tag is bracket-matched, so nested `[1m]` model ids and trailing text are handled). A bare directive with no task is fine too:

```
[router: candidate=claude/claude-fable-5[1m]]      # pin this session
[router: prefer=codex/gpt-5.5]                      # soft preference (falls back)
[router: strategy=pareto-code]                      # set session strategy
[router: exclude=claude|codex/gpt-5.4-mini]         # ban lineages/candidates
[router: switch=claude/opus[1m]]                    # change models mid-session
[router: switch=claude/opus[1m]] now what?          # …and prompt it in one line
[router: version=claude-opus-4-6]                   # run a declared older version
[router: version=default]                           # back to the current api_model
[router: effort=medium]                             # explicit reasoning effort (never capped)
[router: skill=review-opinion]                      # pin that skill_routing rule, in its order
[router: candidate=codex/gpt-6.1-sol] [router: effort=medium] task   # several tags merge
```

Several `[router: …]` tags in one prompt merge as if they were one comma-separated tag: a later key overrides an earlier one, `exclude` lists combine, and every tag is stripped.

Only active tags are commands. Tags inside inline backtick code, backtick or tilde fences, Markdown blockquote lines, and escaped routing brackets remain literal text. The same applies inside `<resumed-conversation-context>`, `<continued-work-handoff>`, and `<turn-context>` history frames, which can nest and span text blocks. These examples reach the downstream model unchanged and cannot override a current model, effort, version, or phase command outside them.

The router strips the tag (downstream models never see it), fails loudly on invalid directives, and records applied directives in the disclosure and state file. `candidate`, `prefer`, `strategy`, and `exclude` apply **pre-pin only** (post-pin: stripped + visible "ignored" note); `exclude` persists for the session, including failover re-pins. `prefer` is a *soft* pin — the named candidate goes to the front of the ranked chain if it is eligible, otherwise routing falls back to the strategy's normal winner rather than erroring.

`switch` is the exception that works **mid-session**: it hands the live conversation to a different model (see below). `version` also works at any time and takes effect on the next provider request without a switch: the candidate, its downstream session and its transcript stay put; only the wire model (and its pricing, scores and effort mapping) changes. It names one of the model's `versions[].api_model` or `default`, overrides `pinned_versions` for this session, and a version the pinned model does not declare is named in the disclosure and falls back to `pinned_versions`. Each candidate option advertises `api_model` and `versions` in `_meta.router_acp` when it has versions. These directives let any CLI client steer routing even though it can't set ACP session config options.

## Switching models mid-session

A pinned session isn't stuck. Because ACP can't transfer a live transcript between agents, the router bridges with a **summary**: it asks the current model to write a handoff (task, decisions, files touched, what's left), opens a fresh downstream session on the target, prepends that summary to your next prompt, re-pins, and closes the old session — the summary turn is captured internally, never shown, and the switch is disclosed like any other routing decision. **If the old model can't summarize** (offline, rate-limited, spend-capped, crashed, refuses), the router provides the session id and a SQLite history lookup command for the incoming agent — so a switch, including an auto-upgrade fired *because* the model is failing, still completes without the dead model's help. A model that is cordoned, quarantined, or dead is not asked for a summary at all, and a summary refused with a limit error cordons it.

Three triggers:

- **Explicit** — `[router: switch=agent/model]` anywhere in a prompt, or the **`model:` shorthand**: start a message with a model reference and a colon. A host can prepend a workflow phase directive without blocking the shorthand. The explicit switch takes precedence over skill names in the same message.

  ```
  opus: take over and finish the refactor
  codex/gpt-5.5: review this
  gpt-5.5:                      # bare — switches, then the new model greets you
  ```

  The reference can be a full `agent/model` id, a bare model id, a family/prefix, or a suffix-less id (`claude/opus` → `claude/opus[1m]`); it resolves to the best eligible matching candidate (highest quality on ambiguity), and a token that names no candidate is left alone as ordinary prose. A named model whose process died still resolves: the switch revives it immediately (no `respawn_cooldown_secs` wait). If the picked model genuinely cannot serve, the turn fails with that reason — it is never run on the model you picked away from. Pre-pin, the same syntax steers the initial pin instead of switching.

  Under `router: planner`, two reserved prefixes subset the planning pool instead of pinning a named model: `hard:` → Astra/Fable, `easy:` → Opus/Sol. No prefix keeps auto ranking (Astra/Fable only at apex complexity). The prefix is stripped.
- **Auto-upgrade** — after each turn the router scores the session's *confidence* (the pinned model's quality for the task class minus a *struggle* score that rises on token-ceiling hits, refusals, and repeated in-turn tool failures). Below `auto_upgrade.confidence_threshold` it upgrades to the best strictly-more-capable eligible candidate on the next prompt. **Opt-in** (`auto_upgrade.enabled: true`): off by default, because a confidence dip re-pinning a live session forfeits its context for what is usually ordinary struggle; explicit `switch=` always works.
- **Skill routing** — `skill_routing` forces a named skill onto a class of candidates: when a human prompt invokes a configured skill (a leading `/name`, a bare command, or an instruction such as `run name`) and the pin isn't already in that skill's `candidates` or `also_acceptable` globs, the session switches to the best `candidates` match (pre-pin, it steers the initial routing instead — unless `candidate_override_source` is already `UserPick`, so an explicit `[router: candidate=…]` / spawn `model` wins on prompt 1). `also_acceptable` models are fine to stay pinned on but are never a switch *target* — the split is what stops a session already on something better than `candidates` from being force-downgraded onto it. Re-invoking the skill re-arms the elevation, and an elevated skill pin expires like any other elevation (`demotion.after_quiet_turns`) once the run goes quiet, stepping back down within that skill's own `candidates`. A later `/ship-pr` on a pinned session still switches.
  Ordinary descriptions, credential names, paths, code examples and negated commands do not invoke a skill. Planner coordinators never infer skill routes from prompt text: only their explicitly assigned planner role selects its configured skill policy. This also applies when the skill's target is in the planning pool. Monitor and other agent-origin prose cannot invoke a skill route.
- **`[router: skill=<pattern>]`** — stripped before the model sees it. The router looks `pattern` up in `skill_routing` (case-insensitive) and pins that rule's own order (`selection: first-match` takes the first glob with an eligible seat). An unknown pattern fails the call. A known pattern with no available candidate fails the call. The pin is a skill override, not a user pick, so it replaces a `candidate=` on the same prompt. A live pin that is not already the chosen seat switches to it.

See [`ROUTERS.md`](ROUTERS.md) for `selection` (`best-quality` vs `first-match`), `terse_handoff`, and the full demotion model.

Read one session's **full** interaction log — including tool calls and their detail, which `sessions --session` omits — with:

```sh
router-acp transcript --state ~/.local/state/router-acp/sessions.db --session rtr-…
```

This takes the legacy state file path directly rather than a `--config`, so it runs standalone (the router finds a sharded session's shard from its id): a model that has just been handed a session (a `terse_handoff` briefing embeds this command already resolved to the running binary and live state file) can read what its briefing omitted, without a router config and without `sqlite3` installed.

### State query boundary

Router-acp is the only reader of router-owned SQLite state. Hosts use the
versioned JSON command instead of opening `sessions.db` or embedding SQL:

```sh
router-acp state-query --config ~/.config/router-acp/router.yaml v1 session --session rtr-…
router-acp state-query --config ~/.config/router-acp/router.yaml v1 delegates --session rtr-… --session rtr-…
router-acp state-query --config ~/.config/router-acp/router.yaml v1 logs --session rtr-… --kind tool_call
router-acp state-query --config ~/.config/router-acp/router.yaml v1 analytics --from-sec 1760000000 --to-end-sec 1760086400
router-acp state-query --config ~/.config/router-acp/router.yaml v1 health
router-acp state-query --config ~/.config/router-acp/router.yaml v1 delegation-report
router-acp state-query --config ~/.config/router-acp/router.yaml v1 transcript --session rtr-…
router-acp state-query --config ~/.config/router-acp/router.yaml v1 planner-works --session rtr-… --min-revision 42 --work work-a work-b
router-acp state-query --config ~/.config/router-acp/router.yaml v1 parent-operations --session rtr-… --min-revision 42
router-acp state-query --config ~/.config/router-acp/router.yaml v1 planner-census --session rtr-… --offset 0
```

`planner-works` also returns `run_status`, `owner` and `superseded_by` from the
same durable snapshot as the selected works. Recovery hosts must establish live
custody before using these records to change worktrees; historical runs remain
readable and do not authorize recovery.

`planner-census` enumerates compact work summaries through `next_offset: null`.
It uses the same projection as `planner_workflow status` with `works_only: true`:
no work specifications, accumulated reconciliation history, proofs or handoffs.
Pages contain at most 32 rows and 12,000 bytes of rows; an oversized identity is
an explicit error. `matched_works` counts visible work, and `membership` identifies
the ordered work IDs across pages. Restart a census if membership changes.
The CLI also reports current owner and run status from each page's snapshot and
works without replacing a running owner. Use targeted full status or
`planner-works --work` for the selected work's detailed records.

Every command prints one JSON object with `version: 1`, `command`, and `data`.
`parent-operations` reads the current planner revision, release/observation identities and states, and
parent tool receipts in one read-only snapshot. It includes calls updated since
the saved continuation and older unfinished calls, with input/output event IDs
and an integer process exit only when recorded. It excludes raw tool bodies and
titles, historical checkpoint bodies and verbose audit evidence. Release summaries retain
the latest checkpoint's exact `ci-build` number when present. Transport completion is not operation success; a background start may
have returned while its work continues. At most 512 calls are returned, with
explicit `complete` and `omitted` fields. A host can consume this installed CLI
while an older native owner and all its children keep running.
`session` includes metadata and title. `title` returns only a title.
`delegates` accepts one or more parent ids and returns every child panel in one
call. Each child includes its chronological log, parsed routing, token and
context totals, and response-complete state. Only `delegate_task`,
`delegate_followup`, and `agent_response` retain `detail` there. A host that
polls passes `--log-limit <n>`: each child then carries its task and its newest
`n` rows, without `detail` or streaming bookkeeping, and a replaced child only
its task; a planner worker's work is its `work_id`.
`--whole-log <child>` returns one child's log whole, and `--live-only` leaves
replaced children out.

`logs` and `transcript` include each row's Unix-second `ts`. `analytics`
returns the relay-compatible `sessions` and daily UTC token buckets grouped by
agent, routing class, and kind. Its `fromSec` bound is inclusive and its
`toEndSec` bound is exclusive. `llmRequests` exposes the rows used by the
savings aggregate. `health` includes database/WAL/freelist bytes (summed
over the legacy file and every shard), the legacy file's path and
auto-vacuum, maintenance lease status, and retention. It deliberately avoids
table-wide row counts, so status refreshes remain cheap as retained history grows.
`delegation-report` is the JSON form of the existing adoption report.

The query command opens the configured state file and every shard read-only.
It does not create shards or schemas, migrate, import legacy JSON, flush
buffered rows, prune retained history, vacuum, or checkpoint the WAL. The v1
JSON shapes are identical for legacy and sharded sessions.

### Cwd-sharded state

New installations default to `~/.local/state/kory/sessions.db`. When
`~/.local/state/router-acp` already exists, that root remains the default,
even if Kory has also created its own directory. This preserves existing
session history across the upgrade without relocating runtime/credential locks. An explicit
`state_file` selects a different session store; neither store is moved or merged.

Each checkout's sessions get their own SQLite file, so routers working in
different checkouts stop queueing on one write lock:

```text
~/.local/state/router-acp/
  sessions.db                 legacy file: legacy sessions, hook outbox, maintenance rows
  maintenance.lock            maintenance election lock (never deleted)
  shards/
    sessions-<tag>.db         one checkout's sessions, delegates, logs, requests
```

`<tag>` is the first 16 bytes of SHA-256 over the canonical cwd (symlinks
resolved), as 32 hex characters. A new session id carries it:
`rtr-<tag>-<uuid>`. A delegate (`<parent>::delegate-…`) lives with its parent.
The router finds a session's file from its id alone, so:

- every session created before sharding (`rtr-<uuid>`) stays in `sessions.db` and stays resumable;
- a session resumed from another checkout stays in its original shard, while
  `continue_from` in another checkout starts a new id in that checkout's shard.

Each shard records its tag and cwd. The router refuses a shard whose recorded
tag differs from its filename, or whose cwd differs from the checkout asking
for it. New shards start with `auto_vacuum = INCREMENTAL`, so they never need
`state-compact`. Box-wide reads (`sessions`, analytics, spend windows, health,
delegation reports) cover the legacy file and every shard.

`router-acp state-bench --state <scratch>/sessions.db --processes 32
--checkouts 8 --seconds 20` spawns router-shaped writer processes with the live
write mix, spread over that many checkouts (one shard each; `--checkouts 1`
puts them all on one file), and prints throughput, latency, and lost-write
counts. It writes only beside `--state`; never point it at a live state file.

### State DB maintenance

Every `router-acp serve` process sharing a state file ticks every 5 minutes, but only the process holding a nonblocking exclusive lock on `maintenance.lock` (beside the state file) does work. A process that loses returns at once. The OS releases the lock when its holder exits, so the next tick elsewhere takes over. The `maintenance_lease` row only reports the holder and its last tick. A tick has a 2-second budget. It sweeps the legacy file, then shards oldest-swept first (`shard_maintenance` rows keep that order across restarts), at most 250 ms per shard. Each file waits at most 200 ms for its write lock; a busy file is recorded as deferred and the tick moves to the next. For each file it:

1. deletes sessions idle past `history` with their `session_log`, `tool_calls` and `llm_requests` rows, in batches of a few thousand rows;
2. clears `tool_calls.detail` on finished calls (new rows never store it; only `active_tool_calls` reads it, and `session_log` keeps the output);
3. returns free pages to the filesystem with `PRAGMA incremental_vacuum` in 8 MB steps once 10 MB are free;
4. runs `wal_checkpoint(PASSIVE)`, or `TRUNCATE` when the WAL is over 64 MB and nothing has logged for a minute.

Step 3 needs `auto_vacuum = INCREMENTAL`, and an existing file can only switch with one full rewrite:

```sh
SQLITE_TMPDIR=/path/on/a/large/disk router-acp state-compact --state ~/.local/state/router-acp/sessions.db
```

`state-compact` holds the write lock for the whole rewrite (other routers' writes wait up to 30 s, then fail), so run it while sessions are idle. It needs free disk of about twice the DB size; SQLite puts its temporary copy in `SQLITE_TMPDIR`. `router-acp state-stats --state …` prints the file and WAL bytes, free pages, `auto_vacuum` mode, and the last tick's result as JSON, read-only, plus a `shards` array with each shard's tag, cwd, sizes, and last sweep.

## In-session delegation

The pinned primary agent gets a router-provided MCP tool, `delegate_task`, for small self-contained subtasks — mechanical edits, isolated bug fixes, focused research. Each delegated subtask runs in an **ephemeral downstream session on a strictly lower-`cost_rank` candidate** (preferring a same-agent sibling before falling back to other agents — so a Sol primary delegates ordinary work to Terra/Luna when they're eligible), returns the sub-agent's output as the tool result, and forwards the sub-session's permission/fs/terminal callbacks to the original client under the parent session id — permission UX stays intact without interleaving sub-agent transcript streaming into the parent's. Delegates have no upstream client of their own, so the router applies each candidate's `auto` `mode_map` entry itself at session creation (for example Claude `bypassPermissions` or Codex `agent-full-access`), and each delegate's full task, final response, streamed progress, and tool activity land in its `session_log` row for UIs.

One routing subtlety: a delegated subtask is usually a long, fully-specified brief, which the classifier would read as *maximum* complexity — routing every subtask to the priciest candidate. `delegation.complexity_cap` (default `0.6`) caps a delegate's classified complexity so cost-aware routing still applies to spec'd work (`1.0` disables it).

Because ACP `mcpServers` entries must be concrete transports, the tool is a real stdio helper: the router appends `router-acp mcp-delegate --socket <unix-socket> --token <session-token>` to the pinned session's MCP servers, bridging its stdio back to the parent router; the random per-session token maps the connection to the owning session. The delegate server is injected only when delegation is enabled, more than one candidate is routeable, and a cheaper candidate actually exists for the parent — never into delegated sessions themselves (depth is capped at 1).

### Host-owned capability MCP catalogs

An ACP host registers concrete named MCP bundles with `router-acp/delegate_mcp_catalogs`; config maps those catalog names to opaque capabilities. A configured pre-classifier extension dimension defines when a first prompt needs those capabilities; the base routing object cannot create capability requirements from prompt text. Before opening the primary downstream session, the router resolves the requirement and attaches the matching registered catalog. A later bounded `delegate_task` instead asks for `required_capabilities`; the router resolves and attaches them only to that delegate. Unknown capabilities, missing catalog registrations, and incomplete coverage fail closed — the router never defines capability meanings, endpoints, or credentials. When a required catalog is selected, its host-supplied entry replaces any same-named server forwarded by the client; the registration is the authoritative definition for that capability.

`required_capabilities` selects optional additional catalogs; ordinary client and project-broker MCP servers are inherited without it. The delegate tool schema enumerates configured capability names, or permits only an empty array when no catalogs are configured. An empty catalog policy does not disable ordinary project tools. A catalog refusal keeps its capability checks intact and distinguishes that optional mechanism from normal MCP attachment.

Some clients never hold a live post-`session/new` connection into the session they created — a client that spawns the router as a subprocess only to relay its stdout can never send that notification. For those, set `ROUTER_ACP_MCP_CATALOGS` to the same `catalogs` JSON shape (`{"<catalog>": [<McpServer>, ...]}`) before the router process starts; it seeds `delegate_mcp_catalogs` once at session creation. It's an additive fallback only: absent or malformed content fails open to no catalogs, and a later live notification still overwrites the seed as usual.

`delegation.inject_prompt: true` also prepends a one-shot directive to each ordinary downstream session that actually received these tools, asking the parent to delegate only bounded, independent work whose briefing/verification overhead is worthwhile and to verify and integrate the result itself. A model switch creates a fresh downstream session, so the router re-injects there when a cheaper worker remains available. The opt-in defaults to `false`. When a session that received this directive uses its adapter's built-in sub-agent tool (Claude's `Task`) instead while `delegation.native_subagents` is `forbid` (the default), the router warns inline (`router-acp · delegation bypassed: …`) and counts it in `native_subagent_calls`; that work is invisible to router routing and cost telemetry. With `native_subagents: allow` it does not fire.

Concurrency is bounded by `delegation.max_concurrent`; `session/cancel` on the parent cancels the primary prompt and every active sub-session.

For **review → fix → re-review** loops, a delegated sub-session can be kept alive: `delegate_task` with `keep_open: true` returns a `delegate_id`; send it more instructions with `delegate_followup` (context preserved), and release it with `delegate_close`. This lets a parent iterate on a subtask without re-briefing a fresh session each round.

For **parallel** subtasks there is a background mode: MCP clients execute tool calls one at a time, so N plain `delegate_task` calls run the subtasks serially no matter what the router allows. `delegate_task` with `background: true` instead returns a `b-…` job id immediately and runs the subtask on its own task; `delegate_await` collects results — it waits up to `timeout_seconds` (default 600, clamped to 5–1500) for the given ids (default: all pending), returns every finished job's output exactly once, and lists the ones still running so the caller polls with short, idle-timeout-safe calls. `background` composes with `keep_open` (the collected result carries the `delegate_id`), and `delegation.max_concurrent` still bounds how many jobs execute at once.

A background `delegate_followup` validates its recipient before returning a job ID.
An unknown, closed, or foreign handle is rejected immediately, with no job created.
A completed `b-…` job is a result handle; use the still-open `d-…` delegate handle
for another turn. Receipt delivery to a finished planner owner uses the explicit
foreground `delivery_only` route described below.

Planner background dispatch claims the admitted work and workspace before acknowledging
startup; a refused claim returns directly to the caller. Live planner workers report through
wakes and are never held in `delegate_await`, but a completed background failure can be
collected and records a parent wake. `delegate_result` also reports failed or queued jobs
before a child session exists. A queued job is not proof that a worker is making progress.

For `review-pending` work, both full and `works_only` status rows include a
`dispatch_blocker`. Before retrying `delegate_task`, the parent records
`planner_workflow review` with independent evidence for the submitted revision.
Acceptance leads to finish-work. Rejection requires bounded corrections that the
parent can dispatch on the same work ID.

`delegate_followup` also accepts a running `b-…` job id. It queues an agent-origin correction
named for the owning parent through the existing session-input delivery path, preserving the
worker and its current attempt. The reply confirms queuing, not delivery; it does not start a
second prompt or cancel an in-flight tool. Foreign parents, stale planner attempts and jobs
without a unique linked child are refused. Original planner `input_ids` still use the normal
owner follow-up at a turn boundary and are never silently consumed by this route.
Planner shutdown interrupts only active children to save state, then saves the final
checkpoint. A shutdown host can save the configured continuation and report its path with
`continuation_saved: true`, completing the save without another model turn. Otherwise the
router asks the parent for one brief continuation update. Ended attempts and idle
keep-open sessions never receive shutdown prompts. An adapter that declines the interrupt
is cancelled with its already recorded state preserved. Shutdown never asks for commits,
pushes, builds or audits. The default child grace is 20 seconds; the parent's final update
is bounded at 30 seconds and is cancelled if it overruns.

### Automatic parent-context handoffs

`routers.planner.handoff` is a native router feature shared by Claude and Codex
ACP adapters. Configure it in `router.yaml`; a project's `.router-acp/router.yaml`
overrides individual settings through the normal configuration merge:

```yaml
routers:
  planner:
    handoff:
      enabled: true                 # default; false disables automatic handoffs
      prewarm_percent: 65
      opportunity_percent: 75
      backstop_percent: 95
      prepare_timeout_seconds: 300   # old parent keeps working during preparation
      cutover_timeout_seconds: 60
      retry_seconds: 60
      checkpoint_interval_seconds: 30
      opportunities:
        operations: [review, integrate, disposition]
        release_stages: []          # optional repository-selected checkpoint labels
        observation_revisions: []  # optional repository-host observation keys
```

Handoff occupancy is the adapter's current ACP `usage_update.used` divided by
its compaction budget (`size × agents[].compaction_percent / 100`), never lifetime
tokens or transcript bytes. An unset compaction percentage means 100. The Claude
preset uses 40% for its 400k auto-compaction point in the advertised 1M window:
the default thresholds prewarm at 260k, request an opportunity handoff at 300k,
and request the backstop at 380k. Codex uses 92%; Gemini/Antigravity uses a
conservative 49%, based on native checkpoints observed around 518–578k of its
advertised 1,048,576-token window.
The ACP context meter still reports the full window: a low reading can follow
provider compaction even when no router handoff occurred. Override the agent's
budget if its native compaction policy changes.
A successfully committed configured transition at
75% requests refresh; 95% requests it without any opportunity. Requests remain
pending across provider compaction and wait for an idle parent with no active
tool or approval. A new observation revision counts only after an initial
baseline. Missing usage capacity cannot be guessed; no threshold is inferred.
Policy is reloaded through the normal config/overlay reader every five seconds.
Invalid configuration defers replacement and retains the live parent.
The built-in opportunities are successful integrate/disposition operations. Release
labels and observation keys are empty by default; deployment-specific names belong
in the repository overlay. An opportunity checks occupancy when the event occurs:
an event below the threshold is not saved to trigger a later refresh. Once due, a
request stays pending until a safe boundary, even if provider compaction lowers usage.
`planner_workflow status` exposes handoff preparation, the pending reason, errors,
and the last receipt's before/first-after context usage, bootstrap character count
and cutover duration. These are observations, not claims about billable tokens or
provider cache hits. The handoff packet does not contain the old transcript or a
full historical work census; the ordinary current-role briefing is retained.
Backstop cancellations retain a `planner_turn_preemption` log receipt with the cause,
downstream session, active tool call IDs, and whether cancellation was sent. Queued-input
and shutdown cancellations use the same receipt with their own causes. These receipts
contain no tool arguments or results and do not prove whether an interrupted action took
effect. The handoff briefing retains its first cancellation and recent requests; a later
empty request cannot erase the earlier call identities. Bounded omissions include a journal
lookup. Saved claims of operator refusal require actual operator input, and failed calls
require reconciliation of actual results and current custody before retrying.
Managed terminal completion output and exit status are saved in the router journal
before delivery. Hot handoffs include a standalone `transcript --kind
managed_background_result --limit 20` lookup for those results; the filter applies
before the limit, so streaming updates cannot hide a completed diagnostic. A failed
journal write keeps the terminal owned for collection. Results remain historical
evidence and do not establish current release readiness.
The parent's first-page, untargeted `planner_workflow status` read also returns
`recent_parent_activity`: timestamped message and thought chunks recorded since
the saved resume note (including its timestamp's second). This retrieves completed
diagnoses and negative reviews that terminal results alone cannot represent.
Adjacent retrieved chunks of the same kind and timestamp are grouped, so token
streaming does not crowd out earlier conclusions. Reads retain up to 16,384 text
characters, 128 groups and 8,192 chunks, with truncation and incomplete reads
explicit. Tool bodies and other sessions are excluded. These
are historical statements to reconcile with current evidence, not verified outcomes;
an unavailable or partial read requires a targeted transcript lookup. They are
retrieved by the status tool, never replayed into the replacement prompt.

Native `/compact` remains available through supporting adapters. This automatic
mechanism uses a deterministic replacement because native compaction summarizes
the old conversation and does not provide a portable checkpoint-replacement API.
Restored automatic parents and hot handoffs use the normal planning selector with
current availability, exclusions, capability requirements and model boosts. A prior
automatic model is not an explicit selection; genuine user picks keep their normal
semantics. Standby preparation verifies the selected model, effort and permission
mode before replacing the parent. Cutover refreshes availability and re-prepares if
the winner changed after prewarming; failure leaves the parent and workers running.
Opening a standby sends no LLM prompt. System/tool instructions may still incur
provider input cost on the first new turn; cross-session cache reuse is not assumed.
Backstop cancellation waits for either a router-owned or `/implement` command turn
to finish before releasing the pending interruption. Transport acceptance alone
does not complete it; an unresponsive turn retains the bounded cancellation timeout.

At 65% the router opens an unprompted standby conversation on the selected
adapter, verifies model/mode/effort, and gives it inactive router tool credentials.
Cutover exports a deterministic checkpoint through the existing shutdown host,
then replaces only the downstream parent pin and fences the retired credentials
and route. Workers, watchers, logical run identity, operation receipts and queues
are retained. Input arriving during export queues for the new parent. Preparation
is asynchronous; cutover's 60-second budget excludes waiting for a safe boundary
and the next ordinary model response. Failed preparation/export keeps the old
parent and retries. No outgoing LLM summary, worker drain or adoption is run.

Live checkpoints, hot handoffs and `/shutdown` share one serialized save path;
shutdown still drains and pauses. Every event records a `checkpoint` receipt
(`event`, `run_revision`, `saved_at_ms`) with the run in the state database.

`routers.planner.continuation` is unset by default. Then nothing is written to the
working tree: the parent records its exact resume point with
`planner_workflow` `record-continuation` (`text`), which is stored with the run.
`planner_workflow status` returns it, adoption by a later `/implement` carries it
(the newer note wins) and shows it to the adopting parent, and a hot handoff seeds
the replacement parent with it. Set `continuation` to a repository-relative file
to opt into a file instead; without a custom host the native exporter then writes
that file plus `checkpoints/` beside the state database.

A custom shutdown host receives `event: checkpoint | handoff | shutdown`,
`run_revision` and `native_state` alongside its existing works/holds/continuation
fields (`continuation` is null when unset). With a configured file it must save
that file atomically and report `continuation_saved` plus that path in `saved`.
State DB records remain authoritative over snapshots; the new parent fetches
targeted current state instead of loading the entire old conversation or every
historical work.

Updating the executable does not change an already running router. Older builds
reject the new YAML key, so activate the block only after upgrading the loaded
router. Subsequent policy tuning requires no restart.

### Host-directed workers

Some hosts run their own multi-agent workflow on top of the router: a parent on one model assigns whole tasks to long-running workers that must run on specific other models, answers their requests, and tracks every worker it starts. These opt-in settings and tools support that without changing default behavior:

- **`candidate_hints: exact`** — `hints.candidate` addresses *any* eligible candidate by name, whatever its cost tier, agent or account (so a Sol parent can hand a task to `grok/grok-4.7` or `claude@personal/opus[1m]`). If that candidate is unknown, not offered by its adapter, signed out, cordoned or quarantined, the call fails and says why; it never substitutes another model. With the default `prefer`, a hint is honored only inside the cost-scoped pool (strictly cheaper, same agent first) and otherwise falls back silently, as before. In `exact` mode the tools are offered whenever any other candidate exists.
- **Capacity.** `delegation.max_concurrent` bounds all delegates at once, and `agents[].max_delegates` bounds one agent (each account seat separately), so adding agents and accounts adds capacity up to the global limit. A full agent is skipped while another ranked candidate remains, otherwise the delegate waits for its slot.
- **Delegate effort.** The assigned task establishes a bounded effort baseline. Model-authored `hints.effort` cannot exceed automatic policy. The proxy resolves that level for the selected worker; native adapters apply and verify advertised effort options. The worker's confirmed effective effort is persisted separately from the parent.
- **`native_subagents: allow`** drops the "never use provider-native Task/spawn/subagent tools" sentence from the injected delegation directive, for hosts whose own instructions decide when a native subagent is right. The default `forbid` keeps it.
- **Long-running workers.** Start a worker with `background: true, keep_open: true`; answer it with `delegate_followup`, which also takes `background: true` so the parent keeps supervising others while one worker runs its next turn; collect with `delegate_await`. `delegate_result` re-reads any delegate's latest output from the state DB by its `b-…`, `w-…` or `d-…` id, including results `delegate_await` already returned (after a compaction, or from a resumed parent).
- **`lifecycle_hook`** runs a command (no shell) with one JSON event on stdin:
  - `delegate_start` — after the delegate's session opens, before its prompt. A non-zero exit or timeout (`timeout_ms`, default 30 s) refuses the delegate with the hook's stderr, so a host can refuse a worker it could not register. A refused start is followed by a `delegate_stop` with outcome `aborted`, in case the host recorded it before timing out.
  - `delegate_turn_end` — whenever a delegate turn ends, with `turn`, `last_message` and the worker's latest structured `handoff`. Exit 2 with a message on stderr sends that message back to the same delegate as its next prompt, at most `max_continuations` (default 3) times per turn — the router equivalent of a provider's subagent-stop hook keeping a worker going. Any other result releases the turn.
  - `delegate_stop` — `completed`, `cancelled` or `failed`, or `closed` when a `keep_open` delegate is closed.
  - `parent_repinned` — a session's pin moved to a new provider session (failover, including hot failover between accounts; an explicit switch; escalation; demotion), with `previous_downstream_session_id`/`previous_candidate`, the new `downstream_session_id`/`candidate`, and `reason`. It is delivered before the new session's first turn, so a host that bound work to the old provider session can follow the parent onto the new model.

  Planner workers continue beyond `max_continuations` while making progress. Three consecutive
  refused turns with no agent output or tool activity instead end the attempt and require the
  parent's existing scope/source reconciliation. Adapter informational warnings alone are not
  work: a broken prompt hook must not trap a worker in an endless continuation loop. Source and
  outstanding checks remain preserved; no acceptance or completion is inferred.

  An ended planner worker's current `ownership_requested` or `reassignment_required` handoff
  reaches a busy router-owned parent at its next parked or ended turn boundary.
  Automatic delivery never cancels the active model turn. Operator turns, approval
  waits, acknowledged or already-claimed deliveries and superseded attempts stay protected.
  While staging or production has a failed build, audit findings use that same urgent path.
  Repository audits may set `blocks_acknowledgement: true` for an actionable duty.
  The native acknowledgement hook re-runs the audit before accepting an `audit:` or
  `gate:` wake acknowledgement and refuses while any such duty remains. Unknown audit
  evidence also refuses acknowledgement. Ordinary worker and operator receipts stay
  independent. A parent turn ending on an actionable duty is re-prompted immediately;
  a pending build alone is not an actionable duty. Eligibility remains repository policy.
  A reply alone cannot dismiss a blocking audit. Its turn-end gate remains pending
  on a 30-second retry until a successful audit clears or replaces the duty.
  Operator input and release transitions lead the delivery batch, followed by
  blocking gates before routine branch results. Waiting for a retry does not
  count as a parent turn.
  A successful repository audit may also set `urgent: true` on a defect to deliver a due
  transition while environments are healthy, including inside a long implementation turn.
  This is delivery metadata, not permission to admit, dispatch, deploy or bypass a gate.
  Continuous parent activity cannot hide changed findings behind routine branch wakes.
  A changed urgent audit supersedes an unclaimed obsolete audit wake, even if that wake
  was never acknowledged. The earlier evidence stays recorded; a claimed delivery stays protected.
  Unchanged delivered findings do not repeatedly interrupt active work. Automatic delivery uses
  the router's parked continuation or the next turn so adapter interruption cannot masquerade as a user refusing an edit;
  direct operator input keeps its interruption authority. Recovery clears audit urgency;
  withdrawing the host's urgency clears it too; ordinary audits retain their idle cadence.
  Stop ends the current turn while the planner run and its workers continue. On a coordinator with
  Auto-ship off, Stop holds wakes, worker results and queued agent input until the next human
  message on any input path. The hold (`PlannerRun.client_stop_at`) survives a restart. With
  Auto-ship on, the next review and queued input can run after the cancelled turn settles.
  Non-coordinator runs do not acquire a hold.
  The ACP host supplies the origin on `session/cancel` in `_meta.router_acp.cancel_origin`.
  For `"human_stop"`, it sends the live coordinator grant state as the boolean
  `_meta.router_acp.auto_ship_armed`. The origins `"agent"` and `"lifecycle"` cancel the turn
  without changing any existing hold. Bare cancels retain the Auto-ship-off Stop behavior for
  compatibility with older hosts.
  Recovery prompts distinguish this from shutting down the run and do not treat a cancelled tool's
  message as an operator stop instruction. Client cancellations are recorded as `client_turn_cancel`
  in session logs, separately from router preemption, without recording prompt or tool bodies.

  The parent capacity census and host work snapshots use the same fresh exact-head CI wait
  as automatic recovery. A parked owner is shown as waiting for CI, not awaiting retry;
  `waiting_build_revision` exposes the verified pending revision for the host to recheck.
  When a fresh audit returns unknown for the exact handoff, the census lists the
  wait separately so manual retries do not bypass automatic recovery backoff.
  A new exact CI wait supersedes the previous result for that work, even at the same
  revision. An audit started before the attempt parked cannot settle the new wait.
  Failed, completed, stale or mismatched observations restore normal recovery. Pending CI
  is neither a passed gate nor proof that an unrelated environment failure has an owner.

  Reconciliation may allocate a work that failed before receiving a workspace. Rechecking
  completed native adoption does not write planner state, so that allocation cannot invalidate
  its own reconciliation revision on every retry. First adoption still uses the existing claim.

  Historical release custody permits an ended worker to resume on a clean local HEAD
  descending from the actual origin branch tip. This preserves local repairs that still
  need verification before pushing. Assignment, frozen-release and deployed-source checks
  still apply; reconciliation neither publishes the local commits nor qualifies them for release.
  Its committed `resume_custody` records the verified source, actual origin tip, prior
  attempt, native owner and existing release revisions for subsequent ordinary recovery audits.

  Worker assignment briefs carry the current scope, source revision and reconciliation
  evidence. Superseded specifications and completion records remain in the planner ledger;
  only their counts enter the brief. Resuming a repeatedly reconciled work therefore does
  not replay its growing archive into the adapter's prompt or discard its source custody.

  A workspace claimed before its worker attempt starts can pass to a new coordinator
  after the old run is paused and its recorded process identity is verified dead.
  Missing owner evidence, malformed attempts, a live owner or a running run keep the claim fenced.

  A blocked or watching assignment keeps its source custody fence but does not generate
  recovery prompts while it waits. Older recovery notices remain in the ledger and are
  skipped during delivery. Changed prerequisite observations and explicit input still
  reach the parent, and runnable work still goes through custody checks.

  Parent delivery prioritizes actionable recovery wakes. Recovery notices for already
  accepted or finished work follow stopped-work recovery and fresh artifact review. They
  still precede capacity/refill reminders. A large adopted backlog therefore cannot fill
  the 32-wake batch with old acknowledgments and hide a newly qualified repair; source
  reconciliation and custody gates remain required.

  A successful child resume or replacement resolves that work's previous child-stop
  notifications. Their records remain available, and the next stop creates or re-arms
  its notification. Failed claims and unreviewed artifacts retain their wakes; operator
  input, recovery, release and other notices still require their own reconciliation.

  Release batching omits finished heads whose revisions are verified ancestors of
  the actual remote staging tip. Unknown ancestry stays waiting; integration,
  qualification and release proofs remain required (see [release checkpoints](docs/planner-throughput.md#release-checkpoints)).
  
  `delegate_stop` and `parent_repinned` go through a `hook_outbox` table in the state DB: an event the hook did not accept stays queued, and every router process sharing that DB retries it every 30 s and at startup. Delegate events carry `worker_id` (the `b-…` job id for a background delegate, else a `w-…` id), `parent_router_session_id`, `parent_downstream_session_id` (the id the provider's own hooks report for the parent), `parent_candidate`, `candidate`, `lineage`, `downstream_session_id`, `state_session_id`, `cwd`, `effort`, `background`, `keep_open` and `task_summary`; every event carries `router_pid` and `router_started_at_ms`, so a host can treat a dead router's workers as stopped even if no stop event arrives.
- **Worker tools.** While a hook is configured, each delegate gets a `router-worker` MCP server: `worker_whoami` returns its worker id, model and parent session, and `worker_handoff {kind, message}` records a structured handoff (`commit_paths_ready`, `waiting`, `lease_requested`, `ownership_requested`, `staging_gate_request`, `round_verified`, `round_failed`, `reassignment_required`) that the turn-end event carries. The delegate's prompt also opens with `[router-acp delegate] worker id: … · model: … · parent session: …`, and the tool result names the worker (`[delegated to grok/grok-4.7, worker b-…]`).
- **Resuming a parent without its client.** `router-acp prompt --config <file> --session <id> --mode auto --message <text>` reopens a router session (`session/resume`, else `session/load`) and sends one message with no ACP client attached, streaming the reply to stdout. `--session` takes a router id or the provider session id the router pinned it to — what the provider's own hooks recorded — so a supervisor can wake a parent whose goose is gone. A reloaded or resumed session gets its router tools back. Every adapter the router spawns inherits `ROUTER_ACP_CONFIG` and `ROUTER_ACP_BIN`, so a host's hooks can tell they run under the router and build that command.

- **Sending a message to a live session.** `router-acp send-input --session <router-id> --cwd <checkout> --id <stable-id> --message-file <file>` sends an explicitly agent-origin message to any active router session without interrupting or taking over it (`planner-input` is the same command's older name and still works). A planner parent takes it through its durable run queue, as before. Any other session (an ordinary kory/goose chat, for instance) gets one durable document per input id in its shard's `session_inputs` table; the router wakes a parked model while preserving its managed terminals, or delivers it as a router-owned turn at the next idle boundary. Active delegates wait for their boundary. Only explicit `--interrupt` permits adapter steering and cancellation when steering is declined. Read delivery and acknowledgment with `send-input --session <router-id> --id <stable-id> --status` (`planner: false` marks the non-planner receipt; `delivery` says `steered` or `turn`). Same-id retries are idempotent; operator approval holds remain effective for planners. See [monitor input](docs/planner-throughput.md#messages-from-a-local-monitor). Use this for a live session; `prompt` is for a session whose client has gone.

  A parent turn ending with delivered but unacknowledged input creates an `input:` reconciliation wake, with its origin. Commands are excluded. Either `acknowledge-input` or `acknowledge-wake` for that input closes both records and removes its queue entry; acknowledgment records handling, not success of the requested work. Reconcile an action already taken without repeating it.

  To deliver queued originals after a finished planner delegate closes, call
  `delegate_followup` with its closed `delegate_id`, `delivery_only: true`, an empty
  `message`, and the explicit `input_ids` already assigned to that work. Leave
  `background` unset. The same durable child receives the stored text and attachments
  on its recorded account in a fresh receipt session. When the adapter advertises modes,
  its configured `preclass` mode must be `read-only` or `plan`. Mode-less adapters use
  the existing tool-free evaluator boundary. The receipt session has no
  workspace or MCP tools, and tool calls and callbacks fail the receipt. If the owner,
  account, or mode cannot be verified, the originals stay queued. On success, use
  `acknowledge-input` separately with the original work as `owner`. Receipt delivery
  leaves the finished attempt, accepted artifact and release records intact and records
  their identities alongside the delivered originals in the native receipt ledger.
  Legacy attempts use the router's exact delegate/child result header to select the
  recorded account; unrelated historical attempts cannot make that choice ambiguous.

  The router supplies the current UTC time on each framed planner parent turn,
  including automatic wakes. The time belongs to this dispatch. For later entries,
  read the clock again. A completed turn records the dispatch time and process
  identity in `planner_turn_clock` without copying input text.

  Ordinary parent wakes and parent `planner_workflow status` also carry the recorded human
  execution input id and original command arguments (or accepted-plan request), independently
  of input pagination and acknowledgment. This preserves the invocation's provenance through
  long runs and model switches; it grants no new scope and never overrides later human
  restrictions or release gates. Agent-origin, missing, withdrawn and unadmitted command
  receipts cannot supply this context.

  Implementation workers receive the repository entrypoint contract recorded for that
  execution input. Receipt IDs are opaque: their alphabetical order never selects the
  contract. An execution input without a recorded entrypoint uses its role instructions
  without inheriting a historical invocation's contract.

  `send-input --session <id> --list` lists unresolved metadata. To withdraw an obsolete message, use `send-input --session <id> --cwd <checkout> --id <input-id> --delete --reason <reason>`; replace `--id … --delete` with `--drain` for all unresolved agent-origin inputs. Both preview by default; add `--apply` to write. Human-origin input requires `--include-human` explicitly, regardless of words in its text. Withdrawal retains the original input and a reason, closes its wake and queue entry, and is reported separately from acknowledgment. A live delivery must finish before withdrawal; this command never cancels a turn. Re-sending the same input id cannot reopen it.

Delegates still end when their router exits: the router kills every adapter when its client disconnects or is interrupted, so a worker cannot outlive the goose session that started it. Committed work survives; a host recovers the rest through its stop events, the router-pid liveness check, `delegate_result` and `router-acp prompt`.

```yaml
delegation:
  candidate_hints: exact
  native_subagents: allow
  max_concurrent: 20
  lifecycle_hook:
    command: /path/to/host/worker-ledger   # reads one JSON event on stdin
    args: ["router-delegate"]
    timeout_ms: 120000
    max_continuations: 3
```

### Managed background terminals

When the upstream ACP client advertises `terminal: true`, the router exposes a
`background_start` MCP tool even when delegation is disabled or no cheaper
candidate exists. The tool forwards its executable, arguments, optional cwd,
and retained-output limit through ACP `terminal/create` and returns immediately.
The router also instructs downstream models to use it instead of an adapter's
private `run_in_background` mode, so the host client can persist the process,
show its output and status, and cancel it independently of foreground turns.

Cancellation stops and releases every terminal owned by the waiting turn, even
when a terminal RPC fails at the same time. An RPC failure without cancellation
keeps the operations available for the next turn to collect; automatic router
wakes also preserve running operations.

## Project MCP servers: one sign-in for every agent

Remote MCP servers that sign in with OAuth (Datadog, Buildkite, a private
company gateway) are project settings. router-acp defines none and has no
router.yaml key for them: it reads each session's own project `.mcp.json`,
the file Claude Code and the Claude ACP adapter already use (the nearest one
from the session's cwd up to the git root). For example, this project file:

```json
{
  "mcpServers": {
    "datadog":   { "type": "http", "url": "https://mcp.datadoghq.com/v1/mcp?toolsets=core,dbm,error-tracking,rum" },
    "buildkite": { "type": "http", "url": "https://mcp.buildkite.com/mcp/readonly" }
  }
}
```

needs one sign-in per server, run once from inside the project:

```sh
router-acp mcp-login datadog      # opens the browser; prints "signed in to `datadog` (N tools)"
router-acp mcp-login buildkite
router-acp mcp-status             # every server in this project's .mcp.json, and its state
```

After that, every session the router opens, for every agent family (Claude,
Codex, Grok, Kimi, Antigravity), in parent sessions, model switches, delegates and planner
workers, receives each signed-in server in ACP `session/new` `mcpServers`.
Codex and Grok never read `.mcp.json` on their own, so this is the only way
they get these servers. Claude seats used to load the project entry and then
fail to authenticate, because a router seat runs in a private configuration
directory that keeps no MCP sign-in.

The router starts Codex adapters with `DISABLE_MCP_CONFIG_FILTERING=true` so
the supplied ACP entries take precedence over same-named user or project
configuration. Otherwise codex-acp discards the authenticated broker entries
and attempts a separate sign-in against the configured upstream URLs.
Unrelated configured servers remain available.

Each broker configuration records `mcp_configuration` before the downstream can
make requests. Bounded `mcp_initialization` receipts record the router owner,
provider, issuance, server and phase for matching upstream `initialize` and
`tools/list` responses. Credentials, URLs and response bodies are excluded.
Recovery requires both phases from the latest issued configuration; pending
requests and late responses from an older issuance cannot reuse prior successes.

How each `.mcp.json` entry is handled:

| entry | handling |
| --- | --- |
| `type: http` (or a bare `url`), no `headers` / `headersHelper`, router signed in | **brokered**: replaced in every session by the router's loopback entry |
| the same, not signed in | left as it is today (Claude reads it itself; the others never see it) |
| `oauth.account` selected, not signed in | brokered; authentication required, with no default-account fallback |
| `headers` or `headersHelper` (static credential) | left as it is today |
| `type: sse` (legacy HTTP+SSE transport) | left as it is today |
| stdio (`command`) | left as it is today |

`${VAR}` and `${VAR:-default}` in a URL are expanded as Claude Code does. An
entry's `oauth.clientId` (a pre-registered public client) and
`oauth.callbackPort` (a fixed redirect port) are honored.

To use a different MCP account, open **/login → MCP accounts**, choose a
server, then **Sign in** or **Sign in again**. Choose System or Project before
browser sign-in. **Change account scope** moves an existing saved login;
moving it to Project removes that login from the system scope. A destination
with an existing login is retained; **Use existing system login** switches the
project's selection without replacing either saved login.
Finish or cancel a pending sign-in before moving its account.

The menu saves a stable profile selection under `mcp_accounts` in
`.router-acp/router.yaml`, leaving generated `.mcp.json` files untouched:

```yaml
mcp_accounts:
  https://mcp.datadoghq.com/v1/mcp:
    account: chordzy
```

Keys may also be server names; URL selections take precedence. `{account: null}`
selects the system login. Selections inherit from the user router file and
override `oauth.account` in `.mcp.json`. For manually managed MCP definitions,
`oauth.account` is also supported:

```json
{
  "mcpServers": {
    "datadog": {
      "type": "http",
      "url": "https://mcp.datadoghq.com/v1/mcp",
      "oauth": { "account": "chordzy" }
    }
  }
}
```

Run `router-acp mcp-login datadog` from that project, or use its `/login`
menu, to sign into that profile. The name is portable: two projects selecting
`chordzy` share that login; a different name gets independent credentials.
Omitting `oauth.account` keeps the existing user-wide login. Login, refresh,
status, tool calls and logout all use the selected profile. Named profiles
never fall back to the default account or the host's credential helper; before
login they stay brokered and report authentication required. Tokens remain in
the user's synced credential store, not in the project repository.

**Sign-in** (`mcp-login <name>`, `--project <dir>` for another project,
`--url <url>` for a server no project names yet) is OAuth 2.1 authorization
code + PKCE (S256) as a public client. Endpoints come from RFC 9728
protected-resource metadata on the MCP URL and the authorization server's
RFC 8414 or OpenID metadata; Datadog's site endpoints are derived from the
`mcp.<site>` host when discovery fails. The router registers itself
dynamically (`client_name: router-acp`, `token_endpoint_auth_method: none`)
with a loopback redirect `http://localhost:<port>/callback`, and binds every
grant to the server with an RFC 8707 `resource` (the URL without its query).
`--no-browser` only prints the sign-in URL. `mcp-logout <name>` forgets the
sign-in locally.

**Storage.** Sign-ins are keyed by the server's URL and optional `oauth.account`
profile (scheme, host and path; the query is ignored, so `?toolsets=…` variants
of the same profile share one sign-in), in
`~/.config/router-acp/mcp/<host>-<hash>/` (`ROUTER_ACP_MCP_DIR` moves the
root). The directory is 0700, every file 0600 and written atomically.
`client.json` names the client that issued the current refresh token and is
written only after a successful exchange; `tokens.json` holds the tokens;
`configured` marks that a sign-in once succeeded, so a lost token file reads
"reconnect needed" rather than "not signed in". One sign-in serves every
project that names the same server and profile. Only the router reads or refreshes these
files, and it never touches Claude's own MCP sign-ins in the macOS Keychain.

**The broker.** `serve` binds a loopback listener on `127.0.0.1` (random
port). A brokered entry reaches the adapter as
`{type: http, name, url: http://127.0.0.1:<port>/mcp/<entry>, headers:
[Authorization: Bearer <per-process secret>]}`, replacing any same-named
server the client sent. The proxy rejects any request without that secret,
forwards streamable HTTP (`POST`/`DELETE` buffered, the `GET` event stream
streamed) to the upstream URL the router itself read from the project file,
and attaches the current access token on every request. It refreshes the
token within two minutes of expiry, one refresh at a time across every router
process (a file lock; waiters reuse the result). When the upstream refuses a
bearer (401/403, or a JSON-RPC or tool error saying the token expired or was
refused, in plain JSON or SSE frames), it forces one refresh and retries; only
a refreshed bearer the upstream also refuses marks the server "reconnect
needed". A transient token-endpoint failure keeps a still-live token and marks
nothing. `server/discover` is answered locally with the legacy protocol
versions, so Grok and goose fall back to `initialize`. An adapter that does not
advertise HTTP MCP support never receives a broker entry.

**Claude duplicates.** Each Claude seat runs in a private runtime directory.
Before a Claude session starts with broker entries, the router replaces that
runtime's `settings.json` symlink with a private copy whose
`disabledMcpjsonServers` also lists those names, so Claude never starts the
unauthenticated project copy beside the broker's. The user's own
`~/.claude/settings.json` is never written. A Claude agent configured outside
router-managed seats (no private runtime) receives the broker entries without
this suppression.

**Status.** `account-status` adds `mcpServers` (once the router has signed in
to any server): `{key, name, resource, state, label}` per server, with `state`
`signed-in`, `signed-out` (`not signed in` / `reconnect needed`) or
`degraded` (the proxy's last live outcome was a transient failure, for 15
minutes). `mcp-status [--project <dir>]` lists the project's servers with
their handling and state.

**From any ACP client: `/mcp`.** Like `/login`, `/mcp` is answered by the
router itself, in any session. It lists every server in the session's
`.mcp.json` with its state (`signed in`, `not signed in`, `reconnect needed`,
`provided credential`, or the pass-through reason), and a server's menu offers
Sign in (or Sign in again), Sign out, and Back. Clients with form elicitation
get forms; others get a numbered list answered by number, and `/cancel`
closes it. Sign in shows the authorization URL and listens on a loopback
redirect, so a browser on the same machine finishes on its own. A browser on
another machine lands on a page that cannot load: send its full address with
`/mcp callback <address>`. `/mcp cancel` stops a started sign-in.

**Calling a tool.** `router-acp mcp-call <server> <tool> [--args <json object>]
[--project <dir>] [--url <url>] [--timeout-ms 20000]` makes one tool call on a
project server with the router's own sign-in. It sends `initialize`,
`notifications/initialized` and `tools/call` over streamable HTTP, reads JSON or
SSE replies, and carries the `Mcp-Session-Id`. A refused bearer gets one forced
refresh and one retry. It prints the tool's `result` object as JSON on stdout.
Exit status: `0` success; `1` usage or other error; `2` not signed in or
reconnect needed (stderr names the state); `3` transient failure (network, token
endpoint, 5xx, timeout); `4` the tool returned `isError: true` (its result is
still printed). A host that must not hold a token calls the tool this way
instead of reading the credential store. Errors name HTTP statuses and OAuth
codes only. `--config <router.yaml>` lets the call use the configuration's
credential helper (below).

**A host-supplied credential.** A host that holds its own credential for a
server, such as a machine token for an unattended box, names a helper in
router.yaml:

```yaml
mcp_credential_command:
  command: /path/to/helper
  args: []
  timeout_ms: 5000   # default
  servers: [kory]    # default: every brokered server
```

When the router has no usable sign-in for a project server, it runs the helper
with `{"name", "url", "resource"}` on stdin. The helper prints
`{"token": "<bearer>", "expiresAt": <epoch ms, optional>}` to supply a bearer,
or exits non-zero to decline. A timeout or crash counts as a decline. The
router keeps a supplied token in memory only, until a minute before
`expiresAt` (five minutes without one), and asks again after a decline a
minute later. A token the upstream refuses is dropped and the helper is asked
once more. The router's own sign-in always wins. Every server the helper
covers (`servers`, or all brokered servers when omitted) reaches sessions even
without a sign-in: a call the helper declines is answered with the sign-in
message. So list only the servers the helper can supply; the others reach
sessions only once the router is signed in. `mcp-status --config <router.yaml>`
reports a helper-served server as `signed-in` with the label
`provided credential`.

A helper may also answer `"denyTools": ["mail_*", "compose_brief"]` (exact
names, or a prefix ending in `*`): tools its credential may not call, such as
tools that act as a specific person. The router answers such a call itself
with a tool error naming the sign-in, and never sends it upstream. The
router's own sign-in is never restricted.

**Tool results in the session.** Some adapters report a finished MCP tool call
to the client with no output. Each session gets its own broker address, so the
router knows which session a result belongs to; it keeps each result briefly
(two minutes, twenty per session) and writes it into a completed tool-call
update that arrives empty. It matches the update's title (`tool`,
`server__tool`, or `mcp__server__tool`) and never replaces output the agent
reported. Delegate workers' results are not filled.

**Hosts that own the redirect** (a remote box whose browser is elsewhere) use
the two-step form: `mcp-login <name> --redirect-uri <public callback>` prints
`{url, expiresAt}` and keeps the pending flow (0600, ten minutes), and
`mcp-login <name> --callback-url <the URL the browser landed on>` completes it
and prints the server's status as JSON.

**Security model.** Sessions never receive an upstream token: a copied access
token dies with its lifetime while the session keeps sending it, and an agent
that can read its own environment could carry it elsewhere. The process secret
is good only against the loopback proxy of one router process, which sends the
token only to URLs read from project files. Tokens and response bodies are
never logged, printed or put in an error message; errors name HTTP statuses and
OAuth error codes only.

## Configuration reference

See [`examples/router-full.yaml`](examples/router-full.yaml) for a complete annotated example, or [`examples/router-preferred.yaml`](examples/router-preferred.yaml) for a real four-agent (Claude/Codex/Grok/Kimi) starting config; `- name: gemini` adds Gemini from its preset.

> **Migration note.** The `orchestration:` block was removed. A config that still has one fails to load with: "`orchestration` was removed: auto-orchestration is superseded by the `planner` router (`router: planner`, ROUTERS.md). Delete the `orchestration:` block." Delete the block; for plan-then-implement routing use [`router: planner`](ROUTERS.md#planner--two-phase-routing-plan--implement).

### Routing & classification

| Key | Default | Meaning |
| --- | --- | --- |
| `router` | `auto` | Default strategy: `auto`, `pareto-code`, `escalation`, `static`. |
| `state_file` | `~/.local/state/router-acp/sessions.db` | SQLite database. `sessions` records pins, lineage, token/context totals, and per-request aggregate cost/count. `session_log` records ACP and proxy events. `llm_requests` records each attributed provider request's model, policy event, latency, exact/cache tokens, and cost. `tool_calls` plus `active_tool_calls` expose tool/model lifecycle. A legacy `sessions.json` beside it is imported once. |
| `history` | `30d` | How long to keep sessions before auto-pruning (with their rows in every table). Duration string: `30d`, `12h`, `90m`, `3600s`, or a bare number of days. Pruned by the background maintenance worker (see [State DB maintenance](#state-db-maintenance)). |
| `score_table` | built-in | Path to a score file whose quality numbers override the shipped ones (agents still inherit their models from `data/providers/<name>.yaml`). |
| `model_catalog.refresh` | Check kory-cli main daily for model metadata. Defaults to `true`. |
| `disclosure` | `chunk` | `chunk` = visible status line before the first response; `meta` = attach route details under `_meta.router_acp` on the first forwarded update. |
| `probe_timeout_ms` | `120000` | Timeout for downstream initialize/probe/session-open calls. |
| `mcp_credential_command` | unset | Host helper that supplies a bearer for a project MCP server the router has no sign-in for (see Project MCP servers). |
| `decision_evidence` | unset | `gateways` (exact MCP URLs) and `meta_key` (`<namespace>/<name>`): a `put_decision`, `supersede_decision`, `resolve_conflict`, `link_work` or `link_anchor` call through the MCP broker to one of the gateways carries the session's person events under `params._meta[meta_key]`, and session-sent `_meta` in that namespace is stripped from every brokered request. Unset attaches and strips nothing. See `AGENTS.md`. |
| `agent_networks` | `[]` | Kory Source instances whose agent network sessions join. Each entry: `server` (the project `.mcp.json` server with the agent-network tools), `repositories` (`owner/name` globs matched against `origin`), optional `stream_url` (default: the server's `/mcp` + `/agent-stream`), `stream_token_tool` (a tool answering `{token, stream_url?}`; without it the stream carries the server's own bearer, only on the server's origin), `pr_command` (argv printing the branch's PR number; run again when the branch changes and once a minute while it does not) and `workstation` (default: host name). A loaded session in a participating checkout, and each of its delegates (its own address, `parent_session` naming the parent's), registers its title, repository, workstation, ticket and PR, each cut to 300 characters (the owner comes from the token), keeps one receive stream with bounded reconnects (polling `receive_agent_messages` while the stream is down), takes each message as `send-input` (`queue` at the next idle boundary, `interrupt` at once; applied once per message id), and closes its registration with the session. `send-input --to-agent <address>` sends to another agent; `--status --id <message_id>` reads its delivery status. A checkout without a network, or an unreachable Source, runs as before. |
| `effort.default` | unset | Reasoning effort (`low` … `max`) used for primary sessions instead of the automatic class/complexity recommendation when nobody asked explicitly (the `router.effort` option or `[router: effort=…]`). See [Reasoning effort](#task-classification). |
| `effort.max_automatic` | unset | Ceiling on any effort the router picks by itself (automatic or `effort.default`). Explicit requests are never capped. `effort.default` above `effort.max_automatic` is a config error. |
| `classifier.backend` | `heuristic` | `heuristic` or `local-model`. |
| `classifier.local_model` | – | e.g. `ollama:qwen3:4b` (or `ollama@host:port:model`); temperature 0, JSON output. Falls back to the heuristic on timeout/parse failure/unavailable runtime. Never uses the seat-backed ACP agents. |
| `classifier.timeout_ms` | `1500` | Local-model call timeout. |
| `classifier.rules_file` | built-in | Path to a classifier rules YAML. |
| `pre_classifier.enabled` | `false` | Replace the heuristic with one authoritative LLM evaluation per session (task class/complexity, planner phase, host `dimensions`). A total miss across every eligible evaluator falls back to the static keyword classifier (confidence 0) so session start is not hard-blocked. |
| `pre_classifier.evaluator` | `*haiku*`, `*mini*`, `*flash*` | Preferred cheap-seat globs for the evaluator, in order; widens to any available model if none are eligible. |
| `pre_classifier.stall_timeout_ms` | `90000` | Max time the evaluator may go with **no streamed progress** before it's treated as a failure and the router tries the next evaluator. Bounds silence, not total run time, so a slow-but-streaming model is still allowed to finish. (`timeout_ms` is a deprecated, ignored field kept only so old configs still load.) |
| `pre_classifier.disclose` | `true` | Emit `router-acp · pre-class …` disclosure lines. |
| `pre_classifier.dimensions[]` | `[]` | Host-registered extra decisions returned by the same evaluation: `id`, `description` (evaluator instruction), `min_confidence` (default `0.70`), `act_when` (`{warranted: true}` or `{field, equals}`), `inject_prompt` (text injected into the turn when the dimension acts). |
| `pre_classifier.evaluator_cwd` | unset | Working directory for the evaluator's throwaway session, replacing the classified session's own cwd (and dropping `additional_directories`) — avoids paying a full project-context load to classify a prompt the project has no bearing on. Unset keeps classifying from the session's own cwd. |

### Availability, cordons & headroom

| Key | Default | Meaning |
| --- | --- | --- |
| `headroom.window_secs` | `18000` | Sliding-window length (5 h). |
| `headroom.quarantine_failures` | `3` | Pre-prompt failures in the window before quarantine. |
| `headroom.quarantine_cooloff_secs` | `600` | Quarantine cool-off. |
| `headroom.cordon_default_secs` | `900` | Cordon length for a rate/usage-limited agent when the error carries no parseable reset time. |
| `cordon.enabled` | `true` | Master switch for proactive usage-cap cordons (inert unless an agent has a `usage_source`). Also gates the usage polling that feeds `availability_preference`. |
| `cordon.poll_secs` | `300` | Usage poll interval / cache TTL. |
| `cordon.min_refresh_secs` | `60` | Box-wide floor between upstream usage-endpoint fetches, enforced through a shared snapshot cache — every `router-acp` process on the box together makes at most one fetch per interval. |
| `availability_preference.enabled` | `true` | Plan-aware routing: effective quota headroom is the lower of local headroom and the candidate's seat budget (real dollars where estimable, else the reported plan fraction); effective preference scales the same way. Paid overage also incurs a difficulty-scaled surcharge. Off = local headroom plus static preference, hints ignored. |
| `availability_preference.cost_aversion` | `0.1` | Paid-overage surcharge coefficient. Utility subtracts `cost_aversion × (1 - task complexity)`; `0` means the user is perfectly willing to pay. Accepts the legacy alias `overage_penalty`. |
| `availability_preference.hint_ttl_secs` | `600` | How long a client `router-acp/availability_hint` outranks the router's own poll (per agent). |
| `availability_preference.headroom_scale_dollars` | `200` | Remaining overage/credit budget, in dollars, at/above which that pool reads fully free. Free included-plan ranking always uses the plan *fraction*, never a dollar estimate (see [Headroom, quarantine, and availability-aware preference](#headroom-quarantine-and-availability-aware-preference)). |
| `availability_preference.overage_budget_weight` | `0.2` | Weight on the overage-dollar term while free plan still remains (`seat_budget = plan_headroom + overage_budget_weight × overage_signal`); used at full scale once plan is empty. |
| `agents[].accounts` | `[]` | Named instances with `name`, `env`, optional `priority` and `reserve_capacity`. Lower priority drains first; priorities are 1-based and default to list order (1, 2, …). Expand into `agent@account` agents with isolated authentication and usage. |
| `agents[].account_priority` | unset | Native priority for an expanded account. Lower numbers drain first within the adapter group, before strategy ranking. Explicit picks still respect cordons. |
| `agents[].account_disabled` / `accounts[].disabled` | `false` | Membership tombstone saved by `/login` deletion. Keeps the adapter template available to add another login while excluding deleted accounts from routing and usage. |
| `agents[].reserve_capacity.weekly` / `.session` | `0` | Percentage of each included-plan window kept unused, in [0,100]. Positive reserves cordon at `100 - reserve` even when paid overage is available, and require enabled cordoning plus a usage source. Account entries may override this block. |
| `agents[].usage_source` | – | Optional provider usage source for proactive cordons. The router credential manager reads canonical credentials and owns provider access. `{ type: anthropic-oauth }` polls `GET /api/oauth/usage`. `{ type: codex-rollout }` polls Codex through one `codex app-server` JSON-RPC round-trip (`account/rateLimits/read`, shared box-wide through a snapshot cache). Credits bypass a saturated window only when usable (`unlimited` or positive `balance`). |
| `agents[].auth_probe` | – | Optional advisory status check. Its result cannot prove logout or make an account unauthenticated. Timeouts, spawn failures, network errors, and unrecognized output are unknown and fail open. |
| `agents[].login_command` | native ACP `/login` | Optional native login configuration. The router credential manager owns the credential mutation and runtime-store setup. |
| `agents[].auth_probe.timeout_ms` | `2000` | Probe timeout. Exceeding it is unknown, not a failure. |
| `agents[].auth_probe.unauthenticated_patterns` | unset | Advisory output patterns only. They cannot prove logout or create an authentication cordon. |

### Failover & mid-session switching

| Key | Default | Meaning |
| --- | --- | --- |
| `failover.enabled` | `true` | Fail a pinned session over to the next best candidate on limit/outage (including hot continuation after partial text or tool output; never on client cancellation). |
| `failover.respawn_cooldown_secs` | `30` | Minimum interval between respawn attempts of a dead downstream process. |
| `failover.max_attempts` | `3` | Candidates tried per prompt (initial + failovers). |
| `failover.on_model_capacity` | `true` | When the provider reports the pinned model at capacity (Codex: `Selected model is at capacity. Please try a different model.`, as an error or as the whole reply), cordon that model for `capacity_cordon_secs` and fail over. A human-picked model moves to the eligible model nearest its quality for the rest of the session. `false` passes the reply through. |
| `failover.capacity_cordon_secs` | `900` | How long a model reported at capacity stays cordoned. |
| `failover.outage_cordon_secs` | `300` | How long a provider outage cordons the failed model on every account of its lineage. `0` keeps only the per-candidate quarantine. |
| `failover.max_wait_secs` | `1800` | When no other model can serve a failed turn, how long the prompt may stay open waiting for the old model's cordon to end before the turn fails. |
| `failover.pause` | `true` | Hold a turn while the network is gone or no candidate is routeable, and continue it when that ends: offline is measured with connection probes, nothing is cordoned for a lost network, the proxy holds and resends the failed request, and planner workers continue in their own sub-session. A capped seat spends no failover attempt; a dead local adapter or a refusal only a person can clear keeps the budget. The hold is published as `_meta.routerAcp.paused` (`{reason, label, since}`, null on resume) beside `busy`. `false` fails the turn once `max_wait_secs` cannot cover the wait. |
| `failover.connectivity_probes` | `[]` | `host:port` addresses that decide whether the network is gone (it is when none accepts a connection). Empty uses the configured providers. |
| `auto_upgrade.enabled` | `false` | Opt in to auto-switching a pinned session up to a more capable model when confidence drops. Off by default: a quality verdict should not re-pin a live session (explicit `[router: switch=…]`, skill routes, and cordon failover always work). |
| `auto_upgrade.confidence_threshold` | `0.55` | Upgrade when confidence (fraction of task capability demand met − struggle) falls below this. Higher = more eager; `0` ≈ never. |
| `demotion.after_quiet_turns` | `0` (disabled) | Steps an *elevated* pin (from a skill route, an escalation, or an auto-upgrade — never an explicit user pick) back down to the strongest cheaper candidate after this many consecutive turns with no struggle signal. `0` keeps an elevated pin for the rest of the session. |
| `skill_routing[]` | `[]` | Rules forcing a skill onto a model class: `pattern` (skill name, matched by a command or explicit invocation) → `candidates` (switch-target globs in preference order), plus optional `also_acceptable` (globs that are fine to stay pinned on but are never switch targets), `selection` (`best-quality` default, or `first-match`), and `terse_handoff` (a three-line handoff instead of a full summary). The pin is left alone if it matches either list; a switch only ever targets `candidates`. Mid-session it switches; pre-pin it steers routing unless an explicit UserPick (`[router: candidate=…]`, `model:` shorthand, `router.candidate`) is already set. `[router: skill=<pattern>]` is separate: it is stripped, looks the pattern up, pins that rule's selection order, and fails the call when the pattern is unknown or no candidate is available. It does not set UserPick. |
| `ticket_context[]` | `[]` | Ticket-loading rules: `prefix` (e.g. `ABC-`, matched at a word start + digits) → `command` (argv, `$TICKET` substituted, run without a shell) whose stdout is prepended to the prompt before routing. Pluggable across ticketing systems; fail-open. |
| `pinned_versions` | `{}` | Version pinning: `agent/model-id` → `default` or one of that model's `versions[].api_model`. Routing never sees it — the candidate keeps its id in every pool, directive, glob and state row — and the per-request proxy sends the pinned version on the wire, priced (`versions[].pricing`) and scored (the entry in its provider's `data/providers/<name>.yaml` whose `id` is the pinned model id) as that version. The routing disclosure adds a `pinned version <api_model>` note. A key that is not a declared model, or a version the model does not declare, fails the load. |
| — pin rejected by the provider | – | When the provider rejects the pinned model's `api_model` (HTTP 400/404 — a version gated behind a newer client, a retired id), the router does **not** fall back to whatever the downstream alias would have served: the session is attributed and priced as the pinned version, so serving a different one silently would be a lie. Instead the provider's error is returned to the adapter verbatim (its message is usually actionable), the session gets a notice, and the candidate is cordoned for `headroom.cordon_default_secs` with the provider's reason — so the picker shows it unavailable, automatic routing drops it, and the next turn routes elsewhere instead of paying the same failing round trip again. Rejections of a router-chosen **alternate** keep the original retry-unchanged recovery: there the pinned model is what the adapter asked for anyway. For a version whose provider-file entry says `system_turns: false` (Opus 4.6/4.7, Sonnet 4.6), the proxy folds Claude Code's mid-conversation `role: "system"` turns into user turns and drops the `mid-conversation-system` / `per-turn-control` beta tokens before sending, so the pinned version is never asked for a feature it lacks. A 400 that still rejects a **feature of the request** rather than the model (`… is not supported on this model`, a structured tool-addition turn the proxy cannot fold, `cache_control`) is relayed but does **not** cordon: the adapter re-sends without the feature and the pinned version serves that retry. |

The request-feature distinction also covers the provider's wording
`"thinking.type.disabled" is not supported for this model`. That response
does not remove the model from service. The error reaches the adapter unchanged;
the router does not enable thinking or change the selected model to hide it.
A corrected request can use the same pin. Missing-model and client-version
rejections still cordon the model.

### Delegation

| Key | Default | Meaning |
| --- | --- | --- |
| `delegation.enabled` | `true` | Offer `delegate_task` to pinned sessions. |
| `delegation.inject_prompt` | `false` | When the tools are actually attached to an ordinary primary session, inject one scoped instruction to use them for suitable bounded work. Re-injected after a model switch. |
| `delegation.mcp_catalogs` | `[]` | Host-defined catalog-to-capability policy for first-prompt and bounded-delegate MCP attachment. |
| `delegation.max_concurrent` | `3` | Concurrent delegated sub-sessions. |
| `delegation.socket_path` | temp dir | Unix socket the delegate helper connects back on. |
| `delegation.complexity_cap` | `0.6` | Ceiling on a delegated subtask's classified complexity, so a long, fully-specified brief doesn't misread as maximum difficulty and route every subtask to the priciest candidate. `1.0` disables it. |
| `delegation.candidate_hints` | `prefer` | `exact`: `hints.candidate` addresses any eligible candidate regardless of tier or agent and fails rather than substituting. See [Host-directed workers](#host-directed-workers). |
| `delegation.native_subagents` | `forbid` | `allow` removes the ban on provider-native subagent tools from the injected delegation directive. |
| `delegation.lifecycle_hook` | unset | `{ command, args, timeout_ms, max_continuations }` run with a JSON `delegate_start` / `delegate_turn_end` / `delegate_stop` / `parent_repinned` event on stdin; a failed start refuses the delegate, exit 2 at a turn end sends the worker back. See [Host-directed workers](#host-directed-workers). |
| `agents[].max_delegates` | unset | Concurrent delegates for this agent (each account seat separately), beside `delegation.max_concurrent`. |
| `agents[].plugins` | `true` | Codex adapters only. `false` writes `features.plugins = false` into every runtime's `config.toml`. With plugins on, a Codex process that finds the shared catalog cache stale downloads the whole remote plugin catalog at startup (about 69 MB in Codex 0.159), and the router starts one process per session. |
| `ROUTER_ACP_MCP_CATALOGS` (env) | unset | JSON seed for `delegate_mcp_catalogs` when no client connection can ever send the `router-acp/delegate_mcp_catalogs` notification. Fails open on absent/malformed content. |

### Per-request LLM proxy

| Key | Default | Meaning |
| --- | --- | --- |
| `llm_proxy.enabled` | `true` | Interpose configured adapters (every preset agent has its `agents[].llm_proxy`) and route each attributed provider inference request. With no proxied agent the proxy does not start. Bind/config failures leave ACP-turn routing active. |
| `llm_proxy.listen` | `127.0.0.1:0` | Loopback listener; port `0` selects a free port. Non-loopback addresses are rejected because provider credentials pass through it. |
| `llm_proxy.routine_streak` / `minimum_dwell_requests` / `verdict_ttl_requests` / `verdict_ttl_secs` | — | Deprecated and ignored; the per-request cost policy was removed. Accepted so old configs load, with a load-time warning. |
| `llm_proxy.context_window_fraction` | `0.9` | Maximum fraction of an alternate model's known context window that an estimated request may occupy. |
| `llm_proxy.max_request_bytes` / `max_capture_bytes` | `32 MiB` / `4 MiB` | Request buffering limit and head/tail response capture limit. Responses still stream in full. |
| `agents[].llm_proxy` | – | Adapter interposition: `protocol` (`anthropic` or `openai`), `base_url_env`, and the real `upstream_base_url`. |
| `agents[].llm_proxy.codex_chatgpt_provider` | `false` | For an OpenAI-protocol Codex agent, install a custom HTTP Responses provider so ChatGPT-authenticated Codex traffic traverses the proxy instead of bypassing it over WebSocket. |
| (Anthropic-protocol `agents[].llm_proxy`) | always on | Claude Code disables MCP tool search when `ANTHROPIC_BASE_URL` is not a first-party Anthropic host, eagerly loading every tool schema instead. This proxy forwards `tool_reference` blocks untouched, so `ENABLE_TOOL_SEARCH=true` is set on every anthropic-protocol target unless the process env already sets it explicitly. |

### Strategy-specific knobs

| Key | Default | Meaning |
| --- | --- | --- |
| `routers.static.candidate` | – | `agent/model` default for `static`. |
| `routers.static.allow_fallback` | `false` | Fall back in config order if the static candidate is unavailable. |
| `routers.auto.cost_quality_tradeoff` | `7` | `0` = pure quality, `10` = cheapest survivor; OpenRouter-parity scale and default. |
| `routers.auto.complexity_floor` | `0.7` | Above this classified complexity, candidates below the 75th-percentile quality for the task class are dropped before scoring. |
| `routers.auto.complexity_scales_tradeoff` | `true` | Scale the tradeoff by `1 − complexity`: cost matters for trivial prompts, quality dominates hard ones. |
| `routers.auto.min_cost_weight` | `0.15` | Floor on the cost weight after complexity scaling, so a complexity-1.0 classification can't zero the cost term entirely and send every prompt to the priciest candidate. `0` restores that legacy behavior. |
| `routers.auto.apex_complexity` | `0.9` | At/above this classified complexity, ranking goes pure quality (tradeoff forced to 0, demand cap bypassed) regardless of the configured tradeoff. |
| `routers.auto.allowed_candidates` | `["*"]` | Glob allowlist, e.g. `["claude/*"]`. |
| `routers.pareto-code.min_coding_score` | high tier | Maps to a router-acp coding tier (≥0.66 high, ≥0.33 medium, else low). |
| `routers.escalation.escalation_path` | `ladder` | `ladder` (next tier up) or `leap` (straight to the strongest) on each escalation. |
| `routers.escalation.initial_router` | *(none)* | Delegate the *starting* candidate to another router (`auto`/`pareto-code`/`static`) instead of the cheapest; escalation still applies from there. Cannot be `escalation`. |
| `routers.escalation.escalate_before_side_effects` | `true` | Escalate mid-turn while still investigating (before any output/edit); `false` = post-turn only. |
| `routers.escalation.escalate_after_reads` | `6` | Mid-turn read-volume trigger; investigation events (incl. read-only shell/MCP) before a side effect (`0` = off). |
| `routers.escalation.escalate_after_tool_calls` | `30` | Mid-turn "grinding" trigger: total tool calls in one turn without finishing (robust to edit/Bash-heavy work; `0` = off). |
| `routers.escalation.escalate_after_tool_failures` | `3` | Post-turn: failed tool calls in a turn before escalating (`0` = off). |
| `routers.escalation.escalate_on_max_tokens` / `escalate_on_refusal` | `true` | Post-turn escalation on a max-tokens / refusal stop. |
| `routers.escalation.min_start_score` | `0` | Optional class-quality floor on the *starting* candidate. |
| `routers.escalation.max_escalations` | `3` | Hard cap on escalations per session. |

### Agents & models

**Providers and models.** `data/providers/<name>.yaml` defines each provider router-acp supports
(`claude`, `codex`, `grok`, `kimi`, `gemini`): its default agent settings (command, model selection, usage source,
LLM-proxy upstream, mode map, auth probe, lineage, budget) and every model it supports, grouped by family
and listed by version. Each model is its exact provider API id (never an alias) with its display name,
cost rank, pricing, wire capabilities, its own published benchmark evidence and the quality computed from
that evidence alone. It is the one source of truth for model definitions.

Gemini defaults to `interactive_only: true`. User-directed ACP sessions can use it and
delegate to eligible providers. The router excludes it from delegate workers, pre-classification,
and planner coordinators. The same rule applies when a host marks an ACP session as a worker
using `_meta.router_acp.session_role: "worker"`. For deployments with credentials and terms
that permit external orchestration, set `providers.gemini.interactive_only: false` in the
router config. Existing `providers.antigravity` settings still load. If both
provider keys appear, Gemini settings take precedence and the old key fills
missing fields. Existing `antigravity@<account>` names keep their credential
directories and still resolve in saved sessions and model references.

A router config changes those defaults in `providers:`, a map merged over them: mappings merge, lists and
scalars replace, and its `models:` merge over the catalog by `id` (overriding a model's fields, or adding
a model the catalog lacks). `agents:` lists the accounts: each inherits its provider's effective
settings, and a config that omits `agents:` runs one agent per provider. An agent's provider comes from
`provider:`, from its name (`claude`, `claude@<id>`), or from its usage source. Bare program names
resolve through `PATH`.

```yaml
providers:
  claude:
    command:
      command: npx
      args: ["-y", "@agentclientprotocol/claude-agent-acp"]
    preference: 0.1
```

**Model shorthand.** Anywhere a model is named (`routers.static.candidate`, `router.candidate`,
`[router: candidate=…]`, `model:` prompt prefixes, `pinned_versions`), `claude/haiku` or `haiku` names the
family: the version `pinned_versions` pins for it (`claude/haiku: claude-haiku-4-5`), else its newest. Only
that version of a family is chosen automatically; an older one stays selectable by its exact id. A model
with no evidence of its own is unscored and chosen only by an explicit pick. An account seat `<provider>@<id>` also implies its directory,
`~/.config/router-acp/accounts/<name>`, through the provider's directory variable (`CLAUDE_CONFIG_DIR`,
`CODEX_HOME`, `GROK_HOME`). An entry that sets its own `command` without `provider:` stays exactly as
written. So a complete seat can be just:

```yaml
agents:
- name: claude@07460b494a7f4c0b9474e2957345695f
  account_priority: 1
- name: codex@d16ac4a2639a4d9aa6ed0038ffd9c271
```

Presets apply when the file loads and are never written back. Logins and seat adoption add only what a
new seat changes. `router-acp config-minimize --config <file>` prints any configuration reduced to
what differs from the presets and section defaults. It works on the raw file, so `${VAR}` references
stay unexpanded. It refuses unless the result resolves identically, and names the differing paths when
it would not.

| Key | Default | Meaning |
| --- | --- | --- |
| `agents[].name` | – | Unique, no `/`. Candidate ids are `name/model-id`. |
| `agents[].command` | – | `type: stdio` command/args/env for the adapter. `$VAR` and `${VAR}` in the whole file interpolate from the launching process's environment (unknown names are left intact). |
| `agents[].model_selection.type` | – | `config-option`: one process per agent; the router discovers the `category: model` select option at probe time and applies `session/set_config_option` per session. `spawn-config`: one process per model, built from `process_template` (with `${model_id}` substitution); no universal `-m` flag is assumed. |
| `agents[].budget_prompts_5h` | `400` | Headroom normalization budget. |
| `providers.<name>` | – | Changes to router-acp's defaults for that provider (`data/providers/<name>.yaml`), merged over them for every agent of it; a name router-acp does not ship defines a provider of its own. |
| `agents[].models[]` | catalog | Merged over the provider's catalog by `id`: an entry overrides a model's fields or adds one. `id` (the provider's model id; for `config-option` a model with no selector row of its own opens on its family's row, and one with neither is flagged missing), optional `family` and `version` (only the newest version of a family is chosen automatically), `display_name`, `api_model` (provider model id when `id` is a selector alias; defaults to `id`, and the model is scored as it), `versions`, `cost_rank` (1 = cheapest/least scarce), and optional `pricing`. |
| — automatic eligibility | derived | Not configurable. A model is left out of every **automatic** selection pool (the `auto`/`pareto-code` strategies, escalation and demotion targets, pre-classifier evaluators, skill routes, failover, delegate scoping, and per-request proxy routing) when a newer version of its family is declared, unless `pinned_versions` keeps it, or when its catalog entry is unscored. It stays advertised in `router.candidate` (flagged `auto_eligible: false` in the option's `_meta.router_acp`) and selectable by name. |
| `agents[].models[].versions` | `[]` | Older provider versions `pinned_versions` may select: each `{ api_model, pricing? }`. `api_model` must be unique and differ from the model's current one. |
| `agents[].models[].pricing` | – | API-equivalent USD per Mtok: `input_per_mtok`, `output_per_mtok`, and optional `cache_read_per_mtok`/`cache_write_per_mtok` (default to `0.1×`/`1.25×` the input rate when unset). Prices every attributed request and drives the LLM-proxy cache-reprime gate. |
| `agents[].mode_map` | `{}` | Translate client-requested session mode ids to this agent's ids (e.g. goose's `auto` -> claude's `bypassPermissions`). When `pre_classifier.enabled`, an evaluator that advertises session modes requires an explicit tool-safe `preclass` entry whose target it advertises; it is applied before the classifier prompt. Mode-less adapters run the evaluator without `session/set_mode`; a tool call from those adapters is cancelled but not cordoned, and routing falls back to the static classifier. |
| `agents[].lineage` | agent name | Model-company tag (e.g. `anthropic`, `openai`). Account seats (`agents[].accounts`) share their base agent's lineage, and `lifecycle_hook` delegate events report it as `lineage`. Two agents backed by the same vendor should declare the same `lineage`. |
| `agents[].preference` | `0` | Additive utility tie-break for this agent (`auto`) and within-tier tie-break (`pareto-code`). Keep small, e.g. `0.05`. Scaled dynamically by seat availability unless `availability_preference.enabled: false`. |

## Session modes

Some clients (goose) send `session/set_mode` right after `session/new`, before the first prompt exists. The router accepts and **defers** the mode, applying it to the downstream session at pin time: the agent's `mode_map` translation wins, then an exact id match against the modes the downstream advertised; with no equivalent the mode is skipped with a warning and the downstream stays in its default mode. Post-pin mode changes relay with the same translation, and are likewise lenient when no equivalent exists. Delegated sessions explicitly apply the candidate's `auto` mapping because there is no separate upstream client to send them a mode request.

Pre-classifier sessions are intentionally different: an adapter that advertises session modes requires an explicit `mode_map.preclass` target (for example `preclass: plan` for Claude or `preclass: read-only` for Codex), and the target must be advertised by that adapter. The router never reuses `auto` or guesses `chat`; an adapter with modes but without that safe mapping is skipped before it receives the user or classifier prompt. An adapter that advertises no modes (such as Grok) has no mode gate to arm and runs without `session/set_mode`. Any evaluator tool call or downstream callback is cancelled. A mode-advertising evaluator is then cordoned and the next evaluator is tried; a mode-less evaluator is not cordoned, and if nothing else classifies, routing falls back to the static keyword classifier so the session can still start.

## First-run authentication

`src/credentials.rs` is the canonical credential authority for Claude, Codex,
Grok, Kimi, and Antigravity. It owns login, refresh, repair, removal, generation, and
per-credential OS locking. The lock covers only login, automatic repair, and
removal. It never covers a session or model turn. Adapter runtime stores are
private and access-only.

Antigravity is the exception to access-only. The router never refreshes its
login, because Google's token endpoint needs agy's own client secret. Each
runtime instead gets a private copy of the whole token file, refresh token
included, and agy renews that copy itself. Google does not rotate the refresh
token, so concurrent runtimes cannot invalidate each other. Antigravity
reports no usage meter.

On macOS agy keeps its sign-in in the login Keychain, which no other machine
can read. The router runs an Antigravity login (only the login) with `HOME`
set to an empty private directory, so `/usr/bin/security` finds no default
keychain and agy writes its token file instead. That file is what the router
publishes to the account directory, so a login made on a Mac also works on
Linux machines that share the configuration. Sessions keep the real `HOME`,
so the commands they run (git, gh) keep their own Keychain logins.

For managed Claude accounts with the LLM proxy enabled, every proxied request
reads the current canonical access token. Expiring tokens refresh through the
same credential lock. A token that is still unexpired is sent when that refresh
is temporarily unknown. An HTTP 401 reuses a sibling's completed refresh or
requests repair, then retries that HTTP request once before streaming a reply.
It does not restart the adapter or replay completed tools. A second 401 does
not prove logout or model unavailability. Missing credentials never fall back
to the adapter's launch token. Without the proxy, adapter authentication errors
continue to use the session repair path.

Grok uses `GROK_HOME` when set, with `HOME/.grok` as its legacy fallback.
Symlinked stores retain their canonical identity for locking and shared-account
removal protection. Native login writes that store without changing the
configured HOME. Each adapter gets a private GROK_HOME and an access-only token
hook, including when the canonical directory has a different basename.

```mermaid
flowchart TD
    E[Session reports an authentication error] --> L[Acquire this credential's shared lock]
    L --> G{Has its generation changed?}
    G -->|Yes| R[Reuse the completed repair]
    G -->|No| F[Refresh the current credential]
    F -->|Success| A[Publish tokens and keep the account eligible]
    F -->|Network or unknown failure| U[Keep status unknown and retryable]
    F -->|Definitive refresh rejection| C[Cordon this account and request sign-in]
```

Use `/login` in a router session to choose a provider and complete browser
authentication. Account management remains available even when no account can
serve a model turn. Managed providers reject downstream `authenticate` requests
and direct users to this single login flow.

An adapter authentication error requests credential repair before the router
marks an account auth-pending. A definitive refresh rejection for the current
credential generation removes that account from routing. Unknown failures stay
retryable. Successful login restores the account and hands existing sessions
back to its replacement adapter. Other accounts continue concurrently.

Do not launch a provider CLI against canonical credentials outside the router.

## Session lifecycle

`session/list`, `session/load`, `session/resume`, `session/delete`, and `session/close` are router capabilities. They do not depend on provider lifecycle support:

- `session/new` saves the router id and configuration before the first prompt. `_meta.router_acp.continue_from` snapshots another router conversation into the new id. The new id keeps the source's human choices (strategy, a user-picked model, effort, version, exclusions, coordinator role) and drops what the source's own work derived (planner phase, pre-class verdict, skill elevation, an automatically chosen model, escalation counters), so its first turn routes the new request afresh. Resuming the same id keeps everything.
- Every user content block and downstream update is stored in SQLite without a row or character cap.
- `load` and `resume` require a known router id. They restore routing settings and open a fresh private adapter runtime. The incoming agent receives the router session id, SQLite database path, and a runnable history lookup command, then retrieves the records it needs itself. Provider-local session files are optional.
- `load` also replays saved ACP updates to the client. `resume` restores model context without duplicating a host's existing UI transcript.
- `list` reads router SQLite. `close` ends the live adapter but retains the conversation. `delete` removes the router conversation.
- Unknown ids fail. SQLite write failures fail the ACP operation rather than creating an unresumable conversation.

Planner Resume also restores the durable phase, coordinator role, and assignments.
Adopted unfinished assignments require scope/source reconciliation before dispatch.
That fence applies to each affected assignment: independent capacity checks and
release reminders continue under the normal ownership and dependency gates.
An allocator can return its persisted `completion_contract_version`. On refresh of
the same recorded workspace and lease, version 2 recovers an omitted native field
and preserves the prior assignment in reconciliation history. Explicit versions,
new allocations and different leases cannot be migrated this way. The allocation
request advertises `completion_contract_recovery: true` so hosts do not enable this
recovery for older routers that ignore the receipt. Ordinary readmission and
reconciliation still cannot change the admitted version.
Finished and integrated assignments can be reopened for a bounded correction under
their existing contract, including legacy records with an omitted version. This
requires the same plan and guide, an ended attempt, changed scope, durable evidence
and a source revision carried by the workspace. Prior completion and frozen release
receipts remain historical; the corrected artifact needs fresh review and completion.
Managed background operations report each completion independently. A long-running
fold or watcher cannot hold a later finished admission check's result; remaining
operations stay owned across that continuation and automatic router wakes. A failed
terminal wait or output RPC also retains ownership: the error is reported, and a
subsequent turn collects the existing operations without restarting or killing them.
Execution receipts exposed in status and ordinary parent prompts, including
restored sessions, model switches and wakes, include the admitted human input's
identity and typed scope, current run state and revision beside the historical
checkpoint. They do not depend on the bounded conversation digest. Withdrawn or
agent-origin inputs cannot supply that provenance. A resumed run remains
distinguishable from its earlier shutdown without replaying the expanded workflow,
changing role dispatch, overriding later restrictions or treating a continuation
as new operator authorization. Existing action refusals and release gates remain
in force.
An explicit repository `plan` or `implement` invocation also carries that
entrypoint's current contract alongside the selected parent role, including its
duties and restrictive scope. Identical source and content are delivered once per command;
the implementation receipt retains source and content identity for worker
assignments. Parent and worker roles still determine which duties each performs.
Uninvoked repository skills and agent-origin command claims grant no scope, and
ordinary follow-up turns do not replay the entrypoint body.
Audit freshness starts when the host answers, so time spent collecting observations
or recovering workers before the audit does not immediately expire a pending CI wait.
The answer preserves the scheduling clock but is never dated before the current response time.
Recovery prompts use the repository's
exact CI handoff instead of asking workers to poll within a turn; failed, changed,
missing or genuinely stale observations retain normal recovery.
See [durable planner progress](docs/planner-throughput.md).
An `implement` command that overlaps a previous router's drain records a pending
handoff. The ordinary capacity cycle retries after owner exit before new work can
start; see [recovery details](docs/planner-capacity.md).
Restored effort preferences do not establish confirmed active effort.
Planner close pauses running work while retaining assignments and repository artifacts.
Planner delete refuses unfinished assignments, including their live attempts, pending inputs, wakes, and approval waits.
After reconciliation, deletion removes only that run's planner state and workspace claims.

Hosts own presentation state and queued UI actions. They must retain the router id and call these lifecycle methods. They must not synthesize an LLM recap or manage provider conversation files.

## Troubleshooting

**`initialize` fails with "zero routeable candidates".**
Every agent failed spawn/probe/model validation. Run `router-acp check-config --config …`, then `RUST_LOG=router_acp=debug` and read the per-target warnings (spawn failure, probe timeout, missing model option).

**A model shows "Missing from binary".**
The catalog decides which models exist, so a declared model is never dropped from `router.candidate`. It is flagged (`missing: true`, `available: false`, `unavailable_reason: "Missing from binary"` in the option's `_meta.router_acp`) only when the adapter's model selector offers no row for it and none for another version of its family. A flagged model is never chosen automatically and a pick of it is refused with that reason. A version the selector does not list by name opens on its family's row, and the per-request proxy sends its exact id; a provider that rejects that id cordons the candidate with the provider's reason. `RUST_LOG=router_acp=debug` prints the values the adapter offers.

**"model verification failed … silent no-op".**
The adapter accepted `session/set_config_option` but still reports another model as current. The router refuses to pin (the response is authoritative; no `config_option_update` notification is awaited). Usually this means the model id exists in the selector but the seat/plan doesn't allow it.

**"target … advertises no `category: model` select config option".**
The agent is configured with `model_selection: config-option` but the adapter exposes no model selector. Switch to `spawn-config` with a per-model process template, or declare exactly the adapter's default model.

**Notice: "routing directive ignored (session already pinned)".**
`router.strategy`/`router.candidate`/`prefer`/`exclude` only shape the *initial* routing decision, so they're ignored after the first prompt. A `candidate=` that names the model the session is already pinned to (same agent and model, any account seat) is a no-op and prints nothing. To change models mid-session use `[router: switch=agent/model]`, which summarizes the work and re-pins onto a fresh downstream — or open a new session.

**A `[router: …]` tag or `/plan` reached the model as text.**
A session whose model was set through the `router.candidate` option treats every prompt as data. Completion callers pin this way and send transcripts that quote tags, `model:` prefixes, skill names and slash commands; none of them re-routes the call, changes the planner phase, or opens a planner run. That pin never falls back to another model, even with `routers.static.allow_fallback: true`: a failed seat moves only to another account serving the same model, and with none left the turn fails with the pin's id. Pick the model with a `[router: candidate=…]` tag instead to keep prompt controls live.

**Candidate keeps being skipped.**
It may be quarantined after repeated pre-prompt failures (see `headroom.quarantine_*`), or its agent's headroom hit 0 after a rate-limit error; both recover with time. Check the disclosure line/`_meta.router_acp` for the note explaining tier or fallback decisions.

**Delegation tool never appears.**
The tool is only injected when delegation is enabled, more than one candidate is routeable, and a strictly cheaper candidate exists for the pinned parent.

**Measure ordinary delegation adoption.**
Each model-facing injection is recorded as a `delegation_directive` session-log event; actual use remains authoritative child rows in `sessions`. Summarize prompted sessions, adoption, native-subagent bypasses, and parent/delegate cost:

```sh
router-acp delegation-report --config router.yaml
```

## Integration matrix

Automated protocol tests cover a scripted mock downstream (see [Development](#development)). Manual matrix for real seats:

| Client | Downstream | Notes |
| --- | --- | --- |
| goose | claude-agent-acp | `router-acp serve` as a claude-acp-style provider command. |
| Zed | claude-agent-acp | `agent_servers` entry as above; model picker shows `router.candidate`. |
| goose / Zed | codex-acp | Use `spawn-config` with `CODEX_CONFIG` per model. |
| goose / Zed | grok (`@xai-official/grok`) | Native ACP: `command: grok`, `args: ["agent"]`, `spawn-config` template `["--model", "${model_id}", "stdio"]`. Auth via `grok login`; confirm ids with `grok models`. |
| goose / Zed | kimi (Moonshot `kimi-cli`) | Native ACP: `command: kimi`, no base args, `spawn-config` template `["--model", "${model_id}", "acp"]` (`--model` is a global flag, so it precedes `acp`). Auth via `kimi login` (browser OAuth, auto-configures model ids). |
| goose / Zed | gemini (Google `agy`) | Native ACP: `command: agy`, args `["acp", "--disable-telemetry"]`, `config-option` model and `thought_level` effort. The router appends `--gemini-dir <dir>` and sets `AGY_CLI_DISABLE_AUTO_UPDATE=1`. Auth via `agy acp --login` (Google URL, then paste the code or landing URL). |

When an adapter rejects a client's live `_session/steering` request as unsupported
(including Antigravity 1.5.20), the router cancels that session's current turn and
returns `outcome: declined`. Kory retains the message and sends it as the next
`session/prompt` in the same conversation. This prevents long-running turns from
holding follow-ups indefinitely. The interruption is disclosed, and the next
prompt explains that interrupted tools are not an operator refusal. Other sessions
and non-interrupting `send-input` delivery keep running normally.
| any | mixed Claude + Codex, auth-pending at startup | Authenticate via the namespaced method ids. |
| any | single-candidate config | Passthrough; startup logs "routing and delegation are inert". |

## Development

Contributor/agent context (architecture, SDK pitfalls, test infrastructure, invariants) lives in [`AGENTS.md`](AGENTS.md).

```sh
cargo test                 # unit + protocol tests (spawns mock-agent binaries)
cargo run --bin mock-agent # scripted ACP downstream used by the tests
```

The protocol tests drive the full router in-process against real `mock-agent` subprocesses: lazy pinning, model verification (including silent no-op detection), namespaced auth, capability filtering, fallback chains, crash handling, cancellation, delegation (including the 5-bug acceptance scenario with bounded concurrency and no recursive delegate injection), and the lifecycle roundtrip.

The shared protocol harness boxes each test callback before building the ACP
client. Keep that client stack non-generic so debug builds compile it once;
duplicating it per test exceeds macOS compact-unwind limits. Tests retain their
individual fixtures, assertions and router teardown. The harness does not grade
total test duration. Managed-terminal fixtures await the actual terminal wait
request and fail if the prompt ends before parking; a creation acknowledgment
alone is not readiness. Their steering regression holds creation across virtual
time advances before releasing it, without sleeping or measuring machine speed.
Contain a hung test process at the suite runner boundary; report interruption as
an incomplete run rather than attributing elapsed time to a protocol failure.

Two implementation notes for the curious:

- The router is a terminal ACP agent upstream plus N downstream ACP client connections — deliberately not the linear proxy-chain/conductor role.
- Transports are local replacements over the SDK's `Lines` component that flush after every line: the SDK's built-in `Stdio`/`AcpAgent` transports (agent-client-protocol 1.2.0) buffer writes without flushing, which deadlocks small JSON-RPC exchanges.
