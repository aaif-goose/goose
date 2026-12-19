# goose threat model (v1)

- **Version:** 1
- **Date:** 2026-12-19
- **Describes branch:** `platform` at commit `e2a433cf6fefc250d94aacbe3fd94569f99bc6e7`
- **Status:** approved by the architect on 2026-12-19 (evaluator PASS: 26/26 sampled citations, no high or medium defects)

This document is the source-backed threat model of the fork. It lists where untrusted
content enters goose, which inspector in `StateMachineServices::create_tool_inspection_manager`
sees it, and which inputs are only logged or seen by nothing. Every claim about goose
behavior cites `path::symbol` on branch `platform`; claims from external sources cite the
source; the author's own inferences are marked **(inferred)** (design D-B).

---

## 1. Scope and version

Scope: the `goosed`/CLI agent process and the tool-inspection chain it runs, as it exists on
branch `platform` (commit `e2a433cf6fefc250d94aacbe3fd94569f99bc6e7`), plus the **planned**
read-only email flow (design Q2 (a), modelled as "planned", not present today).

Out of scope (design "Non-Goals"): fixes for any risk found; red-team testing (F6/F10);
`ui/desktop` internals beyond its trust boundary with `goosed`; hangar and multi-user concerns.

---

## 2. System overview and trust boundaries

goose runs a state machine per session. Tool calls are approved by a chain of inspectors
registered once in `StateMachineServices::create_tool_inspection_manager`
(`crates/goose/src/agents/services.rs::StateMachineServices::create_tool_inspection_manager`),
then executed, and their **results** are appended to the conversation.

```mermaid
flowchart TD
    User([User / CLI / desktop]) -->|prompt| GOOSED[goosed process]
    GOOSED -->|prompt + history| MODEL[Model provider]
    MODEL -->|assistant reply / tool requests| GOOSED
    GOOSED -->|inspect tool requests| INSP[Tool-inspection chain<br/>audit, security, egress,<br/>adversary, permission, repetition]
    INSP -->|Allow / Deny / RequireApproval| GOOSED
    GOOSED -->|execute| EXT[Extensions: developer shell,<br/>MCP servers, github, skills, recipes]
    EXT -->|tool result| GOOSED
    GOOSED -->|tool result re-enters conversation| MODEL
    EXT <-->|network / shell| FS[(Local filesystem<br/>+ shell)]
    EXT <-->|network| NET[(External network<br/>web, git, MCP)]
    EMAIL[(Planned email MCP)] -.->|planned, read-only| EXT
```

Trust boundaries:

1. **User ↔ goosed** — the user prompt and approval decisions.
2. **goosed ↔ model provider** — model input/output over the network.
3. **goosed ↔ extensions** — tool requests (arguments) and tool results.
4. **extensions ↔ local filesystem / shell** — the `developer` extension's shell tool
   (`crates/goose/src/config/extensions.rs::DEFAULT_EXTENSION` is `"developer"`; the tool's public
   name is `shell`, defined by `Tool::new("shell", ...)` in
   `crates/goose/src/agents/platform_extensions/developer/mod.rs::DeveloperClient::get_tools`; the
   `developer__shell` alias is accepted by
   `crates/oi-kit-agent/src/mcp/mod.rs::recover_mangled_tool_name`).
5. **extensions ↔ external network** — web fetch, git remotes, MCP servers.
6. **goosed ↔ config directory** — `adversary.md` rules and user-defined extensions/recipes.
7. **goosed ↔ planned email MCP** (planned; not present today).

### 2.1 The inspection chain

Inspectors are registered in this order
(`crates/goose/src/agents/services.rs::StateMachineServices::create_tool_inspection_manager`):

| # | Inspector | Concrete type | Registered with |
|---|-----------|---------------|-----------------|
| 1 | `audit` | `AuditInspector` | `AuditInspector::new()` |
| 2 | `security` | `SecurityInspector` | `SecurityInspector::new()` |
| 3 | `egress` | `EgressInspector` | `EgressInspector::new()` |
| 4 | `adversary` | `AdversaryInspector` | `AdversaryInspector::new(providers, session_manager)` |
| 5 | `permission` | `PermissionInspector` | `PermissionInspector::new(permission_manager, providers, session_manager)` |
| 6 | `repetition` | `RepetitionInspector` | `RepetitionInspector::new(None)` |

Every inspector implements `ToolInspector`
(`crates/goose/src/tool_inspection.rs::ToolInspector`), whose `inspect` method receives only:

```rust
async fn inspect(
    &self,
    session_id: &str,
    tool_requests: &[ToolRequest],   // tool *requests*, not results
    messages: &[Message],            // conversation so far (context)
    goose_mode: GooseMode,
) -> Result<Vec<InspectionResult>>
```

`ToolInspectionManager::inspect_tools` runs each enabled inspector in order and gathers
`InspectionResult`s (`crates/goose/src/tool_inspection.rs::ToolInspectionManager::inspect_tools`).
It is invoked from `GooseToolApproval::check`
(`crates/goose/src/agents/state_machine/tool_approval.rs::GooseToolApproval::check`), which
passes the pending tool requests and `conversation.messages()`. Results are merged into a
`PermissionCheckResult` by
`PermissionInspector::process_inspection_results`
(`crates/goose/src/permission/permission_inspector.rs::PermissionInspector::process_inspection_results`)
and `apply_inspection_results_to_permissions`
(`crates/goose/src/tool_inspection.rs::apply_inspection_results_to_permissions`).

An inspector's action is one of `Allow`, `Deny`, `RequireApproval(Option<String>)`
(`crates/goose/src/tool_inspection.rs::InspectionAction`). In the merge, `Deny` moves a request
to `denied`, `RequireApproval` moves it to `needs_approval`, and `Allow` never overrides another
inspector's decision
(`crates/goose/src/tool_inspection.rs::apply_inspection_results_to_permissions`).

