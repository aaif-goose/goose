use crate::config::paths::Paths;
use anyhow::Context;
use fs2::FileExt;
use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};
use tempfile::NamedTempFile;
use tracing;

const PERMISSION_FILE: &str = "permission.yaml";

static PERMISSION_MANAGER: LazyLock<Arc<PermissionManager>> =
    LazyLock::new(|| Arc::new(PermissionManager::new(Paths::config_dir())));

/// Enum representing the possible permission levels for a tool.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PermissionLevel {
    AlwaysAllow, // Tool can always be used without prompt
    AskBefore,   // Tool requires permission to be granted before use
    NeverAllow,  // Tool is never allowed to be used
}

/// Struct representing the configuration of permissions, categorized by level.
#[derive(Debug, Deserialize, Serialize, Default, Clone)]
pub struct PermissionConfig {
    pub always_allow: Vec<String>, // List of tools that are always allowed
    pub ask_before: Vec<String>,   // List of tools that require user consent
    pub never_allow: Vec<String>,  // List of tools that are never allowed
}

impl PermissionConfig {
    fn level(&self, principal_name: &str) -> Option<PermissionLevel> {
        if self.never_allow.iter().any(|name| name == principal_name) {
            Some(PermissionLevel::NeverAllow)
        } else if self.always_allow.iter().any(|name| name == principal_name) {
            Some(PermissionLevel::AlwaysAllow)
        } else if self.ask_before.iter().any(|name| name == principal_name) {
            Some(PermissionLevel::AskBefore)
        } else {
            None
        }
    }
}

#[derive(Debug)]
pub(crate) struct DeferredUserAllow {
    previous_level: Option<PermissionLevel>,
}

/// PermissionManager manages permission configurations for various tools.
#[derive(Debug)]
pub struct PermissionManager {
    config_path: PathBuf,
    permission_map: RwLock<HashMap<String, PermissionConfig>>,
    deferred_user_allows: Mutex<HashMap<String, Weak<DeferredUserAllow>>>,
}

// Constants representing specific permission categories
const USER_PERMISSION: &str = "user";
const SMART_APPROVE_PERMISSION: &str = "smart_approve";

impl PermissionManager {
    pub fn new(config_dir: PathBuf) -> Self {
        let permission_path = config_dir.join(PERMISSION_FILE);
        let permission_map = if permission_path.exists() {
            Self::load_permission_map(&permission_path)
        } else {
            // Consolidate directory creation for re-use in global singleton or ACP.
            if let Err(error) = fs::create_dir_all(&config_dir) {
                tracing::warn!(
                    "Failed to create config directory {}: {error}. Permissions will not persist.",
                    config_dir.display(),
                );
            }
            HashMap::new()
        };
        PermissionManager {
            config_path: permission_path,
            permission_map: RwLock::new(permission_map),
            deferred_user_allows: Mutex::default(),
        }
    }

    pub fn instance() -> Arc<PermissionManager> {
        Arc::clone(&PERMISSION_MANAGER)
    }

    /// Returns a list of all the names (keys) in the permission map.
    pub fn get_permission_names(&self) -> Vec<String> {
        self.permission_map
            .read()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    }

    /// Retrieves the user permission level for a specific tool.
    pub fn get_user_permission(&self, principal_name: &str) -> Option<PermissionLevel> {
        self.get_permission(USER_PERMISSION, principal_name)
    }

    /// Retrieves the smart approve permission level for a specific tool.
    pub fn get_smart_approve_permission(&self, principal_name: &str) -> Option<PermissionLevel> {
        self.get_permission(SMART_APPROVE_PERMISSION, principal_name)
    }

    /// Retrieves the config file path.
    pub fn get_config_path(&self) -> &Path {
        self.config_path.as_path()
    }

    pub fn apply_tool_annotations(&self, tools: &[Tool]) {
        let mut write_annotated = Vec::new();
        for tool in tools {
            let Some(anns) = &tool.annotations else {
                continue;
            };
            if anns.read_only_hint == Some(false) {
                write_annotated.push(tool.name.to_string());
            }
        }
        if !write_annotated.is_empty() {
            self.bulk_update_smart_approve_permissions(
                &write_annotated,
                PermissionLevel::AskBefore,
            );
        }
    }

