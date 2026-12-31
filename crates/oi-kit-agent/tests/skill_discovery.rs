use std::fs;
use std::path::Path;

use oi_kit_agent::skills::{discover_skills, SkillRoot};

fn skill_root(path: &Path, preserve_path: bool) -> SkillRoot {
    SkillRoot {
        path: path.to_path_buf(),
        global: false,
        writable: true,
        preserve_path,
    }
}

fn write_skill(dir: &Path, name: &str) -> anyhow::Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: A test skill\n---\nSkill body"),
    )?;
    Ok(())
}

#[test]
fn skips_dot_directories_below_an_explicit_root() -> anyhow::Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join(".skills");
    let visible = root.join("group/visible");
    write_skill(&root, "root-skill")?;
    write_skill(&visible, "visible")?;
    write_skill(&root.join(".trash/deleted"), "deleted")?;
    write_skill(&root.join(".staging/pending"), "pending")?;
    write_skill(&root.join("group/.hidden/nested"), "nested-hidden")?;

    let supporting_file = visible.join(".notes/reference.md");
    fs::create_dir_all(visible.join(".notes"))?;
    fs::write(&supporting_file, "Supporting notes")?;

    let mut skills = discover_skills([skill_root(&root, false)]);
    skills.sort_by(|left, right| left.name.cmp(&right.name));
    assert_eq!(
        skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect::<Vec<_>>(),
        ["root-skill", "visible"]
    );
    assert_eq!(
        skills[1].supporting_files,
        [supporting_file.canonicalize()?.to_string_lossy()]
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn skips_directory_aliases_into_hidden_subtrees() -> anyhow::Result<()> {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir()?;
    let actual_root = fixture.path().join("actual");
    let root = fixture.path().join("skills");
    let hidden = actual_root.join(".trash/deleted");
    let visible = fixture.path().join(".shared/visible");
    write_skill(&hidden, "deleted")?;
    write_skill(&visible, "visible")?;
    symlink(&actual_root, &root)?;
    symlink(&hidden, root.join("active"))?;
    symlink(&visible, root.join("linked"))?;
    let skills = discover_skills([skill_root(&root, true)]);

    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "visible");
    assert_eq!(skills[0].path, root.join("linked").to_string_lossy());
    Ok(())
}

#[cfg(unix)]
#[test]
fn skips_manifest_symlinks_into_hidden_subtrees() -> anyhow::Result<()> {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    write_skill(&root.join(".trash/deleted"), "deleted")?;
    let templates = root.join("templates");
    write_skill(&templates, "visible")?;
    fs::rename(templates.join("SKILL.md"), templates.join("manifest.md"))?;

    let active = root.join("active");
    fs::create_dir(&active)?;
    symlink("../.trash/deleted/SKILL.md", active.join("SKILL.md"))?;
    let linked = root.join("linked");
    fs::create_dir(&linked)?;
    symlink("../templates/manifest.md", linked.join("SKILL.md"))?;

    let skills = discover_skills([skill_root(root, false)]);
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "visible");
    assert_eq!(skills[0].path, linked.canonicalize()?.to_string_lossy());
    Ok(())
}

#[test]
fn keeps_dashes_inside_frontmatter_values_and_body() -> anyhow::Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("skills");
    let dir = root.join("release-notes");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("SKILL.md"),
        "---\r\nname: release-notes\r\ndescription: 'Write release notes --- not marketing copy'\r\nmetadata:\r\n  owner: docs-team\r\n---\r\n\r\nSteps.\r\n---\r\nMore steps.\r\n",
    )?;

    let skills = discover_skills([skill_root(&root, false)]);

    assert_eq!(skills.len(), 1);
    assert_eq!(
        skills[0].description,
        "Write release notes --- not marketing copy"
    );
    assert_eq!(
        skills[0].properties.get("owner"),
        Some(&serde_json::Value::from("docs-team"))
    );
    assert_eq!(skills[0].content, "Steps.\r\n---\r\nMore steps.");
    Ok(())
}

#[test]
fn finds_skills_with_a_comment_above_the_frontmatter() -> anyhow::Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("skills");
    for (name, newline) in [("lf", "\n"), ("crlf", "\r\n")] {
        let dir = root.join(name);
        fs::create_dir_all(&dir)?;
        let content =
            format!("<!-- license -->\n---\nname: {name}\ndescription: A test skill\n---\nBody\n");
        fs::write(dir.join("SKILL.md"), content.replace('\n', newline))?;
    }
    fs::create_dir_all(root.join("notes"))?;
    fs::write(
        root.join("notes/SKILL.md"),
        "Notes\n\n---\n\nNo frontmatter here.\n\n---\n\nMore notes.\n",
    )?;

    let mut skills = discover_skills([skill_root(&root, false)]);
    skills.sort_by(|left, right| left.name.cmp(&right.name));

    assert_eq!(
        skills
            .iter()
            .map(|skill| (
                skill.name.as_str(),
                skill.description.as_str(),
                skill.content.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            ("crlf", "A test skill", "Body"),
            ("lf", "A test skill", "Body")
        ]
    );
    Ok(())
}
