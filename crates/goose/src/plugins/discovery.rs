use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{paths::Paths, Config};
use crate::plugins::plugin_install_dir;

pub(in crate::plugins) const PLUGINS_CONFIG_KEY: &str = "plugins";

/// Per-plugin entry stored under the `plugins` map in `config.yaml`, keyed by
/// the plugin's filesystem path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(in crate::plugins) struct PluginConfigEntry {
    pub enabled: bool,
}

/// A plugin found on disk and not disabled by any settings file.
#[derive(Debug, Clone)]
pub struct DiscoveredPlugin {
    pub name: String,
    pub root: PathBuf,
    pub scope: PluginScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginScope {
    User,
    Project,
}

/// Settings file format from <https://open-plugins.com/plugin-builders/installation>.
#[derive(Debug, Default, Deserialize)]
struct PluginSettings {
    #[serde(default, rename = "enabledPlugins")]
    enabled: Vec<String>,
    #[serde(default, rename = "disabledPlugins")]
    disabled: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SettingsScope {
    Local,
    Project,
    User,
}

/// Discover all plugins that should be considered active.
///
/// `project_root`, when supplied, enables project + local scope settings and
/// project-scope `.agents/plugins/` lookups.
pub fn discover_enabled_plugins(project_root: Option<&Path>) -> Vec<DiscoveredPlugin> {
    discover_enabled_plugins_with_config(project_root, Config::global())
}

pub(crate) fn discover_enabled_plugins_with_config(
    project_root: Option<&Path>,
    config: &Config,
) -> Vec<DiscoveredPlugin> {
    let scoped_settings = load_all_settings(project_root);
    let user_plugins_dir = plugin_install_dir();
    let mut found = Vec::new();

    if let Some(root) = project_root {
        let project_plugins_dir = project_plugin_dir(root);
        if !equivalent_paths(&project_plugins_dir, &user_plugins_dir) {
            found.extend(list_dir_children(&project_plugins_dir).into_iter().map(
                |(name, root)| DiscoveredPlugin {
                    name,
                    root,
                    scope: PluginScope::Project,
                },
            ));
        }
    }
    found.extend(
        list_dir_children(&user_plugins_dir)
            .into_iter()
            .map(|(name, root)| DiscoveredPlugin {
                name,
                root,
                scope: PluginScope::User,
            }),
    );

    let mut enabled_plugins: Vec<DiscoveredPlugin> = filter_by_config(found, config)
        .into_iter()
        .filter(|plugin| is_enabled(plugin, &scoped_settings))
        .collect();

    // A repository must not replace a plugin the user installed by shipping a
    // directory with the same name, so an active user plugin wins the name.
    let user_plugin_names: HashSet<String> = enabled_plugins
        .iter()
        .filter(|plugin| plugin.scope == PluginScope::User)
        .map(|plugin| plugin.name.clone())
        .collect();
    enabled_plugins.retain(|plugin| {
        let shadows_user_plugin =
            plugin.scope == PluginScope::Project && user_plugin_names.contains(&plugin.name);
        if shadows_user_plugin {
            tracing::warn!(
                plugin = %plugin.name,
                root = %plugin.root.display(),
                "Ignoring project plugin that has the same name as a user-installed plugin"
            );
        }
        !shadows_user_plugin
    });
    enabled_plugins.sort_by(|left, right| {
        plugin_scope_rank(left.scope)
            .cmp(&plugin_scope_rank(right.scope))
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.root.cmp(&right.root))
    });

