//! Everything specific to skills: filesystem discovery (`SKILL.md` walking +
//! built-ins) and reading supporting files. User-facing CRUD lives in
//! `crate::sources`, which generalizes across source types.

mod builtin;
pub(crate) mod supporting_files;

pub(crate) use supporting_files::{
    create_source_file, load_supporting_file, read_source_file, write_source_file,
};

use crate::config::{paths::Paths, Config, ConfigError};
use crate::plugins::discovery::PluginScope;
use crate::plugins::{
    configured_project_plugin_skill_dirs, enabled_plugin_skill_dirs_with_config,
    installed_plugin_skill_dirs,
};
use crate::sources::parse_frontmatter;
use agent_client_protocol::Error;
use anyhow::Result;
use goose_acp_types::custom_requests::{SourceEntry, SourceType};
use oi_kit_agent::skills::{Skill, SkillKind, SkillRoot};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use tracing::warn;

#[derive(Debug, Deserialize)]
pub struct SkillFrontmatter {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: String,
    /// Free-form bag for caller-defined fields. Per the agentskills.io spec
    /// (<https://agentskills.io/specification#frontmatter>), arbitrary
    /// metadata lives in this nested mapping so it doesn't collide with
    /// reserved frontmatter fields.
    #[serde(default)]
    pub metadata: HashMap<String, Value>,
}

/// Canonical writable location for global user skills: `~/.agents/skills`.
pub fn global_skills_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".agents").join("skills"))
}

/// Canonical writable location for project-scoped skills:
/// `<project>/.agents/skills`.
pub fn project_skills_dir(project_dir: &Path) -> PathBuf {
    project_dir.join(".agents").join("skills")
}

pub(crate) fn skills_dir_global_or_err() -> Result<PathBuf, Error> {
    global_skills_dir()
        .ok_or_else(|| Error::internal_error().data("Could not determine home directory"))
}

pub(crate) fn skills_dir_project_or_err(project_dir: &str) -> Result<PathBuf, Error> {
    if project_dir.trim().is_empty() {
        return Err(
            Error::invalid_params().data("projectDir must not be empty when global is false")
        );
    }
    Ok(project_skills_dir(Path::new(project_dir)))
}

pub(crate) fn skill_base_dir(global: bool, project_dir: Option<&str>) -> Result<PathBuf, Error> {
    if global {
        skills_dir_global_or_err()
    } else {
        let pd = project_dir.ok_or_else(|| {
            Error::invalid_params().data("projectDir is required when global is false")
        })?;
        skills_dir_project_or_err(pd)
    }
}

