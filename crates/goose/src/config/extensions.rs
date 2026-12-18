use super::base::Config;
use crate::agents::extension::{Envs, TransportConfig, PLATFORM_EXTENSIONS};
use crate::agents::ExtensionConfig;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_yaml::Mapping;
use tracing::{info, warn};

pub const DEFAULT_EXTENSION: &str = "developer";
pub const DEFAULT_EXTENSION_TIMEOUT: u64 = 300;
pub const DEFAULT_EXTENSION_DESCRIPTION: &str = "";
pub const DEFAULT_DISPLAY_NAME: &str = "Developer";
const EXTENSIONS_CONFIG_KEY: &str = "extensions";

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ExtensionEntry {
    pub enabled: bool,
    #[serde(flatten)]
    pub config: ExtensionConfig,
}

pub use oi_kit_agent::extension::name_to_key;

pub(crate) fn is_extension_available(config: &ExtensionConfig) -> bool {
    match config {
        ExtensionConfig::Platform { name, .. } => {
            crate::agents::extension::PLATFORM_EXTENSIONS.contains_key(name_to_key(name).as_str())
        }
        _ => true,
    }
}

fn inject_name_if_missing(key: &str, value: serde_yaml::Value) -> serde_yaml::Value {
    let name_key = serde_yaml::Value::String("name".to_string());
    if let serde_yaml::Value::Mapping(mut map) = value {
        if !map.contains_key(&name_key) {
            map.insert(name_key, serde_yaml::Value::String(key.to_string()));
        }
        serde_yaml::Value::Mapping(map)
    } else {
        value
    }
}

fn parse_extensions_map(raw: &Mapping) -> IndexMap<String, ExtensionEntry> {
    let mut extensions_map = IndexMap::with_capacity(raw.len());
    for (k, v) in raw {
        let Some(key) = k.as_str() else {
            warn!(key = ?k, "Skipping malformed extension config entry");
            continue;
        };

        let v = inject_name_if_missing(key, v.clone());
        match serde_yaml::from_value::<ExtensionEntry>(v) {
            Ok(entry) => {
                if !is_extension_available(&entry.config) {
                    continue;
                }
                extensions_map.insert(key.to_string(), entry);
            }
            Err(err) => {
                info!(
                    key = %key,
                    error = %err,
                    "Skipping malformed extension config entry"
                );
            }
        }
    }

    extensions_map
}

fn get_extensions_map_with_config(config: &Config) -> IndexMap<String, ExtensionEntry> {
    let raw: Mapping = config
        .get_param(EXTENSIONS_CONFIG_KEY)
        .unwrap_or_else(|err| {
            warn!(
                "Failed to load {}: {err}. Falling back to empty object.",
                EXTENSIONS_CONFIG_KEY
            );
            Default::default()
        });

    parse_extensions_map(&raw)
}

fn get_extensions_map() -> IndexMap<String, ExtensionEntry> {
    get_extensions_map_with_config(Config::global())
}

enum ExtensionMutation {
    Upsert(String, Box<ExtensionEntry>),
    Remove(String),
    Noop,
}

fn with_raw_extensions_mapping<F>(config: &Config, mutate: F)
where
    F: FnOnce(&mut IndexMap<String, ExtensionEntry>) -> ExtensionMutation,
{
    let mut serialize_error = None;
    let result = config.update_param::<Mapping, Mapping, _>(EXTENSIONS_CONFIG_KEY, |mut raw| {
        let mut extensions = parse_extensions_map(&raw);

        match mutate(&mut extensions) {
            ExtensionMutation::Upsert(key, entry) => match serde_yaml::to_value(entry) {
                Ok(value) => {
                    raw.insert(serde_yaml::Value::String(key), value);
                }
                Err(err) => {
                    serialize_error = Some(err);
                }
            },
            ExtensionMutation::Remove(key) => {
                raw.shift_remove(key.as_str());
            }
            ExtensionMutation::Noop => {}
        }

        raw
    });

    if let Some(e) = serialize_error {
        warn!("Failed to serialize extensions config entry: {}", e);
    } else if let Err(e) = result {
        warn!("Failed to save extensions config: {}", e);
    }
}

