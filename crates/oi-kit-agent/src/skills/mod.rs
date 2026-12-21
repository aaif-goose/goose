//! Application-independent skill argument substitution, rendering and the skill operation.
//! Native targets also support filesystem discovery under explicit roots.

mod arguments;
#[cfg(not(target_arch = "wasm32"))]
mod discovery;
mod operation;

#[cfg(not(target_arch = "wasm32"))]
pub use discovery::{discover_skills, SkillRoot};
pub use operation::{SkillOperation, SkillSource, LOAD_SKILL_TOOL_NAME};

use anyhow::Result;
use arguments::apply_skill_arguments;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillKind {
    Filesystem,
    Builtin,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub kind: SkillKind,
    pub name: String,
    pub description: String,
    pub content: String,
    /// Directory containing SKILL.md or a host-defined identifier for a built-in.
    pub path: String,
    pub global: bool,
    pub writable: bool,
    /// Paths of files alongside SKILL.md, including the skill directory.
    pub supporting_files: Vec<String>,
    pub properties: std::collections::HashMap<String, serde_json::Value>,
}

fn skill_argument_names(skill: &Skill) -> Vec<String> {
    skill
        .properties
        .get("arguments")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Returns skill content with optional argument substitution.
pub fn skill_content_with_args(skill: &Skill, args: Option<&str>) -> Result<String> {
    let content = if let Some(args) = args {
        apply_skill_arguments(&skill.content, args, &skill_argument_names(skill))?
    } else {
        skill.content.clone()
    };

    Ok(content)
}

/// Formats a loaded skill using caller-supplied, postprocessed content.
pub fn loaded_skill_context(skill: &Skill, content: &str) -> String {
    let kind = match skill.kind {
        SkillKind::Filesystem => "skill",
        SkillKind::Builtin => "builtin skill",
    };
    let title = format!("{} ({kind})", skill.name);
    let mut output = format!(
        "# Loaded Skill: {title}\n\n{}\n\n## Content\n\n{}\n",
        skill.description, content
    );

    if !skill.supporting_files.is_empty() {
        let skill_dir = Path::new(&skill.path);
        if skill.kind == SkillKind::Builtin {
            output.push_str(
                "\n## Supporting Files\n\n\
                 Load any bundled supporting file on demand with `load_skill`:\n\n",
            );
            for file in &skill.supporting_files {
                if let Ok(relative) = Path::new(file).strip_prefix(skill_dir) {
                    let rel_str = relative.to_string_lossy().replace('\\', "/");
                    output.push_str(&format!(
                        "- {} (load_skill(name: \"{}/{}\"))\n",
                        rel_str, skill.name, rel_str
                    ));
                }
            }
        } else {
            output.push_str(&format!(
                "\n## Supporting Files\n\nSkill directory: {}\n\n\
                 Relative paths in this skill resolve from the skill directory. \
                 The shell tool runs in the session working directory, so use the \
                 resolved path below or `cd` into the skill directory before running \
                 supporting scripts.\n\n",
                skill.path
            ));
            for file in &skill.supporting_files {
                if let Ok(relative) = Path::new(file).strip_prefix(skill_dir) {
                    let rel_str = relative.to_string_lossy().replace('\\', "/");
                    let resolved_path = Path::new(file).to_string_lossy().replace('\\', "/");
                    output.push_str(&format!(
                        "- {} → {} (load_skill(name: \"{}/{}\"))\n",
                        rel_str, resolved_path, skill.name, rel_str
                    ));
                }
            }
        }
    }

    output
}