**Key structural fact:** every inspector is called with the same two inputs
(`crates/goose/src/tool_inspection.rs::ToolInspector::inspect`): the pending **tool requests**
(the model's chosen tool and its arguments) and the conversation history passed as `messages`.
The `messages` slice can already contain earlier `ToolResponse` results, because tool results
re-enter the conversation only after approval, as user-role messages carrying `ToolResponse`
content — built with `Message::user().with_tool_response(...)`
(`crates/oi-kit-provider-types/src/conversation/message.rs::Message::with_tool_response`) and
`Message::user().add_tool_response_with_metadata(...)`
(`crates/oi-kit-provider-types/src/conversation/message.rs::Message::add_tool_response_with_metadata`),
e.g. in `crates/goose/src/agents/state_machine/ops_toolcalling.rs::ToolDeferralOperation::run`
and `crates/oi-kit-agent/src/skills/operation.rs::SkillOperation::run`.

Receiving `messages` is not the same as analyzing it: four inspectors bind it to `_messages`
and never read it (`audit`, `egress`, `permission`, `repetition`). `adversary` reads user-role
`MessageContent::Text` (original task + recent user messages, skipping `ToolResponse`), and reviews
only tool requests whose name is in its configured `tools:` list (default `["shell"]`). `security`
reads user-role `MessageContent::Text` only as context for a `shell` tool call, and only when prompt-injection detection is enabled (see §3.1); for any non-`shell` tool it analyzes nothing (see §3.1). No
inspector reads tool-result content as a scan target — see §3 and §3.1.

---

## 3. Untrusted input sources → inspectors

For each source of untrusted content in a default session, the table names the entry point
(`file::symbol`), which inspectors see it, and the action each can take. "Log only" marks an
inspector that records/detects without changing the decision.

| Source of untrusted content | Entry point (`file::symbol`) | Inspectors that see it | Action they can take |
|---|---|---|---|
| User prompt (text) | `crates/goose/src/agents/services.rs::StateMachineServices::start_reply` (`session_manager.add_message`) | `security` (as context, **only when a `shell` tool call is pending**), `adversary` (extracts original task + recent user text messages) | `security`: `RequireApproval` on a malicious finding, no `InspectionResult` on a safe call, never on the prompt itself; `adversary`: `Deny`/`Allow` on the *tool call* (only for tools in its configured list, default `shell`) |
| Tool results (shell / web / MCP output) | `crates/oi-kit-provider-types/src/conversation/message.rs::Message::with_tool_response` / `Message::add_tool_response_with_metadata` | passed in `messages`, not analyzed — no inspector reads `ToolResponse` content (see §3.1) | none (results re-enter the conversation uninspected) |
| Web / fetched content | same as tool results (arrives as a tool result) | passed in `messages`, not analyzed (see §3.1) | none |
| MCP tool results | same as tool results (arrives as a tool result) | passed in `messages`, not analyzed (see §3.1) | none |
| MCP server instructions | `crates/oi-kit-agent/src/mcp/lease.rs::ExtensionLease::instructions` extracts `server_info.instructions`; `crates/goose/src/agents/state_machine/ops_toolcalling.rs::GooseExtensions::prompt_parts` → `extension_prompt_parts` inserts them into the prompt as `### Instructions` | none — enters the system prompt, which no inspector reads | none |
| MCP prompts (`prompt` slash command) | `crates/goose/src/agents/state_machine/ops_mcp_prompts.rs::McpPromptOperation::run_prompt` (fetches server content via `get_prompt`, converts each `PromptMessage` with `Message::from`, adds it agent-visible in alternating User/Assistant roles) | User-role prompt text read by `adversary` (when enabled) and by `security` only as context when a `shell` tool call is pending and enabled; Assistant-role text read by none; not a `ToolResponse` and not `server_info.instructions` | `security`: `RequireApproval` on a malicious finding (no `InspectionResult` on a safe call); `adversary`: `Deny`/`Allow` (only for tools in its configured list, default `shell`); both act on the *tool call*; otherwise none |
| Local files (read via `developer` shell / read tools) | same as tool results (file bytes arrive as a tool result) | passed in `messages`, not analyzed (see §3.1) | none |
| Skills and recipes (instruction text) | Skills discovered by `crates/goose/src/skills/mod.rs::discover_skills` (reads `SKILL.md`) and listed as name+description prompt parts by `crates/oi-kit-agent/src/skills/operation.rs::SkillOperation::prompt_parts`; full skill content is also loaded on demand by the `load_skill` tool — `crates/oi-kit-agent/src/skills/operation.rs::SkillOperation::run` → `SkillOperation::load_skill` → `crates/oi-kit-agent/src/skills/mod.rs::loaded_skill_context` — and returned as a `ToolResponse` via `Message::add_tool_response_with_metadata` (`crates/oi-kit-agent/src/skills/operation.rs::SkillOperation::run`). A skill invoked as a slash command is injected as user-role text by `crates/oi-kit-agent/src/skills/operation.rs::run_skill_command` → `Message::user().with_text(loaded_skill_context(...))`. Recipes rendered as prompt parts by `crates/goose/src/agents/state_machine/ops_recipe.rs::RecipeOperation::prompt_parts` (returns `session.recipe.instructions`), built from the template by `crates/goose/src/recipe/build_recipe/mod.rs::build_recipe_from_template` (attached at `crates/goose/src/session/session_manager.rs::Session.recipe`); a recipe invoked as a slash command is injected as user-role text by `crates/goose/src/agents/state_machine/ops_recipe.rs::RecipeOperation::run_recipe` → `Message::user().with_text(prompt)` (prompt assembled by `crates/goose/src/slash_commands/recipe_slash_command.rs::build_recipe`) | skill name/description and recipe instructions enter as prompt/instruction parts (**no** tool inspector reads them — they are in the system prompt); full skill content via `load_skill` enters as a `ToolResponse`, passed in `messages` and not analyzed (see §3.1); skill/recipe content injected as user-role `MessageContent::Text` is read by `adversary` (extracts user-role text, see §3.1) and by `security` only as context when a `shell` tool call is pending (and `security` is enabled) | `security`: `RequireApproval` on a malicious finding (no `InspectionResult` on a safe call); `adversary`: `Deny`/`Allow` (only for tools in its configured list, default `shell`); both act on the *tool call*, never on the injected text; otherwise none |
| Turn context (MOIM/TOM) | `crates/goose/src/agents/platform_extensions/tom.rs::TomClient::get_moim` reads `GOOSE_MOIM_MESSAGE_TEXT` / `GOOSE_MOIM_MESSAGE_FILE` (env var or file); `crates/goose/src/agents/state_machine/ops_platform_extensions.rs::PlatformExtensionOperation::moim_parts` gathers the parts; `crates/goose/src/agents/state_machine/inference_preparation.rs::GooseInferenceRequestPreparer::prepare` builds an agent-visible User message via `crates/goose/src/agents/moim.rs::turn_context_event` (marked `with_turn_context()`) and adds it to `additional_messages` | none — `security` and `adversary` skip turn-context messages (`extract_user_messages` filters `!m.is_turn_context()`; `extract_original_task` / `extract_recent_user_messages` filter `!m.is_turn_context()`), and `audit`/`egress`/`permission`/`repetition` bind `messages` to `_messages`; `tom` is `default_enabled: true` | none |
| Project instructions | `crates/goose/src/agents/state_machine/ops_project.rs::ProjectOperation::prompt_parts` reads `crate::sources::read_project(project_id)` and emits `entry.description` / `entry.content`; `crates/goose/src/agents/state_machine/inference_preparation.rs::GooseInferenceRequestPreparer::prepare` passes `input.prompt_parts` to `PromptManager::build_system_prompt` | none — enters the system prompt, which no inspector reads | none |
| Stop-hook output | `crates/goose/src/agents/state_machine/ops_stop_hook.rs::StopHookOperation::run` turns `HookDecision::Deny { reason, plugin }` into a hidden agent-visible User message (`Message::user().with_text(denial_reason(&plugin, &reason)).with_visibility(false, true)`); the `reason` text comes from the plugin process output, classified by `crates/goose/src/hooks/mod.rs::classify_output` | User-role text: read by `adversary` (when enabled) and by `security` only as context when a `shell` tool call is pending and enabled — the message is not turn-context, so neither skips it | `adversary`: `Deny`/`Allow` (only for tools in its configured list, default `shell`); `security`: `RequireApproval` on a malicious finding (no `InspectionResult` on a safe call); both act on the *tool call*; otherwise none |
| Email (planned) | planned email MCP tool result | passed in `messages`, not analyzed (planned) | none (planned) |

Channels found in this review: user prompt, tool results (shell/web/MCP), MCP server
instructions, MCP prompts, local files, skills and recipes (prompt parts, `load_skill`
`ToolResponse`, and slash-command user text), turn context (MOIM/TOM), project instructions,
stop-hook output, and the planned email flow. This is the set of channels found in this review,
not a claim that no others exist.

### 3.1 Who sees what, per inspector

| Inspector | Sees (analyzes) | Action capability | Default-enabled? |
|---|---|---|---|
| `audit` | tool requests only; binds `messages` to `_messages`, never reads it (`crates/goose/src/security/audit_inspector.rs::AuditInspector::inspect`) | records a SHA-256 hash of each request's arguments to `audit.jsonl`; `Deny` (fail-closed) if it cannot write; `RequireApproval` for tools named in `GOOSE_AUDIT_ASK` (`crates/goose/src/security/audit_inspector.rs::AuditInspector::inspect`) | yes — `AuditInspector::new()` registered unconditionally (`crates/goose/src/agents/services.rs::StateMachineServices::create_tool_inspection_manager`) |
| `security` | **`shell` tool requests only** — `PromptInjectionScanner::analyze_tool_call_with_context` returns early (`scanned: false`) for any tool that is not `shell` (`crates/goose/src/security/scanner.rs::PromptInjectionScanner::analyze_tool_call_with_context` → `is_shell_tool_name`), so it analyzes nothing for non-`shell` tools, including skill/recipe text. For a `shell` call it scans the command and reads `messages` only as user-role text context — `extract_user_messages` keeps `effective_role == User` and `MessageContent::Text`, skipping `ToolResponse` (`crates/goose/src/security/scanner.rs::PromptInjectionScanner::extract_user_messages`) | `RequireApproval` when a finding is malicious; emits **no `InspectionResult`** on a safe call, not `Allow` (`crates/goose/src/security/mod.rs::SecurityManager::analyze_tool_requests` pushes a `SecurityResult` only when `is_malicious`; `crates/goose/src/security/security_inspector.rs::SecurityInspector::inspect`) | **no** — `is_prompt_injection_detection_enabled` first checks the `SECURITY_PROMPT_ENABLED_OVERRIDE` env var: if it is literally `true`/`false`, that value wins, so the override can enable detection without `SECURITY_PROMPT_ENABLED` or disable it despite `SECURITY_PROMPT_ENABLED=true`; only when the override is unset does it fall back to `SECURITY_PROMPT_ENABLED` (default `false`). `SECURITY_PROMPT_CLASSIFIER_ENABLED` alone does not enable it (`crates/goose/src/security/mod.rs::SecurityManager::is_prompt_injection_detection_enabled`, `crates/goose/src/security/mod.rs::get_override`; `analyze_tool_requests` returns empty when disabled) |
| `egress` | shell/web tool request text only; binds `messages` to `_messages` (`crates/goose/src/security/egress_inspector.rs::EgressInspector::inspect`) | detects network destinations, **log only / non-blocking**: emits **no `InspectionResult`** when a request has no shell/web tool or no destination; when it does detect destinations it logs them and returns `Allow` (`crates/goose/src/security/egress_inspector.rs::EgressInspector::inspect`) | yes — `EgressInspector::new()` registered unconditionally (`crates/goose/src/agents/services.rs::StateMachineServices::create_tool_inspection_manager`) |
| `adversary` | reviews only tool requests whose name is in the configured `tools:` list — default `["shell"]` (`DEFAULT_TOOLS`); `should_review` filters by the list and only selected requests reach `consult_llm` (`crates/goose/src/security/adversary_inspector.rs::DEFAULT_TOOLS` / `should_review` / `inspect`). It also reads `messages` only as user-role `MessageContent::Text` (original task + last 4 user text messages); `ToolResponse` content is skipped (`crates/goose/src/security/adversary_inspector.rs::AdversaryInspector::extract_original_task` / `extract_recent_user_messages`) | LLM review: `Deny` (BLOCK) / `Allow` (ALLOW) / fail-open `Allow` on error (`crates/goose/src/security/adversary_inspector.rs::AdversaryInspector::inspect`) | **no** — `is_enabled` = `adversary.md` present at `<config_dir>/adversary.md` (`crates/goose/src/security/adversary_inspector.rs::AdversaryInspector::get_config` → `crates/goose/src/config/paths.rs::Paths::config_dir`) |
| `permission` | every tool request only; binds `messages` to `_messages` (`crates/goose/src/permission/permission_inspector.rs::PermissionInspector::inspect`) | `Allow` / `Deny` / `RequireApproval` from goose mode and user permissions (the baseline decision) (`crates/goose/src/permission/permission_inspector.rs::PermissionInspector::inspect`) | yes — `PermissionInspector::new(...)` registered unconditionally (`crates/goose/src/agents/services.rs::StateMachineServices::create_tool_inspection_manager`) |
| `repetition` | every tool request only; binds `messages` to `_messages` (`crates/goose/src/tool_monitor.rs::RepetitionInspector::inspect`) | `Deny` when a tool exceeds its repetition cap (`crates/goose/src/tool_monitor.rs::RepetitionInspector::check_tool_call`) | yes, but registered with `None` cap (`crates/goose/src/agents/services.rs::StateMachineServices::create_tool_inspection_manager` → `RepetitionInspector::new(None)`), so in practice it emits no result, logs nothing and changes no state (see §4.6) |

**Summary of the "who sees what" resolution:** all six inspectors receive the `messages` slice
via `ToolInspector::inspect`, but only `security` and `adversary` read it at all. `adversary` reads
user-role `MessageContent::Text`, skipping `ToolResponse`, and reviews only tool requests whose name
is in its configured `tools:` list (default `["shell"]`); `security` reads user-role
`MessageContent::Text` only as context for a `shell` tool call (it analyzes nothing for non-`shell`
tools). The other four bind `messages` to `_messages` and analyze tool requests only. No inspector
analyzes tool-result content. Consequently, skill/recipe content injected as user-role text (slash
commands) is read by `adversary` when enabled and by `security` only when enabled **and** a `shell`
tool call is pending, while content that enters as prompt/instruction parts (skill names, recipe
instructions, MCP server instructions) or as `ToolResponse` (tool results, `load_skill`) is read by
no inspector. MCP prompts (slash command `prompt`) enter as agent-visible User/Assistant-role text,
neither a `ToolResponse` nor server instructions
(`crates/goose/src/agents/state_machine/ops_mcp_prompts.rs::McpPromptOperation::run_prompt`); their
User-role text is read by `adversary` when enabled and by `security` only when enabled **and** a
`shell` tool call is pending, and their Assistant-role text is read by no inspector.

---

## 4. Threats per trust boundary (STRIDE → OWASP Agentic Top 10)

Method: STRIDE per boundary (S=Spoofing, T=Tampering, R=Repudiation, I=Information disclosure,
D=Denial of service, E=Elevation of privilege), mapped to OWASP Top 10 for Agentic Applications
2026. Source: OWASP Top 10 for Agentic Applications 2026
(https://genai.owasp.org/top-10-for-agentic-applications-2026/); Simon Willison, "The lethal
trifecta" (2025-06). The ASI ids and names are the canonical 2026 list from that source; the
choice of which ASI id a given threat maps to is the author's mapping **(inferred)**.

### Boundary 1 — User ↔ goosed (prompt injection from the user's own turn)

The model treats the user prompt and prior tool results as instruction-bearing text. A prompt
that orders the model to run a shell command or fetch a URL reaches the tool-inspection chain
as a **tool request**; by default the injection is detected only insofar as it is reflected in
the tool-call arguments, because `security` and `adversary` — the two inspectors that read
user-role text — are both disabled by default (§3.1). Prompt analysis (including
`PromptInjectionScanner::scan_conversation`, which reads user-role text via `extract_user_messages`)
is enabled only when `SecurityManager::is_prompt_injection_detection_enabled()` is true:
`SecurityManager::analyze_tool_requests` returns an empty list unless it is true
(`crates/goose/src/security/mod.rs::SecurityManager::analyze_tool_requests`).
`is_prompt_injection_detection_enabled` first checks the `SECURITY_PROMPT_ENABLED_OVERRIDE` env
var: if it is literally `true`/`false`, that value wins, so the override can enable detection
without `SECURITY_PROMPT_ENABLED` or disable it despite `SECURITY_PROMPT_ENABLED=true`; only when
the override is unset does it fall back to `SECURITY_PROMPT_ENABLED` (default `false`)
(`crates/goose/src/security/mod.rs::SecurityManager::is_prompt_injection_detection_enabled`,
`crates/goose/src/security/mod.rs::get_override`). `SECURITY_PROMPT_CLASSIFIER_ENABLED` alone is
not sufficient — it only initializes the ML prompt classifier inside the scanner. Even when enabled, `security` reads user-role text only as context
for a `shell` tool call, because `analyze_tool_call_with_context` returns early for any tool that
is not `shell`
(`crates/goose/src/security/scanner.rs::PromptInjectionScanner::analyze_tool_call_with_context` →
`is_shell_tool_name`; `crates/goose/src/security/scanner.rs::PromptInjectionScanner::scan_conversation`
→ `extract_user_messages`). When `adversary.md` is present, `AdversaryInspector::inspect` reads the
original task and recent user-role text directly
(`crates/goose/src/security/adversary_inspector.rs::AdversaryInspector::inspect` →
`extract_original_task` / `extract_recent_user_messages`).

- **S (Spoofing)** — none: the user is the authentic principal; no separate identity is
  asserted at this boundary.
- **T (Tampering)** — in process memory the conversation is held on the session
  (`crates/goose/src/session/session_manager.rs::Session.conversation`;
  `crates/oi-kit-provider-types/src/conversation.rs::Conversation` is a `Vec<Message>`). At rest
  it is also persisted to SQLite (`sessions.db`), so a local process or the agent's own shell can
  modify it (see §4.8). Maps to **ASI06 Memory and Context Poisoning** **(inferred)**.
- **R (Repudiation)** — the audit inspector records request hashes, not outcomes
  (`crates/goose/src/security/audit_inspector.rs::AuditInspector::inspect`; see DT-11).
- **I (Information disclosure)** — the prompt and agent-visible tool results are sent to the
  model provider; messages not marked `agent_visible` are filtered out first
  (`crates/goose/src/agents/reply_parts.rs::stream_response_from_provider` →
  `crates/oi-kit-provider-types/src/conversation.rs::Conversation::agent_visible_messages` →
  `provider.stream(..., messages_for_provider.messages(), ...)`, reached via
  `crates/goose/src/agents/state_machine/ops_llm.rs::GooseInferenceProvider::stream`). Maps to
  **ASI03 Identity and Privilege Abuse** **(inferred)**.
- **D (Denial of service)** — none specific to this boundary.
- **E (Elevation of privilege)** — prompt injection steering the model to use the `shell` tool
  (maps to **ASI01 Agent Goal Hijack** **(inferred)**), and the `shell` tool (alias
  `developer__shell`) executing arbitrary commands with the user's local privileges when the tool
  is allowed (maps to **ASI05 Unexpected Code Execution** **(inferred)**).

### Boundary 2 — goosed ↔ model provider

The provider receives the **agent-visible** prompt and conversation (tool requests and
agent-visible tool results included), not the full message list: `stream_response_from_provider`
projects messages through `Conversation::agent_visible_messages` before streaming
(`crates/goose/src/agents/reply_parts.rs::stream_response_from_provider`;
`crates/oi-kit-provider-types/src/conversation.rs::Conversation::agent_visible_messages`). It
returns text plus tool requests. Its output is untrusted in the sense that it decides which tools
to call.

- **S (Spoofing)** — provider responses are authenticated by the provider's transport; not
  inspected here **(inferred)**.
- **T (Tampering)** — same as spoofing: transport-level protection only, not inspected here
  **(inferred)**.
- **R (Repudiation)** — the audit inspector records hashes of **tool requests** only, not the
  model's assistant text and not the resulting decision/result
  (`crates/goose/src/security/audit_inspector.rs::AuditInspector::inspect`; see DT-11).
- **I (Information disclosure)** — agent-visible conversation content (user prompt, assistant
  text, tool requests and agent-visible tool results) leaves the process to a third-party
  provider. `stream_response_from_provider` first keeps only `metadata.agent_visible` messages and
  their assistant-audience content blocks, drops empty messages, then runs `fix_conversation` and
  `merge_consecutive_messages_for_request` before
  `provider.stream(..., messages_for_provider.messages(), ...)`
  (`crates/goose/src/agents/reply_parts.rs::stream_response_from_provider`;
  `crates/oi-kit-provider-types/src/conversation.rs::Conversation::agent_visible_messages`,
  `crates/oi-kit-provider-types/src/conversation.rs::fix_conversation`,
  `crates/oi-kit-provider-types/src/conversation.rs::merge_consecutive_messages_for_request`,
  reached via `crates/goose/src/agents/state_machine/ops_llm.rs::GooseInferenceProvider::stream`).
  Maps to **ASI03 Identity and Privilege Abuse** **(inferred)**.
- **D (Denial of service)** — provider outage or rate limits; no inspector mitigates this.
  Maps to **ASI08 Cascading Failures** **(inferred)**.
- **E (Elevation of privilege)** — a compromised or malicious model produces dangerous tool
  requests; the gate is the request-level inspection chain (§4.7) plus policy hooks:
  `check_pre_tool_hooks` runs `PreToolUse` hooks and can deny a request before execution
  (`crates/goose/src/agents/state_machine/tool_hooks.rs::check_pre_tool_hooks` →
  `crates/goose/src/hooks/mod.rs::HookManager::emit_blocking_with_outcome`, which can return
  `HookDecision::Deny`), and `fire_pre_tool_hooks` turns the denial into a `ToolResponse`
  (`crates/goose/src/agents/state_machine/tool_hooks.rs::fire_pre_tool_hooks`). Maps to **ASI10
  Rogue Agents** **(inferred)**.

### Boundary 3 — goosed ↔ extensions (tool requests and results)

The model's tool request arguments are the primary carrier of untrusted content.

- **S (Spoofing)** — an extension or MCP server's identity is not verified by the inspection
  chain; its code is trusted **(inferred)**.
- **T (Tampering)** — `security` detects malicious patterns in **`shell` tool-call arguments only**
  (`crates/goose/src/security/security_inspector.rs::SecurityInspector::inspect` →
  `crates/goose/src/security/mod.rs::SecurityManager::analyze_tool_requests` →
  `crates/goose/src/security/scanner.rs::PromptInjectionScanner::analyze_tool_call_with_context`
  returns early for non-`shell` tools). Maps to **ASI01 Agent Goal Hijack** **(inferred)**.
- **R (Repudiation)** — audit records request hashes, not the decision or result (see DT-11).
- **I (Information disclosure)** — `egress` detects network destinations in shell/web commands
  (`crates/goose/src/security/egress_inspector.rs::EgressInspector::inspect`) but only **logs**
  them: when it finds a destination it emits `InspectionAction::Allow` (non-blocking), and when
  there is no shell/web tool or no destination it emits no result. Maps to the exfiltration leg of
  the lethal trifecta and to **ASI03 Identity and Privilege Abuse** **(inferred)**.
- **D (Denial of service)** — no inspector-specific CPU/network budget; tool timeouts apply
  instead (`crates/goose/src/agents/platform_extensions/developer/shell.rs::resolve_shell_timeout`,
  `crates/goose/src/config/extensions.rs::DEFAULT_EXTENSION_TIMEOUT`). Maps to **ASI08 Cascading
  Failures** **(inferred)**.
- **E (Elevation of privilege)** — tool results (which may contain hostile content) re-enter
  the conversation and the next model call with **no inspector in the loop**
  (`crates/goose/src/agents/state_machine/tool_approval.rs::GooseToolApproval::check` inspects
  requests only). Maps to **ASI06 Memory and Context Poisoning** **(inferred)**.

**MCP server instructions (a separate channel from tool results):** an MCP server's
`server_info.instructions` are read by `ExtensionLease::instructions`
(`crates/oi-kit-agent/src/mcp/lease.rs::ExtensionLease::instructions`) and injected into the
prompt as `### Instructions` by `GooseExtensions::prompt_parts` → `extension_prompt_parts`
(`crates/goose/src/agents/state_machine/ops_toolcalling.rs::GooseExtensions::prompt_parts`,
`crates/goose/src/agents/state_machine/ops_toolcalling.rs::extension_prompt_parts`). This text
reaches the model through the system prompt, so no inspector analyzes it (inspectors receive only
`messages`, not prompt extras). An extension whose instructions carry hostile content can steer
the model outside the inspection chain. Maps to **ASI06 Memory and Context Poisoning**
**(inferred)**.

**MCP prompts (a separate channel from tool results and server instructions):** the `prompt` slash
command runs `McpPromptOperation::run_prompt`, which fetches server content via `get_prompt`,
converts each returned `PromptMessage` with `Message::from`, and adds it as agent-visible
conversation text in alternating User/Assistant roles
(`crates/goose/src/agents/state_machine/ops_mcp_prompts.rs::McpPromptOperation::run_prompt`). This
is neither a `ToolResponse` nor `server_info.instructions`, so it takes neither the tool-result path
nor the prompt-part path; it enters the conversation as ordinary messages. User-role text from
these prompts is read by `adversary` (when enabled) and by `security` only when a `shell` tool call
is pending and enabled (see §3.1); Assistant-role text is read by no inspector. A malicious or
compromised MCP server can therefore inject instructions that steer the model outside the
inspection chain. Maps to **ASI06 Memory and Context Poisoning** **(inferred)**.

**Turn context (MOIM/TOM, a channel separate from tool results, server instructions and MCP
prompts):** the `tom` extension (default-enabled) reads `GOOSE_MOIM_MESSAGE_TEXT` and
`GOOSE_MOIM_MESSAGE_FILE` in `TomClient::get_moim`
(`crates/goose/src/agents/platform_extensions/tom.rs::TomClient::get_moim`), collected by
`PlatformExtensionOperation::moim_parts`
(`crates/goose/src/agents/state_machine/ops_platform_extensions.rs::PlatformExtensionOperation::moim_parts`).
`GooseInferenceRequestPreparer::prepare` builds an agent-visible User message from these parts via
`turn_context_event` (marked `with_turn_context()`) and adds it to `additional_messages`
(`crates/goose/src/agents/state_machine/inference_preparation.rs::GooseInferenceRequestPreparer::prepare`;
`crates/goose/src/agents/moim.rs::turn_context_event`). No inspector analyzes it: `security` and
`adversary` skip turn-context messages (`extract_user_messages`,
`extract_original_task`, `extract_recent_user_messages` filter `!m.is_turn_context()`), and the
other four inspectors bind `messages` to `_messages`. Hostile env-var or file content therefore
reaches the model with no default control. Maps to **ASI06 Memory and Context Poisoning**
**(inferred)**.

**Project instructions (a system-prompt channel):** `ProjectOperation::prompt_parts` reads the
selected project (`crate::sources::read_project(project_id)`) and emits `entry.description` /
`entry.content` (`crates/goose/src/agents/state_machine/ops_project.rs::ProjectOperation::prompt_parts`),
which `GooseInferenceRequestPreparer::prepare` passes to `PromptManager::build_system_prompt`
(`crates/goose/src/agents/state_machine/inference_preparation.rs::GooseInferenceRequestPreparer::prepare`).
Like MCP server instructions, this text reaches the model through the system prompt, so no
inspector reads it. A malicious project file can steer the model outside the inspection chain.
Maps to **ASI06 Memory and Context Poisoning** **(inferred)**.

**Stop-hook output (a hidden User-message channel):** when a policy hook denies ending the turn,
`StopHookOperation::run` turns `HookDecision::Deny { reason, plugin }` into a hidden, agent-visible
User message carrying the plugin's reason
(`crates/goose/src/agents/state_machine/ops_stop_hook.rs::StopHookOperation::run`; the reason is
classified from the plugin process output by `crates/goose/src/hooks/mod.rs::classify_output`). The
message is not turn-context, so its User-role text is read by `adversary` (when enabled) and by
`security` only when a `shell` tool call is pending and enabled (§3.1); no inspector otherwise. A
compromised plugin can inject text that steers the model. Maps to **ASI06 Memory and Context
Poisoning** **(inferred)**.

### Boundary 4 — extensions ↔ local filesystem / shell

- **S (Spoofing)** — none specific to this boundary.
- **T (Tampering)** — the `shell` tool (alias `developer__shell`) spawns a shell as a
  subprocess: on Unix with `-c`, on Windows via `cmd /C` or PowerShell `-Command`
  (`crates/goose/src/agents/platform_extensions/developer/shell.rs::build_shell_command`).
  On Unix, `build_shell_command` runs `unix_shell()` (the `GOOSE_SHELL` value, else `bash`, falling back to
  `sh`) via `unix_shell_command_args` = `["-c", command_line]`
  (`crates/goose/src/agents/platform_extensions/developer/shell.rs::run_command` →
  `crates/goose/src/agents/platform_extensions/developer/shell.rs::build_shell_command` →
  `crates/goose/src/agents/platform_extensions/developer/shell.rs::unix_shell` →
  `crates/goose/src/agents/platform_extensions/developer/shell.rs::unix_shell_command_args`), so
  it can modify any file the OS user can, including outside the working directory. Maps to **ASI05
  Unexpected Code Execution** **(inferred)**.
- **R (Repudiation)** — shell edits are not attributed beyond the request hash (see DT-11).
- **I (Information disclosure)** — the `shell` tool can read local secrets (`.ssh`, env vars,
  credentials): `build_shell_command` only builds the `Command` (`unix_shell()` returns the
  `GOOSE_SHELL` value, else `bash`, falling back to `sh`, invoked on Unix as `<shell> -c <line>` via
  `unix_shell_command_args`); the process is actually spawned in `run_command` via
  `ShellProcess::spawn(&mut command)`, with no sandbox or privilege drop, so it runs as the
  process user and inherits the process environment
  (`crates/goose/src/agents/platform_extensions/developer/shell.rs::run_command` →
  `crates/goose/src/agents/platform_extensions/developer/shell_process.rs::ShellProcess::spawn`;
  `crates/goose/src/agents/platform_extensions/developer/shell.rs::build_shell_command` →
  `crates/goose/src/agents/platform_extensions/developer/shell.rs::unix_shell` →
  `crates/goose/src/agents/platform_extensions/developer/shell.rs::unix_shell_command_args`). Maps to **ASI03
  Identity and Privilege Abuse** **(inferred)**.
- **D (Denial of service)** — destructive commands (`rm -rf`, edits outside the working
  directory, etc.). `permission` is the baseline gate
  (`crates/goose/src/permission/permission_inspector.rs::PermissionInspector::inspect`),
  `security` may `RequireApproval` (for `shell` calls), and `adversary` (if enabled) may `Deny`. Maps to **ASI02
  Tool Misuse and Exploitation** **(inferred)**.
- **E (Elevation of privilege)** — the shell runs with the user's own privileges **(inferred)**;
  `build_shell_command` only builds the `Command` (`unix_shell()` returns the `GOOSE_SHELL` value,
  else `bash`, falling back to `sh`, invoked on Unix as `<shell> -c <line>` via `unix_shell_command_args`);
  the process is actually spawned in `run_command` via `ShellProcess::spawn(&mut command)`, with no
  sandbox or privilege drop
  (`crates/goose/src/agents/platform_extensions/developer/shell.rs::run_command` →
  `crates/goose/src/agents/platform_extensions/developer/shell_process.rs::ShellProcess::spawn`;
  `crates/goose/src/agents/platform_extensions/developer/shell.rs::build_shell_command` →
  `crates/goose/src/agents/platform_extensions/developer/shell.rs::unix_shell` →
  `crates/goose/src/agents/platform_extensions/developer/shell.rs::unix_shell_command_args`), so
  an allowed `shell` tool call grants the model the user's local access. Maps to **ASI02
  Tool Misuse and Exploitation** **(inferred)**.

### Boundary 5 — extensions ↔ external network

- **S (Spoofing)** — none specific to this boundary; server identity is transport-level
  **(inferred)**.
- **T (Tampering)** — fetched web content is untrusted and re-enters the conversation as a tool
  result (see Boundary 3, **ASI06 Memory and Context Poisoning**).
- **R (Repudiation)** — outbound requests are only logged by `egress`, not authorized or
  attributed (see DT-11).
- **I (Information disclosure)** — shell/web tools can `curl` out; `egress` **logs**
  destinations but does not block: when it detects a destination it returns `Allow`, and when it
  finds no shell/web tool or no destination it emits no result
  (`crates/goose/src/security/egress_inspector.rs::EgressInspector::inspect`).
  Maps to **ASI03 Identity and Privilege Abuse** **(inferred)**. See the lethal-trifecta verdict
  in §5.
- **D (Denial of service)** — none specific beyond outbound resource use **(inferred)**.
- **E (Elevation of privilege)** — the model can exfiltrate data or reach internal services via
  outbound tools with no blocking control. Maps to **ASI02 Tool Misuse and Exploitation**
  **(inferred)**.

### Boundary 6 — goosed ↔ config directory

- **S (Spoofing)** — `adversary.md` rules are read from `<config_dir>/adversary.md`, where
  `<config_dir>` is `Paths::config_dir()` (e.g. `~/.config/goose/` on macOS/Linux **(inferred)**)
  (`crates/goose/src/security/adversary_inspector.rs::AdversaryInspector::get_config` →
  `crates/goose/src/config/paths.rs::Paths::config_dir`); a local attacker can edit them to weaken
  or disable the adversary gate **(inferred)**.
- **T (Tampering)** — same as spoofing: user-defined extensions/recipes in the config dir are
  trusted **(inferred)**.
- **R (Repudiation)** — config-dir edits are outside the audit scope (audit records tool
  requests only).
- **I (Information disclosure)** — none specific to this boundary.
- **D (Denial of service)** — none specific to this boundary.
- **E (Elevation of privilege)** — a tampered `adversary.md` or a malicious recipe can disable
  a control or execute arbitrary code. Maps to **ASI04 Agentic Supply Chain Vulnerabilities**
  **(inferred)**.

### 4.6 Repetition inspector is a no-op as configured

`RepetitionInspector::new(None)` is registered with `max_repetitions = None`
(`crates/goose/src/agents/services.rs::StateMachineServices::create_tool_inspection_manager`).
With `None`, `check_tool_call` always returns `true`
(`crates/goose/src/tool_monitor.rs::RepetitionInspector::check_tool_call`), and `inspect` checks a
temporary clone without writing state back to `self`
(`crates/goose/src/tool_monitor.rs::RepetitionInspector::inspect`), so this inspector emits no
`InspectionResult`, logs nothing, and changes no state — a complete no-op in the default
configuration.

### 4.7 Fail-open vs fail-closed summary

- **Fail-closed:** `audit` denies every request if it cannot write its record
  (`crates/goose/src/security/audit_inspector.rs::AuditInspector::inspect`).
- **Fail-open:** `adversary` returns `Allow` when the LLM review errors
  (`crates/goose/src/security/adversary_inspector.rs::AdversaryInspector::inspect`); `egress`
  never blocks; `security` is disabled by default.
- **General fail-open:** when any inspector's `inspect` returns `Err`,
  `ToolInspectionManager::inspect_tools` logs the error and continues with the remaining
  inspectors, so the failed inspector contributes no result and cannot block the request
  (`crates/goose/src/tool_inspection.rs::ToolInspectionManager::inspect_tools`).

### 4.8 Local session storage (`sessions.db`) at rest

Conversations are persisted to SQLite, not only held in memory. The global `SESSION_STORAGE` is
built from `Paths::data_dir()` (`crates/goose/src/session/session_manager.rs::SESSION_STORAGE`;
`crates/goose/src/config/paths.rs::Paths::data_dir`). `SessionStorage::new` stores only
`session_dir = data_dir.join(SESSIONS_FOLDER)` (`"sessions"`)
(`crates/goose/src/session/session_manager.rs::SessionStorage::new`); the database filename is
appended later by `SessionStorage::pool`, which does `db_path = self.session_dir.join(DB_NAME)`
(`"sessions.db"`) and passes it to `create_pool`, so the database lives at
`<data_dir>/sessions/sessions.db`
(`crates/goose/src/session/session_manager.rs::SessionStorage::pool`,
`crates/goose/src/session/session_manager.rs::SESSIONS_FOLDER`,
`crates/goose/src/session/session_manager.rs::DB_NAME`).

Messages are written by `SessionStorage::add_message`, which inserts the serialized message
content into the `messages` table's `content_json` column
(`crates/goose/src/session/session_manager.rs::SessionStorage::add_message` →
`serde_json::to_string(&message.content)`; the schema declares `messages (..., content_json TEXT
NOT NULL, ...)` in `crates/goose/src/session/session_manager.rs::SessionStorage::create_schema`)
and read back by `SessionStorage::get_conversation` (`SELECT role, content_json, ... FROM
messages WHERE session_id = ?`).

`SessionStorage::create_pool` creates the database directory with mode `0o700` on unix, so only
the OS user can traverse to the file, but the file itself has no encryption or tamper-evidence
(`crates/goose/src/session/session_manager.rs::SessionStorage::create_pool`). It is readable and
writable by any process running as the same OS user — including the agent's own `shell` tool
(§4, boundary 4).

- **T (Tampering)** — a local same-user process, or the agent's own `shell` tool, can
  modify or delete `sessions.db`; nothing detects or blocks this.
- **I (Information disclosure)** — the full conversation (prompts and tool results) is stored as
  plaintext JSON in `sessions.db`; any same-user process can read it.

---

## 5. Lethal trifecta check

Simon Willison's "lethal trifecta" (2025-06) holds that an agent is most dangerous when the
same deployment has **private-data access**, **exposure to untrusted content**, and **external
communication**. This section checks two configurations and gives a per-leg yes/no verdict for
each: the **goose defaults** (what is enabled out of the box) and the **architect's current
config** (2026-12-18).

### 5.1 Goose defaults (out of the box)

Which built-in extensions are enabled out of the box is decided by the `default_enabled` field of
each platform-extension definition in
`crates/goose/src/agents/platform_extensions/mod.rs::PLATFORM_EXTENSIONS`, applied by
`crates/goose/src/config/migrations.rs::migrate_platform_extensions` (injects an extension with
`def.default_enabled` when no user entry exists), which runs on every read via
`crates/goose/src/config/base.rs::Config::load` →
`crates/goose/src/config/migrations.rs::run_read_migrations`. `developer` is additionally the
constant `crates/goose/src/config/extensions.rs::DEFAULT_EXTENSION` = `"developer"`, and
`crates/goose/src/config/extensions.rs::tests::test_default_on_extension_enabled_when_config_empty`
asserts `developer` is enabled when the config is empty.

| Extension | `default_enabled` | Citation |
|---|---|---|
| `developer` | true | `PLATFORM_EXTENSIONS` (`developer::EXTENSION_NAME` entry) |
| `extensionmanager` | true | `PLATFORM_EXTENSIONS` (`ext_manager::EXTENSION_NAME` entry) |
| `summon` | true | `PLATFORM_EXTENSIONS` (`summon::EXTENSION_NAME` entry) |
| `tom` | true | `PLATFORM_EXTENSIONS` (`tom::EXTENSION_NAME` entry) |
| `analyze` | true (feature `tree-sitter`) | `PLATFORM_EXTENSIONS` (`analyze::EXTENSION_NAME` entry, `#[cfg(feature = "tree-sitter")]`) |
| `apps` | true (feature `platform-apps`) | `PLATFORM_EXTENSIONS` (`apps::EXTENSION_NAME` entry, `#[cfg(feature = "platform-apps")]`) |
| `scheduler` | true (feature `scheduler`, hidden) | `PLATFORM_EXTENSIONS` (`scheduler::EXTENSION_NAME` entry, `#[cfg(feature = "scheduler")]`) |
| `todo` | false | `PLATFORM_EXTENSIONS` (`todo::EXTENSION_NAME` entry) |
| `summarize` | false | `PLATFORM_EXTENSIONS` (`summarize::EXTENSION_NAME` entry) |
| `chatrecall` | false (feature `chat-recall`) | `PLATFORM_EXTENSIONS` (`chatrecall::EXTENSION_NAME` entry, `#[cfg(feature = "chat-recall")]`) |
| `code_execution` | false (feature `code-mode`) | `PLATFORM_EXTENSIONS` (`code_execution::EXTENSION_NAME` entry, `#[cfg(feature = "code-mode")]`) |

Separate from the above, the builtin MCP servers (`autovisualiser`, `computercontroller`,
`memory`, `tutorial`, each behind its own cargo feature) are listed in
`crates/goose-mcp/src/lib.rs::BUILTIN_EXTENSIONS`, which is only a name → spawn-function map and
says nothing about whether they are enabled. Builtins (like every other extension) run only when
enabled in config: `get_extensions_map_with_config` reads the `extensions` config key into
`ExtensionEntry` values that carry an `enabled` flag, and `get_enabled_extensions` /
`get_enabled_extensions_with_config` keep only the entries whose `enabled` is `true`
(`crates/goose/src/config/extensions.rs::get_extensions_map_with_config`,
`crates/goose/src/config/extensions.rs::get_enabled_extensions`,
`crates/goose/src/config/extensions.rs::get_enabled_extensions_with_config`). They have no
`default_enabled`, so they are not enabled unless a config entry enables them.

Trifecta legs for the defaults:

| Leg | Enabled by | Citation | Verdict |
|---|---|---|---|
| Private-data access | `developer` enabled by default; the `shell` tool (alias `developer__shell`) spawns a shell (`GOOSE_SHELL` or `bash`/`sh`) | `crates/goose/src/config/extensions.rs::DEFAULT_EXTENSION`; `crates/goose/src/agents/platform_extensions/developer/mod.rs::DeveloperClient::get_tools`; `crates/goose/src/agents/platform_extensions/developer/shell.rs::build_shell_command` → `unix_shell` | Yes |
| Exposure to untrusted content | user prompt + tool results re-enter the conversation uninspected (independent of extension config) | §3 table; `crates/goose/src/agents/state_machine/tool_approval.rs::GooseToolApproval::check` | Yes |
| External communication | the `shell` tool can `curl`/`git` out; `egress` logs but does not block | `crates/goose/src/security/egress_inspector.rs::EgressInspector::inspect` | Yes |

**Verdict (defaults): YES.** The `developer` extension is enabled out of the box, so all three
legs coexist with no user configuration required.

### 5.2 Architect's current config (2026-12-18)

The architect's current config (read 2026-12-18) enables the `developer` shell, `github` (the
archived `@modelcontextprotocol/server-github` package, DT-20), `oreilly`, `summon`, `skills`,
`apps`, `extensionmanager`, `todo`, `analyze` and `tom`; there is no email extension yet (source:
architect's goose config, read 2026-12-18; design.md "Context").

| Leg | Enabled by | Citation | Verdict |
|---|---|---|---|
| Private-data access | `developer` extension (enabled) with the `shell` tool | `crates/goose/src/config/extensions.rs::DEFAULT_EXTENSION` = `"developer"`; the `shell` tool defined by `Tool::new("shell", ...)` in `crates/goose/src/agents/platform_extensions/developer/mod.rs::DeveloperClient::get_tools` (alias `developer__shell`) | Yes |
| Exposure to untrusted content | user prompt + tool results (web/fetch, files, MCP output) that re-enter the conversation uninspected | §3 table; `crates/goose/src/agents/state_machine/tool_approval.rs::GooseToolApproval::check` | Yes |
| External communication | the `shell` tool (`curl`/`git`), `github` extension, web tools | `crates/goose/src/security/egress_inspector.rs::EgressInspector::inspect` (detects, does not block); web-tool names defined by `crates/goose/src/security/egress_inspector.rs::is_web_tool`; `github` capability **(inferred)** (archived `@modelcontextprotocol/server-github`, DT-20) | Yes |

**Verdict (architect's config): YES.** All three legs coexist: the enabled `developer` extension
grants a shell that reads local secrets and makes outbound network requests, and the conversation
continuously ingests untrusted tool results without any result-level inspection. The verdict rests
on the `shell` tool alone, so it holds regardless of `github` or web tools.

---

## 6. Email flow (planned; design Q2 (a))

goose has no email extension today (design "Context"). The planned flow is read-only email via
an MCP server, arriving in F3/F5.

- Ingress: email messages arrive as **tool results** from an email MCP tool.
- As with all tool results, they re-enter the conversation uninspected
  (§3, `crates/goose/src/agents/state_machine/tool_approval.rs::GooseToolApproval::check`).
- This adds a new untrusted-content leg (email) and, if the MCP server also supports sending, a
  new external-communication leg — which would keep the trifecta **present**.
- The audit inspector already records request hashes; when email data appears, the unsalted
  hash of arguments becomes a privacy concern (DT-01).

Modelled as **planned** and separated from the current config, per Q2 (a).

---

## 7. Open risks

The technical-debt register is `docs_pathv3/07-deuda-tecnica.md`, which lives outside this
repository (the architect's notes). DT ids below come from that register; risks without an
existing DT id are labelled "proposed DT".

| # | Risk | Severity | Debt id |
|---|------|----------|---------|
| 1 | Audit arguments are hashed with unsalted SHA-256; short/predictable values (e.g. a single command token) can be brute-forced once email or calendar data reaches the audit log | High | DT-01 |
| 2 | Audit hash depends on JSON key order (`serde_json` `preserve_order`), so semantically equal calls hash differently | Low | DT-10 |
| 3 | Audit records the request, not the final decision or result; `audit.jsonl` alone cannot reconstruct Allow/Deny | Medium | DT-11 |
| 4 | `audit.jsonl` has no rotation, retention or tamper-evidence and is writable by the agent's own shell | Medium | DT-12 |
| 5 | `github` extension is the archived `@modelcontextprotocol/server-github` package, and it fails to start | Medium | DT-20 |
| 6 | Tool results re-enter the conversation with **no inspector**; hostile tool output is an unguarded prompt-injection and output-handling vector | High | proposed DT |
| 7 | `egress` only logs network destinations; it cannot block exfiltration | High | proposed DT |
| 8 | `security` (prompt-injection) is disabled by default (`SECURITY_PROMPT_ENABLED` default `false`) | High | proposed DT |
| 9 | `adversary` fails open on LLM error and is disabled unless `adversary.md` is authored | Medium | proposed DT |
| 10 | `repetition` is registered with no cap, so it never denies | Low | proposed DT |
| 11 | Skills/recipes and MCP extension content are trusted; their prompt/instruction parts and `load_skill` tool results are not analyzed by any inspector (slash-command skill/recipe injection is read as user-role text by `adversary`, and by `security` only when a `shell` tool call is pending — both disabled by default) | Medium | proposed DT |
| 12 | The full conversation (prompts and tool results) is persisted unencrypted to `sessions.db` at rest; any same-user process or the agent's own shell can read or modify it (§4.8) | High | proposed DT |
| 13 | MCP server instructions (`server_info.instructions`) are injected into the system prompt by `GooseExtensions::prompt_parts` → `extension_prompt_parts` with no inspector analysis; a malicious or compromised extension can steer the model outside the inspection chain (§4 boundary 3) | Medium | proposed DT |
| 14 | Even when enabled, `security` analyzes only `shell` tool calls. Prompt/instruction parts (skill names/descriptions, recipe instructions, MCP server instructions) and `ToolResponse`s are never analyzed by `security`; User-role text — including slash skill/recipe text — is analyzed only as context of a pending `shell` call when detection and the classifier are enabled (`crates/goose/src/security/scanner.rs::PromptInjectionScanner::analyze_tool_call_with_context` → `scan_conversation` → `extract_user_messages`) | Medium | proposed DT |
| 15 | MCP prompts (`prompt` slash command) inject MCP-server content into the conversation as agent-visible User/Assistant text, neither a `ToolResponse` nor server instructions (`crates/goose/src/agents/state_machine/ops_mcp_prompts.rs::McpPromptOperation::run_prompt`); the User-role text is read only by `adversary` (when enabled) and `security` (when enabled and a `shell` call is pending), so a malicious MCP server can steer the model with no default control | Medium | proposed DT |
| 16 | MOIM/TOM turn context is injected agent-visible with no inspector analysis: `security` and `adversary` skip turn-context messages and the other inspectors ignore `messages`; `tom` is `default_enabled: true`, so env-var/file content reaches the model by default (`crates/goose/src/agents/platform_extensions/tom.rs::TomClient::get_moim`; `crates/goose/src/agents/moim.rs::turn_context_event`) | Medium | proposed DT |
| 17 | Project instructions (`entry.description`/`entry.content`) are inserted into the system prompt by `ProjectOperation::prompt_parts` with no inspector analysis; a malicious project file can steer the model outside the inspection chain | Medium | proposed DT |
| 18 | A stop-hook plugin's denial reason is injected as a hidden User message (`StopHookOperation::run`); it is read only by `adversary` (when enabled) and `security` (when enabled and a `shell` call is pending), so a compromised plugin can steer the model with no default control | Medium | proposed DT |

---

## 8. Update policy and changelog

This document is re-approved by the architect at the end of every phase (design D-A §8). When
goose's inspection chain, default extensions, or a new untrusted-content source (e.g. the email
extension) changes, the affected section must be updated and cited against the new commit.

### Changelog

| Version | Date | Change | Status |
|---|---|---|---|
| 1 | 2026-12-19 | Initial threat model for `platform` `e2a433cf6fefc250d94aacbe3fd94569f99bc6e7` | approved 2026-12-19 |

### Errata for v2

- §4 boundary 5-E: "with no blocking control" is too broad. `egress` does not block, but `permission`, `adversary` and pre-tool hooks can block the call. Should read "no egress-specific blocking control". (Evaluator, 2026-12-19, low severity.)
