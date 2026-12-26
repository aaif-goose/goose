use etcetera::{choose_app_strategy, AppStrategy, AppStrategyArgs};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub struct Paths;

impl Paths {
    fn get_dir(dir_type: DirType) -> PathBuf {
        if let Some(base) = Self::path_root() {
            match dir_type {
                DirType::Config => base.join("config"),
                DirType::Data => base.join("data"),
                DirType::State => base.join("state"),
                DirType::Plugins => base.join(".agents").join("plugins"),
                DirType::Agents => base.join(".agents").join("agents"),
                DirType::AgentsHome => base.join(".agents"),
            }
        } else {
            // NOTE: "Block" is kept here for backwards compatibility with existing
            // user config/data directories (e.g. ~/Library/Application Support/Block/goose/).
            // Changing this would orphan existing installations.
            let strategy = choose_app_strategy(AppStrategyArgs {
                top_level_domain: "Block".to_string(),
                author: "Block".to_string(),
                app_name: "goose".to_string(),
            })
            .expect("goose requires a home dir");

            match dir_type {
                DirType::Config => strategy.config_dir(),
                DirType::Data => strategy.data_dir(),
                DirType::State => strategy.state_dir().unwrap_or(strategy.data_dir()),
                DirType::Plugins => strategy.home_dir().join(".agents").join("plugins"),
                DirType::Agents => strategy.home_dir().join(".agents").join("agents"),
                DirType::AgentsHome => strategy.home_dir().join(".agents"),
            }
        }
    }

    pub(crate) fn path_root() -> Option<PathBuf> {
        Self::validated_path_root(std::env::var_os("GOOSE_PATH_ROOT"))
    }

    fn validated_path_root(value: Option<OsString>) -> Option<PathBuf> {
        value.map(PathBuf::from).filter(|path| path.is_absolute())
    }

    pub fn config_dir() -> PathBuf {
        Self::get_dir(DirType::Config)
    }

    pub fn data_dir() -> PathBuf {
        Self::get_dir(DirType::Data)
    }

    pub fn state_dir() -> PathBuf {
        Self::get_dir(DirType::State)
    }

    pub fn plugins_dir() -> PathBuf {
        Self::get_dir(DirType::Plugins)
    }

    pub fn agents_dir() -> PathBuf {
        Self::get_dir(DirType::Agents)
    }

    pub fn agents_home_dir() -> PathBuf {
        Self::get_dir(DirType::AgentsHome)
    }

    pub fn in_agents_home_dir(subpath: &str) -> PathBuf {
        Self::agents_home_dir().join(subpath)
    }

    pub fn in_state_dir(subpath: &str) -> PathBuf {
        Self::state_dir().join(subpath)
    }

    pub fn in_config_dir(subpath: &str) -> PathBuf {
        Self::config_dir().join(subpath)
    }

    pub fn in_data_dir(subpath: &str) -> PathBuf {
        Self::data_dir().join(subpath)
    }
}

/// Where Summon looks for recipes and agents. Kept with goose's other paths because the
/// sandbox has to keep every one of them read-only: a recipe can start extensions outside it.
pub struct SourceDirs {
    pub local_recipes: Vec<PathBuf>,
    pub global_recipes: Vec<PathBuf>,
    pub local_agents: Vec<PathBuf>,
    pub global_agents: Vec<PathBuf>,
}

impl SourceDirs {
    pub fn for_working_dir(working_dir: &Path) -> Self {
        let home = dirs::home_dir();
        let config = Paths::config_dir();

        let local_recipes = vec![
            working_dir.join(".goose/recipes"),
            working_dir.join(".agents/recipes"),
        ];

        let global_recipes = std::env::var("GOOSE_RECIPE_PATH")
            .ok()
            .into_iter()
            .flat_map(|p| {
                let sep = if cfg!(windows) { ';' } else { ':' };
                p.split(sep).map(PathBuf::from).collect::<Vec<_>>()
            })
            .chain(
                [
                    home.as_ref().map(|h| h.join(".goose/recipes")),
                    Some(config.join("recipes")),
                    home.as_ref().map(|h| h.join(".agents/recipes")),
                ]
                .into_iter()
                .flatten(),
            )
            .collect();

        let local_agents = vec![
            working_dir.join(".goose/agents"),
            working_dir.join(".claude/agents"),
            working_dir.join(".agents/agents"),
        ];

        let global_agents = [
            home.as_ref().map(|h| h.join(".goose/agents")),
            home.as_ref().map(|h| h.join(".agents/agents")),
            Some(config.join("agents")),
            home.as_ref().map(|h| h.join(".claude/agents")),
        ]
        .into_iter()
        .flatten()
        .collect();

        Self {
            local_recipes,
            global_recipes,
            local_agents,
            global_agents,
        }
    }