pub fn get_extension_by_name(name: &str) -> Option<ExtensionConfig> {
    get_extension_by_name_with_config(Config::global(), name)
}

fn get_extension_by_name_with_config(config: &Config, name: &str) -> Option<ExtensionConfig> {
    let extensions = get_extensions_map_with_config(config);
    let key = name_to_key(name);

    if let Some(entry) = extensions
        .values()
        .find(|entry| entry.config.name() == name)
        .or_else(|| extensions.get(&key))
    {
        return Some(entry.config.clone());
    }

    get_available_extensions()
        .into_iter()
        .find(|config| config.name() == name || config.key() == key)
}

pub fn set_extension(entry: ExtensionEntry) {
    set_extension_with_config(Config::global(), entry);
}

pub(crate) fn set_extension_preserving_transport_settings(
    config: &Config,
    mut entry: ExtensionEntry,
    config_key: Option<&str>,
    updated_env_keys: &[&str],
) {
    let key = entry.config.key();
    with_raw_extensions_mapping(config, |_| {
        if let (Some(config_key), ExtensionConfig::External(transport)) =
            (config_key, &mut entry.config)
        {
            let _ = apply_saved_settings_for_edit(config, transport, config_key, updated_env_keys);
        }
        ExtensionMutation::Upsert(key, Box::new(entry))
    });
}

pub(crate) fn apply_saved_settings_for_edit(
    config: &Config,
    draft: &mut TransportConfig,
    config_key: &str,
    updated_env_keys: &[&str],
) -> Option<TransportConfig> {
    let name = draft.name();
    if name_to_key(&name) != config_key {
        return None;
    }
    let mut extensions = get_extensions_map_with_config(config);
    let entry = extensions.shift_remove(config_key).or_else(|| {
        extensions
            .into_values()
            .find(|entry| entry.config.name() == name)
    })?;
    match entry.config {
        ExtensionConfig::External(saved) if saved.name() == name => {
            apply_saved_transport_settings(draft, &saved, updated_env_keys);
            Some(saved)
        }
        _ => None,
    }
}

fn apply_saved_transport_settings(
    draft: &mut TransportConfig,
    saved: &TransportConfig,
    updated_env_keys: &[&str],
) {
    // ACP omits the working directory and legacy inline values. Carry the
    // latter only when the same target will receive them.
    let (envs, env_keys, saved_envs, saved_env_keys) = match (draft, saved) {
        (
            TransportConfig::Stdio {
                cmd,
                args,
                cwd,
                envs,
                env_keys,
                ..
            },
            TransportConfig::Stdio {
                cmd: saved_cmd,
                args: saved_args,
                cwd: saved_cwd,
                envs: saved_envs,
                env_keys: saved_env_keys,
                ..
            },
        ) => {
            cwd.clone_from(saved_cwd);
            if cmd != saved_cmd || args != saved_args {
                return;
            }
            (envs, env_keys, saved_envs, saved_env_keys)
        }
        (
            TransportConfig::StreamableHttp {
                uri,
                socket,
                envs,
                env_keys,
                ..
            },
            TransportConfig::StreamableHttp {
                uri: saved_uri,
                socket: saved_socket,
                envs: saved_envs,
                env_keys: saved_env_keys,
                ..
            },
        ) if uri == saved_uri && socket == saved_socket => {
            (envs, env_keys, saved_envs, saved_env_keys)
        }
        _ => return,
    };
    let mut values = saved_envs.get_env();
    values.retain(|key, _| {
        let same_reference = env_keys.contains(key) == saved_env_keys.contains(key);
        same_reference && !updated_env_keys.contains(&key.as_str())
    });
    *envs = Envs::new(values);
}

fn set_extension_with_config(config: &Config, entry: ExtensionEntry) {
    let key = entry.config.key();
    with_raw_extensions_mapping(config, |_| ExtensionMutation::Upsert(key, Box::new(entry)));
}

pub fn set_extension_if_absent(entry: ExtensionEntry) -> bool {
    set_extension_if_absent_with_config(Config::global(), entry)
}

