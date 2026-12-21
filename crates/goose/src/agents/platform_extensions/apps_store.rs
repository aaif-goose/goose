//! PatBeam (ADR 0002, Ticket 7): the two folders of the `apps` extension.
//!
//! A view that the agent makes in a matter session belongs to that matter. It
//! lives in `<matter folder>/.patbeam/views/`. The global apps folder is the
//! "kept" library: a view there shows in every matter. A session whose
//! `working_dir` is not a matter sees only the global folder, as in upstream
//! Goose.
//!
//! This module knows only files and folders. What an app is (its HTML, the
//! bundled default) stays in `apps.rs`.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use super::{is_single_file_name, CLOCK_APP_NAME};

/// A folder is a PatBeam matter if this file exists in it.
const MATTER_FILE: [&str; 2] = [".patbeam", "matter.json"];
/// The views of a matter live in this folder of the matter folder.
const MATTER_VIEWS_DIR: [&str; 2] = [".patbeam", "views"];

/// The place of a stored app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppScope {
    /// `<matter folder>/.patbeam/views/`: shows only in this matter.
    Matter,
    /// The global apps folder: the kept library, shows everywhere.
    Global,
}

impl AppScope {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            AppScope::Matter => "matter",
            AppScope::Global => "global",
        }
    }
}

/// One name that a session can see, after the matter view hides a global app
/// of the same name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct VisibleApp {
    pub(super) name: String,
    /// The place the name resolves to.
    pub(super) scope: AppScope,
    /// True when the global (kept) folder has an app of this name.
    pub(super) kept: bool,
}

/// The folders that one session reads and writes.
#[derive(Clone, Debug)]
pub(super) struct AppStore {
    global_dir: PathBuf,
    matter_views_dir: Option<PathBuf>,
}

impl AppStore {
    /// Only the global folder (upstream behavior).
    pub(super) fn global(global_dir: PathBuf) -> Self {
        Self {
            global_dir,
            matter_views_dir: None,
        }
    }

    /// The global folder, plus the views folder of `working_dir` when it is a
    /// matter. Does not create a folder.
    pub(super) fn for_working_dir(global_dir: PathBuf, working_dir: Option<&Path>) -> Self {
        let matter_views_dir = working_dir
            .filter(|dir| is_matter(dir))
            .map(|dir| join_all(dir, &MATTER_VIEWS_DIR));
        Self {
            global_dir,
            matter_views_dir,
        }
    }

    pub(super) fn is_matter(&self) -> bool {
        self.matter_views_dir.is_some()
    }

    /// The place of an app that the agent creates now.
    pub(super) fn scope_for_new(&self) -> AppScope {
        if self.is_matter() {
            AppScope::Matter
        } else {
            AppScope::Global
        }
    }

    /// The file of `name` in `scope`. Refuses a name that is not a single file
    /// name, and the matter scope outside a matter.
    pub(super) fn path_in(&self, scope: AppScope, name: &str) -> Result<PathBuf, String> {
        check_name(name)?;
        let dir = match scope {
            AppScope::Global => self.global_dir.as_path(),
            AppScope::Matter => self
                .matter_dir_for(name)
                .ok_or_else(|| format!("App '{name}' cannot be stored in a matter folder"))?,
        };
        Ok(dir.join(format!("{name}.html")))
    }

    /// The place and file of `name`: the matter view first, then the global
    /// folder. `None` when neither has the file.
    pub(super) fn locate(&self, name: &str) -> Result<Option<(AppScope, PathBuf)>, String> {
        check_name(name)?;
        if let Some(dir) = self.matter_dir_for(name) {
            let path = dir.join(format!("{name}.html"));
            if path.is_file() {
                return Ok(Some((AppScope::Matter, path)));
            }
        }
        let path = self.global_dir.join(format!("{name}.html"));
        Ok(path.is_file().then_some((AppScope::Global, path)))
    }

    /// The names that this session can see, sorted by name. A missing or
    /// unreadable matter views folder gives no matter views. An unreadable
    /// global folder is an error, as in upstream.
    pub(super) fn list(&self) -> Result<Vec<VisibleApp>, String> {
        let global = html_stems(&self.global_dir)
            .map_err(|e| format!("Failed to read apps directory: {}", e))?;

        let mut matter = match &self.matter_views_dir {
            None => Vec::new(),
            Some(dir) => match html_stems(dir) {
                Ok(names) => names,
                Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
                Err(e) => {
                    tracing::warn!("Failed to read matter views folder {}: {e}", dir.display());
                    Vec::new()
                }
            },
        };
        matter.retain(|name| name != CLOCK_APP_NAME);

        let mut apps: Vec<VisibleApp> = matter
            .iter()
            .map(|name| VisibleApp {
                name: name.clone(),
                scope: AppScope::Matter,
                kept: global.contains(name),
            })
            .collect();
        apps.extend(
            global
                .iter()
                .filter(|name| !matter.contains(name))
                .map(|name| VisibleApp {
                    name: name.clone(),
                    scope: AppScope::Global,
                    kept: true,
                }),
        );
        apps.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(apps)
    }

