# Tasks

Doc-only change: touch only `docs/threat-model.md`. Do not edit any code, config, `Cargo.*` or `ui/desktop`. Read the code to cite it; never describe goose from memory.

## 1. Research (read only)

- [x] 1.1 Read `crates/goose/src/agents/services.rs` (`create_tool_inspection_manager`), `crates/goose/src/tool_inspection.rs`, every inspector (`security/*.rs`, `permission/permission_inspector.rs`, `tool_monitor.rs`) and where tool results re-enter the conversation (search `agents/` for the tool-result path). Note `path::symbol` for each fact you will use.

## 2. Draft `docs/threat-model.md`

- [x] 2.1 Write sections 1–8 of design D-A, following the method chosen for Q1 and the email scope chosen for Q2 (see design.md "Decisions taken" once filled; default: Q1 (a), Q2 (a)).
- [x] 2.2 Apply D-B to every statement: `path::symbol`, external source, or "(inferred)".
- [x] 2.3 Open risks: reuse DT ids DT-01, DT-10..DT-13, DT-20 from `docs_pathv3/07-deuda-tecnica.md` where they fit; label others "proposed DT".

## 3. Verification

- [x] 3.1 Self-check against every scenario in `specs/threat-model/spec.md`; `git diff --stat platform` shows only `docs/threat-model.md` and `openspec/changes/add-threat-model/`.
- [x] 3.2 Evaluator (different model) checks ≥10 citations against the code and every spec scenario; result in `evaluation.md`.
- [x] 3.3 Architect approves v1 (changelog entry).

## 4. Fix round 1 (orchestrator review)

Edit only `docs/threat-model.md`. Do not use web search; the facts you need are below.

