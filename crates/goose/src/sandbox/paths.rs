//! Where the file tools may write with a sandbox configured, and the paths in there (and
//! elsewhere) that goose or git load code or config from outside it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use super::settings::configured;
use super::SANDBOX_COMMAND_KEY;
use crate::config::paths::{Paths, SourceDirs};
use crate::config::Config;

/// Paths relative to the workspace that goose loads later, outside the sandbox.
const WORKSPACE_READONLY: [&str; 3] = [".agents", ".goose", ".config/goose"];

/// Directories the file tools don't write to at any depth: goose or git load code or config from
/// them when run there, and a `.git` file names another directory to load it from.
const LOADED_DIRS: [&str; 5] = [
    ".git",
    ".goose",
    ".agents",
    ".config/goose",
    ".claude/agents",
];

/// The paths a launcher has to keep read-only for a session in `cwd`.
pub(super) fn protected_paths(cwd: &Path) -> Vec<PathBuf> {
    protected_entries(cwd)
        .into_iter()
        .map(|(path, _)| path)
        .collect()
}

/// Each protected path with the comparable form it resolves to.
fn protected_entries(cwd: &Path) -> Vec<(PathBuf, PathBuf)> {
    unique_resolved(session_paths(cwd))
}

/// Every place goose or git later read code or config from. A new loader adds its path here.
fn session_paths(cwd: &Path) -> Vec<PathBuf> {
    let mut paths = vec![
        Paths::config_dir(),
        Paths::plugins_dir(),
        Paths::agents_dir(),
    ];
    // Sessions keep the extensions a resume starts again, and the scheduler runs its recipes
    // headless: both start code outside the sandbox.
    let data = Paths::data_dir();
    paths.extend([
        data.join(crate::session::session_manager::SESSIONS_FOLDER),
        data.join("schedule.json"),
        data.join("scheduled_recipes"),
    ]);
    // Relative entries (GOOSE_RECIPE_PATH, GOOSE_ADDITIONAL_CONFIG_FILES) are read from
    // goose's own directory, but the launcher runs in the session's.
    let absolute = |path: &PathBuf| std::path::absolute(path).unwrap_or_else(|_| path.clone());
    paths.extend(SourceDirs::for_working_dir(cwd).all().map(absolute));
    paths.extend(Config::global().config_paths().iter().map(absolute));
    paths.extend(WORKSPACE_READONLY.iter().map(|rel| cwd.join(rel)));
    paths.extend(git_paths(cwd));
    paths
}

/// What git loads from a git directory: hooks it runs, config that can name programs, and
/// `commondir`, which moves both somewhere else. Launchers hold a missing path with an empty
/// placeholder, and git doesn't run with an empty `commondir`, so it's listed only if it exists.
fn git_dir_paths(git_dir: &Path) -> Vec<PathBuf> {
    let mut paths = ["hooks", "config", "config.worktree"]
        .map(|name| git_dir.join(name))
        .to_vec();
    let commondir = git_dir.join("commondir");
    if std::fs::symlink_metadata(&commondir).is_ok() {
        paths.push(commondir);
    }
    paths
}

/// A session can run in a subdirectory of a repository, and in a linked worktree or a checkout
/// with a separate git dir `.git` is a file naming the directories git reads.
fn git_paths(cwd: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let own = cwd.join(".git");
    let canonical = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    // The nearest `.git` that names a git directory: one that names none doesn't hide the
    // repository above it.
    let repository = canonical.ancestors().find_map(|dir| {
        let git_dirs = crate::hints::import_files::git_metadata_directories(dir);
        (!git_dirs.is_empty()).then(|| (dir.join(".git"), git_dirs))
    });
    match std::fs::symlink_metadata(&own) {
        Ok(metadata) if metadata.is_dir() => {
            paths.extend(git_dir_paths(&own));
        }
        // A command could create one that names its own git directory. Below a repository it
        // isn't listed either: git stops at the placeholder.
        Err(_) if repository.is_some() => {}
        _ => paths.push(own),
    }
    let own = canonical.join(".git");
    if let Some((dot_git, git_dirs)) = repository {
        // A `.git` file is the pointer to the git directory: rewriting it moves git's hooks
        // and config to wherever it then names.
        if std::fs::symlink_metadata(&dot_git).is_ok_and(|metadata| metadata.is_file()) {
            paths.push(dot_git);
        }
        for git_dir in git_dirs.into_iter().filter(|git_dir| *git_dir != own) {
            paths.extend(git_dir_paths(&git_dir));
        }
    }
    paths
}