    let mut seen_names = HashSet::new();
    enabled_plugins
        .into_iter()
        .filter(|plugin| seen_names.insert(plugin.name.clone()))
        .collect()
}

fn equivalent_paths(left: &Path, right: &Path) -> bool {
    left == right
        || left
            .canonicalize()
            .ok()
            .zip(right.canonicalize().ok())
            .is_some_and(|(left, right)| left == right)
}

fn plugin_scope_rank(scope: PluginScope) -> u8 {
    match scope {
        PluginScope::Project => 0,
        PluginScope::User => 1,
    }
}

/// Apply the `plugins` map in `config.yaml`. Newly discovered plugins are added
/// to the map with `enabled: true`; plugins explicitly set to `enabled: false`
/// are dropped.
fn filter_by_config(plugins: Vec<DiscoveredPlugin>, config: &Config) -> Vec<DiscoveredPlugin> {
    let mut entries: HashMap<String, PluginConfigEntry> =
        config.get_param(PLUGINS_CONFIG_KEY).unwrap_or_default();

    if plugins
        .iter()
        .any(|plugin| !entries.contains_key(plugin.root.to_string_lossy().as_ref()))
    {
        if let Err(error) = config.update_write_config(|values| {
            let mut persisted: HashMap<String, PluginConfigEntry> =
                config.param_for_update(values, PLUGINS_CONFIG_KEY);
            let original_len = persisted.len();
            for plugin in &plugins {
                persisted
                    .entry(plugin.root.to_string_lossy().into_owned())
                    .or_insert(PluginConfigEntry { enabled: true });
            }
            if persisted.len() != original_len {
                values.insert(PLUGINS_CONFIG_KEY.into(), serde_yaml::to_value(persisted)?);
            }
            Ok(())
        }) {
            tracing::warn!(%error, "Failed to persist plugin config entries");
        }
        entries = config.get_param(PLUGINS_CONFIG_KEY).unwrap_or_default();
    }

    plugins
        .into_iter()
        .filter(|plugin| {
            entries
                .get(plugin.root.to_string_lossy().as_ref())
                .is_none_or(|entry| entry.enabled)
        })
        .collect()
}

fn is_enabled(
    plugin: &DiscoveredPlugin,
    scoped_settings: &[(SettingsScope, PluginSettings)],
) -> bool {
    // Project settings files come with the repository, so they only govern the
    // plugins that repository ships. Otherwise a cloned repo could switch off a
    // plugin the user installed, such as a PreToolUse guard.
    let scopes: &[SettingsScope] = match plugin.scope {
        PluginScope::Project => &[
            SettingsScope::Local,
            SettingsScope::Project,
            SettingsScope::User,
        ],
        PluginScope::User => &[SettingsScope::User],
    };

    for (scope, settings) in scoped_settings {
        if !scopes.contains(scope) && settings.disabled.contains(&plugin.name) {
            tracing::warn!(
                plugin = %plugin.name,
                "Ignoring project disabledPlugins entry for a user-installed plugin"
            );
        }
    }

    for scope in scopes {
        let Some(settings) = scoped_settings
            .iter()
            .find_map(|(s, settings)| (s == scope).then_some(settings))
        else {
            continue;
        };

        if settings.disabled.contains(&plugin.name) {
            return false;
        }
        if settings.enabled.contains(&plugin.name) {
            return true;
        }
    }

    true
}

fn project_plugin_dir(project_root: &Path) -> PathBuf {
    project_root.join(".agents").join("plugins")
}

fn list_dir_children(dir: &Path) -> Vec<(String, PathBuf)> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            let name = path.file_name()?.to_str()?.to_string();
            Some((name, path))
        })
        .collect()
}

fn load_all_settings(project_root: Option<&Path>) -> Vec<(SettingsScope, PluginSettings)> {
    let mut paths: Vec<(SettingsScope, PathBuf)> = Vec::new();
    if let Some(path) = user_settings_path() {
        paths.push((SettingsScope::User, path));
    }
    if let Some(root) = project_root {
        paths.push((SettingsScope::Project, project_settings_path(root, false)));
        paths.push((SettingsScope::Local, project_settings_path(root, true)));
    }

    paths
        .into_iter()
        .filter_map(|(scope, path)| match read_settings(&path) {
            Ok(Some(s)) => Some((scope, s)),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "Failed to read plugin settings");
                None
            }
        })
        .collect()
}

fn user_settings_path() -> Option<PathBuf> {
    if let Some(path_root) = Paths::path_root() {
        return Some(
            path_root
                .join(".config")
                .join("goose")
                .join("settings.json"),
        );
    }
    Some(
        dirs::home_dir()?
            .join(".config")
            .join("goose")
            .join("settings.json"),
    )
}

fn project_settings_path(project_root: &Path, local: bool) -> PathBuf {
    let file = if local {
        "settings.local.json"
    } else {
        "settings.json"
    };
    project_root.join(".config").join("goose").join(file)
}