- [x] 4.1 STRIDE letters are wrong in section 4 (e.g. "T (spoofing)", "I (tampering)", two "D"). Use exactly S=Spoofing, T=Tampering, R=Repudiation, I=Information disclosure, D=Denial of service, E=Elevation of privilege, one bullet per letter per boundary.
- [x] 4.2 Replace OWASP LLM-Top-10 names ("Prompt Injection", "Excessive Agency", ...) with OWASP Top 10 for Agentic Applications 2026 IDs and names: ASI01 Agent Goal Hijack; ASI02 Tool Misuse and Exploitation; ASI03 Identity and Privilege Abuse; ASI04 Agentic Supply Chain Vulnerabilities; ASI05 Unexpected Code Execution; ASI06 Memory and Context Poisoning; ASI07 Insecure Inter-Agent Communication; ASI08 Cascading Failures; ASI09 Human-Agent Trust Exploitation; ASI10 Rogue Agents. Source URL: https://genai.owasp.org/top-10-for-agentic-applications-2026/ . Remove the "(inferred)" note on numbering; keep "(inferred)" only on the mapping choice per threat.
- [x] 4.3 Section 7: the register `docs_pathv3/07-deuda-tecnica.md` lives outside the repo (architect's notes). Remove "not present in this checkout". Relevant ids: DT-01 unsalted SHA-256 of audit args; DT-10 hash depends on key order; DT-11 audit records request, not decision/result; DT-12 no rotation/retention/tamper protection, agent shell can edit it; DT-20 archived `@modelcontextprotocol/server-github` extension, and it fails to start. Keep the rest as "proposed DT".
- [x] 4.4 `cargo fmt` not needed; `git diff --stat platform` shows only `docs/threat-model.md` and `openspec/changes/add-threat-model/`.

## 5. Fix round 2 (evaluator findings, Kimi round 2)

Edit only `docs/threat-model.md` (and tick boxes here). No web search. Verify every fact in the code before writing it.

- [x] 5.1 "Who sees what" contradiction: §2.1 says every inspector receives `messages` (the conversation, which includes `ToolResponse` results); §3 says no inspector sees tool results. Read each inspector's `inspect` and state precisely, per inspector, whether it *analyzes* message/result content or only the tool requests (cite `path::symbol`). Replace "none sees it" with the precise wording, e.g. "passed in `messages`, not analyzed" where true.
- [x] 5.2 D-B gaps: add `path::symbol` or "(inferred)" to: conversation history kept in memory (§4 boundary 1), shell privileges over files (§4 boundary 4), every configuration claim in §3.1, and give skills/recipes an entry point `path::symbol` (find where goose loads skills and recipes).
- [x] 5.3 §4 boundary 2 says "model-request hashes are audited": the audit inspector records tool requests only. Fix the wording.
- [x] 5.4 Do the self-check of task 3.1 against every scenario of `specs/threat-model/spec.md`, then tick 3.1.

## 6. Fix round 3 (Kimi round 3)

Edit only `docs/threat-model.md`. Verify in code before writing.

- [x] 6.1 Where `tool_call_labels.rs` is cited without a symbol (§2 boundary 4, §5), add the symbol that names `developer__shell`.
- [x] 6.2 Mark as "(inferred)" or cite: §4 boundary 4-E (shell runs with the user's privileges), §4 boundary 6-S (malicious edit of `adversary.md`).
- [x] 6.3 §5: rename "default session config" to "architect's current config (2026-12-18)" and list the enabled extensions as given in design.md Context (source: architect's goose config, read 2026-12-18). For `github` and web tools, cite the code that defines their capabilities or mark "(inferred)"; keep the verdict if `developer__shell` alone supports it.

## 7. Fix round 4 (Kimi round 4)

Edit only `docs/threat-model.md`. Verify in code before writing.

- [x] 7.1 §5 must cover the spec's "default session configuration": first the goose defaults (which built-in extensions are enabled out of the box; cite where the defaults are defined, or mark "(inferred)"), then the architect's current config (2026-12-18) as a second table. Give a yes/no verdict for each.
- [x] 7.2 Add `path::symbol` or "(inferred)" to the facts in §4 boundary 1-I and 2-I (prompt and tool results sent to the provider) and boundary 4-I (reading secrets from disk).
- [x] 7.3 Re-run the self-check (3.1) honestly; leave 3.2 and 3.3 unticked (they belong to the evaluator and the architect).

## 8. Fix round 5 (Kimi with repo access)

Edit only `docs/threat-model.md`. Verify in code before writing.

- [x] 8.1 Conversations ARE persisted: `SessionStorage` stores `content_json` in SQLite. Replace "none at rest" (§4 boundary 1-T and wherever it appears) and add local session storage as an asset: Tampering and Information disclosure threats, with `path::symbol` citations (where the DB lives and who can read/write it). Add an open risk ("proposed DT") if nothing protects it.
- [x] 8.2 Shell: not necessarily a login shell; it uses the configured shell or `bash`/`sh` with `-c`. Fix the wording and cite the symbol.
- [x] 8.3 Security inspector: on a safe call it normally emits no `InspectionResult` (not `Allow`). Fix §3.1.
- [x] 8.4 Repetition with cap `None` is a no-op (no log, no state change from `inspect`). Fix the wording.
- [x] 8.5 Recipes as prompt parts: cite `ops_recipe.rs::prompt_parts` (verify); replace the `ops_subagent.rs` citation without symbol.
- [x] 8.6 Re-run the self-check of 3.1 against every scenario, including that each code citation supports its statement.

## 9. Fix round 6 (Kimi round 7 findings)

Edit only `docs/threat-model.md`. Verify each fix in the code before writing; every changed statement must be supported by its citation.

- [x] 9.1 Provider boundary: "full/all conversation is sent to the provider" is wrong; `stream_response_from_provider` filters messages. Describe what is filtered and what is sent, with citations.
- [x] 9.2 Skills: full skill content can also be loaded through the `load_skill` tool and return as a `ToolResponse`, not only as prompt parts. Update §3 and the who-sees-what map, with citations.
- [x] 9.3 SQLite path: `SessionStorage::new` does not append `DB_NAME`; the pool setup does. Cite the right symbol.
- [x] 9.4 Replace the `ops_subagent.rs::delegate_message` citation (a test helper) with production code, or mark "(inferred)".
- [x] 9.5 Shell tool: its public name is `shell` (the `developer__shell` alias is accepted). Use the production definition as citation, not a test.
- [x] 9.6 Egress: not "always returns Allow"; when there is no inspectable tool/destination it emits no result. Keep "log only / non-blocking".
- [x] 9.7 Re-run the self-check of 3.1 including that each code citation supports its statement.

## 10. Fix round 7 (Kimi round 8 findings)

Edit only `docs/threat-model.md`. Verify each fix in the code; every changed statement must be supported by its citation, and avoid universal claims ("all", "none", "always") unless the code proves them.

- [x] 10.1 MCP server instructions are a separate channel: `crates/oi-kit-agent/src/mcp/lease.rs::ExtensionLease::instructions` extracts `server_info.instructions`; `ops_toolcalling.rs::GooseExtensions::prompt_parts` and `extension_prompt_parts` insert them into the prompt as `### Instructions`. Split the MCP row in §3 into "tool results" and "server instructions (system prompt, no inspector analyzes them)". Add it to the threats (§4 boundary 3) and open risks ("proposed DT").
- [x] 10.2 Skills and recipes also enter as user-role text: `crates/oi-kit-agent/src/skills/operation.rs::run_skill_command` (`loaded_skill_context` via `Message::user()`), `ops_recipe.rs::RecipeOperation::run_recipe`, `slash_commands/recipe_slash_command.rs::build_recipe`. `security` and `adversary` analyze user-role text, so they can see this content. Fix the "none" in §3 and the who-sees-what map.
- [x] 10.3 §4.7: add the general fail-open path: `tool_inspection.rs::ToolInspectionManager::inspect_tools` logs an inspector's `Err` and continues with the others.
- [x] 10.4 §4 boundary 4-E: `build_shell_command` only builds the `Command`; the spawn happens in `run_command` via `ShellProcess::spawn`. Fix the citation.
- [x] 10.5 Re-run the self-check of 3.1; tick it only if every scenario holds.

## 11. Fix round 8 (Kimi round 10: 22/24 citations OK)

Edit only `docs/threat-model.md`. Verify each fix in the code.

- [x] 11.1 §3 (both places where `security` is listed with `RequireApproval`/`Allow`): `security` emits `RequireApproval` on a malicious finding and no `InspectionResult` on a safe call. Remove `Allow` for `security`; keep `Deny`/`Allow` only for `adversary` if the code supports it.
- [x] 11.2 §4 boundary 4-I: `build_shell_command` does not spawn; `run_command` calls `ShellProcess::spawn`. Use the same wording as boundary 4-E.
- [x] 11.3 §4 boundary 1: "injection only detected insofar as it is reflected in tool-call arguments" is too absolute. When the prompt classifier (`security/scanner.rs::scan_conversation`) or `adversary` (`adversary_inspector.rs::inspect`) is enabled, they read user-role text directly. Qualify by configuration (both off by default, as §3 already states).
- [x] 11.4 Self-check 3.1 again; search the whole doc for other occurrences of the three errors above and fix them too.

## 12. Fix round 9 (Kimi round 11: 21/23 citations OK)

Edit only `docs/threat-model.md`. Verify each fix in the code, then grep the WHOLE doc for every other place that repeats the same wrong claim and fix it there too.

- [x] 12.1 Prompt analysis activation: `security/...::SecurityManager::is_prompt_injection_detection_enabled` requires `SECURITY_PROMPT_ENABLED`; without it `analyze_tool_requests` returns empty. `SECURITY_PROMPT_CLASSIFIER_ENABLED` alone is not sufficient. Fix §4 boundary 1 and every other mention.
- [x] 12.2 `security` scope: `scanner.rs::analyze_tool_call_with_context` returns early for any tool that is not `shell`, before `scan_conversation`. So `security` analyzes only `shell` calls (and the conversation context only for them); for non-shell tools it analyzes nothing, including skill/recipe text. Fix §3 (all rows), §3.1, §4 and §5 where `security` coverage is stated, and add this limit as an open risk ("proposed DT") if not already there.
- [x] 12.3 Shell invocation: `sh -c`/`bash -c` on Unix; Windows uses `cmd /C` or PowerShell `-Command` (`shell.rs`). Add "on Unix" where the doc states `-c`.
- [x] 12.4 Self-check 3.1: tick it only if every scenario holds, including that each code citation supports its statement. If you are not sure, leave it unticked and say why in a one-line note under the task.

## 13. Fix round 10 (Kimi round 12: 14/16 citations OK)

Edit only `docs/threat-model.md`. Verify each fix in the code and fix every other place in the doc with the same claim.

- [x] 13.1 Prompt-injection activation: `crates/goose/src/security/mod.rs::SecurityManager::is_prompt_injection_detection_enabled` first checks `SECURITY_PROMPT_ENABLED_OVERRIDE`, which can enable detection without `SECURITY_PROMPT_ENABLED` or disable it despite it. Describe the exact precedence with the citation.
- [x] 13.2 Built-in extension enablement: `BUILTIN_EXTENSIONS` (the name → spawn map) does not prove how builtins are enabled. Cite `crates/goose/src/config/extensions.rs::get_extensions_map_with_config` and `get_enabled_extensions` for "builtins run only when enabled in config" (verify first).
- [x] 13.3 Self-check 3.1 per task 12.4 rules.

## 14. Fix round 11 (Kimi round 14: 22/24 citations OK)

Edit only `docs/threat-model.md`. Verify each fix in the code and fix every other place in the doc with the same claim.

- [x] 14.1 New untrusted channel: MCP prompts. `crates/goose/src/agents/state_machine/ops_mcp_prompts.rs::McpPromptOperation::run_prompt` gets server content via `get_prompt`, converts each `PromptMessage` with `Message::from` and adds it as agent-visible conversation (alternating User/Assistant roles); it is neither a `ToolResponse` nor `server_info.instructions`. Add a row in §3, threats in §4 boundary 3, and an open risk ("proposed DT") in §7. User-role text can be read by `adversary` and, under the documented conditions, by `security`.
- [x] 14.2 `adversary` scope: `DEFAULT_TOOLS = &["shell"]`; `should_review` filters by the configured list; only selected requests reach `consult_llm`. State: when enabled it reviews `shell` by default, other tools only via `tools:` in `adversary.md`. Fix §3/§3.1 and every mention.
- [x] 14.3 `adversary.md` path: `AdversaryInspector::get_config` uses `Paths::config_dir().join("adversary.md")`; write `<config_dir>/adversary.md` (e.g. `~/.config/goose/` on macOS/Linux, inferred) instead of a literal universal path.
- [x] 14.4 Self-check 3.1 per task 12.4 rules; additionally list in one line every untrusted-content channel you found in `crates/goose/src/agents/state_machine/ops_*.rs` and confirm each is in §3.
  - Channels found in `ops_*.rs`: tool results + MCP server instructions (`ops_toolcalling.rs`), subagent output → tool result (`ops_subagent.rs`), recipes (`ops_recipe.rs`), skills source (`ops_skills.rs`), MCP prompts (`ops_mcp_prompts.rs`), extension prompt parts (`ops_platform_extensions.rs`); model output (`ops_llm.rs`) is the provider trust boundary (§4 boundary 2), not a §3 input row — all external untrusted inputs are in §3.

## 15. Fix round 12 (Kimi round 15)

Edit only `docs/threat-model.md`. Verify each fact in the code and fix every other place in the doc with the same claim.

- [x] 15.1 Add three missing untrusted channels to §3, §4 and §7 ("proposed DT" where unprotected):
  (a) MOIM/TOM: `agents/platform_extensions/tom.rs::TomClient::get_moim` reads `GOOSE_MOIM_MESSAGE_TEXT`/`GOOSE_MOIM_MESSAGE_FILE`; `ops_platform_extensions.rs::PlatformExtensionOperation::moim_parts`; `agents/moim.rs::turn_context_event` makes an agent-visible User message `with_turn_context()`; `inference_preparation.rs::prepare` adds it to `additional_messages`. `security` and `adversary` exclude turn-context; other inspectors ignore `messages`. `tom` is `default_enabled: true`.
  (b) Project instructions: `ops_project.rs::ProjectOperation::prompt_parts` inserts `entry.description`/`entry.content` into the system prompt via `inference_preparation.rs::prepare`; no inspector receives it.
  (c) Stop-hook output: `ops_stop_hook.rs::StopHookOperation::run` turns `HookDecision::Deny { reason, plugin }` into a hidden User message; the reason comes from the plugin process (`hooks/mod.rs::classify_output`). Map it as User text (adversary when enabled; security under its documented conditions).
- [x] 15.2 Risk 14 is false as written ("skill/recipe text never analyzed by security"). Correct: prompt/instruction parts and ToolResponses are never analyzed; User-role text (including slash skill/recipe text) is analyzed only as context of a pending `shell` call when detection and the classifier are enabled (`analyze_tool_call_with_context` → `scan_conversation` → `extract_user_messages`).
- [x] 15.3 §4 boundary 2-E: the inspector chain is not the only gate. Add policy hooks: `state_machine/tool_hooks.rs::check_pre_tool_hooks` runs `PreToolUse`; `hooks/mod.rs::HookManager::emit_blocking_with_outcome` can return `HookDecision::Deny`; `fire_pre_tool_hooks` turns it into a ToolResponse.
- [x] 15.4 §4 boundary 3-D: replace "unbounded CPU or network" with "no inspector-specific CPU/network budget; tool timeouts apply" (`shell.rs::resolve_shell_timeout`, `config/extensions.rs::DEFAULT_EXTENSION_TIMEOUT`).
- [x] 15.5 Self-check per 12.4; for 14.4-style claims, never write "all channels are covered"; write "channels found in this review" instead.
