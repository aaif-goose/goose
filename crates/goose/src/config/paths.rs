use etcetera::{choose_app_strategy, AppStrategy, AppStrategyArgs};
use std::ffi::OsString;
use std::path::PathBuf;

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

enum DirType {
    Config,
    Data,
    State,
    Plugins,
    Agents,
    AgentsHome,
}

/// Points the config, data and state dirs at a private root for the lifetime of
/// the guard, so a test never reads the developer's own Goose installation.
///
/// `GOOSE_PATH_ROOT` is the only thing `Paths` consults before falling back to
/// the home dir, so pinning it is enough -- and `HOME` is deliberately left
/// alone: `insta` shells out to `cargo metadata` to find its snapshot directory,
/// and with a temporary `HOME` that call blocks on a cargo that has to bootstrap
/// from an empty config dir.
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

    /// Isolate and pin `extra` alongside `GOOSE_PATH_ROOT`, under one lock.
    ///
    /// The values are leaked because `EnvGuard` has to outlive the temporary
    /// strings they come from and the guard itself lives for the whole test.
    /// A handful of small strings per test is not worth threading a lifetime
    /// through every caller.
    pub(crate) fn with_env<'a>(
        extra: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    ) -> Self {
        let temp = tempfile::tempdir().expect("temp dir for an isolated path root");
        let root: &'static str = Box::leak(temp.path().display().to_string().into_boxed_str());
        let mut variables: Vec<(&'static str, Option<&'static str>)> =
            vec![("GOOSE_PATH_ROOT", Some(root))];
        for (name, value) in extra {
            let name: &'static str = Box::leak(name.to_string().into_boxed_str());
            let value: Option<&'static str> =
                value.map(|value| &*Box::leak(value.to_string().into_boxed_str()));
            variables.push((name, value));
        }
        let guard = env_lock::lock_env(variables);
        Self {
            _guard: guard,
            _temp: temp,
        }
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
