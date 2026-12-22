//! The paths goose loads code or config from outside the sandbox, and the file tools' check
//! against writing them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::launcher::{readonly_flag, with_cwd};
use super::settings::{configured, SandboxConfig};
use super::{CWD_PLACEHOLDER, SANDBOX_COMMAND_KEY};
use crate::config::paths::{Paths, SourceDirs};
use crate::config::Config;

/// Paths relative to the workspace that goose or git load later, outside the sandbox.
const WORKSPACE_READONLY: [&str; 7] = [
    ".agents",
    ".goose",
    ".config/goose",
    ".git/hooks",
    ".git/config",
    ".git/config.worktree",
    ".git/commondir",
];

/// What git loads from a git directory: hooks it runs, config that can name programs, and
/// `commondir`, which moves both somewhere else.
const GIT_DIR_READONLY: [&str; 4] = ["hooks", "config", "config.worktree", "commondir"];

#[cfg(test)]
fn readonly_paths(cwd: &Path) -> Vec<PathBuf> {
    unique(base_paths(cwd))
}

/// Every place goose later reads code or config from, outside any sandbox.
fn base_paths(cwd: &Path) -> Vec<PathBuf> {
    let mut paths = session_paths(cwd);
    let loaded = loaded();
    // Another session's workspace, such as a delegate's parent, or the directory goose started
    // in, which a resumed session can leave different from its own (the CLI changes into the
    // session's directory later). A deleted one has nothing left to load.
    for root in loaded.roots.iter().filter(|root| root.is_dir()) {
        paths.extend(WORKSPACE_READONLY.iter().map(|rel| root.join(rel)));
        let SourceDirs {
            local_recipes,
            local_agents,
            ..
        } = SourceDirs::for_working_dir(root);
        paths.extend(local_recipes.into_iter().chain(local_agents));
    }
    // A plugin directory can be a link to anywhere.
    paths.extend(loaded.dirs.iter().cloned());
    let linked = loaded.linked.iter();
    paths.extend(linked.filter(|path| !cwd.starts_with(path)).cloned());
    paths
}

/// What a session in `cwd` protects from its first command on. A new loader adds its path here.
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
    // A session can run in a subdirectory of a repository, and in a linked worktree or a
    // checkout with a separate git dir `.git` is a file naming the directories git reads.
    if let Ok(canonical) = cwd.canonicalize() {
        let own = canonical.join(".git");
        // The nearest `.git` that names a git directory: one that names none doesn't hide the
        // repository above it.
        let repository = canonical.ancestors().find_map(|dir| {
            let git_dirs = crate::hints::import_files::git_metadata_directories(dir);
            (!git_dirs.is_empty()).then(|| (dir.join(".git"), git_dirs))
        });
        if let Some((dot_git, git_dirs)) = repository {
            // A `.git` file is the pointer to the git directory: rewriting it moves git's hooks
            // and config to wherever it then names.
            if std::fs::symlink_metadata(&dot_git).is_ok_and(|metadata| metadata.is_file()) {
                paths.push(dot_git);
            }
            for git_dir in git_dirs.into_iter().filter(|git_dir| *git_dir != own) {
                paths.extend(GIT_DIR_READONLY.iter().map(|name| git_dir.join(name)));
            }
        }
    }
    paths
}

#[derive(Default)]
struct Loaded {
    roots: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    linked: Vec<PathBuf>,
    launcher_cwds: Vec<PathBuf>,
}

fn loaded() -> std::sync::MutexGuard<'static, Loaded> {
    static LOADED: OnceLock<std::sync::Mutex<Loaded>> = OnceLock::new();
    LOADED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn note(list: &mut Vec<PathBuf>, path: &Path) {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if !list.contains(&path) {
        list.push(path);
    }
}

/// Records a workspace goose loaded code from (plugin hooks at startup, recipes and agents in a
/// session), so its loaders stay protected for the rest of the process whatever directory a
/// session runs in.
pub(crate) fn note_loader_root(root: &Path) {
    note(&mut loaded().roots, root);
}

/// Records a directory goose loaded code from (a plugin), wherever it is, and what the links in
/// it point to outside.
pub(crate) fn note_loaded_dir(dir: &Path) {
    note(&mut loaded().dirs, dir);
    if !super::requested() {
        return;
    }
    for target in links_out_of(dir) {
        note(&mut loaded().linked, &target);
    }
}

