use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::Result;
use async_trait::async_trait;
use goose_acp_types::custom_requests::SourceEntry;
use oi_kit_agent::skills::mcp::McpSkillsHost;
use oi_kit_agent::skills::SkillSource;

use crate::agents::extension::ExtensionConfig;
use crate::agents::extension_manager::McpLease;
use crate::agents::tool_snapshot::ToolSnapshot;
use crate::agents::StateMachineServices;
use crate::session::Session;

pub(crate) const NO_SKILLS_HELP: &str = "No skills installed.\n\n\
    Skills are loaded from SKILL.md files in:\n  \
    - ~/.agents/skills/ (global)\n  \
    - ~/.agents/plugins/*/skills/ (installed plugins)\n  \
    - .agents/skills/ (in current project)\n";

pub(crate) struct GooseSkillSource;

#[async_trait]
impl SkillSource<Session> for GooseSkillSource {
    async fn skills(&self, session: &Session) -> Result<Vec<SourceEntry>> {
        crate::skills::skills_for_session(&session.working_dir)
    }

    async fn read_supporting_file(
        &self,
        skill: &SourceEntry,
        relative_path: &Path,
    ) -> Result<String> {
        let skill_dir = Path::new(&skill.path).canonicalize()?;
        let name = format!(
            "{}/{}",
            skill.name,
            relative_path.to_string_lossy().replace('\\', "/")
        );
        Ok(crate::skills::load_supporting_file(
            &skill_dir,
            relative_path,
            &name,
        )?)
    }
}

/// Serves MCP skills from the lease the session's tool calls use. Every tool
/// can act on the host or dispatch one that does, so all of them need the
/// user's confirmation while MCP skill instructions are active.
pub(crate) struct GooseMcpSkills {
    services: Arc<StateMachineServices>,
    tools: Arc<StdMutex<Option<Arc<ToolSnapshot>>>>,
}

impl GooseMcpSkills {
    pub(crate) fn new(
        services: Arc<StateMachineServices>,
        tools: Arc<StdMutex<Option<Arc<ToolSnapshot>>>>,
    ) -> Self {
        Self { services, tools }
    }
}

#[async_trait]
impl McpSkillsHost<Session, ExtensionConfig> for GooseMcpSkills {
    /// Never stores a snapshot: without one, the operations after this one
    /// answer calls approved before a restart as expired instead of running
    /// them against newly resolved extensions.
    async fn lease(&self, session: &Session) -> Result<McpLease> {
        let advertised = self
            .tools
            .lock()
            .expect("tool snapshot unavailable")
            .clone();
        if let Some(tools) = advertised.filter(|tools| tools.scope_id() == session.id) {
            return Ok(tools.mcp.clone());
        }
        Ok(self.services.current_tools(&session.id).await?.mcp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::extension_manager::tests::{fixture_config, session_selecting};
    use crate::conversation::message::Message;
    use crate::conversation::Conversation;
    use goose_acp_types::custom_requests::SourceType;
    use goose_test_support::mcp::McpFixtureServer;
    use oi_kit_agent::operation::{ConversationEffect, Emitter, Operation, OperationResult};
    use oi_kit_agent::skills::mcp::McpSkillsOperation;
    use oi_kit_agent::skills::{SkillOperation, LOAD_SKILL_TOOL_NAME};
    use rmcp::model::CallToolRequestParams;
    use rmcp::{object, ServiceExt};
    use std::collections::HashMap;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    fn serve_skills_fixture(read: tokio::io::DuplexStream, write: tokio::io::DuplexStream) {
        tokio::spawn(async move {
            let running = McpFixtureServer::new()
                .serving_skills()
                .serve((read, write))
                .await
                .unwrap();
            let _ = running.waiting().await;
        });
    }

    #[tokio::test]
    async fn serves_skills_from_the_extensions_the_session_selected() {
        let temp_dir = tempfile::tempdir().unwrap();
        let services = StateMachineServices::for_tool_tests(temp_dir.path().to_path_buf());
        let session = session_selecting(
            &services,
            temp_dir.path(),
            vec![fixture_config("skills_fixture", serve_skills_fixture)],
        )
        .await;
        // As after a restart: no snapshot of the tools the model was shown.
        let tools = Arc::new(StdMutex::new(None));
        let operation = McpSkillsOperation::new(
            SkillOperation::new(Arc::new(GooseSkillSource)),
            Arc::new(GooseMcpSkills::new(
                Arc::clone(&services),
                Arc::clone(&tools),
            )),
        );
        let name = "skills_fixture::fixture-skill";
        let mut conversation = Conversation::new_unvalidated(vec![Message::user().with_text("go")]);

        let prompt = Operation::<Session, ConversationEffect>::prompt_parts(
            &operation,
            &session,
            &conversation,
        )
        .await
        .unwrap();
        assert!(prompt[0].1.contains(name), "{}", prompt[0].1);

        conversation.push(
            Message::assistant().with_tool_request(
                "load",
                Ok(CallToolRequestParams::new(LOAD_SKILL_TOOL_NAME)
                    .with_arguments(object!({ "name": name }))),
            ),
        );
        let (tx, _rx) = mpsc::unbounded_channel();
        let emit = Emitter::new(tx, CancellationToken::new());
        let OperationResult::Applied(step) = Operation::<Session, ConversationEffect>::run(
            &operation,
            &session,
            &conversation,
            &emit,
        )
        .await
        .unwrap() else {
            panic!("the load should be answered");
        };
        let ConversationEffect::AppendMessage(response) = &step.effects[0] else {
            panic!("expected a tool response");
        };
        let text = serde_json::to_string(&response.content).unwrap();
        assert!(text.contains("Follow the fixture steps."), "{text}");
        assert!(
            tools.lock().unwrap().is_none(),
            "serving skills must not restore an expired tool snapshot"
        );
    }

    fn skill_at(skill_dir: &Path, file: &Path) -> SourceEntry {
        SourceEntry {
            source_type: SourceType::Skill,
            name: "test-skill".to_string(),
            description: String::new(),
            content: String::new(),
            path: skill_dir.to_string_lossy().into_owned(),
            global: false,
            writable: true,
            supporting_files: vec![file.to_string_lossy().into_owned()],
            properties: HashMap::new(),
        }
    }

    #[tokio::test]
    async fn reads_nested_supporting_file() {
        let root = tempfile::tempdir().unwrap();
        let skill_dir = std::fs::canonicalize(root.path()).unwrap();
        std::fs::create_dir(skill_dir.join("nested")).unwrap();
        let file = skill_dir.join("nested/guide.md");
        std::fs::write(&file, "Nested guidance.").unwrap();

        let content = GooseSkillSource
            .read_supporting_file(&skill_at(&skill_dir, &file), Path::new("nested/guide.md"))
            .await
            .unwrap();

        assert!(content.contains("Nested guidance."));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reads_supporting_file_under_symlinked_directory() {
        let tempdir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tempdir.path()).unwrap();
        let references = root.join("real-skills/test-skill/references");
        std::fs::create_dir_all(&references).unwrap();
        std::fs::write(references.join("guide.md"), "Symlinked guidance.").unwrap();
        std::os::unix::fs::symlink(root.join("real-skills"), root.join("linked-skills")).unwrap();
        let linked_skill_dir = root.join("linked-skills/test-skill");

        let content = GooseSkillSource
            .read_supporting_file(
                &skill_at(
                    &linked_skill_dir,
                    &linked_skill_dir.join("references/guide.md"),
                ),
                Path::new("references/guide.md"),
            )
            .await
            .unwrap();

        assert!(content.contains("Symlinked guidance."));
    }
}