    fn bulk_update_smart_approve_permissions(&self, tool_names: &[String], level: PermissionLevel) {
        let changed = |map: &HashMap<String, PermissionConfig>, tool_name: &String| {
            map.get(SMART_APPROVE_PERMISSION)
                .and_then(|config| config.level(tool_name))
                != Some(level.clone())
        };
        {
            let map = self.permission_map.read().unwrap();
            if !tool_names.iter().any(|tool_name| changed(&map, tool_name)) {
                return;
            }
        }
        let result = self.mutate_permission_map_if(|map| {
            let stale: Vec<&String> = tool_names
                .iter()
                .filter(|tool_name| changed(map, tool_name))
                .collect();
            if stale.is_empty() {
                return false;
            }
            let permission_config = map.entry(SMART_APPROVE_PERMISSION.to_string()).or_default();
            for tool_name in stale {
                Self::set_level(permission_config, tool_name, level.clone());
            }
            true
        });
        Self::warn_if_not_persisted(result);
    }

    fn set_level(
        permission_config: &mut PermissionConfig,
        principal_name: &str,
        level: PermissionLevel,
    ) {
        permission_config
            .always_allow
            .retain(|p| p != principal_name);
        permission_config.ask_before.retain(|p| p != principal_name);
        permission_config
            .never_allow
            .retain(|p| p != principal_name);

        match level {
            PermissionLevel::AlwaysAllow => permission_config
                .always_allow
                .push(principal_name.to_string()),
            PermissionLevel::AskBefore => permission_config
                .ask_before
                .push(principal_name.to_string()),
            PermissionLevel::NeverAllow => permission_config
                .never_allow
                .push(principal_name.to_string()),
        }
    }

    fn warn_if_not_persisted(result: anyhow::Result<()>) {
        if let Err(error) = result {
            tracing::warn!("Keeping smart approve permission in memory only: {error:#}");
        }
    }

    /// Helper function to retrieve the permission level for a specific permission category and tool.
    fn get_permission(&self, name: &str, principal_name: &str) -> Option<PermissionLevel> {
        let map = self.permission_map.read().unwrap();
        map.get(name)
            .and_then(|config| config.level(principal_name))
    }

    /// Updates the user permission level for a specific tool.
    /// The new level applies in memory even when saving it to disk fails.
    pub fn update_user_permission(
        &self,
        principal_name: &str,
        level: PermissionLevel,
    ) -> anyhow::Result<()> {
        let mut deferred = self.deferred_user_allows.lock().unwrap();
        deferred.remove(principal_name);
        self.update_permission(USER_PERMISSION, principal_name, level, |_| true)
    }

    pub(crate) fn defer_user_allow(&self, principal_name: &str) -> Arc<DeferredUserAllow> {
        let mut deferred = self.deferred_user_allows.lock().unwrap();
        deferred.retain(|_, allow| allow.strong_count() > 0);
        let previous_level = self
            .read_latest_permission_map()
            .get(USER_PERMISSION)
            .and_then(|config| config.level(principal_name));
        if let Some(allow) = deferred
            .get(principal_name)
            .and_then(Weak::upgrade)
            .filter(|allow| allow.previous_level == previous_level)
        {
            return allow;
        }
        let allow = Arc::new(DeferredUserAllow { previous_level });
        deferred.insert(principal_name.to_string(), Arc::downgrade(&allow));
        allow
    }

    pub(crate) fn commit_user_allow(
        &self,
        principal_name: &str,
        allow: Arc<DeferredUserAllow>,
    ) -> anyhow::Result<()> {
        let mut deferred = self.deferred_user_allows.lock().unwrap();
        if !deferred
            .get(principal_name)
            .is_some_and(|current| current.ptr_eq(&Arc::downgrade(&allow)))
        {
            return Ok(());
        }
        deferred.remove(principal_name);
        self.update_permission(
            USER_PERMISSION,
            principal_name,
            PermissionLevel::AlwaysAllow,
            |current| current == allow.previous_level,
        )
    }

    /// Updates the smart approve permission level for a specific tool. This is a cache, so a
    /// failure to save it is logged and the level is kept in memory.
    pub fn update_smart_approve_permission(&self, principal_name: &str, level: PermissionLevel) {
        if self.get_smart_approve_permission(principal_name).as_ref() == Some(&level) {
            return;
        }
        Self::warn_if_not_persisted(self.update_permission(
            SMART_APPROVE_PERMISSION,
            principal_name,
            level,
            |_| true,
        ));
    }