fn set_extension_if_absent_with_config(config: &Config, entry: ExtensionEntry) -> bool {
    let key = entry.config.key();
    let name = entry.config.name();
    let inserted = std::cell::Cell::new(false);
    with_raw_extensions_mapping(config, |extensions| {
        if extensions.contains_key(&key)
            || extensions
                .values()
                .any(|existing| existing.config.name() == name)
        {
            ExtensionMutation::Noop
        } else {
            inserted.set(true);
            ExtensionMutation::Upsert(key, Box::new(entry))
        }
    });
    inserted.get()
}

pub(crate) fn add_extensions(config: &Config, entries: &[ExtensionEntry]) -> anyhow::Result<()> {
    anyhow::ensure!(
        std::env::var_os("EXTENSIONS").is_none(),
        "cannot import while the EXTENSIONS environment override is set"
    );
    config.update_write_config(|values| {
        let mut occupied: std::collections::HashSet<_> = get_available_extensions()
            .into_iter()
            .map(|extension| extension.key())
            .chain(PLATFORM_EXTENSIONS.keys().map(|name| name_to_key(name)))
            .collect();
        for source in config.get_param_source_values::<Mapping>(EXTENSIONS_CONFIG_KEY)? {
            for (key, value) in source {
                occupied.extend(key.as_str().map(name_to_key));
                occupied.extend(
                    value
                        .get("name")
                        .and_then(serde_yaml::Value::as_str)
                        .map(name_to_key),
                );
            }
        }
        let extension_key = serde_yaml::Value::String(EXTENSIONS_CONFIG_KEY.into());
        let extensions = values
            .entry(extension_key)
            .or_insert_with(|| serde_yaml::Value::Mapping(Mapping::new()));
        let extensions = extensions
            .as_mapping_mut()
            .ok_or_else(|| anyhow::anyhow!("invalid extensions mapping"))?;
        for entry in entries {
            let key = entry.config.key();
            anyhow::ensure!(
                occupied.insert(key.clone()),
                "extension '{}' already exists",
                entry.config.name()
            );
            extensions.insert(key.into(), serde_yaml::to_value(entry)?);
        }
        Ok(())
    })
}

pub fn remove_extension(key: &str) {
    remove_extension_with_config(Config::global(), key);
}

fn remove_extension_with_config(config: &Config, key: &str) {
    with_raw_extensions_mapping(config, |_| ExtensionMutation::Remove(key.to_string()));
}

/// Returns true when an existing extension was updated, false when the key was missing.
pub fn set_extension_enabled(key: &str, enabled: bool) -> bool {
    set_extension_enabled_with_config(Config::global(), key, enabled)
}

fn set_extension_enabled_with_config(config: &Config, key: &str, enabled: bool) -> bool {
    let mut updated = false;
    with_raw_extensions_mapping(config, |extensions| {
        let Some(entry) = extensions.get_mut(key) else {
            return ExtensionMutation::Noop;
        };

        entry.enabled = enabled;
        updated = true;
        ExtensionMutation::Upsert(key.to_string(), Box::new(entry.clone()))
    });

    updated
}

pub fn get_all_extensions() -> Vec<ExtensionEntry> {
    let extensions = get_extensions_map();
    extensions.into_values().collect()
}

pub fn get_all_extension_names() -> Vec<String> {
    let extensions = get_extensions_map();
    extensions.keys().cloned().collect()
}

pub fn is_extension_enabled(key: &str) -> bool {
    let extensions = get_extensions_map();
    extensions.get(key).map(|e| e.enabled).unwrap_or(false)
}

/// Returns the configured enabled state for an extension, or `None` when it has no entry.
pub fn configured_enabled_state(config: &Config, name: &str) -> Option<bool> {
    let extensions = get_extensions_map_with_config(config);
    let key = name_to_key(name);
    extensions
        .values()
        .find(|entry| entry.config.name() == name)
        .or_else(|| extensions.get(&key))
        .map(|entry| entry.enabled)
}

pub fn get_enabled_extensions() -> Vec<ExtensionConfig> {
    get_all_extensions()
        .into_iter()
        .filter(|ext| ext.enabled)
        .map(|ext| ext.config)
        .collect()
}