    pub fn all(&self) -> impl Iterator<Item = &PathBuf> {
        self.local_recipes
            .iter()
            .chain(&self.global_recipes)
            .chain(&self.local_agents)
            .chain(&self.global_agents)
    }
}

enum DirType {
    Config,
    Data,
    State,
    Plugins,
    Agents,
    AgentsHome,
}

#[cfg(test)]
thread_local! {
    /// How many `IsolatedPathRoot` guards are alive on this thread.
    ///
    /// `Config::global()` uses this to decide whether the caller belongs to an
    /// isolated test: readers outside a guard must keep seeing the one
    /// process-wide config, or a test that resolves the global twice around an
    /// `await` would get two different configs when a guard is taken elsewhere
    /// in between.
    static ISOLATED_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether the calling thread is inside an `IsolatedPathRoot` guard.
#[cfg(test)]
pub(crate) fn is_isolated() -> bool {
    ISOLATED_DEPTH.with(|depth| depth.get() > 0)
}

/// Points every dir a test could read at a private root for the guard's lifetime,
/// so the test never depends on the developer's own machine.
///
/// Three variables, because one is not enough:
///
/// - `GOOSE_PATH_ROOT` covers everything that goes through `Paths`.
/// - `HOME` covers what does not: the summon extension discovers agents and
///   recipes under `dirs::home_dir()`, which reads `HOME` directly and never
///   consults `Paths`. A developer's `~/.claude/agents` would otherwise appear in
///   the platform-extension snapshot.
/// - `INSTA_WORKSPACE_ROOT` keeps `insta` from shelling out to `cargo metadata`
///   to find its snapshot directory. With `HOME` pinned it would run the rustup
///   shim, which then has no toolchain to find and stalls instead of failing.
///   The value is the workspace root, which is the parent of this crate.
///
/// The guard holds the process-wide environment lock, so a test that also needs
/// other variables must list them here instead of calling `env_lock::lock_env`
/// itself: that lock is not reentrant and a second call in the same thread
/// deadlocks.
#[cfg(test)]
pub(crate) struct IsolatedPathRoot {
    _guard: env_lock::EnvGuard<'static>,
    _temp: tempfile::TempDir,
}

#[cfg(test)]
impl IsolatedPathRoot {
    /// Isolate with no other variables pinned.
    pub(crate) fn new() -> Self {
        Self::with_env(std::iter::empty::<(&'static str, Option<&'static str>)>())
    }

    /// Isolate and pin `extra` alongside the isolation variables, under one lock.
    ///
    /// The path values are leaked because `EnvGuard` has to outlive the temporary
    /// strings they come from and the guard itself lives for the whole test.
    /// A handful of small strings per test is not worth threading a lifetime
    /// through every caller.
    pub(crate) fn with_env<'a>(
        extra: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    ) -> Self {
        let temp = tempfile::tempdir().expect("temp dir for an isolated path root");
        let root: &'static str = Box::leak(temp.path().display().to_string().into_boxed_str());
        // `CARGO_MANIFEST_DIR` is `<workspace>/crates/goose` when this is compiled,
        // so the workspace root is two levels up.
        let workspace: &'static str = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .and_then(std::path::Path::to_str)
            .expect("the goose crate sits at <workspace>/crates/goose");
        let mut variables: Vec<(&'static str, Option<&'static str>)> = vec![
            ("GOOSE_PATH_ROOT", Some(root)),
            ("HOME", Some(root)),
            ("INSTA_WORKSPACE_ROOT", Some(workspace)),
        ];
        for (name, value) in extra {
            let name: &'static str = Box::leak(name.to_string().into_boxed_str());
            let value: Option<&'static str> =
                value.map(|value| &*Box::leak(value.to_string().into_boxed_str()));
            variables.push((name, value));
        }
        let guard = env_lock::lock_env(variables);
        ISOLATED_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self {
            _guard: guard,
            _temp: temp,
        }
    }
}

#[cfg(test)]
impl Drop for IsolatedPathRoot {
    fn drop(&mut self) {
        ISOLATED_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

#[cfg(test)]
mod tests {
    use super::Paths;
    use std::ffi::OsString;

    #[test]
    fn path_root_requires_an_absolute_path() {
        assert_eq!(Paths::validated_path_root(None), None);
        assert_eq!(Paths::validated_path_root(Some(OsString::new())), None);
        assert_eq!(
            Paths::validated_path_root(Some(OsString::from("relative/root"))),
            None
        );

        let absolute = std::env::current_dir()
            .unwrap()
            .join("nonexistent-goose-root");
        assert_eq!(
            Paths::validated_path_root(Some(absolute.clone().into_os_string())),
            Some(absolute)
        );
    }
}