/// Each step of a chain of links, since replacing any of them changes what is loaded, and the
/// links in the directories they lead to.
fn links_out_of(dir: &Path) -> Vec<PathBuf> {
    let started = std::env::current_dir().unwrap_or_default();
    let mut targets = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = vec![resolved(dir)];
    while let Some(root) = pending.pop() {
        if !seen.insert(root.clone()) {
            continue;
        }
        let entries = ignore::WalkBuilder::new(&root)
            .standard_filters(false)
            .build();
        for entry in entries.flatten().filter(|entry| entry.path_is_symlink()) {
            let mut at = entry.into_path();
            for _ in 0..MAX_LINKS {
                let Ok(target) = std::fs::read_link(&at) else {
                    break;
                };
                let target = at.parent().unwrap_or(&root).join(target);
                at = match (target.parent(), target.file_name()) {
                    (Some(parent), Some(name)) => resolved(parent).join(name),
                    _ => resolved(&target),
                };
                if !at.starts_with(&root) {
                    targets.push(at.clone());
                }
            }
            // One that contains the workspace isn't protected, and can be the whole disk.
            if at.is_dir() && !at.starts_with(&root) && !started.starts_with(&at) {
                pending.push(at);
            }
        }
    }
    targets
}

/// The base list plus the launcher's own files, which the command it confines could otherwise
/// rewrite: its programs and any argument that names a file (an adapter script,
/// `--config=policy.json`), also one that doesn't exist yet.
pub(super) fn protected_paths(config: &SandboxConfig, cwd: &Path) -> Vec<PathBuf> {
    protected_entries(config, cwd)
        .into_iter()
        .map(|(path, _)| path)
        .collect()
}

/// Each protected path with the comparable form it resolves to.
fn protected_entries(config: &SandboxConfig, cwd: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut paths = base_paths(cwd);
    paths.push(PathBuf::from(&config.command[0]));
    if let Some(status_command) = &config.status_command {
        paths.push(PathBuf::from(&status_command[0]));
    }
    // An argument can name a different file in each working directory (`{cwd}/adapter.mjs`), and
    // a delegate's isn't its parent's: those of every directory so far stay protected.
    let mut loaded = loaded();
    note(&mut loaded.launcher_cwds, cwd);
    let workspace = resolved(cwd);
    paths.extend(launcher_files(config, cwd));
    for dir in loaded.launcher_cwds.iter().chain(&loaded.roots) {
        if dir.is_dir() {
            // Not a directory this session works in: its workspace stays writable.
            let files = launcher_files(config, dir).into_iter();
            paths.extend(files.filter(|path| !workspace.starts_with(resolved(path))));
        }
    }
    drop(loaded);
    unique_resolved(paths)
}

/// The files the launcher's and status command's arguments name in `cwd`.
fn launcher_files(config: &SandboxConfig, cwd: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for argv in std::iter::once(&config.command).chain(&config.status_command) {
        let script = (1..argv.len()).find(|index| !argv[*index].starts_with('-'));
        for (index, arg) in argv.iter().enumerate() {
            let arg = match arg.strip_prefix('-') {
                _ if readonly_flag(arg).is_some() => continue,
                Some(flag) => match flag.split_once('=') {
                    Some((_, value)) => value,
                    None => continue,
                },
                None => arg.as_str(),
            };
            let path = cwd.join(with_cwd(arg, cwd));
            let named = if path.is_dir() {
                script == Some(index) && is_program_dir(&path, index == 1, cwd)
            } else {
                path.is_file()
                    || (!path.exists() && !cwd.starts_with(&path) && looks_like_a_file(arg))
            };
            // A script imports the modules next to it.
            if script == Some(index) && path.is_file() {
                files.extend(
                    resolved(&path)
                        .parent()
                        .filter(|dir| !resolved(cwd).starts_with(dir))
                        .map(Path::to_path_buf),
                );
            }
            if named {
                files.push(path);
            }
        }
    }
    files
}

/// An interpreter also runs a directory (`python3 box/`, `node box/`). Anywhere but right after
/// the program it can be a directory to write in (`--rw /data`), so there it has to look like one.
fn is_program_dir(path: &Path, after_program: bool, cwd: &Path) -> bool {
    let has_entry = || {
        ["__main__.py", "package.json", "index.js"]
            .iter()
            .any(|entry| path.join(entry).exists())
    };
    !resolved(cwd).starts_with(resolved(path)) && (after_program || has_entry())
}

