use std::io;
use std::path::{Component, Path};

use include_dir::{include_dir, Dir};

use super::SkillFrontmatter;
use crate::sources::parse_frontmatter;

static BUILTIN_SKILLS_DIR: Dir = include_dir!("$CARGO_MANIFEST_DIR/src/skills/builtins");

pub(crate) const BUILTIN_SKILL_PATH_PREFIX: &str = "builtin://skills/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BuiltinSkill<'a> {
    pub(crate) content: &'a str,
    pub(crate) supporting_files: Vec<String>,
}

pub(crate) fn get_all() -> Vec<BuiltinSkill<'static>> {
    collect_skills(&BUILTIN_SKILLS_DIR)
}

pub(crate) fn read_supporting_file(skill_name: &str, relative_path: &Path) -> io::Result<String> {
    read_supporting_file_from_dir(&BUILTIN_SKILLS_DIR, skill_name, relative_path)
}

fn is_skipped_dir_name(name: &str) -> bool {
    matches!(name, ".git" | ".hg" | ".svn")
}

fn is_dot_prefixed(name: &str) -> bool {
    name.starts_with('.')
}

fn find_skill_md<'a>(dir: &'a Dir<'a>) -> Option<&'a str> {
    dir.files()
        .find(|f| f.path().file_name().and_then(|n| n.to_str()) == Some("SKILL.md"))
        .and_then(|f| f.contents_utf8())
}

fn collect_supporting_files_in_dir(root_path: &Path, dir: &Dir<'_>, out: &mut Vec<String>) {
    for file in dir.files() {
        let Some(file_name) = file.path().file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if file_name == "SKILL.md" || file_name == ".DS_Store" {
            continue;
        }
        if let Ok(relative) = file.path().strip_prefix(root_path) {
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }

    for subdir in dir.dirs() {
        let Some(dir_name) = subdir.path().file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_skipped_dir_name(dir_name) || find_skill_md(subdir).is_some() {
            continue;
        }
        collect_supporting_files_in_dir(root_path, subdir, out);
    }
}

pub(crate) fn collect_skills<'a>(root: &'a Dir<'a>) -> Vec<BuiltinSkill<'a>> {
    let mut skills = Vec::new();

    for file in root.files() {
        if file.path().extension().is_some_and(|ext| ext == "md") {
            if let Some(content) = file.contents_utf8() {
                skills.push(BuiltinSkill {
                    content,
                    supporting_files: Vec::new(),
                });
            }
        }
    }

    for subdir in root.dirs() {
        if subdir
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_dot_prefixed)
        {
            continue;
        }
        if let Some(content) = find_skill_md(subdir) {
            let mut supporting_files = Vec::new();
            collect_supporting_files_in_dir(subdir.path(), subdir, &mut supporting_files);
            supporting_files.sort();
            skills.push(BuiltinSkill {
                content,
                supporting_files,
            });
        }
    }

    skills
}

fn validate_skill_name_segment(skill_name: &str) -> io::Result<()> {
    if skill_name.is_empty()
        || matches!(skill_name, "." | "..")
        || skill_name.contains(['/', '\\', '\0'])
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid builtin skill name",
        ));
    }
    Ok(())
}

fn validated_builtin_relative_segments(relative_path: &Path) -> io::Result<Vec<&str>> {
    let raw = relative_path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "supporting file path must be valid UTF-8",
        )
    })?;

    if raw.is_empty()
        || raw.contains('\0')
        || raw.contains('\\')
        || raw.starts_with('/')
        || raw.ends_with('/')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "supporting file path must be a relative POSIX path within the skill directory",
        ));
    }

    if !Path::new(raw)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "supporting file path must stay within the skill directory",
        ));
    }

    let segments: Vec<&str> = raw.split('/').collect();
    if segments
        .iter()
        .any(|seg| seg.is_empty() || matches!(*seg, "." | ".."))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "supporting file path must stay within the skill directory",
        ));
    }

    if segments.as_slice() == ["SKILL.md"] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SKILL.md is not a supporting file",
        ));
    }

    Ok(segments)
}

