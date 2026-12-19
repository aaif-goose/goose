# Citation check (orchestrator, mechanical)

Commit base: e2a433cf6. Each `file::symbol` cited in docs/threat-model.md: file exists on this branch and contains the last symbol segment.

| Citation | Result |
|---|---|
| `crates/goose-mcp/src/lib.rs::BUILTIN_EXTENSIONS` | OK |
| `crates/goose/src/agents/platform_extensions/developer/mod.rs::DeveloperClient::get_tools` | OK |
| `crates/goose/src/agents/platform_extensions/developer/shell.rs::build_shell_command` | OK |
| `crates/goose/src/agents/platform_extensions/developer/shell.rs::run_command` | OK |
| `crates/goose/src/agents/platform_extensions/developer/shell.rs::unix_shell` | OK |
| `crates/goose/src/agents/platform_extensions/developer/shell.rs::unix_shell_command_args` | OK |
| `crates/goose/src/agents/platform_extensions/mod.rs::PLATFORM_EXTENSIONS` | OK |
| `crates/goose/src/agents/reply_parts.rs::stream_response_from_provider` | OK |
| `crates/goose/src/agents/services.rs::StateMachineServices::create_tool_inspection_manager` | OK |
| `crates/goose/src/agents/services.rs::StateMachineServices::start_reply` | OK |
| `crates/goose/src/agents/state_machine/ops_llm.rs::GooseInferenceProvider::stream` | OK |
| `crates/goose/src/agents/state_machine/ops_recipe.rs::RecipeOperation::prompt_parts` | OK |
| `crates/goose/src/agents/state_machine/ops_toolcalling.rs::ToolDeferralOperation::run` | OK |
| `crates/goose/src/agents/state_machine/tool_approval.rs::GooseToolApproval::check` | OK |
| `crates/goose/src/config/base.rs::Config::load` | OK |
| `crates/goose/src/config/extensions.rs::DEFAULT_EXTENSION` | OK |
| `crates/goose/src/config/extensions.rs::tests::test_default_on_extension_enabled_when_config_empty` | OK |
| `crates/goose/src/config/migrations.rs::migrate_platform_extensions` | OK |
| `crates/goose/src/config/migrations.rs::run_read_migrations` | OK |
| `crates/goose/src/config/paths.rs::Paths::data_dir` | OK |
| `crates/goose/src/permission/permission_inspector.rs::PermissionInspector::inspect` | OK |
| `crates/goose/src/permission/permission_inspector.rs::PermissionInspector::process_inspection_results` | OK |
| `crates/goose/src/recipe/build_recipe/mod.rs::build_recipe_from_template` | OK |
| `crates/goose/src/security/adversary_inspector.rs::AdversaryInspector::extract_original_task` | OK |
| `crates/goose/src/security/adversary_inspector.rs::AdversaryInspector::get_config` | OK |
| `crates/goose/src/security/adversary_inspector.rs::AdversaryInspector::inspect` | OK |
| `crates/goose/src/security/audit_inspector.rs::AuditInspector::inspect` | OK |
| `crates/goose/src/security/egress_inspector.rs::EgressInspector::inspect` | OK |
| `crates/goose/src/security/egress_inspector.rs::is_web_tool` | OK |
| `crates/goose/src/security/mod.rs::SecurityManager::analyze_tool_requests` | OK |
| `crates/goose/src/security/mod.rs::SecurityManager::is_prompt_injection_detection_enabled` | OK |
| `crates/goose/src/security/scanner.rs::PromptInjectionScanner::extract_user_messages` | OK |
| `crates/goose/src/security/security_inspector.rs::SecurityInspector::inspect` | OK |
| `crates/goose/src/session/session_manager.rs::DB_NAME` | OK |
| `crates/goose/src/session/session_manager.rs::SESSIONS_FOLDER` | OK |
| `crates/goose/src/session/session_manager.rs::SESSION_STORAGE` | OK |
| `crates/goose/src/session/session_manager.rs::SessionStorage::add_message` | OK |
| `crates/goose/src/session/session_manager.rs::SessionStorage::create_pool` | OK |
| `crates/goose/src/session/session_manager.rs::SessionStorage::create_schema` | OK |
| `crates/goose/src/session/session_manager.rs::SessionStorage::new` | OK |
| `crates/goose/src/session/session_manager.rs::SessionStorage::pool` | OK |
| `crates/goose/src/skills/mod.rs::discover_skills` | OK |
| `crates/goose/src/tool_inspection.rs::InspectionAction` | OK |
| `crates/goose/src/tool_inspection.rs::ToolInspectionManager::inspect_tools` | OK |
| `crates/goose/src/tool_inspection.rs::ToolInspector` | OK |
| `crates/goose/src/tool_inspection.rs::ToolInspector::inspect` | OK |
| `crates/goose/src/tool_inspection.rs::apply_inspection_results_to_permissions` | OK |
| `crates/goose/src/tool_monitor.rs::RepetitionInspector::check_tool_call` | OK |
| `crates/goose/src/tool_monitor.rs::RepetitionInspector::inspect` | OK |
| `crates/oi-kit-agent/src/mcp/mod.rs::recover_mangled_tool_name` | OK |
| `crates/oi-kit-agent/src/skills/mod.rs::loaded_skill_context` | OK |
| `crates/oi-kit-agent/src/skills/operation.rs::SkillOperation::prompt_parts` | OK |
| `crates/oi-kit-agent/src/skills/operation.rs::SkillOperation::run` | OK |
| `crates/oi-kit-provider-types/src/conversation.rs::Conversation` | OK |
| `crates/oi-kit-provider-types/src/conversation.rs::Conversation::agent_visible_messages` | OK |
| `crates/oi-kit-provider-types/src/conversation.rs::fix_conversation` | OK |
| `crates/oi-kit-provider-types/src/conversation.rs::merge_consecutive_messages_for_request` | OK |
| `crates/oi-kit-provider-types/src/conversation/message.rs::Message::add_tool_response_with_metadata` | OK |
| `crates/oi-kit-provider-types/src/conversation/message.rs::Message::with_tool_response` | OK |

Total: 59, failing: 0