/// Whether an argument that names nothing yet would name a file: the model could create it, and
/// the launcher would run or read it on the next command. Leaves out words (`run`, `--`), mounts
/// and URLs (`/a:/b`), and inline scripts or profiles.
fn looks_like_a_file(arg: &str) -> bool {
    if arg.contains([':', '"', '\'', '$', ';', '|', '&', '<', '>', '(', '\n']) {
        return false;
    }
    let has_extension = Path::new(arg)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.starts_with(|c: char| c.is_ascii_alphabetic()));
    let is_path = ["/", "./", "../", CWD_PLACEHOLDER]
        .iter()
        .any(|prefix| arg.starts_with(prefix));
    is_path || (has_extension && !arg.contains(char::is_whitespace))
}

/// The file tools run inside goose, outside the launcher. With a sandbox asked for they may
/// not write where the shell can't: one `write` to config.yaml would otherwise turn the
/// sandbox off for the next command.
pub fn file_write_refusal(path: &Path, cwd: &Path) -> Option<String> {
    let protected = match configured() {
        Ok(None) => return None,
        Ok(Some(config)) => protected_entries(&config, cwd),
        // Which programs are launcher code is unknown, so nothing is written, as nothing runs.
        Err(error) => {
            return Some(format!(
                "{} was not written: the sandbox settings are unusable ({error})",
                path.display()
            ))
        }
    };
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    // The target, and every directory `write` would create on the way: `.goose/x/../../out`
    // creates `.goose/x` although the file lands outside. Directories that already exist,
    // also reached through `..` from one that doesn't yet, are only passed through.
    let mut prefix = PathBuf::new();
    let mut checked = Vec::new();
    for component in path.components() {
        prefix.push(component);
        let real = resolved(&prefix);
        if prefix == path || std::fs::symlink_metadata(&real).is_err() {
            checked.push(real);
        }
    }
    for real in checked {
        let target = comparable(&real);
        if let Some((protected, _)) = protected.iter().find(|(_, real)| target.starts_with(real)) {
            return Some(format!(
                "{} is read-only while {SANDBOX_COMMAND_KEY} is set: goose loads {} outside the sandbox",
                path.display(),
                protected.display()
            ));
        }
    }
    hard_link_refusal(&path)
}

/// goose starts a recipe's extensions outside the launcher, so with a sandbox asked for it only
/// runs recipes the shell can't rewrite. `dir` is the recipe's directory, all of which has to be
/// protected: a template can include the files next to it. Directories protected only since
/// another session loaded from them don't count: the model may have written there before.
pub(crate) fn recipe_refusal(dir: &Path, cwd: &Path) -> Option<String> {
    let protected = match configured() {
        Ok(None) => return None,
        Ok(Some(_)) => unique_resolved(session_paths(cwd)),
        Err(error) => return Some(format!("the sandbox settings are unusable ({error})")),
    };
    let target = comparable(&resolved(dir));
    if protected.iter().any(|(_, real)| target.starts_with(real)) {
        return None;
    }
    Some(format!(
        "{} is not a protected directory, and goose starts a recipe's extensions outside the \
         sandbox. While {SANDBOX_COMMAND_KEY} is set, keep recipes in a recipe directory such \
         as .goose/recipes",
        dir.display()
    ))
}