pub fn get_enabled_extensions_with_config(config: &Config) -> Vec<ExtensionConfig> {
    get_extensions_map_with_config(config)
        .into_values()
        .filter(|ext| ext.enabled)
        .map(|ext| ext.config)
        .collect()
}

pub fn get_available_extensions() -> Vec<ExtensionConfig> {
    let mut builtin_names = crate::builtin_extension::get_builtin_extension_names();
    builtin_names.sort_unstable();

    let mut platform_definitions = PLATFORM_EXTENSIONS
        .values()
        .filter(|definition| !definition.hidden)
        .collect::<Vec<_>>();
    platform_definitions.sort_unstable_by_key(|definition| definition.name);

    builtin_names
        .into_iter()
        .map(|name| ExtensionConfig::Builtin {
            name: name.to_string(),
            description: String::new(),
            display_name: Some(name.to_string()),
            timeout: None,
            bundled: Some(true),
            available_tools: Vec::new(),
        })
        .chain(
            platform_definitions
                .into_iter()
                .map(|definition| ExtensionConfig::Platform {
                    name: definition.name.to_string(),
                    description: definition.description.to_string(),
                    display_name: Some(definition.display_name.to_string()),
                    bundled: Some(true),
                    available_tools: Vec::new(),
                }),
        )
        .collect()
}

pub fn get_warnings() -> Vec<String> {
    let raw: Mapping = Config::global()
        .get_param(EXTENSIONS_CONFIG_KEY)
        .unwrap_or_default();

    let mut warnings = Vec::new();
    for (k, v) in raw {
        let Some(key) = k.as_str() else {
            continue;
        };
        let Some(extension) = v.as_mapping() else {
            continue;
        };
        let extension_type = extension
            .get(serde_yaml::Value::String("type".to_string()))
            .and_then(serde_yaml::Value::as_str);
        if extension_type == Some("sse") {
            warnings.push(format!(
                "'{}': SSE is unsupported, migrate to streamable_http",
                key
            ));
        }
    }
    warnings
}