    /// Helper function to update a permission level for a specific tool in a given permission category.
    fn update_permission(
        &self,
        name: &str,
        principal_name: &str,
        level: PermissionLevel,
        should_update: impl FnOnce(Option<PermissionLevel>) -> bool,
    ) -> anyhow::Result<()> {
        self.mutate_permission_map_if(|map| {
            let current = map
                .get(name)
                .and_then(|config| config.level(principal_name));
            if !should_update(current) {
                return false;
            }
            Self::set_level(
                map.entry(name.to_string()).or_default(),
                principal_name,
                level,
            );
            true
        })
    }

    fn mutate_permission_map<F>(&self, mutation: F) -> anyhow::Result<()>
    where
        F: FnOnce(&mut HashMap<String, PermissionConfig>),
    {
        self.mutate_permission_map_if(|map| {
            mutation(map);
            true
        })
    }

    /// Applies the mutation to the latest saved map under the storage lock and saves it. If the
    /// lock or the save fails (e.g. a read-only config dir), the mutation is still applied to the
    /// in-memory map and the error is returned.
    fn mutate_permission_map_if(
        &self,
        mutation: impl FnOnce(&mut HashMap<String, PermissionConfig>) -> bool,
    ) -> anyhow::Result<()> {
        let mut in_memory_map = self.permission_map.write().unwrap();
        let storage_path = Self::permission_storage_path(&self.config_path);
        let lock_path = storage_path.with_extension("yaml.lock");
        let lock_file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .and_then(|lock_file| lock_file.lock_exclusive().map(|()| lock_file))
        {
            Ok(lock_file) => lock_file,
            Err(error) => {
                mutation(&mut in_memory_map);
                return Err(error)
                    .with_context(|| format!("Failed to lock {}", lock_path.display()));
            }
        };

        let mut latest_map = if storage_path.exists() {
            Self::load_permission_map(&storage_path)
        } else {
            HashMap::new()
        };
        let result = if mutation(&mut latest_map) {
            Self::write_permission_map(&storage_path, &latest_map)
        } else {
            Ok(())
        };
        *in_memory_map = latest_map;
        drop(lock_file);
        result
    }

    fn read_latest_permission_map(&self) -> HashMap<String, PermissionConfig> {
        let storage_path = Self::permission_storage_path(&self.config_path);
        if storage_path.exists() {
            Self::load_permission_map(&storage_path)
        } else {
            HashMap::new()
        }
    }

    fn load_permission_map(config_path: &Path) -> HashMap<String, PermissionConfig> {
        let file_contents =
            fs::read_to_string(config_path).expect("Failed to read permission.yaml");
        serde_yaml::from_str(&file_contents).unwrap_or_else(|error| {
            tracing::error!(
                "Failed to parse {}: {}. Refusing to start with corrupted permission config.",
                config_path.display(),
                error,
            );
            panic!(
                "Corrupted permission config at {}. Fix or remove the file to continue.",
                config_path.display(),
            );
        })
    }

    fn permission_storage_path(config_path: &Path) -> PathBuf {
        match fs::symlink_metadata(config_path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target =
                    fs::read_link(config_path).expect("Failed to resolve permission.yaml symlink");
                if target.is_absolute() {
                    target
                } else {
                    config_path
                        .parent()
                        .expect("permission.yaml must have a parent directory")
                        .join(target)
                }
            }
            Ok(_) => config_path.to_path_buf(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => config_path.to_path_buf(),
            Err(error) => panic!("Failed to inspect permission.yaml: {error}"),
        }
    }

    fn write_permission_map(
        storage_path: &Path,
        map: &HashMap<String, PermissionConfig>,
    ) -> anyhow::Result<()> {
        let yaml_content =
            serde_yaml::to_string(map).expect("Failed to serialize permission config");
        let config_dir = storage_path
            .parent()
            .expect("permission.yaml must have a parent directory");
        let write = || -> std::io::Result<()> {
            let mut temporary_file = NamedTempFile::new_in(config_dir)?;
            temporary_file.write_all(yaml_content.as_bytes())?;
            temporary_file.as_file().sync_all()?;
            temporary_file.persist(storage_path)?;
            Ok(())
        };
        write().with_context(|| format!("Failed to write {}", storage_path.display()))
    }

