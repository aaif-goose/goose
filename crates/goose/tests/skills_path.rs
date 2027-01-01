use goose::sources::{
    create_source, delete_source, export_source, import_sources, list_sources,
    update_source_with_roots, UpdateSourceOptions,
};
use goose_acp_types::custom_requests::{SourceEntry, SourceType};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

struct Fixture {
    root: tempfile::TempDir,
    _env: env_lock::EnvGuard<'static>,
}

impl Fixture {
    fn new(listed: &[&str]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let skills_path = std::env::join_paths(listed.iter().map(|dir| root.path().join(dir)))
            .unwrap()
            .into_string()
            .unwrap();
        let env = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", root.path().join("goose").to_str()),
            ("GOOSE_SKILLS_PATH", Some(skills_path.as_str())),
            ("PLUGINS", None),
        ]);
        let fixture = Self { root, _env: env };
        fixture.write_skill("first/shared", "first");
        fixture.write_skill("second/shared", "second");
        fixture.write_skill("second/extra", "second");
        fixture.write_skill("project/.agents/skills/in-project", "project");
        fixture.write_skill("project/.agents/plugins/local/skills/in-plugin", "plugin");
        fixture
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    fn write_skill(&self, relative: &str, body: &str) {
        let dir = self.path(relative);
        let name = dir.file_name().unwrap().to_str().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test skill\n---\n{body}"),
        )
        .unwrap();
    }

    fn project(&self) -> String {
        self.path("project").to_str().unwrap().to_string()
    }

    fn list(&self) -> Vec<SourceEntry> {
        list_sources(Some(SourceType::Skill), Some(&self.project()), false).unwrap()
    }

    fn find(&self, name: &str) -> SourceEntry {
        self.list()
            .into_iter()
            .find(|skill| skill.name == name)
            .unwrap_or_else(|| panic!("{name} should be listed"))
    }

    fn create(&self, project_dir: Option<&str>) -> Result<SourceEntry, String> {
        create_source(
            SourceType::Skill,
            "created",
            "Test skill",
            "body",
            project_dir.is_none(),
            project_dir,
            HashMap::new(),
        )
        .map_err(|err| format!("{err:?}"))
    }
}

fn update(skill: &SourceEntry) -> Result<SourceEntry, String> {
    update_source_with_roots(
        SourceType::Skill,
        &skill.path,
        &skill.name,
        "updated",
        "updated body",
        UpdateSourceOptions {
            properties: None,
            additional_roots: &[],
        },
    )
    .map_err(|err| format!("{err:?}"))
}

fn assert_read_only(skill: &SourceEntry, dir: &Path) {
    assert!(!skill.writable);
    assert!(update(skill).is_err());
    assert!(export_source(SourceType::Skill, &skill.path).is_err());
    assert!(delete_source(SourceType::Skill, &skill.path).is_err());
    assert!(dir.join("SKILL.md").is_file());
}

#[test]
fn env_var_replaces_default_dirs_in_order() {
    let fixture = Fixture::new(&["first", "second"]);

    let skills = fixture.list();
    let found: Vec<_> = skills
        .iter()
        .map(|skill| (skill.name.as_str(), skill.content.trim()))
        .collect();
    assert_eq!(found, [("extra", "second"), ("shared", "first")]);
}

#[test]
fn listed_skills_can_be_edited_and_deleted() {
    let fixture = Fixture::new(&["first", "second"]);
    let skill = fixture.find("extra");
    assert!(skill.global && skill.writable);

    let updated = update(&skill).unwrap();
    assert_eq!(updated.content, "updated body");
    assert!(updated.global);

    delete_source(SourceType::Skill, &skill.path).unwrap();
    assert!(!fixture.path("second/extra").exists());
}

#[test]
fn new_global_skills_go_to_first_listed_dir_outside_project_plugins() {
    let fixture = Fixture::new(&["project/.agents/plugins/local/skills", "new", "second"]);

    let created = fixture.create(None).unwrap();
    assert_eq!(Path::new(&created.path), fixture.path("new/created"));

    let (exported, _) = export_source(SourceType::Skill, &created.path).unwrap();
    let imported = import_sources(&exported, true, None).unwrap();
    assert_eq!(
        Path::new(&imported[0].path),
        fixture.path("new/created-imported")
    );

    for name in ["created", "created-imported"] {
        let skill = fixture.find(name);
        assert!(skill.global && skill.writable);
    }
}

#[test]
fn project_skills_cannot_be_created_or_imported() {
    let fixture = Fixture::new(&["first", "second"]);
    let project = fixture.project();
    let (exported, _) = export_source(SourceType::Skill, &fixture.find("extra").path).unwrap();

    let create_err = fixture.create(Some(&project)).unwrap_err();
    let import_err = import_sources(&exported, false, Some(&project)).unwrap_err();

    assert!(create_err.contains("GOOSE_SKILLS_PATH"));
    assert!(format!("{import_err:?}").contains("GOOSE_SKILLS_PATH"));
    assert!(!fixture.path("project/.agents/skills/created").exists());
    assert!(!fixture.path("project/.agents/skills/extra").exists());
}

#[test]
fn listed_project_plugin_skills_stay_read_only() {
    for listed in [
        "project/.agents/plugins/local/skills",
        "project/.agents/plugins",
    ] {
        let fixture = Fixture::new(&[listed]);

        assert_read_only(
            &fixture.find("in-plugin"),
            &fixture.path("project/.agents/plugins/local/skills/in-plugin"),
        );
        assert!(fixture
            .create(None)
            .unwrap_err()
            .contains("GOOSE_SKILLS_PATH"));
    }
}

#[cfg(unix)]
#[test]
fn listed_symlinked_project_plugin_skills_stay_read_only() {
    for listed in [
        "project/.agents/plugins/linked/skills",
        "project/.agents/plugins/linked",
        "project/.agents/plugins",
    ] {
        let fixture = Fixture::new(&[listed]);
        fixture.write_skill("external/skills/in-linked-plugin", "plugin");
        std::os::unix::fs::symlink(
            fixture.path("external"),
            fixture.path("project/.agents/plugins/linked"),
        )
        .unwrap();

        assert_read_only(
            &fixture.find("in-linked-plugin"),
            &fixture.path("external/skills/in-linked-plugin"),
        );
    }
}

fn assert_user_plugin_is_editable(fixture: &Fixture) {
    let skill = fixture.find("in-user-plugin");
    assert!(skill.global && skill.writable);
    update(&skill).unwrap();
    export_source(SourceType::Skill, &skill.path).unwrap();
    fixture.create(None).unwrap();
    delete_source(SourceType::Skill, &skill.path).unwrap();
}

#[test]
fn listed_user_plugin_skills_can_be_edited() {
    let fixture = Fixture::new(&["goose/.agents/plugins/usr/skills"]);
    fixture.write_skill("goose/.agents/plugins/usr/skills/in-user-plugin", "plugin");

    assert_user_plugin_is_editable(&fixture);
}

#[cfg(unix)]
#[test]
fn listed_user_plugin_skills_can_be_edited_when_home_is_symlinked() {
    for listed in [
        "goose/.agents/plugins/usr/skills",
        "real/.agents/plugins/usr/skills",
    ] {
        let fixture = Fixture::new(&[listed]);
        fixture.write_skill("real/.agents/plugins/usr/skills/in-user-plugin", "plugin");
        std::os::unix::fs::symlink(fixture.path("real"), fixture.path("goose")).unwrap();

        assert_user_plugin_is_editable(&fixture);
    }
}