fn find_builtin_skill_dir<'a>(root: &'a Dir<'a>, skill_name: &str) -> Option<&'a Dir<'a>> {
    for subdir in root.dirs() {
        if subdir
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_dot_prefixed)
        {
            continue;
        }
        let Some(content) = find_skill_md(subdir) else {
            continue;
        };
        if let Ok(Some((meta, _))) = parse_frontmatter::<SkillFrontmatter>(content) {
            if meta.name.as_deref() == Some(skill_name) {
                return Some(subdir);
            }
        }
    }
    None
}

pub(crate) fn read_supporting_file_from_dir(
    root: &Dir<'_>,
    skill_name: &str,
    relative_path: &Path,
) -> io::Result<String> {
    validate_skill_name_segment(skill_name)?;
    let segments = validated_builtin_relative_segments(relative_path)?;

    let skill_dir = find_builtin_skill_dir(root, skill_name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("builtin skill '{skill_name}' has no supporting files"),
        )
    })?;

    let (file_name, dir_segments) = segments.split_last().unwrap();
    let mut current = skill_dir;
    for dir_segment in dir_segments {
        let next = current
            .dirs()
            .find(|d| d.path().file_name().and_then(|n| n.to_str()) == Some(*dir_segment))
            .filter(|d| !is_skipped_dir_name(dir_segment) && find_skill_md(d).is_none())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "supporting file '{}' not found in builtin skill '{skill_name}'",
                        relative_path.display()
                    ),
                )
            })?;
        current = next;
    }

    let file = current
        .files()
        .find(|f| f.path().file_name().and_then(|n| n.to_str()) == Some(*file_name))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "supporting file '{}' not found in builtin skill '{skill_name}'",
                    relative_path.display()
                ),
            )
        })?;

    file.contents_utf8()
        .map(str::to_string)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "supporting file is not UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use include_dir::{DirEntry, File};

    static FIXTURE_BUILTIN_DIR: Dir<'static> = Dir::new(
        "",
        &[
            DirEntry::File(File::new(
                "flat_skill.md",
                b"---\nname: flat-skill\ndescription: Legacy flat skill\n---\nFlat body",
            )),
            DirEntry::Dir(Dir::new(
                "epo_office_action",
                &[
                    DirEntry::File(File::new(
                        "epo_office_action/SKILL.md",
                        b"---\nname: epo-office-action\ndescription: EPO OA workflow\n---\nMain OA instructions",
                    )),
                    DirEntry::File(File::new("epo_office_action/.DS_Store", b"junk")),
                    DirEntry::Dir(Dir::new(
                        "epo_office_action/references",
                        &[
                            DirEntry::File(File::new(
                                "epo_office_action/references/epo-legal-tests.md",
                                b"# Problem-Solution Approach\nEPC Art. 56",
                            )),
                            DirEntry::File(File::new(
                                "epo_office_action/references/added-matter.md",
                                b"# Art. 123(2) EPC\nGold standard",
                            )),
                        ],
                    )),
                    DirEntry::Dir(Dir::new(
                        "epo_office_action/templates",
                        &[DirEntry::File(File::new(
                            "epo_office_action/templates/response-outline.md",
                            b"# Response Outline",
                        ))],
                    )),
                ],
            )),
            DirEntry::File(File::new("secret.txt", b"do not escape here")),
        ],
    );

    #[test]
    fn collects_both_flat_and_subdirectory_builtin_skills_with_supporting_files() {
        let skills = collect_skills(&FIXTURE_BUILTIN_DIR);
        assert_eq!(skills.len(), 2);

        let flat = skills
            .iter()
            .find(|s| s.content.contains("name: flat-skill"))
            .expect("flat skill collected");
        assert!(flat.supporting_files.is_empty());

        let subdir = skills
            .iter()
            .find(|s| s.content.contains("name: epo-office-action"))
            .expect("subdirectory skill collected");
        assert_eq!(
            subdir.supporting_files,
            vec![
                "references/added-matter.md",
                "references/epo-legal-tests.md",
                "templates/response-outline.md",
            ]
        );
    }

    #[test]
    fn reads_nested_builtin_supporting_file_by_frontmatter_name() {
        let content = read_supporting_file_from_dir(
            &FIXTURE_BUILTIN_DIR,
            "epo-office-action",
            Path::new("references/epo-legal-tests.md"),
        )
        .unwrap();
        assert_eq!(content, "# Problem-Solution Approach\nEPC Art. 56");

        let template = read_supporting_file_from_dir(
            &FIXTURE_BUILTIN_DIR,
            "epo-office-action",
            Path::new("templates/response-outline.md"),
        )
        .unwrap();
        assert_eq!(template, "# Response Outline");
    }

    #[test]
    fn rejects_path_traversal_and_unsafe_paths_for_builtin_supporting_files() {
        for bad_path in [
            "../secret.txt",
            "../../etc/passwd",
            "/etc/passwd",
            "references/../../secret.txt",
            "references\\epo-legal-tests.md",
            "references/epo-legal-tests.md\0.txt",
            "",
            ".",
            "./references/epo-legal-tests.md",
            "references/",
            "references//epo-legal-tests.md",
            "SKILL.md",
        ] {
            let err = read_supporting_file_from_dir(
                &FIXTURE_BUILTIN_DIR,
                "epo-office-action",
                Path::new(bad_path),
            )
            .unwrap_err();
            assert_eq!(
                err.kind(),
                io::ErrorKind::InvalidInput,
                "expected InvalidInput for path {bad_path:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn returns_not_found_for_missing_builtin_supporting_file() {
        let err = read_supporting_file_from_dir(
            &FIXTURE_BUILTIN_DIR,
            "epo-office-action",
            Path::new("references/does-not-exist.md"),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        let err = read_supporting_file_from_dir(
            &FIXTURE_BUILTIN_DIR,
            "flat-skill",
            Path::new("references/anything.md"),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    fn extract_reference_paths(content: &str) -> Vec<String> {
        const PREFIX: &str = "references/";
        let mut refs = Vec::new();

        for after_prefix in content.split(PREFIX).skip(1) {
            let raw_tail: String = after_prefix
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
                .collect();
            let trimmed_tail = raw_tail.trim_end_matches(['.', '/']);
            if !trimmed_tail.is_empty() && !trimmed_tail.starts_with('/') {
                let candidate = format!("{PREFIX}{trimmed_tail}");
                if !refs.contains(&candidate) {
                    refs.push(candidate);
                }
            }
        }

        refs
    }

    #[test]
    fn patbeam_builtin_skills_pass_qa_gate() {
        use std::collections::HashSet;

        const FORBIDDEN_TOKENS: &[&str] = &[
            "write_patent_results",
            "mcp__flowleap__",
            "flowleap://",
            "patbeam-patent-data",
            "compare_claims",
        ];

        const REQUIRED_PATENT_SKILLS: &[&str] = &[
            "office-action-response",
            "amendment-basis-audit",
            "claim-chart",
            "claim-drafting",
            "continuation-divisional",
            "prior-art-search",
            "idf-triage",
            "fto-triage",
            "invalidity-analysis",
            "spec-quality-check",
        ];

        let all_skills = get_all();
        assert!(!all_skills.is_empty(), "expected compiled built-in skills");

        let mut seen_names = HashSet::new();

        for skill in &all_skills {
            let (meta, _body) = parse_frontmatter::<SkillFrontmatter>(skill.content)
                .expect("built-in skill frontmatter must parse cleanly")
                .expect("built-in skill must contain YAML frontmatter");

            let name = meta
                .name
                .as_deref()
                .expect("built-in skill must declare a frontmatter name");
            super::super::validate_skill_name(name)
                .unwrap_or_else(|err| panic!("invalid built-in skill name {name:?}: {err:?}"));
            assert!(
                seen_names.insert(name.to_string()),
                "duplicate built-in skill name: {name}"
            );

            let description = meta.description.trim();
            assert!(
                !description.is_empty(),
                "built-in skill '{name}' must have a non-empty description"
            );
            assert!(
                description.chars().count() <= 400,
                "built-in skill '{name}' description exceeds 400 chars ({} chars)",
                description.chars().count()
            );

            for forbidden in FORBIDDEN_TOKENS {
                assert!(
                    !skill.content.contains(forbidden),
                    "built-in skill '{name}' contains dead/legacy reference '{forbidden}'"
                );
            }

            for supporting in &skill.supporting_files {
                let loaded = read_supporting_file(name, Path::new(supporting)).unwrap_or_else(
                    |err| {
                        panic!(
                            "failed to load supporting file '{supporting}' for '{name}': {err}"
                        )
                    },
                );
                assert!(
                    !loaded.trim().is_empty(),
                    "supporting file '{supporting}' for '{name}' must not be empty"
                );
                for forbidden in FORBIDDEN_TOKENS {
                    assert!(
                        !loaded.contains(forbidden),
                        "supporting file '{name}/{supporting}' contains dead/legacy reference '{forbidden}'"
                    );
                }
            }

            for mentioned_ref in extract_reference_paths(skill.content) {
                assert!(
                    skill.supporting_files.contains(&mentioned_ref),
                    "built-in skill '{name}' mentions '{mentioned_ref}', which is missing from supporting_files ({:?})",
                    skill.supporting_files
                );
                let loaded = read_supporting_file(name, Path::new(&mentioned_ref)).unwrap_or_else(
                    |err| {
                        panic!(
                            "built-in skill '{name}' failed to read mentioned reference '{mentioned_ref}': {err}"
                        )
                    },
                );
                assert!(
                    !loaded.trim().is_empty(),
                    "mentioned reference '{name}/{mentioned_ref}' must not be empty"
                );
            }
        }

        // Subdirectory patent skills carry stricter progressive-disclosure and legal-QA invariants.
        let mut subdir_skill_names = HashSet::new();
        for subdir in BUILTIN_SKILLS_DIR.dirs() {
            let Some(dir_name) = subdir.path().file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_dot_prefixed(dir_name) {
                continue;
            }
            let Some(content) = find_skill_md(subdir) else {
                continue;
            };

            let (meta, body) = parse_frontmatter::<SkillFrontmatter>(content)
                .expect("subdirectory skill frontmatter must parse cleanly")
                .expect("subdirectory skill must contain YAML frontmatter");
            let name = meta
                .name
                .as_deref()
                .expect("subdirectory skill must declare frontmatter name");
            assert_eq!(
                name, dir_name,
                "subdirectory skill folder '{dir_name}' must match frontmatter name '{name}'"
            );
            subdir_skill_names.insert(name.to_string());

            let line_count = content.lines().count();
            assert!(
                line_count <= 450,
                "subdirectory skill '{name}' SKILL.md exceeds 450 lines ({line_count} lines)"
            );

            for required_key in ["last_verified", "freshness_window"] {
                let value = meta
                    .metadata
                    .get(required_key)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                assert!(
                    !value.is_empty(),
                    "subdirectory skill '{name}' must define non-empty metadata.{required_key}"
                );
            }

            assert!(
                body.lines()
                    .any(|line| line.trim().eq_ignore_ascii_case("## What This Skill Does Not Do")),
                "subdirectory skill '{name}' must contain an explicit '## What This Skill Does Not Do' section"
            );
        }

        for required in REQUIRED_PATENT_SKILLS {
            assert!(
                subdir_skill_names.contains(*required),
                "missing required built-in patent skill '{required}'; found: {subdir_skill_names:?}"
            );
        }

        assert!(
            !seen_names.contains("patent-search-method"),
            "legacy 'patent-search-method' should be removed and replaced by 'prior-art-search'"
        );
    }
}