/// The model picks a delegate's directory `dir`, and a launcher argument can name a file that
/// depends on it (`{cwd}/adapter.mjs`). One the session in `parent` doesn't protect could be the
/// model's, and the delegate's first check would run it as the launcher.
pub(crate) fn delegate_dir_refusal(dir: &Path, parent: &Path) -> Option<String> {
    let config = match configured() {
        Ok(None) => return None,
        Ok(Some(config)) => config,
        Err(error) => return Some(format!("the sandbox settings are unusable ({error})")),
    };
    let protected = unique_resolved(
        session_paths(parent)
            .into_iter()
            .chain(launcher_files(&config, parent))
            .collect(),
    );
    let file = launcher_files(&config, dir).into_iter().find(|file| {
        let target = comparable(&resolved(file));
        !protected.iter().any(|(_, real)| target.starts_with(real))
    })?;
    Some(format!(
        "a delegate can't work in {}: the sandbox launcher would load {} there, which this \
         session doesn't protect. Name the launcher's files by a fixed absolute path",
        dir.display(),
        file.display()
    ))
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
fn resolved(path: &Path) -> PathBuf {
    resolved_within(path, 0)
}

/// Linux gives up after 40 links in one lookup; so does this.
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

/// macOS and Windows file systems ignore case by default, so `.GIT/HOOKS` is `.git/hooks`.
fn comparable(path: &Path) -> PathBuf {
    if cfg!(any(target_os = "macos", windows)) {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_path_buf()
    }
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

    #[test]
    fn launcher_programs_are_protected_and_paths_listed_once() {
        let config = SandboxConfig {
            command: vec!["/opt/box/run".into()],
            status_command: Some(vec!["/opt/box/status".into()]),
        };
        let paths = protected_paths(&config, Path::new("/w"));
        assert!(paths.contains(&PathBuf::from("/opt/box/run")));
        assert!(paths.contains(&PathBuf::from("/opt/box/status")));
        assert_eq!(unique(paths.clone()), paths);
        let tools = tempfile::tempdir().unwrap();
        let tools = tools.path().canonicalize().unwrap();
        let adapter = tools.join("adapter.mjs");
        std::fs::write(&adapter, "").unwrap();
        let adapter = adapter.to_str().unwrap().to_string();
        let interpreted = SandboxConfig {
            command: vec!["/usr/bin/node".into(), adapter.clone(), "--".into()],
            status_command: None,
        };
        let paths = protected_paths(&interpreted, Path::new("/w"));
        assert!(
            paths.contains(&tools),
            "with the modules it imports: {paths:?}"
        );
        let elsewhere = tempfile::tempdir().unwrap();
        protected_paths(&interpreted, elsewhere.path());
        let inside = protected_paths(&interpreted, &tools.join("work"));
        assert!(inside.contains(&PathBuf::from(&adapter)), "{inside:?}");
        assert!(!inside.contains(&tools), "{inside:?}");
        assert!(!paths.contains(&PathBuf::from("--")));
        let a = PathBuf::from("/a");
        let b = PathBuf::from("/b");
        assert_eq!(
            unique(vec![a.clone(), b.clone(), a.join("x"), a.clone()]),
            vec![a, b]
        );
    }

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
    fn workspaces_goose_loaded_from_stay_protected_from_any_session() {
        let started = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        note_loader_root(started.path());
        let paths = readonly_paths(session.path());
        let started = std::path::absolute(started.path()).unwrap();
        for rel in [".agents", ".goose"] {
            assert!(
                paths.iter().any(|path| started.join(rel).starts_with(path)),
                "{rel} of the start directory: {paths:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn adapter_scripts_are_protected_wherever_they_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        std::fs::write(cwd.join("adapter.mjs"), "").unwrap();
        std::fs::write(cwd.join("status.mjs"), "").unwrap();
        std::fs::write(cwd.join("policy.json"), "").unwrap();
        let config = SandboxConfig {
            command: vec![
                "/usr/bin/node".into(),
                "{cwd}/adapter.mjs".into(),
                "--config={cwd}/policy.json".into(),
                "--write".into(),
                "{cwd}".into(),
                "{readonly:--deny}".into(),
            ],
            status_command: Some(vec!["/usr/bin/node".into(), "status.mjs".into()]),
        };
        let paths = protected_paths(&config, &cwd);
        assert!(paths.contains(&cwd.join("adapter.mjs")), "{paths:?}");
        assert!(paths.contains(&cwd.join("status.mjs")), "{paths:?}");
        assert!(paths.contains(&cwd.join("policy.json")), "{paths:?}");
        assert!(!paths.contains(&cwd), "the workspace itself stays writable");
    }

    #[test]
    fn launcher_files_are_protected_before_they_exist() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let tools = tools.path().canonicalize().unwrap();
        let absent = tools.join("new/adapter");
        let cache = tools.join("cache");
        std::fs::create_dir(&cache).unwrap();
        let text = |path: &Path| path.to_str().unwrap().to_string();
        let files = |args: &[&str]| {
            let config = SandboxConfig {
                command: std::iter::once("/usr/bin/python3")
                    .chain(args.iter().copied())
                    .map(String::from)
                    .collect(),
                status_command: None,
            };
            launcher_files(&config, &cwd)
                .into_iter()
                .filter(|path| path != Path::new("/usr/bin/python3"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            files(&[
                &text(&absent),
                "{cwd}/adapter.py",
                "--config=policy.json",
                "./run"
            ]),
            [
                absent.clone(),
                cwd.join("adapter.py"),
                cwd.join("policy.json"),
                cwd.join("./run")
            ]
        );
        let profile = "(version 1)(import \"system.sb\")";
        let others = [
            "run",
            "--",
            "{cwd}",
            "--volume={cwd}:/work",
            "1.5",
            profile,
            &text(&cache),
        ];
        assert_eq!(files(&others), Vec::<PathBuf>::new());
        assert_eq!(files(&["-c", "/opt/box/run \"$@\""]), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_directory_the_launcher_runs_is_protected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let [work, app, data] = ["work", "app", "data"].map(|name| root.join(name));
        for dir in [&work, &app, &data] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(app.join("__main__.py"), "").unwrap();
        std::fs::write(work.join("package.json"), "").unwrap();
        let [app_arg, data_arg] = [&app, &data].map(|path| path.to_str().unwrap());
        for (args, protected) in [
            (vec![app_arg], Some(&app)),
            (vec!["-I", app_arg], Some(&app)),
            (vec![data_arg], Some(&data)),
            (vec!["--rw", data_arg], None),
            (vec!["{cwd}"], None),
            (vec!["{cwd}/.."], None),
        ] {
            let config = SandboxConfig {
                command: std::iter::once("/opt/box/run")
                    .chain(args.iter().copied())
                    .map(String::from)
                    .collect(),
                status_command: None,
            };
            let mut files = launcher_files(&config, &work);
            files.retain(|path| path != Path::new("/opt/box/run"));
            assert_eq!(files.iter().collect::<Vec<_>>(), Vec::from_iter(protected));
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_a_plugin_are_followed_to_every_step() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let [hooks, work] = ["plugin/hooks", "work"].map(|name| root.join(name));
        std::fs::create_dir_all(&hooks).unwrap();
        std::fs::create_dir(&work).unwrap();
        std::fs::write(hooks.join("own.py"), "").unwrap();
        std::fs::write(work.join("real.py"), "").unwrap();
        symlink("real.py", work.join("check.py")).unwrap();
        symlink("../../work/check.py", hooks.join("check.py")).unwrap();
        symlink("own.py", hooks.join("inside.py")).unwrap();
        assert_eq!(
            links_out_of(&root.join("plugin")),
            [work.join("check.py"), work.join("real.py")]
        );

        // Through a linked directory, which can also link back.
        let [shared, plugin] = ["shared", "linked"].map(|name| root.join(name));
        std::fs::create_dir(&shared).unwrap();
        std::fs::create_dir(&plugin).unwrap();
        symlink(&shared, plugin.join("code")).unwrap();
        symlink(work.join("real.py"), shared.join("check")).unwrap();
        symlink(&plugin, shared.join("back")).unwrap();
        let targets = links_out_of(&plugin);
        for target in [&shared, &work.join("real.py")] {
            assert!(targets.contains(target), "{targets:?}");
        }
    }

    #[test]
    fn a_parents_launcher_files_stay_protected_from_its_delegate() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(parent.join("src")).unwrap();
        let adapter = parent.join("adapter.mjs");
        std::fs::write(&adapter, "").unwrap();
        let config = SandboxConfig {
            command: vec!["/usr/bin/node".into(), "{cwd}/adapter.mjs".into()],
            status_command: None,
        };
        assert!(protected_paths(&config, &parent).contains(&adapter));
        let paths = protected_paths(&config, &parent.join("src"));
        assert!(paths.contains(&adapter), "{paths:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_plugin_linked_from_elsewhere_stays_protected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let shared = root.join("shared/demo");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::create_dir_all(root.join("work/.agents/plugins")).unwrap();
        let link = root.join("work/.agents/plugins/demo");
        std::os::unix::fs::symlink(&shared, &link).unwrap();
        note_loaded_dir(&link);
        let config = SandboxConfig {
            command: vec!["/bin/sh".into()],
            status_command: None,
        };
        let protected = protected_entries(&config, &root.join("elsewhere"));
        let target = comparable(&resolved(&shared.join("hooks/hooks.json")));
        assert!(
            protected.iter().any(|(_, real)| target.starts_with(real)),
            "{protected:?}"
        );
    }

    #[test]
    fn a_session_in_a_subdirectory_protects_its_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let paths = readonly_paths(&repo.join("src"));
        for name in ["hooks", "config", "config.worktree", "commondir"] {
            assert!(
                paths.contains(&repo.join(".git").join(name)),
                "{name}: {paths:?}"
            );
        }
        let at_top = readonly_paths(&repo);
        assert!(
            at_top.contains(&repo.join(".git/commondir")),
            "in its own directory too: {at_top:?}"
        );
    }

    #[test]
    fn a_git_file_that_names_nothing_does_not_hide_the_repository_above() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(repo.join("vendor/lib/src")).unwrap();
        std::fs::write(repo.join("vendor/lib/.git"), "not a pointer\n").unwrap();
        let paths = readonly_paths(&repo.join("vendor/lib/src"));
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
            let paths = readonly_paths(&cwd);
            for path in [
                linked.join(".git"),
                own.join("commondir"),
                root.join("main/.git/commondir"),
            ] {
                assert!(paths.contains(&path), "{}: {paths:?}", path.display());
            }
        }
    }

    #[test]
    fn readonly_paths_cover_workspace_loaders() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let paths = readonly_paths(cwd);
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