/// The file tools run inside goose, outside the launcher. With a sandbox asked for they write
/// only in the working directory, and not to the protected paths in it: one `write` to
/// config.yaml would otherwise turn the sandbox off for the next command.
pub fn file_write_refusal(path: &Path, cwd: &Path) -> Option<String> {
    let usable = match configured() {
        Ok(None) => return None,
        Ok(Some(config)) => config.check_outside(cwd),
        Err(error) => Err(error),
    };
    if let Err(error) = usable {
        return Some(format!(
            "{} was not written: the sandbox settings are unusable ({error})",
            path.display()
        ));
    }
    let real = resolved(path);
    // Exact: both are spelled as on disk, and `Work` can be another directory than `work`.
    if !is_below(&real, &resolved(cwd)) {
        return Some(format!(
            "{} was not written: while {SANDBOX_COMMAND_KEY} is set, files are only written \
             inside the working directory {}",
            path.display(),
            cwd.display()
        ));
    }
    let target = comparable(&real);
    let protected = protected_entries(cwd)
        .into_iter()
        .find(|(_, real)| target.starts_with(real))
        .map(|(path, _)| path)
        .or_else(|| loaded_dir(&real, cwd));
    if let Some(protected) = protected {
        return Some(format!(
            "{} is read-only while {SANDBOX_COMMAND_KEY} is set: goose or git load {} outside the sandbox",
            path.display(),
            protected.display()
        ));
    }
    hard_link_refusal(&real)
}

fn loaded_dir(real: &Path, cwd: &Path) -> Option<PathBuf> {
    let cwd = resolved(cwd);
    real.ancestors()
        .take_while(|dir| comparable(dir) != comparable(&cwd))
        .find(|dir| {
            LOADED_DIRS
                .iter()
                .any(|name| comparable(dir).ends_with(name))
        })
        .map(Path::to_path_buf)
}

/// Whether `path` is somewhere below `cwd`.
fn is_below(path: &Path, cwd: &Path) -> bool {
    path != cwd && path.starts_with(cwd)
}

/// Whether following `path` goes through something below `cwd`, also when a link there leads out
/// again: replacing that link changes what `path` names.
pub(super) fn passes_through(path: &Path, cwd: &Path) -> bool {
    passes_through_within(path, &comparable(&resolved(cwd)), 0)
}

fn passes_through_within(path: &Path, cwd: &Path, depth: usize) -> bool {
    if depth > MAX_LINKS {
        return true;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            part => {
                out.push(part);
                if is_below(&comparable(&out), cwd) {
                    return true;
                }
                if let Ok(target) = std::fs::read_link(&out) {
                    let parent = out.parent().map(Path::to_path_buf).unwrap_or_default();
                    if passes_through_within(&parent.join(target), cwd, depth + 1) {
                        return true;
                    }
                    out = resolved(&out);
                }
            }
        }
    }
    false
}

/// A second name for a file elsewhere (a hard link made from the workspace) can't be told
/// apart from the path alone, and writing through it changes the protected file.
#[cfg(unix)]
fn hard_link_refusal(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    (meta.is_file() && meta.nlink() > 1).then(|| {
        format!(
            "{} was not written: it has {} hard links while {SANDBOX_COMMAND_KEY} is set, and one may be a file goose loads outside the sandbox",
            path.display(),
            meta.nlink()
        )
    })
}

#[cfg(not(unix))]
fn hard_link_refusal(_path: &Path) -> Option<String> {
    None
}

/// Resolves the path the way the kernel will: symlinks as far as it exists, then `..`
/// lexically through the directories a write would create. Neither a link in the workspace
/// (also one to a file not created yet) nor a missing directory can then alias a protected
/// path.
pub(super) fn resolved(path: &Path) -> PathBuf {
    resolved_within(path, 0)
}

/// Ends a loop of links; Linux gives up on a lookup after as many.
const MAX_LINKS: usize = 40;

fn resolved_within(path: &Path, depth: usize) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            part => {
                out.push(part);
                if let Ok(real) = out.canonicalize() {
                    out = real;
                } else if depth < MAX_LINKS {
                    // A dangling link: a write through it creates its target.
                    if let Ok(target) = std::fs::read_link(&out) {
                        let parent = out.parent().map(Path::to_path_buf).unwrap_or_default();
                        out = resolved_within(&parent.join(target), depth + 1);
                    }
                }
            }
        }
    }
    out
}