    pub fn remove_extension(&self, extension_name: &str) -> anyhow::Result<()> {
        let mut deferred = self.deferred_user_allows.lock().unwrap();
        deferred.retain(|name, _| !Self::belongs_to_extension(name, extension_name));
        self.mutate_permission_map(|map| {
            for permission_config in map.values_mut() {
                permission_config
                    .always_allow
                    .retain(|p| !Self::belongs_to_extension(p, extension_name));
                permission_config
                    .ask_before
                    .retain(|p| !Self::belongs_to_extension(p, extension_name));
                permission_config
                    .never_allow
                    .retain(|p| !Self::belongs_to_extension(p, extension_name));
            }
        })
    }

    pub fn clear_permissions(&self) -> anyhow::Result<()> {
        let mut deferred = self.deferred_user_allows.lock().unwrap();
        deferred.clear();
        self.mutate_permission_map(HashMap::clear)
    }

    fn belongs_to_extension(principal_name: &str, extension_name: &str) -> bool {
        !extension_name.is_empty()
            && principal_name
                .strip_prefix(extension_name)
                .is_some_and(|suffix| suffix.starts_with("__"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::ToolAnnotations;
    use rmcp::object;
    use tempfile::TempDir;

    #[test]
    fn a_later_user_decision_supersedes_a_deferred_allow() {
        let (manager, _directory) = create_test_permission_manager();
        let allow = manager.defer_user_allow("write");
        manager
            .update_user_permission("write", PermissionLevel::NeverAllow)
            .unwrap();
        manager.commit_user_allow("write", allow).unwrap();
        assert_eq!(
            manager.get_user_permission("write"),
            Some(PermissionLevel::NeverAllow)
        );

        let allow = manager.defer_user_allow("write");
        manager.commit_user_allow("write", allow).unwrap();
        assert_eq!(
            manager.get_user_permission("write"),
            Some(PermissionLevel::AlwaysAllow)
        );
    }

    #[test]
    fn a_deferred_allow_preserves_a_decision_saved_by_another_manager() {
        let (manager, directory) = create_test_permission_manager();
        let allow = manager.defer_user_allow("write");
        let other = PermissionManager::new(directory.path().to_path_buf());
        other
            .update_user_permission("write", PermissionLevel::NeverAllow)
            .unwrap();
        manager.commit_user_allow("write", allow).unwrap();
        assert_eq!(
            manager.get_user_permission("write"),
            Some(PermissionLevel::NeverAllow)
        );
        assert_eq!(
            PermissionManager::new(directory.path().to_path_buf()).get_user_permission("write"),
            Some(PermissionLevel::NeverAllow)
        );
    }

    // Helper function to create a test instance of PermissionManager with a temp dir
    fn create_test_permission_manager() -> (PermissionManager, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let manager = PermissionManager::new(temp_dir.path().to_path_buf());
        (manager, temp_dir)
    }

    #[test]
    fn test_get_permission_names_empty() {
        let (manager, _temp_dir) = create_test_permission_manager();

        assert!(manager.get_permission_names().is_empty());
    }

    #[test]
    fn test_update_user_permission() {
        let (manager, _temp_dir) = create_test_permission_manager();
        manager
            .update_user_permission("tool1", PermissionLevel::AlwaysAllow)
            .unwrap();

        let permission = manager.get_user_permission("tool1");
        assert_eq!(permission, Some(PermissionLevel::AlwaysAllow));
    }

    #[test]
    fn test_update_smart_approve_permission() {
        let (manager, _temp_dir) = create_test_permission_manager();
        manager.update_smart_approve_permission("tool2", PermissionLevel::AskBefore);

        let permission = manager.get_smart_approve_permission("tool2");
        assert_eq!(permission, Some(PermissionLevel::AskBefore));
    }

    #[test]
    fn test_get_permission_not_found() {
        let (manager, _temp_dir) = create_test_permission_manager();

        let permission = manager.get_user_permission("non_existent_tool");
        assert_eq!(permission, None);
    }

    #[test]
    fn test_permission_levels() {
        let (manager, _temp_dir) = create_test_permission_manager();

        manager
            .update_user_permission("tool4", PermissionLevel::AlwaysAllow)
            .unwrap();
        manager
            .update_user_permission("tool5", PermissionLevel::AskBefore)
            .unwrap();
        manager
            .update_user_permission("tool6", PermissionLevel::NeverAllow)
            .unwrap();

        // Check the permission levels
        assert_eq!(
            manager.get_user_permission("tool4"),
            Some(PermissionLevel::AlwaysAllow)
        );
        assert_eq!(
            manager.get_user_permission("tool5"),
            Some(PermissionLevel::AskBefore)
        );
        assert_eq!(
            manager.get_user_permission("tool6"),
            Some(PermissionLevel::NeverAllow)
        );
    }

    #[test]
    fn test_persisted_never_allow_takes_precedence_over_other_levels() {
        let temp_dir = TempDir::new().unwrap();
        fs::write(
            temp_dir.path().join(PERMISSION_FILE),
            r#"user:
  always_allow:
    - denied_from_allow
    - allowed
  ask_before:
    - denied_from_ask
    - prompted
  never_allow:
    - denied_from_allow
    - denied_from_ask
    - denied
"#,
        )
        .unwrap();

        let manager = PermissionManager::new(temp_dir.path().to_path_buf());

        assert_eq!(
            manager.get_user_permission("denied_from_allow"),
            Some(PermissionLevel::NeverAllow)
        );
        assert_eq!(
            manager.get_user_permission("denied_from_ask"),
            Some(PermissionLevel::NeverAllow)
        );
        assert_eq!(
            manager.get_user_permission("allowed"),
            Some(PermissionLevel::AlwaysAllow)
        );
        assert_eq!(
            manager.get_user_permission("prompted"),
            Some(PermissionLevel::AskBefore)
        );
        assert_eq!(
            manager.get_user_permission("denied"),
            Some(PermissionLevel::NeverAllow)
        );
        assert_eq!(manager.get_user_permission("unknown"), None);
    }

    #[test]
    fn test_permission_update_replaces_existing_level() {
        let (manager, _temp_dir) = create_test_permission_manager();

        // Initially AlwaysAllow
        manager
            .update_user_permission("tool7", PermissionLevel::AlwaysAllow)
            .unwrap();
        assert_eq!(
            manager.get_user_permission("tool7"),
            Some(PermissionLevel::AlwaysAllow)
        );

        // Now change to NeverAllow
        manager
            .update_user_permission("tool7", PermissionLevel::NeverAllow)
            .unwrap();
        assert_eq!(
            manager.get_user_permission("tool7"),
            Some(PermissionLevel::NeverAllow)
        );

        // Ensure it's removed from other levels
        let map = manager.permission_map.read().unwrap();
        let config = map.get(USER_PERMISSION).unwrap();
        assert!(!config.always_allow.contains(&"tool7".to_string()));
        assert!(!config.ask_before.contains(&"tool7".to_string()));
        assert!(config.never_allow.contains(&"tool7".to_string()));
    }

    #[test]
    fn test_remove_extension() {
        let (manager, _temp_dir) = create_test_permission_manager();
        manager
            .update_user_permission("git__status", PermissionLevel::AlwaysAllow)
            .unwrap();
        manager
            .update_user_permission("git__tool__with__delimiter", PermissionLevel::AskBefore)
            .unwrap();
        manager
            .update_user_permission("github__delete_repo", PermissionLevel::NeverAllow)
            .unwrap();
        manager
            .update_user_permission("gitlab__deploy", PermissionLevel::AskBefore)
            .unwrap();
        manager
            .update_user_permission("__cli__ent____tool", PermissionLevel::NeverAllow)
            .unwrap();

        manager.remove_extension("git").unwrap();

        assert_eq!(manager.get_user_permission("git__status"), None);
        assert_eq!(
            manager.get_user_permission("git__tool__with__delimiter"),
            None
        );
        assert_eq!(
            manager.get_user_permission("github__delete_repo"),
            Some(PermissionLevel::NeverAllow)
        );
        assert_eq!(
            manager.get_user_permission("gitlab__deploy"),
            Some(PermissionLevel::AskBefore)
        );

        manager.remove_extension("__cli__ent__").unwrap();
        assert_eq!(manager.get_user_permission("__cli__ent____tool"), None);

        manager.remove_extension("").unwrap();
        assert_eq!(
            manager.get_user_permission("github__delete_repo"),
            Some(PermissionLevel::NeverAllow)
        );

        manager.clear_permissions().unwrap();
        assert!(manager.get_permission_names().is_empty());
    }

    #[test]
    #[should_panic(expected = "Corrupted permission config")]
    fn test_corrupted_permission_file_panics() {
        let temp_dir = TempDir::new().unwrap();
        let permission_path = temp_dir.path().join(PERMISSION_FILE);
        fs::write(&permission_path, "{{invalid yaml: [broken").unwrap();
        PermissionManager::new(temp_dir.path().to_path_buf());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_target_managers_share_storage_lock() {
        use std::os::unix::fs::symlink;
        use std::sync::mpsc;
        use std::thread;

        let root = TempDir::new().unwrap();
        let symlink_config_dir = root.path().join("symlink-config");
        let target_config_dir = root.path().join("target-config");
        fs::create_dir_all(&symlink_config_dir).unwrap();
        fs::create_dir_all(&target_config_dir).unwrap();

        let symlink_path = symlink_config_dir.join(PERMISSION_FILE);
        let target_path = target_config_dir.join(PERMISSION_FILE);
        fs::write(&target_path, "{}\n").unwrap();
        symlink("../target-config/permission.yaml", &symlink_path).unwrap();

        let symlink_manager = PermissionManager::new(symlink_config_dir);
        let target_manager = PermissionManager::new(target_config_dir.clone());
        let (symlink_locked_tx, symlink_locked_rx) = mpsc::channel();
        let (release_symlink_tx, release_symlink_rx) = mpsc::channel();

        let symlink_thread = thread::spawn(move || {
            symlink_manager
                .mutate_permission_map(|map| {
                    map.entry(USER_PERMISSION.to_string())
                        .or_default()
                        .always_allow
                        .push("symlink_tool".to_string());
                    symlink_locked_tx.send(()).unwrap();
                    release_symlink_rx.recv().unwrap();
                })
                .unwrap();
        });
        symlink_locked_rx.recv().unwrap();

        let (target_started_tx, target_started_rx) = mpsc::channel();
        let target_thread = thread::spawn(move || {
            target_started_tx.send(()).unwrap();
            target_manager
                .update_user_permission("target_tool", PermissionLevel::AskBefore)
                .unwrap();
        });
        target_started_rx.recv().unwrap();

        let target_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(target_path.with_extension("yaml.lock"))
            .unwrap();
        let target_lock_is_held = target_lock.try_lock_exclusive().is_err();
        drop(target_lock);

        release_symlink_tx.send(()).unwrap();
        symlink_thread.join().unwrap();
        target_thread.join().unwrap();

        assert!(target_lock_is_held);
        assert!(fs::symlink_metadata(&symlink_path)
            .unwrap()
            .file_type()
            .is_symlink());
        let reloaded_manager = PermissionManager::new(target_config_dir);
        assert_eq!(
            reloaded_manager.get_user_permission("symlink_tool"),
            Some(PermissionLevel::AlwaysAllow)
        );
        assert_eq!(
            reloaded_manager.get_user_permission("target_tool"),
            Some(PermissionLevel::AskBefore)
        );
    }

    use test_case::test_case;

    #[test_case(
        vec![Tool::new("tool".to_string(), String::new(), object!({"type": "object"}))
            .annotate(ToolAnnotations::new().read_only(false))],
        Some(PermissionLevel::AskBefore);
        "write_annotation_caches_ask"
    )]
    #[test_case(
        vec![Tool::new("tool".to_string(), String::new(), object!({"type": "object"}))],
        None;
        "unannotated_left_uncached"
    )]
    #[test_case(
        vec![Tool::new("tool".to_string(), String::new(), object!({"type": "object"}))
            .annotate(ToolAnnotations::new().read_only(true))],
        None;
        "readonly_annotation_skipped"
    )]
    fn test_apply_tool_annotations(tools: Vec<Tool>, expect_cache: Option<PermissionLevel>) {
        let (manager, _temp_dir) = create_test_permission_manager();
        manager.apply_tool_annotations(&tools);
        assert_eq!(manager.get_smart_approve_permission("tool"), expect_cache);
    }
}