pub fn resolve_extensions_for_new_session(
    recipe_extensions: Option<&[ExtensionConfig]>,
    override_extensions: Option<Vec<ExtensionConfig>>,
) -> Vec<ExtensionConfig> {
    let extensions = if let Some(exts) = recipe_extensions {
        exts.to_vec()
    } else if let Some(exts) = override_extensions {
        exts
    } else {
        get_enabled_extensions()
    };

    extensions
        .into_iter()
        .filter(is_extension_available)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt;
    use std::sync::{Arc, Mutex};
    use tempfile::NamedTempFile;
    use tracing::{Event, Level, Subscriber};
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn extension_names_have_stable_keys() {
        assert_eq!(name_to_key("Test Client"), "testclient");
        assert_eq!(name_to_key("__cli__ent__"), "__cli__ent__");
        assert_eq!(name_to_key("client 🚀"), "client_");
    }

    fn test_config(content: &str) -> (Config, NamedTempFile, NamedTempFile) {
        let config_file = NamedTempFile::new().unwrap();
        let secrets_file = NamedTempFile::new().unwrap();
        std::fs::write(config_file.path(), content).unwrap();
        let config =
            Config::new_with_file_secrets(config_file.path(), secrets_file.path()).unwrap();
        (config, config_file, secrets_file)
    }

    #[test]
    fn import_collision_rejects_the_whole_batch() {
        let original = "extensions:\n  io_example_weather: {type: stdio, enabled: false, cmd: weather, args: []}\n";
        let (config, file, _) = test_config(original);
        let entries = [
            builtin_entry("io.other/weather", true),
            builtin_entry("io.example/weather", true),
        ];
        let error = add_extensions(&config, &entries).unwrap_err();
        assert!(error.to_string().contains("already exists"));
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), original);
    }

    #[test]
    fn import_propagates_write_failure_without_replacing_config() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.yaml");
        let original = "extensions: {}\n";
        std::fs::write(&file, original).unwrap();
        let config = Config::new_with_file_secrets(&file, dir.path().join("secrets.yaml")).unwrap();
        std::fs::create_dir(dir.path().join("config.yaml.lock")).unwrap();
        let entries = [
            builtin_entry("io.example/weather", true),
            builtin_entry("io.other/weather", true),
        ];
        assert!(add_extensions(&config, &entries).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    }

    fn read_extensions(config: &Config) -> Mapping {
        let content = std::fs::read_to_string(config.path()).unwrap();
        let values: Mapping = serde_yaml::from_str(&content).unwrap();
        values
            .get(EXTENSIONS_CONFIG_KEY)
            .unwrap()
            .as_mapping()
            .unwrap()
            .clone()
    }

    #[test]
    fn saving_an_edit_preserves_inherited_transport_settings() {
        let _env = env_lock::lock_env([("EXTENSIONS", None::<&str>)]);
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base.yaml");
        let user = dir.path().join("config.yaml");
        std::fs::write(
            &base,
            "extensions:\n  fixture:\n    cwd: inherited-dir\n    envs: {FIXTURE_VALUE: inherited-value}\n",
        )
        .unwrap();
        std::fs::write(
            &user,
            "extensions:\n  fixture: {type: stdio, enabled: false, cmd: sh, args: [server.sh]}\n",
        )
        .unwrap();
        let config =
            Config::new_with_config_paths(vec![base, user], dir.path().join("secrets.yaml"))
                .unwrap();
        let before = get_extension_by_name_with_config(&config, "fixture").unwrap();
        let before = serde_yaml::to_value(before).unwrap();
        assert_eq!(before["cwd"].as_str(), Some("inherited-dir"));
        assert_eq!(
            before["envs"]["FIXTURE_VALUE"].as_str(),
            Some("inherited-value")
        );

        let draft = parse_extensions_map(&read_extensions(&config))
            .shift_remove("fixture")
            .unwrap();
        set_extension_preserving_transport_settings(&config, draft, Some("fixture"), &[]);

        let saved = get_extension_by_name_with_config(&config, "fixture").unwrap();
        assert_eq!(serde_yaml::to_value(saved).unwrap(), before);
    }

    fn builtin_entry(name: &str, enabled: bool) -> ExtensionEntry {
        ExtensionEntry {
            enabled,
            config: ExtensionConfig::Builtin {
                name: name.to_string(),
                description: format!("{name} description"),
                display_name: Some(name.to_string()),
                timeout: None,
                bundled: None,
                available_tools: Vec::new(),
            },
        }
    }

    #[test]
    fn test_is_extension_available_filters_unknown_platform() {
        let unknown_platform = ExtensionConfig::Platform {
            name: "definitely_not_real_platform_extension".to_string(),
            description: "unknown".to_string(),
            display_name: None,
            bundled: None,
            available_tools: Vec::new(),
        };

        let builtin = ExtensionConfig::Builtin {
            name: "developer".to_string(),
            description: "".to_string(),
            display_name: Some("Developer".to_string()),
            timeout: None,
            bundled: None,
            available_tools: Vec::new(),
        };

        assert!(!is_extension_available(&unknown_platform));
        assert!(is_extension_available(&builtin));
    }

    #[test]
    fn test_set_extension_enabled_preserves_clean_siblings() {
        let (config, _config_file, _secrets_file) = test_config(
            r#"
extensions:
  first:
    enabled: true
    type: builtin
    name: first
    description: first description
    display_name: First
  second:
    enabled: true
    type: builtin
    name: second
    description: second description
    display_name: Second
    extra_field: preserved
"#,
        );
        let before = read_extensions(&config);
        let second_before = before.get("second").unwrap().clone();

        set_extension_enabled_with_config(&config, "first", false);

        let extensions = read_extensions(&config);
        assert_eq!(
            extensions
                .get("first")
                .unwrap()
                .as_mapping()
                .unwrap()
                .get("enabled")
                .unwrap()
                .as_bool(),
            Some(false)
        );
        assert_eq!(extensions.get("second").unwrap(), &second_before);
    }

    #[test]
    fn test_set_extension_enabled_preserves_unparseable_sibling() {
        let (config, _config_file, _secrets_file) = test_config(
            r#"
extensions:
  valid:
    enabled: true
    type: builtin
    name: valid
    description: valid description
    display_name: Valid
  broken:
    enabled: true
    type: stdio
    name: Broken
    description: missing cmd
    args: []
"#,
        );
        let before = read_extensions(&config);
        let broken_before = before.get("broken").unwrap().clone();

        set_extension_enabled_with_config(&config, "valid", false);

        let extensions = read_extensions(&config);
        assert!(extensions.contains_key("valid"));
        assert_eq!(extensions.get("broken").unwrap(), &broken_before);
        assert_eq!(
            extensions
                .get("valid")
                .unwrap()
                .as_mapping()
                .unwrap()
                .get("enabled")
                .unwrap()
                .as_bool(),
            Some(false)
        );
    }

    #[test]
    fn test_set_extension_adds_entry_without_dropping_unparseable_entries() {
        let (config, _config_file, _secrets_file) = test_config(
            r#"
extensions:
  broken:
    enabled: true
    type: stdio
    name: Broken
    description: missing cmd
    args: []
"#,
        );
        let before = read_extensions(&config);
        let broken_before = before.get("broken").unwrap().clone();

        set_extension_with_config(&config, builtin_entry("new extension", true));

        let extensions = read_extensions(&config);
        assert_eq!(extensions.get("broken").unwrap(), &broken_before);
        assert!(extensions.contains_key("newextension"));
    }

    #[test]
    fn test_set_extension_if_absent_adds_missing_entry() {
        let (config, _config_file, _secrets_file) = test_config("");
        let entry = builtin_entry("memory", true);

        assert!(set_extension_if_absent_with_config(&config, entry.clone()));

        let extensions = get_extensions_map_with_config(&config);
        let memory = extensions.get("memory").unwrap();
        assert_eq!(memory.enabled, entry.enabled);
        assert_eq!(memory.config, entry.config);
    }

    #[test]
    fn test_set_extension_if_absent_preserves_existing_entry() {
        let (config, _config_file, _secrets_file) = test_config(
            r#"
extensions:
  developer:
    enabled: false
    type: platform
    name: developer
    description: Write and edit files, and execute shell commands
    display_name: Developer
    bundled: true
    available_tools: [shell]
"#,
        );
        let before = read_extensions(&config).get("developer").unwrap().clone();

        assert!(!set_extension_if_absent_with_config(
            &config,
            ExtensionEntry {
                enabled: true,
                config: ExtensionConfig::default(),
            },
        ));

        assert_eq!(read_extensions(&config).get("developer").unwrap(), &before);
    }

    #[test]
    fn test_set_extension_if_absent_preserves_disabled_developer_for_login_default() {
        let (config, _config_file, _secrets_file) = test_config(
            r#"
extensions:
  developer:
    enabled: false
    type: platform
    name: developer
    description: Write and edit files, and execute shell commands
    display_name: Developer
    bundled: true
    available_tools: [shell]
"#,
        );
        let before = read_extensions(&config).get("developer").unwrap().clone();

        assert!(!set_extension_if_absent_with_config(
            &config,
            ExtensionEntry {
                enabled: true,
                config: ExtensionConfig::Platform {
                    name: "developer".to_string(),
                    description: "Developer extension".to_string(),
                    display_name: Some(DEFAULT_DISPLAY_NAME.to_string()),
                    bundled: Some(true),
                    available_tools: Vec::new(),
                },
            },
        ));

        assert_eq!(read_extensions(&config).get("developer").unwrap(), &before);
    }

    #[test]
    fn test_get_extension_by_name_falls_back_to_available_builtin() {
        fn spawn_builtin(_: tokio::io::DuplexStream, _: tokio::io::DuplexStream) {}
        crate::builtin_extension::register_builtin_extension("memory", spawn_builtin);

        let extension = get_extension_by_name("memory").unwrap();

        assert!(matches!(
            extension,
            ExtensionConfig::Builtin { ref name, .. } if name == "memory"
        ));
    }

    #[test]
    fn test_get_extension_by_name_resolves_saved_entry_by_key() {
        let saved = ExtensionEntry {
            enabled: true,
            config: ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
                name: "My Tool".to_string(),
                description: "saved description".to_string(),
                cmd: "my-tool".to_string(),
                args: Vec::new(),
                envs: Default::default(),
                env_keys: Vec::new(),
                timeout: Some(120),
                cwd: None,
                bundled: None,
                available_tools: vec!["run".to_string()],
            }),
        };
        let key = saved.config.key();
        assert_ne!(key, saved.config.name());

        let (config, _config_file, _secrets_file) = test_config("");
        set_extension_with_config(&config, saved);

        let resolved = get_extension_by_name_with_config(&config, &key).unwrap();

        match resolved {
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
                timeout,
                available_tools,
                ..
            }) => {
                assert_eq!(timeout, Some(120));
                assert_eq!(available_tools, vec!["run".to_string()]);
            }
            other => panic!("expected stdio, got {other:?}"),
        }
    }

    #[test]
    fn test_remove_extension_preserves_unparseable_sibling() {
        let (config, _config_file, _secrets_file) = test_config(
            r#"
extensions:
  valid:
    enabled: true
    type: builtin
    name: valid
    description: valid description
    display_name: Valid
  broken:
    enabled: true
    type: stdio
    name: Broken
    description: missing cmd
    args: []
"#,
        );
        let before = read_extensions(&config);
        let broken_before = before.get("broken").unwrap().clone();

        remove_extension_with_config(&config, "valid");

        let extensions = read_extensions(&config);
        assert!(!extensions.contains_key("valid"));
        assert_eq!(extensions.get("broken").unwrap(), &broken_before);
    }

    #[derive(Clone, Default)]
    struct CapturedLogs {
        events: Arc<Mutex<Vec<CapturedEvent>>>,
    }

    #[derive(Debug)]
    struct CapturedEvent {
        level: Level,
        message: String,
        key: Option<String>,
    }

    impl<S> tracing_subscriber::Layer<S> for CapturedLogs
    where
        S: Subscriber,
    {
        fn on_event(&self, event: &Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
            let mut visitor = EventVisitor::default();
            event.record(&mut visitor);
            self.events.lock().unwrap().push(CapturedEvent {
                level: *event.metadata().level(),
                message: visitor.message,
                key: visitor.key,
            });
        }
    }

    #[derive(Default)]
    struct EventVisitor {
        message: String,
        key: Option<String>,
    }

    impl tracing::field::Visit for EventVisitor {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            match field.name() {
                "message" => self.message = value.to_string(),
                "key" => self.key = Some(value.to_string()),
                _ => {}
            }
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
            match field.name() {
                "message" => self.message = format!("{value:?}").trim_matches('"').to_string(),
                "key" => {
                    self.key = Some(format!("{value:?}").trim_matches('"').to_string());
                }
                _ => {}
            }
        }
    }

    #[test]
    fn test_stdio_without_name_uses_map_key() {
        let (config, _config_file, _secrets_file) = test_config(
            r#"
extensions:
  firecrawl:
    enabled: true
    type: stdio
    cmd: npx
    args: ["-y", "firecrawl-mcp"]
    envs:
      FIRECRAWL_API_KEY: test-key
"#,
        );

        let extensions = get_extensions_map_with_config(&config);
        let entry = extensions
            .get("firecrawl")
            .expect("firecrawl extension should parse");
        assert_eq!(entry.config.name(), "firecrawl");
        assert!(entry.enabled);
    }

    #[test]
    fn test_stdio_env_alias_accepted() {
        let (config, _config_file, _secrets_file) = test_config(
            r#"
extensions:
  brave-search:
    enabled: true
    type: stdio
    name: brave-search
    cmd: npx
    args: ["-y", "@modelcontextprotocol/server-brave-search"]
    env:
      BRAVE_API_KEY: test-key
"#,
        );

        let extensions = get_extensions_map_with_config(&config);
        let entry = extensions
            .get("brave-search")
            .expect("brave-search extension should parse");
        match &entry.config {
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
                envs,
                ..
            }) => {
                assert_eq!(
                    envs.get_env().get("BRAVE_API_KEY"),
                    Some(&"test-key".to_string())
                );
            }
            other => panic!("expected Stdio, got {other:?}"),
        }
    }

    #[test]
    fn test_stdio_env_alias_without_name_uses_map_key() {
        let (config, _config_file, _secrets_file) = test_config(
            r#"
extensions:
  brave-search:
    enabled: true
    type: stdio
    cmd: npx
    args: ["-y", "@modelcontextprotocol/server-brave-search"]
    env:
      BRAVE_API_KEY: test-key
"#,
        );

        let extensions = get_extensions_map_with_config(&config);
        let entry = extensions
            .get("brave-search")
            .expect("brave-search extension should parse when name is missing and env: is used");
        assert_eq!(entry.config.name(), "brave-search");
        match &entry.config {
            ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
                envs,
                ..
            }) => {
                assert_eq!(
                    envs.get_env().get("BRAVE_API_KEY"),
                    Some(&"test-key".to_string())
                );
            }
            other => panic!("expected Stdio, got {other:?}"),
        }
    }

    #[test]
    fn test_deserialization_failure_logs_offending_key() {
        let (config, _config_file, _secrets_file) = test_config(
            r#"
extensions:
  valid:
    enabled: true
    type: builtin
    name: valid
    description: valid description
    display_name: Valid
  broken:
    enabled: true
    type: stdio
    name: Broken
    description: missing cmd
    args: []
"#,
        );
        let logs = CapturedLogs::default();
        let subscriber = tracing_subscriber::registry().with(logs.clone());

        tracing::subscriber::with_default(subscriber, || {
            let extensions = get_enabled_extensions_with_config(&config);
            // Bundled platform extensions are auto-injected; filter to user-declared entries
            // (Builtin or anything with the test YAML's names) for the invariant check.
            let user_names: Vec<&str> = extensions
                .iter()
                .filter_map(|ext| match ext {
                    ExtensionConfig::Builtin { name, .. } => Some(name.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                user_names,
                vec!["valid"],
                "expected only the parseable user extension to be enabled, got {:?}",
                user_names
            );
        });

        let matching_events: Vec<_> = logs
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| {
                event.level == Level::INFO
                    && event
                        .message
                        .contains("Skipping malformed extension config entry")
            })
            .map(|event| event.key.clone())
            .collect();

        let broken_logs: Vec<_> = matching_events
            .iter()
            .filter(|k| k.as_deref() == Some("broken"))
            .collect();
        assert!(
            !broken_logs.is_empty(),
            "expected at least one log naming the broken extension key, got {:?}",
            matching_events
        );
        let other_keys: Vec<_> = matching_events
            .iter()
            .filter(|k| k.as_deref() != Some("broken"))
            .collect();
        assert!(
            other_keys.is_empty(),
            "expected no logs for other extension keys, got {:?}",
            other_keys
        );
    }

    #[test]
    fn test_configured_enabled_state_unknown_extension_is_none() {
        let (config, _config_file, _secrets_file) = test_config("");

        assert_eq!(
            configured_enabled_state(&config, "not_a_real_extension"),
            None
        );
    }

    #[test]
    fn test_default_on_extension_enabled_when_config_empty() {
        let (config, _config_file, _secrets_file) = test_config("");

        assert_eq!(configured_enabled_state(&config, "developer"), Some(true));
    }

    #[test]
    fn test_configured_enabled_state_tracks_changes() {
        let (config, _config_file, _secrets_file) = test_config("");
        set_extension_with_config(&config, builtin_entry("developer", false));

        assert_eq!(configured_enabled_state(&config, "developer"), Some(false));

        set_extension_enabled_with_config(&config, "developer", true);
        assert_eq!(configured_enabled_state(&config, "developer"), Some(true));
    }

    #[cfg(feature = "chat-recall")]
    #[test]
    fn test_default_off_extension_disabled_when_config_empty() {
        let (config, _config_file, _secrets_file) = test_config("");

        assert_eq!(configured_enabled_state(&config, "chatrecall"), Some(false));
    }
}