    /// Writes `contents` as the file of `name` in `scope`. Creates the matter
    /// views folder only here. The write goes to a temporary file first, so a
    /// failed write never leaves half an app.
    pub(super) fn write(&self, scope: AppScope, name: &str, contents: &str) -> Result<(), String> {
        let path = self.path_in(scope, name)?;
        let dir = path
            .parent()
            .ok_or_else(|| "Invalid app path".to_string())?;
        fs::create_dir_all(dir).map_err(|e| format!("Failed to create apps directory: {}", e))?;

        let mut temp = tempfile::Builder::new()
            .prefix(&format!(".{name}."))
            .suffix(".tmp")
            .tempfile_in(dir)
            .map_err(|e| format!("Failed to write app file: {}", e))?;
        temp.write_all(contents.as_bytes())
            .and_then(|()| temp.as_file().sync_all())
            .map_err(|e| format!("Failed to write app file: {}", e))?;
        temp.persist(&path)
            .map_err(|e| format!("Failed to write app file: {}", e.error))?;
        Ok(())
    }

    /// Removes the file of `name` in `scope`.
    pub(super) fn remove(&self, scope: AppScope, name: &str) -> Result<(), String> {
        let path = self.path_in(scope, name)?;
        fs::remove_file(&path).map_err(|e| format!("Failed to delete app file: {}", e))
    }

    /// The matter views folder, if `name` may live there. The bundled default
    /// app is never read from or written to a matter folder.
    fn matter_dir_for(&self, name: &str) -> Option<&Path> {
        if name == CLOCK_APP_NAME {
            return None;
        }
        self.matter_views_dir.as_deref()
    }
}

/// True if `dir/.patbeam/matter.json` is a regular file.
fn is_matter(dir: &Path) -> bool {
    join_all(dir, &MATTER_FILE).is_file()
}

fn check_name(name: &str) -> Result<(), String> {
    if is_single_file_name(name) {
        Ok(())
    } else {
        Err("Invalid app name: expected a single file name".to_string())
    }
}

fn join_all(dir: &Path, parts: &[&str]) -> PathBuf {
    parts
        .iter()
        .fold(dir.to_path_buf(), |path, part| path.join(part))
}

fn html_stems(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|s| s.to_str()) == Some("html") {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                names.push(stem.to_string());
            }
        }
    }
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_matter(root: &Path) -> PathBuf {
        let matter = root.to_path_buf();
        fs::create_dir_all(matter.join(".patbeam")).unwrap();
        fs::write(matter.join(".patbeam").join("matter.json"), "{}").unwrap();
        matter
    }

    #[test]
    fn a_matter_is_a_folder_with_a_matter_file_not_a_folder_of_that_name() {
        let temp = tempfile::tempdir().unwrap();
        let global = temp.path().join("apps");

        let matter = make_matter(&temp.path().join("matter"));
        assert!(AppStore::for_working_dir(global.clone(), Some(&matter)).is_matter());

        // Calibration: an `exists()` check accepts a directory named matter.json.
        let fake = temp.path().join("fake");
        fs::create_dir_all(fake.join(".patbeam").join("matter.json")).unwrap();
        assert!(!AppStore::for_working_dir(global.clone(), Some(&fake)).is_matter());

        let plain = temp.path().join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert!(!AppStore::for_working_dir(global.clone(), Some(&plain)).is_matter());
        assert!(!AppStore::for_working_dir(global, None).is_matter());
    }

    #[test]
    fn a_failed_write_leaves_no_temporary_file() {
        // Calibration: temp write + rename without cleanup on failure leaves a
        // `.blocked.*.tmp` file in the folder.
        let temp = tempfile::tempdir().unwrap();
        let global = temp.path().join("apps");
        let store = AppStore::global(global.clone());

        // A non-empty directory at the target path makes the final rename fail.
        fs::create_dir_all(global.join("blocked.html").join("child")).unwrap();
        assert!(store.write(AppScope::Global, "blocked", "new").is_err());

        let leftovers: Vec<_> = fs::read_dir(&global)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
    }
}