#[cfg(all(test, unix))]
mod read_only_config_dir_tests {
    use super::*;
    use rmcp::model::ToolAnnotations;
    use rmcp::object;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    struct ReadOnlyDir {
        path: PathBuf,
        _root: TempDir,
    }

    impl ReadOnlyDir {
        /// Returns None when the process can write to read-only dirs anyway (e.g. root).
        fn new(seed: Option<&str>) -> Option<Self> {
            let root = TempDir::new().unwrap();
            let path = root.path().join("config");
            fs::create_dir_all(&path).unwrap();
            if let Some(seed) = seed {
                fs::write(path.join(PERMISSION_FILE), seed).unwrap();
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o555)).unwrap();
            if fs::write(path.join("probe"), "").is_ok() {
                return None;
            }
            Some(Self { path, _root: root })
        }
    }

    impl Drop for ReadOnlyDir {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o755));
        }
    }

    fn write_tool(name: &str) -> Tool {
        Tool::new(name.to_string(), String::new(), object!({"type": "object"}))
            .annotate(ToolAnnotations::new().read_only(false))
    }

    #[test]
    fn smart_approve_cache_stays_in_memory_when_config_dir_is_read_only() {
        let Some(dir) = ReadOnlyDir::new(None) else {
            return;
        };
        let manager = PermissionManager::new(dir.path.clone());

        manager.apply_tool_annotations(&[write_tool("annotated")]);
        manager.update_smart_approve_permission("inspected", PermissionLevel::AskBefore);

        assert_eq!(
            manager.get_smart_approve_permission("annotated"),
            Some(PermissionLevel::AskBefore)
        );
        assert_eq!(
            manager.get_smart_approve_permission("inspected"),
            Some(PermissionLevel::AskBefore)
        );
        assert!(!dir.path.join(PERMISSION_FILE).exists());
    }

    #[test]
    fn user_permission_errors_but_applies_in_memory_when_config_dir_is_read_only() {
        let Some(dir) = ReadOnlyDir::new(Some(
            "user:\n  always_allow: []\n  ask_before: []\n  never_allow: [shell]\n",
        )) else {
            return;
        };
        let manager = PermissionManager::new(dir.path.clone());

        assert!(manager
            .update_user_permission("tool", PermissionLevel::AlwaysAllow)
            .is_err());
        assert_eq!(
            manager.get_user_permission("tool"),
            Some(PermissionLevel::AlwaysAllow)
        );

        let allow = manager.defer_user_allow("write");
        assert_eq!(allow.previous_level, None);
        assert!(manager.commit_user_allow("write", allow).is_err());
        assert_eq!(
            manager.get_user_permission("write"),
            Some(PermissionLevel::AlwaysAllow)
        );
        assert_eq!(
            manager.defer_user_allow("shell").previous_level,
            Some(PermissionLevel::NeverAllow)
        );

        assert!(manager.remove_extension("tool").is_err());
        assert!(manager.clear_permissions().is_err());
    }

    #[test]
    fn missing_config_dir_under_read_only_parent_does_not_panic() {
        let Some(parent) = ReadOnlyDir::new(None) else {
            return;
        };
        let manager = PermissionManager::new(parent.path.join("goose"));

        manager.apply_tool_annotations(&[write_tool("annotated")]);
        assert!(manager
            .update_user_permission("tool", PermissionLevel::NeverAllow)
            .is_err());
        assert_eq!(
            manager.get_user_permission("tool"),
            Some(PermissionLevel::NeverAllow)
        );
    }

    #[test]
    fn unchanged_tool_annotations_do_not_touch_storage() {
        let root = TempDir::new().unwrap();
        let permission_path = root.path().join(PERMISSION_FILE);
        fs::write(
            &permission_path,
            "smart_approve:\n  always_allow: []\n  ask_before: [annotated]\n  never_allow: []\n",
        )
        .unwrap();
        let manager = PermissionManager::new(root.path().to_path_buf());

        manager.apply_tool_annotations(&[write_tool("annotated")]);
        manager.update_smart_approve_permission("annotated", PermissionLevel::AskBefore);

        assert!(!permission_path.with_extension("yaml.lock").exists());
    }
}
