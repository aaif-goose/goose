use std::path::Path;

use anyhow::Result;
use async_trait::async_trait;
use goose_acp_types::custom_requests::{SourceEntry, SourceType};
use oi_kit_agent::skills::SkillSource;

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
        let name = format!(
            "{}/{}",
            skill.name,
            relative_path.to_string_lossy().replace('\\', "/")
        );
        if skill.source_type == SourceType::BuiltinSkill {
            return Ok(crate::skills::load_builtin_supporting_file(
                skill,
                relative_path,
                &name,
            )?);
        }
        let skill_dir = Path::new(&skill.path).canonicalize()?;
        Ok(crate::skills::load_supporting_file(
            &skill_dir,
            relative_path,
            &name,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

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

    #[tokio::test]
    async fn rejects_traversal_and_mismatched_paths_on_builtin_skill() {
        let builtin = SourceEntry {
            source_type: SourceType::BuiltinSkill,
            name: "patent-search-method".to_string(),
            description: String::new(),
            content: String::new(),
            path: "builtin://skills/patent-search-method".to_string(),
            global: true,
            writable: false,
            supporting_files: Vec::new(),
            properties: HashMap::new(),
        };

        for bad in ["../secret", "/etc/passwd", "references/../../secret"] {
            let err = GooseSkillSource
                .read_supporting_file(&builtin, Path::new(bad))
                .await
                .unwrap_err();
            let io_err = err.downcast_ref::<std::io::Error>().expect("io::Error");
            assert_eq!(io_err.kind(), std::io::ErrorKind::InvalidInput);
        }

        let mut mismatched = builtin.clone();
        mismatched.path = "builtin://skills/other-skill".to_string();
        let err = GooseSkillSource
            .read_supporting_file(&mismatched, Path::new("references/guide.md"))
            .await
            .unwrap_err();
        let io_err = err.downcast_ref::<std::io::Error>().expect("io::Error");
        assert_eq!(io_err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn user_override_of_builtin_skill_reads_supporting_file_from_disk() {
        let root = tempfile::tempdir().unwrap();
        let skill_dir = std::fs::canonicalize(root.path()).unwrap();
        let references = skill_dir.join("references");
        std::fs::create_dir_all(&references).unwrap();
        let file = references.join("custom.md");
        std::fs::write(&file, "User override reference.").unwrap();

        let user_override = SourceEntry {
            source_type: SourceType::Skill,
            name: "patent-search-method".to_string(),
            description: String::new(),
            content: String::new(),
            path: skill_dir.to_string_lossy().into_owned(),
            global: false,
            writable: true,
            supporting_files: vec![file.to_string_lossy().into_owned()],
            properties: HashMap::new(),
        };

        let loaded = GooseSkillSource
            .read_supporting_file(&user_override, Path::new("references/custom.md"))
            .await
            .unwrap();
        assert!(loaded.contains("# Loaded: patent-search-method/references/custom.md"));
        assert!(loaded.contains("User override reference."));
    }
}