/// One spelling for every name a file system may take for the same one, to refuse by. Many
/// ignore case, also on Linux, and by Unicode's rules: on macOS `.agent\u{17f}` is `.agents` and
/// `.con\u{fb01}g` is `.config`. The round trip through upper case folds those.
fn comparable(path: &Path) -> PathBuf {
    let name: String = path.to_string_lossy().nfd().collect();
    PathBuf::from(name.to_lowercase().to_uppercase().to_lowercase())
}

#[cfg(test)]
fn unique(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    unique_resolved(paths)
        .into_iter()
        .map(|(path, _)| path)
        .collect()
}

/// A launcher treats each entry as its whole subtree, so an entry that resolves inside
/// another adds nothing, and an engine that holds absent paths with placeholders can trip
/// on the pair. Compared resolved: a child that is a symlink out of its parent stays.
fn unique_resolved(paths: Vec<PathBuf>) -> Vec<(PathBuf, PathBuf)> {
    let mut seen = HashSet::new();
    let paths: Vec<(PathBuf, PathBuf)> = paths
        .into_iter()
        .filter(|path| !path.as_os_str().is_empty() && seen.insert(path.clone()))
        .map(|path| {
            let real = comparable(&resolved(&path));
            (path, real)
        })
        .collect();
    paths
        .iter()
        .filter(|(path, real)| {
            !paths.iter().any(|(other, other_real)| {
                other != path && path.starts_with(other) && real.starts_with(other_real)
            })
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn nested_entries_are_listed_once_unless_a_link_leaves_the_parent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let goose = root.join(".goose");
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        assert_eq!(
            unique(vec![goose.clone(), goose.join("agents"), PathBuf::new()]),
            vec![goose.clone()]
        );
        std::fs::create_dir_all(&goose).unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere"), goose.join("recipes")).unwrap();
        assert_eq!(
            unique(vec![goose.clone(), goose.join("recipes")]),
            vec![goose.clone(), goose.join("recipes")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_workspace_is_noticed_on_the_way() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let [work, tools] = ["work", "tools"].map(|name| root.join(name));
        std::fs::create_dir(&work).unwrap();
        std::fs::create_dir(&tools).unwrap();
        std::fs::write(tools.join("box"), "").unwrap();
        // Out of the workspace and back: tools/box is what runs, through a link in work.
        symlink(tools.join("box"), work.join("box")).unwrap();
        symlink(work.join("box"), tools.join("via-work")).unwrap();
        symlink("box", tools.join("alias")).unwrap();
        symlink(&work, root.join("work-link")).unwrap();
        symlink("loop", tools.join("loop")).unwrap();
        for path in [
            work.join("box"),
            work.join("missing"),
            tools.join("via-work"),
            root.join("work-link/box"),
            tools.join("../work/box"),
            tools.join("loop"),
        ] {
            assert!(passes_through(&path, &work), "{}", path.display());
        }
        for path in [
            tools.join("box"),
            tools.join("alias"),
            work.clone(),
            root.join("work-link"),
            root.join("work-other/box"),
        ] {
            assert!(!passes_through(&path, &work), "{}", path.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn resolved_follows_links_and_missing_parents() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
        std::os::unix::fs::symlink(root.join(".git/hooks"), root.join("link")).unwrap();
        let hooks = root.join(".git/hooks/x");
        assert_eq!(resolved(&root.join("link/x")), hooks);
        assert_eq!(resolved(&root.join("new/dir/../../.git/hooks/x")), hooks);
        assert_eq!(resolved(&root.join("./.git/./hooks/x")), hooks);
        assert_eq!(resolved(&root.join("new/../link/x")), hooks);
        // A link to a file not created yet resolves to where the write would land.
        std::os::unix::fs::symlink(root.join(".git/hooks/post-merge"), root.join("dangling"))
            .unwrap();
        assert_eq!(
            resolved(&root.join("dangling")),
            root.join(".git/hooks/post-merge")
        );
        // A loop ends instead of recursing forever.
        std::os::unix::fs::symlink(root.join("loop-b"), root.join("loop-a")).unwrap();
        std::os::unix::fs::symlink(root.join("loop-a"), root.join("loop-b")).unwrap();
        let _ = resolved(&root.join("loop-a"));
    }

    #[test]
    fn directories_goose_or_git_load_are_found_at_any_depth() {
        let dir = tempfile::tempdir().unwrap();
        // The names count below the working directory, not above it.
        let cwd = dir.path().canonicalize().unwrap().join(".agents/work");
        std::fs::create_dir_all(&cwd).unwrap();
        for (file, loaded) in [
            (".git", ".git"),
            ("vendor/lib/.git/config", "vendor/lib/.git"),
            ("pkg/.agents/plugins/x/.mcp.json", "pkg/.agents"),
            ("pkg/.goose/recipes/x.yaml", "pkg/.goose"),
            ("pkg/.config/goose/config.yaml", "pkg/.config/goose"),
            ("pkg/.claude/agents/x.md", "pkg/.claude/agents"),
        ] {
            assert_eq!(
                loaded_dir(&cwd.join(file), &cwd),
                Some(cwd.join(loaded)),
                "{file}"
            );
        }
        for file in [
            ".gitignore",
            ".github/workflows/ci.yml",
            ".goosehints",
            ".claude/settings.json",
            "agents/x.md",
        ] {
            assert_eq!(loaded_dir(&cwd.join(file), &cwd), None, "{file}");
        }
    }

    #[test]
    fn other_spellings_of_a_loaded_directory_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        for file in [
            ".GIT/hooks/pre-commit",
            "pkg/.agent\u{17f}/plugins/x/.mcp.json",
            "pkg/.con\u{fb01}g/goose/config.yaml",
        ] {
            assert!(loaded_dir(&cwd.join(file), &cwd).is_some(), "{file}");
        }
    }

    #[test]
    fn a_missing_git_file_is_listed_only_outside_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        assert!(protected_paths(&repo).contains(&repo.join(".git")));
        std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        assert!(!protected_paths(&repo).contains(&repo.join(".git")));
        let paths = protected_paths(&repo.join("src"));
        assert!(
            !paths
                .iter()
                .any(|path| path.starts_with(repo.join("src/.git"))),
            "{paths:?}"
        );
    }

    #[test]
    fn a_session_in_a_subdirectory_protects_its_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let paths = protected_paths(&repo.join("src"));
        for name in ["hooks", "config", "config.worktree"] {
            assert!(
                paths.contains(&repo.join(".git").join(name)),
                "{name}: {paths:?}"
            );
        }
        let commondir = repo.join(".git/commondir");
        for cwd in [repo.clone(), repo.join("src")] {
            assert!(!protected_paths(&cwd).contains(&commondir));
        }
        std::fs::write(&commondir, ".\n").unwrap();
        for cwd in [repo.clone(), repo.join("src")] {
            assert!(protected_paths(&cwd).contains(&commondir));
        }
    }

    #[test]
    fn a_git_file_that_names_nothing_does_not_hide_the_repository_above() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(repo.join("vendor/lib/src")).unwrap();
        std::fs::write(repo.join("vendor/lib/.git"), "not a pointer\n").unwrap();
        let paths = protected_paths(&repo.join("vendor/lib/src"));
        for name in ["hooks", "config"] {
            assert!(
                paths.contains(&repo.join(".git").join(name)),
                "{name}: {paths:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_git_file_of_a_linked_worktree_is_protected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let own = root.join("main/.git/worktrees/linked");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("commondir"), "../..\n").unwrap();
        let linked = root.join("linked");
        std::fs::create_dir_all(linked.join("src")).unwrap();
        std::fs::write(linked.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
        for cwd in [linked.clone(), linked.join("src")] {
            let paths = protected_paths(&cwd);
            for path in [linked.join(".git"), own.join("commondir")] {
                assert!(paths.contains(&path), "{}: {paths:?}", path.display());
            }
        }
    }

    #[test]
    fn readonly_paths_cover_workspace_loaders() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let paths = protected_paths(cwd);
        for rel in [
            ".agents",
            ".goose",
            ".config/goose",
            ".git/hooks",
            ".git/config",
            ".git/config.worktree",
            ".goose/recipes",
            ".claude/agents",
        ] {
            assert!(
                paths.iter().any(|path| cwd.join(rel).starts_with(path)),
                "{rel}"
            );
        }
        assert!(
            !paths.contains(&cwd.join(".goose/recipes")),
            "nested entries are listed once, under their ancestor"
        );
        assert!(paths.contains(&Paths::config_dir()));
        assert!(paths.contains(&Paths::plugins_dir()));
        assert!(paths.iter().all(|path| path.is_absolute()));
    }
}