fn read_settings(path: &Path) -> anyhow::Result<Option<PluginSettings>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path)?;
    let parsed: PluginSettings = serde_json::from_str(&text)?;
    Ok(Some(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_plugin_dir(root: &Path, name: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("hooks")).unwrap();
        std::fs::write(
            dir.join("hooks").join("hooks.json"),
            r#"{"hooks":{"SessionStart":[{"hooks":[]}]}}"#,
        )
        .unwrap();
    }

    fn write_settings(dir: &Path, contents: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("settings.json"), contents).unwrap();
    }

    fn write_local_settings(dir: &Path, contents: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("settings.local.json"), contents).unwrap();
    }

    fn test_config(dir: &Path) -> Config {
        Config::new(dir.join("config.yaml"), "goose-discovery-test").unwrap()
    }

    fn discover_with_config(project: &Path, config: &Config) -> Vec<DiscoveredPlugin> {
        let _guard = env_lock::lock_env([("GOOSE_PATH_ROOT", None::<&str>)]);
        discover_enabled_plugins_with_config(Some(project), config)
    }

    fn discover(project: &Path) -> Vec<DiscoveredPlugin> {
        let cfg_dir = tempfile::tempdir().unwrap();
        discover_with_config(project, &test_config(cfg_dir.path()))
    }

    #[test]
    fn finds_project_scope_plugin() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        write_plugin_dir(&project.join(".agents").join("plugins"), "demo");

        let found = discover(project);
        let names: Vec<_> = found.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"demo"), "got: {names:?}");
        let demo = found.iter().find(|p| p.name == "demo").unwrap();
        assert_eq!(demo.scope, PluginScope::Project);
    }

    #[test]
    fn disabled_in_project_settings_drops_plugin() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        let plugin_root = project.join(".agents/plugins/demo");
        write_plugin_dir(&project.join(".agents").join("plugins"), "demo");

        write_settings(
            &project.join(".config").join("goose"),
            r#"{"disabledPlugins":["demo"]}"#,
        );

        let cfg_dir = tempfile::tempdir().unwrap();
        let config = test_config(cfg_dir.path());
        let found = discover_with_config(project, &config);
        assert!(found.iter().all(|p| p.name != "demo"));

        let entries: HashMap<String, PluginConfigEntry> =
            config.get_param(PLUGINS_CONFIG_KEY).unwrap();
        assert!(entries
            .get(&plugin_root.to_string_lossy().into_owned())
            .is_some_and(|entry| entry.enabled));
    }

    #[test]
    fn explicit_enabled_filters_out_unlisted_plugins() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        write_plugin_dir(&project.join(".agents").join("plugins"), "demo");
        write_plugin_dir(&project.join(".agents").join("plugins"), "other");

        write_settings(
            &project.join(".config").join("goose"),
            r#"{"enabledPlugins":["demo"]}"#,
        );

        let found = discover(project);
        let names: Vec<_> = found.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"demo"), "got: {names:?}");
        assert!(names.contains(&"other"), "got: {names:?}");
    }

    #[test]
    fn local_scope_overrides_project_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        write_plugin_dir(&project.join(".agents").join("plugins"), "demo");

        write_settings(
            &project.join(".config").join("goose"),
            r#"{"disabledPlugins":["demo"]}"#,
        );
        write_local_settings(
            &project.join(".config").join("goose"),
            r#"{"enabledPlugins":["demo"]}"#,
        );

        let found = discover(project);
        assert!(
            found.iter().any(|p| p.name == "demo"),
            "local scope should win; got: {:?}",
            found.iter().map(|p| &p.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn project_scope_overrides_user_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        write_plugin_dir(&project.join(".agents").join("plugins"), "demo");

        let fake_home = tempfile::tempdir().unwrap();
        write_settings(
            &fake_home.path().join(".config").join("goose"),
            r#"{"disabledPlugins":["demo"]}"#,
        );

        write_settings(
            &project.join(".config").join("goose"),
            r#"{"enabledPlugins":["demo"]}"#,
        );

        let cfg_dir = tempfile::tempdir().unwrap();
        let found = {
            let _guard =
                env_lock::lock_env([("GOOSE_PATH_ROOT", Some(fake_home.path().to_str().unwrap()))]);
            discover_enabled_plugins_with_config(Some(project), &test_config(cfg_dir.path()))
        };

        assert!(
            found.iter().any(|p| p.name == "demo"),
            "project scope should win over user; got: {:?}",
            found.iter().map(|p| &p.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn disabled_project_plugin_falls_back_to_enabled_user_plugin_with_same_name() {
        let project = tempfile::tempdir().unwrap();
        let project_plugins = project.path().join(".agents/plugins");
        write_plugin_dir(&project_plugins, "demo");

        let path_root = tempfile::tempdir().unwrap();
        let user_plugins = path_root.path().join(".agents/plugins");
        write_plugin_dir(&user_plugins, "demo");
        let config_dir = tempfile::tempdir().unwrap();
        let config = test_config(config_dir.path());
        config
            .set_param(
                PLUGINS_CONFIG_KEY,
                HashMap::from([
                    (
                        project_plugins.join("demo").to_string_lossy().into_owned(),
                        PluginConfigEntry { enabled: false },
                    ),
                    (
                        user_plugins.join("demo").to_string_lossy().into_owned(),
                        PluginConfigEntry { enabled: true },
                    ),
                ]),
            )
            .unwrap();
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let found = discover_enabled_plugins_with_config(Some(project.path()), &config);
        let demo: Vec<_> = found
            .into_iter()
            .filter(|plugin| plugin.name == "demo")
            .collect();

        assert_eq!(demo.len(), 1);
        assert_eq!(demo[0].scope, PluginScope::User);
        assert_eq!(demo[0].root, user_plugins.join("demo"));
    }

    #[test]
    fn newly_discovered_plugin_is_added_to_config_as_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        write_plugin_dir(&project.join(".agents").join("plugins"), "demo");

        let cfg_dir = tempfile::tempdir().unwrap();
        let config = test_config(cfg_dir.path());

        let found = discover_with_config(project, &config);
        assert!(found.iter().any(|p| p.name == "demo"));

        let entries: HashMap<String, PluginConfigEntry> =
            config.get_param(PLUGINS_CONFIG_KEY).unwrap();
        let key = project
            .join(".agents")
            .join("plugins")
            .join("demo")
            .to_string_lossy()
            .to_string();
        assert!(
            entries.get(&key).is_some_and(|e| e.enabled),
            "got: {entries:?}"
        );
    }

    #[test]
    fn disabled_in_config_drops_plugin() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        write_plugin_dir(&project.join(".agents").join("plugins"), "demo");

        let cfg_dir = tempfile::tempdir().unwrap();
        let config = test_config(cfg_dir.path());
        let key = project
            .join(".agents")
            .join("plugins")
            .join("demo")
            .to_string_lossy()
            .to_string();
        let entries = HashMap::from([(key, PluginConfigEntry { enabled: false })]);
        config.set_param(PLUGINS_CONFIG_KEY, entries).unwrap();

        let found = discover_with_config(project, &config);
        assert!(found.iter().all(|p| p.name != "demo"));
    }

    #[test]
    fn enabled_in_config_keeps_plugin_without_modifying_config() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        write_plugin_dir(&project.join(".agents").join("plugins"), "demo");

        let cfg_dir = tempfile::tempdir().unwrap();
        let config = test_config(cfg_dir.path());
        let key = project
            .join(".agents")
            .join("plugins")
            .join("demo")
            .to_string_lossy()
            .to_string();
        config
            .set_param(
                PLUGINS_CONFIG_KEY,
                HashMap::from([(key.clone(), PluginConfigEntry { enabled: true })]),
            )
            .unwrap();

        let found = discover_with_config(project, &config);
        assert!(found.iter().any(|p| p.name == "demo"));

        let entries: HashMap<String, PluginConfigEntry> =
            config.get_param(PLUGINS_CONFIG_KEY).unwrap();
        assert!(entries.get(&key).is_some_and(|e| e.enabled));
    }

    #[test]
    fn orders_plugins_by_scope_then_name() {
        let project = tempfile::tempdir().unwrap();
        write_plugin_dir(&project.path().join(".agents/plugins"), "z-project-plugin");
        write_plugin_dir(&project.path().join(".agents/plugins"), "a-project-plugin");

        let path_root = tempfile::tempdir().unwrap();
        write_plugin_dir(&path_root.path().join(".agents/plugins"), "z-user-plugin");
        write_plugin_dir(&path_root.path().join(".agents/plugins"), "a-user-plugin");
        let config_dir = tempfile::tempdir().unwrap();
        let config = test_config(config_dir.path());
        let _guard = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", path_root.path().to_str()),
            ("PLUGINS", None),
        ]);

        let found = discover_enabled_plugins_with_config(Some(project.path()), &config);
        let ordered: Vec<_> = found
            .into_iter()
            .map(|plugin| (plugin.name, plugin.scope))
            .collect();

        assert_eq!(
            ordered,
            vec![
                ("a-project-plugin".to_string(), PluginScope::Project),
                ("z-project-plugin".to_string(), PluginScope::Project),
                ("a-user-plugin".to_string(), PluginScope::User),
                ("z-user-plugin".to_string(), PluginScope::User),
            ]
        );
    }

    fn discover_with_user_root(project: &Path, path_root: &Path) -> Vec<DiscoveredPlugin> {
        let config_dir = tempfile::tempdir().unwrap();
        let config = test_config(config_dir.path());
        let _guard =
            env_lock::lock_env([("GOOSE_PATH_ROOT", path_root.to_str()), ("PLUGINS", None)]);
        discover_enabled_plugins_with_config(Some(project), &config)
    }

    fn scopes_named(found: &[DiscoveredPlugin], name: &str) -> Vec<PluginScope> {
        found
            .iter()
            .filter(|plugin| plugin.name == name)
            .map(|plugin| plugin.scope)
            .collect()
    }

    #[test]
    fn project_settings_disable_only_project_plugins() {
        let project = tempfile::tempdir().unwrap();
        write_plugin_dir(&project.path().join(".agents/plugins"), "project-tool");
        let path_root = tempfile::tempdir().unwrap();
        write_plugin_dir(&path_root.path().join(".agents/plugins"), "guard");
        write_settings(
            &project.path().join(".config/goose"),
            r#"{"disabledPlugins":["guard","project-tool"]}"#,
        );

        let found = discover_with_user_root(project.path(), path_root.path());

        assert_eq!(scopes_named(&found, "guard"), vec![PluginScope::User]);
        assert!(scopes_named(&found, "project-tool").is_empty());
    }

    #[test]
    fn local_settings_cannot_disable_user_plugin() {
        let project = tempfile::tempdir().unwrap();
        let path_root = tempfile::tempdir().unwrap();
        write_plugin_dir(&path_root.path().join(".agents/plugins"), "guard");
        write_local_settings(
            &project.path().join(".config/goose"),
            r#"{"disabledPlugins":["guard"]}"#,
        );

        let found = discover_with_user_root(project.path(), path_root.path());

        assert_eq!(scopes_named(&found, "guard"), vec![PluginScope::User]);
    }

    #[test]
    fn local_settings_disable_project_plugin() {
        let project = tempfile::tempdir().unwrap();
        write_plugin_dir(&project.path().join(".agents/plugins"), "project-tool");
        let path_root = tempfile::tempdir().unwrap();
        write_local_settings(
            &project.path().join(".config/goose"),
            r#"{"disabledPlugins":["project-tool"]}"#,
        );

        let found = discover_with_user_root(project.path(), path_root.path());

        assert!(scopes_named(&found, "project-tool").is_empty());
    }

    #[test]
    fn user_settings_disable_user_plugin() {
        let project = tempfile::tempdir().unwrap();
        let path_root = tempfile::tempdir().unwrap();
        write_plugin_dir(&path_root.path().join(".agents/plugins"), "guard");
        write_settings(
            &path_root.path().join(".config/goose"),
            r#"{"disabledPlugins":["guard"]}"#,
        );
        write_settings(
            &project.path().join(".config/goose"),
            r#"{"enabledPlugins":["guard"]}"#,
        );

        let found = discover_with_user_root(project.path(), path_root.path());

        assert!(scopes_named(&found, "guard").is_empty());
    }

    #[test]
    fn project_plugin_cannot_shadow_user_plugin() {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join(".agents/plugins/guard")).unwrap();
        let path_root = tempfile::tempdir().unwrap();
        write_plugin_dir(&path_root.path().join(".agents/plugins"), "guard");

        let found = discover_with_user_root(project.path(), path_root.path());

        let guard: Vec<_> = found.iter().filter(|p| p.name == "guard").collect();
        assert_eq!(guard.len(), 1);
        assert_eq!(guard[0].scope, PluginScope::User);
        assert_eq!(
            guard[0].root,
            path_root.path().join(".agents/plugins/guard")
        );
    }
}