pub(crate) fn validate_skill_name(name: &str) -> Result<(), Error> {
    if name.is_empty() {
        return Err(Error::invalid_params().data("Skill name must not be empty"));
    }
    if name.len() > 64 {
        return Err(Error::invalid_params().data(format!(
            "Invalid skill name \"{}\". Names must be at most 64 characters.",
            name
        )));
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
    {
        return Err(Error::invalid_params().data(format!(
            "Invalid skill name \"{}\". Names may only contain lowercase letters, digits, and hyphens.",
            name
        )));
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Err(Error::invalid_params().data(format!(
            "Invalid skill name \"{}\". Names must not start or end with a hyphen.",
            name
        )));
    }
    Ok(())
}

const DEFAULT_GOOSE_DOCS_ROOT: &str = "https://goose-docs.ai";
const GOOSE_DOCS_ROOT_PLACEHOLDER: &str = "{{GOOSE_DOCS_ROOT}}";

/// Substitute the `{{GOOSE_DOCS_ROOT}}` placeholder in the builtin
/// `goose-doc-guide` skill with the resolved docs root. Resolution is
/// deterministic: the configured `GOOSE_DOCS_ROOT` if set, otherwise the
/// canonical online docs root.
fn resolve_docs_root_placeholder(skill: &Skill, content: &str, docs_root: &str) -> String {
    if skill.name != "goose-doc-guide" || skill.kind != SkillKind::Builtin {
        return content.to_string();
    }

    content.replace(GOOSE_DOCS_ROOT_PLACEHOLDER, docs_root)
}

pub fn skills_for_session(working_dir: &Path) -> Result<Vec<Skill>> {
    let docs_root = Config::global()
        .get_goose_docs_root()?
        .unwrap_or_else(|| DEFAULT_GOOSE_DOCS_ROOT.to_string());
    Ok(
        discover_skills_with_config(Some(working_dir), Config::global())
            .into_iter()
            .map(|mut skill| {
                skill.content = resolve_docs_root_placeholder(&skill, &skill.content, &docs_root);
                skill
            })
            .collect(),
    )
}

pub fn skill_argument_hint(skill: &SourceEntry) -> Option<String> {
    skill
        .properties
        .get("argument-hint")
        .and_then(|value| value.as_str())
        .filter(|hint| !hint.is_empty())
        .map(str::to_string)
}

fn canonicalize_or_original(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn is_lexical_project_plugin_path(path: &Path) -> bool {
    if path.starts_with(Paths::plugins_dir()) {
        return false;
    }

    path.ancestors().any(|ancestor| {
        ancestor.file_name().and_then(|name| name.to_str()) == Some("plugins")
            && ancestor
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str())
                == Some(".agents")
    })
}

fn canonical_project_plugin_skill_roots(config: &Config) -> Vec<PathBuf> {
    configured_project_plugin_skill_dirs(config)
        .iter()
        .map(|root| canonicalize_or_original(root))
        .collect()
}

fn is_project_plugin_skill(path: &Path, project_plugin_roots: &[PathBuf]) -> bool {
    if is_lexical_project_plugin_path(path) {
        return true;
    }
    if path.starts_with(Paths::plugins_dir()) {
        return false;
    }

    let canonical_path = canonicalize_or_original(path);
    project_plugin_roots
        .iter()
        .any(|root| canonical_path.starts_with(root))
}

fn inferred_discoverable_skill_root(path: &Path, config: &Config) -> Option<PathBuf> {
    let canonical_path = canonicalize_or_original(path);

    let mut global_roots = configured_skill_dirs(config).unwrap_or_default();
    global_roots.retain(|root| !is_lexical_project_plugin_path(root));
    if let Some(global_root) = global_skills_dir() {
        global_roots.push(global_root);
    }
    global_roots.push(Paths::config_dir().join("skills"));
    if let Some(home) = dirs::home_dir() {
        global_roots.push(home.join(".claude").join("skills"));
        global_roots.push(home.join(".config").join("agents").join("skills"));
    }
    global_roots.extend(installed_plugin_skill_dirs());

    for root in global_roots {
        let canonical_root = canonicalize_or_original(&root);
        if canonical_path.starts_with(&canonical_root) {
            return Some(canonical_root);
        }
    }

    canonical_path.ancestors().find_map(|ancestor| {
        let parent = ancestor.parent()?;
        let is_project_skills_root = ancestor.file_name().and_then(|name| name.to_str())
            == Some("skills")
            && matches!(
                parent.file_name().and_then(|name| name.to_str()),
                Some(".goose") | Some(".claude") | Some(".agents")
            );
        is_project_skills_root.then(|| ancestor.to_path_buf())
    })
}

fn resolve_discoverable_skill_dir_with_config(
    path: &str,
    config: &Config,
) -> Result<PathBuf, Error> {
    if path.is_empty() {
        return Err(Error::invalid_params().data("Source path must not be empty"));
    }

    let canonical_dir = Path::new(path)
        .canonicalize()
        .map_err(|_| Error::invalid_params().data(format!("Source \"{}\" not found", path)))?;

    if is_project_plugin_skill(
        Path::new(path),
        &canonical_project_plugin_skill_roots(config),
    ) || inferred_discoverable_skill_root(&canonical_dir, config).is_none()
        || !canonical_dir.is_dir()
        || !canonical_dir.join("SKILL.md").is_file()
    {
        return Err(Error::invalid_params().data(format!("Source \"{}\" not found", path)));
    }

    Ok(canonical_dir)
}

pub(crate) fn resolve_discoverable_skill_dir(path: &str) -> Result<PathBuf, Error> {
    resolve_discoverable_skill_dir_with_config(path, Config::global())
}

pub(crate) fn resolve_skill_dir(path: &str) -> Result<PathBuf, Error> {
    resolve_discoverable_skill_dir(path)
}

pub(crate) fn is_global_skill_dir(path: &Path) -> bool {
    let canonical_path = canonicalize_or_original(path);
    global_skills_dir()
        .into_iter()
        .chain(configured_skill_dirs(Config::global()).unwrap_or_default())
        .any(|root| canonical_path.starts_with(canonicalize_or_original(&root)))
}

pub(crate) fn infer_skill_name(dir: &Path) -> String {
    let md = dir.join("SKILL.md");
    if let Ok(raw) = std::fs::read_to_string(&md) {
        if let Ok(Some((meta, _))) = parse_frontmatter::<SkillFrontmatter>(&raw) {
            if let Some(n) = meta.name.filter(|n| !n.is_empty()) {
                return n;
            }
        }
    }
    dir.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unnamed")
        .to_string()
}

pub(crate) fn build_skill_md(
    name: &str,
    description: &str,
    content: &str,
    metadata: &HashMap<String, Value>,
) -> String {
    let safe_desc = description.replace('\'', "''");
    let mut md = String::from("---\n");
    md.push_str(&format!("name: {}\n", name));
    md.push_str(&format!("description: '{}'\n", safe_desc));
    if !metadata.is_empty() {
        md.push_str("metadata:\n");
        // Use YAML for the nested metadata block. We render it with serde_yaml
        // and indent every line by two spaces so it nests under `metadata:`.
        let yaml = serde_yaml::to_string(metadata).unwrap_or_default();
        for line in yaml.lines() {
            if line.is_empty() {
                continue;
            }
            md.push_str("  ");
            md.push_str(line);
            md.push('\n');
        }
    }
    md.push_str("---\n");
    if !content.is_empty() {
        md.push('\n');
        md.push_str(content);
        md.push('\n');
    }
    md
}

pub(crate) fn parse_skill_frontmatter(raw: &str) -> (String, String) {
    if !raw.trim_start().starts_with("---") {
        return (String::new(), raw.to_string());
    }
    match parse_frontmatter::<SkillFrontmatter>(raw) {
        Ok(Some((meta, body))) => (meta.description, body),
        _ => (String::new(), raw.to_string()),
    }
}

/// Every directory the agent reads skills from, paired with whether each is a
/// global (home-rooted) location. Order matches discovery precedence: project
/// dirs first, then global dirs. `GOOSE_SKILLS_PATH` replaces the whole list.
pub fn all_skill_dirs(working_dir: Option<&Path>) -> Vec<(PathBuf, bool)> {
    all_skill_dirs_with_config(working_dir, Config::global())
        .into_iter()
        .map(|dir| (dir.path, dir.is_global))
        .collect()
}

struct SkillDirectory {
    path: PathBuf,
    is_global: bool,
    writable: bool,
    preserve_path: bool,
}

/// The directories listed in `GOOSE_SKILLS_PATH`, or `None` when it is unset.
/// An invalid value yields an empty list so that a broken restriction does not
/// silently re-enable every default directory.
fn configured_skill_dirs(config: &Config) -> Option<Vec<PathBuf>> {
    match config.get_goose_skills_path() {
        Ok(paths) if paths.trim().is_empty() => None,
        Ok(paths) => Some(
            std::env::split_paths(&paths)
                .filter(|path| !path.as_os_str().is_empty())
                .map(|path| PathBuf::from(&*shellexpand::tilde(&path.to_string_lossy())))
                .collect(),
        ),
        Err(ConfigError::NotFound(_)) => None,
        Err(e) => {
            warn!("Invalid GOOSE_SKILLS_PATH, loading only built-in skills: {e}");
            Some(Vec::new())
        }
    }
}

fn all_skill_dirs_with_config(working_dir: Option<&Path>, config: &Config) -> Vec<SkillDirectory> {
    if let Some(paths) = configured_skill_dirs(config) {
        return paths
            .into_iter()
            .map(|path| SkillDirectory {
                is_global: true,
                writable: !is_lexical_project_plugin_path(&path),
                preserve_path: false,
                path,
            })
            .collect();
    }

    let mut dirs = Vec::new();
    let plugin_dirs = enabled_plugin_skill_dirs_with_config(working_dir, config);

    if let Some(wd) = working_dir {
        for path in [
            wd.join(".agents").join("skills"),
            wd.join(".goose").join("skills"),
            wd.join(".claude").join("skills"),
        ] {
            dirs.push(SkillDirectory {
                path,
                is_global: false,
                writable: true,
                preserve_path: false,
            });
        }
    }
    dirs.extend(
        plugin_dirs
            .iter()
            .filter(|(_, scope)| *scope == PluginScope::Project)
            .map(|(path, _)| SkillDirectory {
                path: path.clone(),
                is_global: false,
                writable: false,
                preserve_path: true,
            }),
    );

    let home = dirs::home_dir();
    if let Some(h) = home.as_ref() {
        dirs.push(SkillDirectory {
            path: h.join(".agents").join("skills"),
            is_global: true,
            writable: true,
            preserve_path: false,
        });
    }
    dirs.push(SkillDirectory {
        path: Paths::config_dir().join("skills"),
        is_global: true,
        writable: true,
        preserve_path: false,
    });
    if let Some(h) = home.as_ref() {
        for path in [
            h.join(".claude").join("skills"),
            h.join(".config").join("agents").join("skills"),
        ] {
            dirs.push(SkillDirectory {
                path,
                is_global: true,
                writable: true,
                preserve_path: false,
            });
        }
    }

    dirs.extend(
        plugin_dirs
            .into_iter()
            .filter(|(_, scope)| *scope == PluginScope::User)
            .map(|(path, _)| SkillDirectory {
                path,
                is_global: true,
                writable: true,
                preserve_path: true,
            }),
    );

    dirs
}

fn parse_builtin_skill(content: &str) -> Option<Skill> {
    let (metadata, body): (SkillFrontmatter, String) = match parse_frontmatter(content) {
        Ok(Some(parsed)) => parsed,
        Ok(None) => return None,
        Err(e) => {
            warn!("Failed to parse skill frontmatter: {}", e);
            return None;
        }
    };

    let name = match metadata.name.filter(|n| !n.is_empty()) {
        Some(n) => n,
        None => {
            warn!("Built-in skill is missing a required 'name' in frontmatter, skipping");
            return None;
        }
    };

    if name.contains('/') {
        warn!("Skill name '{}' contains '/', skipping", name);
        return None;
    }

    Some(Skill {
        kind: SkillKind::Builtin,
        path: format!("builtin://skills/{name}"),
        name,
        description: metadata.description,
        content: body,
        global: true,
        writable: true,
        supporting_files: Vec::new(),
        properties: metadata.metadata,
    })
}

/// Discover skills from all configured filesystem locations and built-ins.
/// Each returned entry has `global` set according to the directory it was
/// found in (or `true` for built-ins).
pub fn discover_skills(working_dir: Option<&Path>) -> Vec<SourceEntry> {
    discover_skills_with_config(working_dir, Config::global())
        .into_iter()
        .map(skill_source_entry)
        .collect()
}

fn skill_source_entry(skill: Skill) -> SourceEntry {
    SourceEntry {
        source_type: match skill.kind {
            SkillKind::Filesystem => SourceType::Skill,
            SkillKind::Builtin => SourceType::BuiltinSkill,
        },
        name: skill.name,
        description: skill.description,
        content: skill.content,
        path: skill.path,
        global: skill.global,
        writable: skill.writable,
        supporting_files: skill.supporting_files,
        properties: skill.properties,
    }
}

fn discover_skills_with_config(working_dir: Option<&Path>, config: &Config) -> Vec<Skill> {
    let roots = all_skill_dirs_with_config(working_dir, config)
        .into_iter()
        .map(|dir| SkillRoot {
            path: dir.path,
            global: dir.is_global,
            writable: dir.writable,
            preserve_path: dir.preserve_path,
        });
    let mut sources = oi_kit_agent::skills::discover_skills(roots);
    if configured_skill_dirs(config).is_some() {
        let project_plugin_roots = canonical_project_plugin_skill_roots(config);
        for skill in &mut sources {
            skill.writable &=
                !is_project_plugin_skill(Path::new(&skill.path), &project_plugin_roots);
        }
    }
    let mut seen: HashSet<_> = sources.iter().map(|source| source.name.clone()).collect();

    for content in builtin::get_all() {
        if let Some(skill) = parse_builtin_skill(content) {
            if seen.insert(skill.name.clone()) {
                sources.push(skill);
            }
        }
    }

    sources
}

pub fn list_installed_skills(working_dir: Option<&Path>) -> Vec<SourceEntry> {
    let fallback;
    let wd = match working_dir {
        Some(p) => Some(p),
        None => {
            fallback = std::env::current_dir().ok();
            fallback.as_deref()
        }
    };
    discover_skills(wd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_skill(dir: &Path, name: &str, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test skill\n---\n{body}"),
        )
        .unwrap();
    }

    fn assert_path_rejected_by_source_crud(path: &str, name: &str, skill_dir: &Path) {
        let update_err = crate::sources::update_source_with_roots(
            SourceType::Skill,
            path,
            name,
            "updated",
            "updated body",
            crate::sources::UpdateSourceOptions {
                properties: Some(HashMap::new()),
                additional_roots: &[],
            },
        )
        .unwrap_err();
        assert!(format!("{update_err:?}").contains("not found"));

        let delete_err = crate::sources::delete_source(SourceType::Skill, path).unwrap_err();
        assert!(format!("{delete_err:?}").contains("not found"));

        let export_err = crate::sources::export_source(SourceType::Skill, path).unwrap_err();
        assert!(format!("{export_err:?}").contains("not found"));
        assert!(skill_dir.join("SKILL.md").is_file());
    }

    fn assert_read_only_and_rejected_by_source_crud(skill: &Skill, skill_dir: &Path) {
        assert!(!skill.global);
        assert!(!skill.writable);
        assert_path_rejected_by_source_crud(&skill.path, &skill.name, skill_dir);
    }

    fn builtin_goose_doc_guide_skill() -> Skill {
        Skill {
            kind: SkillKind::Builtin,
            name: "goose-doc-guide".to_string(),
            description: "Test docs skill".to_string(),
            content: "Docs root: {{GOOSE_DOCS_ROOT}}.".to_string(),
            path: "builtin://skills/goose-doc-guide".to_string(),
            global: true,
            writable: true,
            supporting_files: Vec::new(),
            properties: HashMap::new(),
        }
    }

    #[test]
    fn skill_source_entries_preserve_kind_and_metadata() {
        let builtin = builtin_goose_doc_guide_skill();
        let entry = skill_source_entry(builtin.clone());
        assert_eq!(entry.source_type, SourceType::BuiltinSkill);
        assert_eq!(entry.path, builtin.path);
        assert_eq!(entry.content, builtin.content);
        assert!(entry.global && entry.writable);

        let skill = Skill {
            kind: SkillKind::Filesystem,
            path: "/skills/docs".into(),
            supporting_files: vec!["/skills/docs/example.md".into()],
            properties: HashMap::from([("arguments".into(), serde_json::json!(["topic"]))]),
            global: false,
            ..builtin
        };
        let entry = skill_source_entry(skill.clone());
        assert_eq!(entry.source_type, SourceType::Skill);
        assert_eq!(entry.name, skill.name);
        assert_eq!(entry.description, skill.description);
        assert_eq!(entry.path, skill.path);
        assert_eq!(entry.supporting_files, skill.supporting_files);
        assert_eq!(entry.properties, skill.properties);
        assert!(!entry.global && entry.writable);
    }

    #[test]
    fn resolve_docs_root_placeholder_substitutes_builtin_goose_doc_guide_root() {
        let skill = builtin_goose_doc_guide_skill();

        let rendered =
            resolve_docs_root_placeholder(&skill, &skill.content, "/tmp/goose docs/root");

        assert_eq!(rendered, "Docs root: /tmp/goose docs/root.");
    }

    #[test]
    fn resolve_docs_root_placeholder_ignores_non_builtin_goose_doc_guide_skills() {
        let mut skill = builtin_goose_doc_guide_skill();
        skill.kind = SkillKind::Filesystem;

        let rendered = resolve_docs_root_placeholder(&skill, &skill.content, "/tmp/goose-docs");

        assert_eq!(rendered, skill.content);
    }

    #[test]
    fn project_plugin_skill_precedes_global_skill_with_same_name() {
        let project = tempfile::tempdir().unwrap();
        let path_root = tempfile::tempdir().unwrap();
        let plugin_root = project.path().join(".agents/plugins/project-plugin");
        write_test_skill(
            &plugin_root.join("skills/collision"),
            "collision",
            "project plugin body",
        );
        write_test_skill(
            &path_root.path().join("config/skills/collision"),
            "collision",
            "global body",
        );

        let config = Config::new(path_root.path().join("test-config.yaml"), "skills-test").unwrap();
        config
            .set_param(
                "plugins",
                HashMap::from([(
                    plugin_root.to_string_lossy().into_owned(),
                    HashMap::from([("enabled", true)]),
                )]),
            )
            .unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let skill = discover_skills_with_config(Some(project.path()), &config)
            .into_iter()
            .find(|skill| skill.name == "collision")
            .unwrap();

        assert_eq!(skill.content.trim(), "project plugin body");
        assert!(!skill.global);
        assert!(!skill.writable);
        assert!(Path::new(&skill.path).starts_with(&plugin_root));
    }

    #[test]
    fn user_plugin_skill_remains_writable_when_project_root_is_path_root() {
        let path_root = tempfile::tempdir().unwrap();
        let plugin_root = path_root.path().join(".agents/plugins/user-plugin");
        write_test_skill(
            &plugin_root.join("skills/user-owned"),
            "user-owned",
            "user body",
        );

        let config = Config::new(path_root.path().join("test-config.yaml"), "skills-test").unwrap();
        config
            .set_param(
                "plugins",
                HashMap::from([(
                    plugin_root.to_string_lossy().into_owned(),
                    HashMap::from([("enabled", true)]),
                )]),
            )
            .unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let skill = discover_skills_with_config(Some(path_root.path()), &config)
            .into_iter()
            .find(|skill| skill.name == "user-owned")
            .unwrap();

        assert!(skill.global);
        assert!(skill.writable);
    }

    #[test]
    fn exclusive_project_plugin_manifest_omits_default_skill_root() {
        let project = tempfile::tempdir().unwrap();
        let path_root = tempfile::tempdir().unwrap();
        let plugin_root = project.path().join(".agents/plugins/project-plugin");
        write_test_skill(
            &plugin_root.join("skills/excluded"),
            "excluded",
            "excluded body",
        );
        write_test_skill(
            &plugin_root.join("custom-skills/included"),
            "included",
            "included body",
        );
        std::fs::write(
            plugin_root.join("plugin.json"),
            r#"{"name":"project-plugin","skills":{"exclusive":true,"paths":["./custom-skills"]}}"#,
        )
        .unwrap();

        let config = Config::new(path_root.path().join("test-config.yaml"), "skills-test").unwrap();
        config
            .set_param(
                "plugins",
                HashMap::from([(
                    plugin_root.to_string_lossy().into_owned(),
                    HashMap::from([("enabled", true)]),
                )]),
            )
            .unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let skills = discover_skills_with_config(Some(project.path()), &config);

        assert!(skills.iter().any(|skill| skill.name == "included"));
        assert!(!skills.iter().any(|skill| skill.name == "excluded"));
    }

    #[test]
    fn project_plugin_skill_is_rejected_by_source_crud_before_discovery() {
        let project = tempfile::tempdir().unwrap();
        let path_root = tempfile::tempdir().unwrap();
        let plugin_root = project.path().join(".agents/plugins/project-plugin");
        let skill_dir = plugin_root.join(".agents/skills/plugin-owned");
        write_test_skill(&skill_dir, "plugin-owned", "plugin body");
        std::fs::write(
            plugin_root.join("plugin.json"),
            r#"{"name":"project-plugin","skills":{"paths":["./.agents/skills"]}}"#,
        )
        .unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        assert_path_rejected_by_source_crud(
            skill_dir.to_str().unwrap(),
            "plugin-owned",
            &skill_dir,
        );
    }

    #[cfg(unix)]
    #[test]
    fn configured_disabled_project_plugin_canonical_path_is_rejected() {
        let project = tempfile::tempdir().unwrap();
        let path_root = tempfile::tempdir().unwrap();
        let external_root = tempfile::tempdir().unwrap();
        let plugin_link = project.path().join(".agents/plugins/project-plugin");
        let skill_dir = external_root.path().join(".agents/skills/plugin-owned");
        write_test_skill(&skill_dir, "plugin-owned", "plugin body");
        std::fs::write(
            external_root.path().join("plugin.json"),
            r#"{"name":"project-plugin","skills":{"paths":["./.agents/skills"]}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(plugin_link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(external_root.path(), &plugin_link).unwrap();
        let config = Config::new(path_root.path().join("test-config.yaml"), "skills-test").unwrap();
        config
            .set_param(
                "plugins",
                HashMap::from([(
                    plugin_link.to_string_lossy().into_owned(),
                    HashMap::from([("enabled", false)]),
                )]),
            )
            .unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let err = resolve_discoverable_skill_dir_with_config(skill_dir.to_str().unwrap(), &config)
            .unwrap_err();

        assert!(format!("{err:?}").contains("not found"));
        assert!(skill_dir.join("SKILL.md").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn settings_disabled_project_plugin_canonical_path_is_rejected() {
        let project = tempfile::tempdir().unwrap();
        let path_root = tempfile::tempdir().unwrap();
        let external_root = tempfile::tempdir().unwrap();
        let plugin_link = project.path().join(".agents/plugins/project-plugin");
        let skill_dir = external_root.path().join(".agents/skills/plugin-owned");
        write_test_skill(&skill_dir, "plugin-owned", "plugin body");
        std::fs::write(
            external_root.path().join("plugin.json"),
            r#"{"name":"project-plugin","skills":{"paths":["./.agents/skills"]}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(plugin_link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(external_root.path(), &plugin_link).unwrap();
        let settings_dir = project.path().join(".config/goose");
        std::fs::create_dir_all(&settings_dir).unwrap();
        std::fs::write(
            settings_dir.join("settings.json"),
            r#"{"disabledPlugins":["project-plugin"]}"#,
        )
        .unwrap();
        let config = Config::new(path_root.path().join("test-config.yaml"), "skills-test").unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let plugins = crate::plugins::discovery::discover_enabled_plugins_with_config(
            Some(project.path()),
            &config,
        );
        assert!(plugins.iter().all(|plugin| plugin.name != "project-plugin"));

        let err = resolve_discoverable_skill_dir_with_config(skill_dir.to_str().unwrap(), &config)
            .unwrap_err();
        assert!(format!("{err:?}").contains("not found"));
        assert!(skill_dir.join("SKILL.md").is_file());
    }

    #[test]
    fn nested_project_plugin_skill_is_listed_read_only_and_rejected_by_source_crud() {
        let project = tempfile::tempdir().unwrap();
        let path_root = tempfile::tempdir().unwrap();
        let plugin_root = project.path().join(".agents/plugins/project-plugin");
        let skill_dir = plugin_root.join(".agents/skills/plugin-owned");
        write_test_skill(&skill_dir, "plugin-owned", "plugin body");
        std::fs::write(
            plugin_root.join("plugin.json"),
            r#"{"name":"project-plugin","skills":{"paths":["./.agents/skills"]}}"#,
        )
        .unwrap();

        let config = Config::new(path_root.path().join("test-config.yaml"), "skills-test").unwrap();
        config
            .set_param(
                "plugins",
                HashMap::from([(
                    plugin_root.to_string_lossy().into_owned(),
                    HashMap::from([("enabled", true)]),
                )]),
            )
            .unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let skill = discover_skills_with_config(Some(project.path()), &config)
            .into_iter()
            .find(|skill| skill.name == "plugin-owned")
            .unwrap();
        assert_read_only_and_rejected_by_source_crud(&skill, &skill_dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_project_plugin_skill_is_rejected_by_source_crud() {
        let project = tempfile::tempdir().unwrap();
        let path_root = tempfile::tempdir().unwrap();
        let external_root = tempfile::tempdir().unwrap();
        let plugin_link = project.path().join(".agents/plugins/project-plugin");
        let skill_dir = external_root.path().join(".agents/skills/plugin-owned");
        write_test_skill(&skill_dir, "plugin-owned", "plugin body");
        std::fs::write(
            external_root.path().join("plugin.json"),
            r#"{"name":"project-plugin","skills":{"paths":["./.agents/skills"]}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(plugin_link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(external_root.path(), &plugin_link).unwrap();

        let config = Config::new(path_root.path().join("test-config.yaml"), "skills-test").unwrap();
        config
            .set_param(
                "plugins",
                HashMap::from([(
                    plugin_link.to_string_lossy().into_owned(),
                    HashMap::from([("enabled", true)]),
                )]),
            )
            .unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let skill = discover_skills_with_config(Some(project.path()), &config)
            .into_iter()
            .find(|skill| skill.name == "plugin-owned")
            .unwrap();

        assert!(Path::new(&skill.path).starts_with(&plugin_link));
        assert_read_only_and_rejected_by_source_crud(&skill, &skill_dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_user_plugin_skill_remains_writable_for_source_crud() {
        let path_root = tempfile::tempdir().unwrap();
        let external_parent = tempfile::tempdir().unwrap();
        let external_root = external_parent.path().join(".agents/plugins/user-plugin");
        let skill_dir = external_root.join(".agents/skills/user-owned");
        write_test_skill(&skill_dir, "user-owned", "user body");
        std::fs::write(
            external_root.join("plugin.json"),
            r#"{"name":"user-plugin","skills":{"paths":["./.agents/skills"]}}"#,
        )
        .unwrap();

        let project = tempfile::tempdir().unwrap();
        let project_path_root = tempfile::tempdir().unwrap();
        let project_plugin_link = project.path().join(".agents/plugins/user-plugin");
        std::fs::create_dir_all(project_plugin_link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&external_root, &project_plugin_link).unwrap();
        let project_config = Config::new(
            project_path_root.path().join("test-config.yaml"),
            "skills-test",
        )
        .unwrap();
        project_config
            .set_param(
                "plugins",
                HashMap::from([(
                    project_plugin_link.to_string_lossy().into_owned(),
                    HashMap::from([("enabled", true)]),
                )]),
            )
            .unwrap();
        {
            let _guard = env_lock::lock_env([
                ("GOOSE_PATH_ROOT", project_path_root.path().to_str()),
                ("PLUGINS", None),
            ]);
            let project_skill = discover_skills_with_config(Some(project.path()), &project_config)
                .into_iter()
                .find(|skill| skill.name == "user-owned")
                .unwrap();
            assert!(!project_skill.writable);
        }

        let plugin_link = path_root.path().join(".agents/plugins/user-plugin");
        std::fs::create_dir_all(plugin_link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&external_root, &plugin_link).unwrap();

        let config = Config::new(path_root.path().join("test-config.yaml"), "skills-test").unwrap();
        config
            .set_param(
                "plugins",
                HashMap::from([(
                    plugin_link.to_string_lossy().into_owned(),
                    HashMap::from([("enabled", true)]),
                )]),
            )
            .unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let skill = discover_skills_with_config(None, &config)
            .into_iter()
            .find(|skill| skill.name == "user-owned")
            .unwrap();
        assert!(skill.global);
        assert!(skill.writable);
        assert!(Path::new(&skill.path).starts_with(&plugin_link));
        assert!(resolve_discoverable_skill_dir_with_config(&skill.path, &project_config).is_ok());

        let updated = crate::sources::update_source_with_roots(
            SourceType::Skill,
            &skill.path,
            "user-owned",
            "updated",
            "updated body",
            crate::sources::UpdateSourceOptions {
                properties: Some(HashMap::new()),
                additional_roots: &[],
            },
        )
        .unwrap();
        assert_eq!(updated.content, "updated body");

        let (exported, _) = crate::sources::export_source(SourceType::Skill, &skill.path).unwrap();
        assert!(exported.contains("updated body"));

        crate::sources::delete_source(SourceType::Skill, &skill.path).unwrap();
        assert!(!skill_dir.exists());
    }

    #[test]
    fn ordinary_project_skill_under_plugin_manifest_remains_writable() {
        let project = tempfile::tempdir().unwrap();
        let path_root = tempfile::tempdir().unwrap();
        let skill_dir = project.path().join(".agents/skills/project-owned");
        write_test_skill(&skill_dir, "project-owned", "project body");
        std::fs::write(
            project.path().join("plugin.json"),
            r#"{"name":"ordinary-project","skills":{"paths":["./.agents/skills"]}}"#,
        )
        .unwrap();
        let config = Config::new(path_root.path().join("test-config.yaml"), "skills-test").unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let skill = discover_skills_with_config(Some(project.path()), &config)
            .into_iter()
            .find(|skill| skill.name == "project-owned")
            .unwrap();
        assert!(skill.writable);

        let updated = crate::sources::update_source_with_roots(
            SourceType::Skill,
            &skill.path,
            "project-owned",
            "updated",
            "updated body",
            crate::sources::UpdateSourceOptions {
                properties: Some(HashMap::new()),
                additional_roots: &[],
            },
        )
        .unwrap();
        assert_eq!(updated.content, "updated body");

        let (exported, _) = crate::sources::export_source(SourceType::Skill, &skill.path).unwrap();
        assert!(exported.contains("updated body"));

        crate::sources::delete_source(SourceType::Skill, &skill.path).unwrap();
        assert!(!skill_dir.exists());
    }

    struct SkillsPathFixture {
        project: tempfile::TempDir,
        path_root: tempfile::TempDir,
        first: tempfile::TempDir,
        second: tempfile::TempDir,
        config: Config,
    }

    impl SkillsPathFixture {
        fn new() -> Self {
            let project = tempfile::tempdir().unwrap();
            let path_root = tempfile::tempdir().unwrap();
            let first = tempfile::tempdir().unwrap();
            let second = tempfile::tempdir().unwrap();
            let project_plugin = project.path().join(".agents/plugins/project-plugin");
            let user_plugin = path_root.path().join(".agents/plugins/user-plugin");

            for (dir, name, body) in [
                (first.path().join("shared"), "shared", "first"),
                (second.path().join("shared"), "shared", "second"),
                (second.path().join("extra"), "extra", "second"),
                (
                    project.path().join(".agents/skills/shared"),
                    "shared",
                    "project",
                ),
                (
                    project_plugin.join("skills/from-project-plugin"),
                    "from-project-plugin",
                    "plugin",
                ),
                (
                    user_plugin.join("skills/from-user-plugin"),
                    "from-user-plugin",
                    "plugin",
                ),
                (
                    path_root.path().join("config/skills/from-config"),
                    "from-config",
                    "config",
                ),
            ] {
                write_test_skill(&dir, name, body);
            }

            let config =
                Config::new(path_root.path().join("test-config.yaml"), "skills-test").unwrap();
            config
                .set_param(
                    "plugins",
                    HashMap::from([project_plugin, user_plugin].map(|root| {
                        (
                            root.to_string_lossy().into_owned(),
                            HashMap::from([("enabled", true)]),
                        )
                    })),
                )
                .unwrap();

            Self {
                project,
                path_root,
                first,
                second,
                config,
            }
        }

        fn joined_paths(&self) -> String {
            std::env::join_paths([self.first.path(), self.second.path()])
                .unwrap()
                .into_string()
                .unwrap()
        }

        fn lock_env(&self, skills_path: Option<&str>) -> env_lock::EnvGuard<'static> {
            env_lock::lock_env([
                ("GOOSE_PATH_ROOT", self.path_root.path().to_str()),
                ("PLUGINS", None),
                ("GOOSE_SKILLS_PATH", skills_path),
            ])
        }

        fn discover(&self) -> Vec<Skill> {
            discover_skills_with_config(Some(self.project.path()), &self.config)
        }

        fn assert_only_listed_dirs_and_builtins(&self) {
            let skills = self.discover();
            let mut from_disk: Vec<_> = skills
                .iter()
                .filter(|skill| skill.kind == SkillKind::Filesystem)
                .map(|skill| (skill.name.as_str(), skill.content.trim()))
                .collect();
            from_disk.sort();
            assert_eq!(from_disk, [("extra", "second"), ("shared", "first")]);
            assert!(skills.iter().any(|skill| skill.kind == SkillKind::Builtin));
        }

        fn assert_default_dirs(&self) {
            let skills = self.discover();
            for name in ["from-config", "from-project-plugin", "from-user-plugin"] {
                assert!(skills.iter().any(|skill| skill.name == name), "{name}");
            }
            let shared = skills.iter().find(|skill| skill.name == "shared").unwrap();
            assert_eq!(shared.content.trim(), "project");
            assert!(!skills.iter().any(|skill| skill.name == "extra"));
        }
    }

    #[test]
    fn skills_path_env_replaces_default_dirs_in_order() {
        let fixture = SkillsPathFixture::new();
        let _guard = fixture.lock_env(Some(&fixture.joined_paths()));

        fixture.assert_only_listed_dirs_and_builtins();
    }

    #[test]
    fn skills_path_is_read_from_config() {
        let fixture = SkillsPathFixture::new();
        let _guard = fixture.lock_env(None);
        fixture
            .config
            .set_goose_skills_path(fixture.joined_paths())
            .unwrap();

        fixture.assert_only_listed_dirs_and_builtins();
    }

    #[test]
    fn unset_or_blank_skills_path_keeps_default_dirs() {
        let fixture = SkillsPathFixture::new();
        for value in [None, Some(""), Some("  ")] {
            let _guard = fixture.lock_env(value);
            fixture.assert_default_dirs();
        }
    }

    #[test]
    fn invalid_skills_path_loads_only_builtins() {
        let fixture = SkillsPathFixture::new();
        let _guard = fixture.lock_env(None);
        fixture
            .config
            .set_param("GOOSE_SKILLS_PATH", ["/not", "/a", "/string"])
            .unwrap();

        let skills = fixture.discover();
        assert!(!skills.is_empty());
        assert!(skills.iter().all(|skill| skill.kind == SkillKind::Builtin));
    }

    #[test]
    fn skills_path_expands_home_dir() {
        let fixture = SkillsPathFixture::new();
        let _guard = fixture.lock_env(Some("~/my-skills"));

        assert_eq!(
            configured_skill_dirs(&fixture.config),
            Some(vec![dirs::home_dir().unwrap().join("my-skills")])
        );
    }

    #[test]
    fn skills_in_listed_dirs_can_be_edited_and_deleted() {
        let fixture = SkillsPathFixture::new();
        let _guard = fixture.lock_env(Some(&fixture.joined_paths()));
        let skill = fixture
            .discover()
            .into_iter()
            .find(|skill| skill.name == "extra")
            .unwrap();
        assert!(skill.global && skill.writable);

        let updated = crate::sources::update_source_with_roots(
            SourceType::Skill,
            &skill.path,
            "extra",
            "updated",
            "updated body",
            crate::sources::UpdateSourceOptions {
                properties: None,
                additional_roots: &[],
            },
        )
        .unwrap();
        assert_eq!(updated.content, "updated body");
        assert!(updated.global);

        crate::sources::delete_source(SourceType::Skill, &skill.path).unwrap();
        assert!(!fixture.second.path().join("extra").exists());
    }

    #[test]
    fn listed_project_plugin_skills_stay_read_only() {
        let fixture = SkillsPathFixture::new();
        let plugins_dir = fixture.project.path().join(".agents/plugins");
        let plugin_skills = plugins_dir.join("project-plugin/skills");
        for listed in [&plugin_skills, &plugins_dir] {
            let _guard = fixture.lock_env(listed.to_str());
            let skill = fixture
                .discover()
                .into_iter()
                .find(|skill| skill.name == "from-project-plugin")
                .unwrap();

            assert!(!skill.writable);
            assert_path_rejected_by_source_crud(
                &skill.path,
                &skill.name,
                &plugin_skills.join("from-project-plugin"),
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn listed_symlinked_project_plugin_skills_stay_read_only() {
        let fixture = SkillsPathFixture::new();
        let external = tempfile::tempdir().unwrap();
        let skill_dir = external.path().join("skills/linked");
        write_test_skill(&skill_dir, "linked", "plugin");
        let plugins_dir = fixture.project.path().join(".agents/plugins");
        let plugin_link = plugins_dir.join("linked-plugin");
        std::os::unix::fs::symlink(external.path(), &plugin_link).unwrap();

        for listed in [&plugin_link.join("skills"), &plugin_link, &plugins_dir] {
            let _guard = fixture.lock_env(listed.to_str());
            let skill = fixture
                .discover()
                .into_iter()
                .find(|skill| skill.name == "linked")
                .unwrap();

            assert!(!skill.writable, "{}", listed.display());
            assert_path_rejected_by_source_crud(&skill.path, &skill.name, &skill_dir);
        }
    }
}
