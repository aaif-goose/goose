use crate::paths::Paths;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tempfile::NamedTempFile;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Registry {
    paths: Vec<String>,
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

fn registry_path() -> PathBuf {
    Paths::data_dir().join("local_inference_local_models.json")
}

fn registry() -> &'static Mutex<Registry> {
    REGISTRY.get_or_init(|| Mutex::new(Registry::load(&registry_path())))
}

impl Registry {
    fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn update(&mut self, path: &Path, change: impl FnOnce(&mut Vec<String>)) -> Result<()> {
        let mut updated = self.clone();
        change(&mut updated.paths);
        if updated.paths != self.paths {
            let parent = path
                .parent()
                .context("Registry path has no parent directory")?;
            fs::create_dir_all(parent)?;
            let mut file = NamedTempFile::new_in(parent)?;
            serde_json::to_writer_pretty(&mut file, &updated)?;
            file.as_file().sync_all()?;
            file.persist(path)?;
            *self = updated;
        }
        Ok(())
    }

    fn register(
        &mut self,
        registry_path: &Path,
        path: &str,
        replacing_model_id: Option<&str>,
    ) -> Result<String> {
        let canonical = fs::canonicalize(path).with_context(|| format!("Cannot open {path}"))?;
        ensure!(canonical.is_file(), "Selected path is not a file");
        ensure!(
            crate::has_extension(&canonical, "gguf"),
            "Only GGUF files are supported"
        );
        let model_id = canonical
            .into_os_string()
            .into_string()
            .ok()
            .context("GGUF path is not valid UTF-8")?;
        if self.paths.contains(&model_id) {
            ensure!(
                replacing_model_id.is_none_or(|old_id| old_id == model_id),
                "That GGUF file is already registered. Choose a different file."
            );
        } else {
            self.update(registry_path, |paths| paths.push(model_id.clone()))?;
        }
        Ok(model_id)
    }

    fn unregister(&mut self, path: &Path, model_id: &str) -> Result<()> {
        self.update(path, |paths| paths.retain(|id| id != model_id))
    }
}

pub fn register(path: &str, replacing_model_id: Option<&str>) -> Result<String> {
    registry()
        .lock()
        .unwrap()
        .register(&registry_path(), path, replacing_model_id)
}

pub fn unregister(model_id: &str) -> Result<()> {
    registry()
        .lock()
        .unwrap()
        .unregister(&registry_path(), model_id)
}

pub fn list() -> Vec<String> {
    registry().lock().unwrap().paths.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_registration_can_be_retried_and_reopened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json");
        let model = dir.path().join("model.GGUF");
        fs::write(&model, b"fixture").unwrap();
        fs::create_dir(&path).unwrap();
        let mut registry = Registry::default();
        let register =
            |registry: &mut Registry| registry.register(&path, model.to_str().unwrap(), None);

        assert!(register(&mut registry).is_err());
        assert!(register(&mut registry).is_err());
        assert!(registry.paths.is_empty());

        fs::remove_dir(&path).unwrap();
        let id = register(&mut registry).unwrap();
        assert_eq!(register(&mut registry).unwrap(), id);
        assert_eq!(Registry::load(&path).paths, vec![id]);
    }

    #[test]
    fn failed_unregistration_can_be_retried_without_deleting_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json");
        let model = dir.path().join("model.gguf");
        fs::write(&model, b"fixture").unwrap();
        let mut registry = Registry::default();
        let id = registry
            .register(&path, model.to_str().unwrap(), None)
            .unwrap();
        let saved = dir.path().join("registry-backup.json");
        fs::rename(&path, &saved).unwrap();
        fs::create_dir(&path).unwrap();

        assert!(registry.unregister(&path, &id).is_err());
        assert!(registry.unregister(&path, &id).is_err());
        assert_eq!(registry.paths, vec![id.clone()]);
        assert_eq!(Registry::load(&saved).paths, registry.paths);

        fs::remove_dir(&path).unwrap();
        fs::rename(&saved, &path).unwrap();
        registry.unregister(&path, &id).unwrap();
        assert!(registry.paths.is_empty());
        assert!(Registry::load(&path).paths.is_empty());
        assert_eq!(fs::read(&model).unwrap(), b"fixture");
    }

    #[test]
    fn locate_rejects_another_registered_file_by_canonical_path() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("registry.json");
        let original = dir.path().join("original.gguf");
        let replacement = dir.path().join("replacement.gguf");
        fs::write(&original, b"original")?;
        fs::write(&replacement, b"replacement")?;
        let mut registry = Registry::default();
        let original_id = registry.register(&path, original.to_str().unwrap(), None)?;
        let replacement_id = registry.register(&path, replacement.to_str().unwrap(), None)?;
        let saved_registry = fs::read(&path)?;
        fs::remove_file(&original)?;

        let alias = dir.path().join(".").join("replacement.gguf");
        let error = registry
            .register(&path, alias.to_str().unwrap(), Some(&original_id))
            .unwrap_err();
        assert!(error.to_string().contains("already registered"));
        assert_eq!(registry.paths, [original_id.clone(), replacement_id]);
        assert_eq!(fs::read(&path)?, saved_registry);

        fs::write(&original, b"original")?;
        assert_eq!(
            registry.register(&path, original.to_str().unwrap(), Some(&original_id))?,
            original_id
        );
        assert_eq!(fs::read(&path)?, saved_registry);
        Ok(())
    }
}
