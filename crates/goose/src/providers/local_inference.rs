pub mod management;

pub use oi_kit_providers::local_inference::*;

use crate::config::{Config, ConfigError, ExtensionConfig};
use crate::providers::api_client::TlsConfig;
use crate::providers::base::ProviderDef;
use anyhow::{anyhow, Context, Result};
use futures::future::BoxFuture;
use model::ModelSettings;
use serde_yaml::{Mapping, Value};

const LOCAL_MODEL_SETTINGS_KEY: &str = "GOOSE_LOCAL_MODEL_SETTINGS";

fn resolve_huggingface_token() -> BoxFuture<'static, Result<Option<String>>> {
    Box::pin(crate::providers::huggingface_auth::resolve_token_async())
}

fn resolve_string_param(key: &'static str) -> Result<Option<String>> {
    Ok(crate::config::Config::global()
        .get_param::<String>(key)
        .ok())
}

fn resolve_bool_param(key: &'static str) -> Result<Option<bool>> {
    Ok(crate::config::Config::global().get_param::<bool>(key).ok())
}

fn resolve_model_settings(config: &Config, model_id: &str) -> Result<Option<ModelSettings>> {
    let value = match config.get_param_strict::<Value>(LOCAL_MODEL_SETTINGS_KEY) {
        Ok(value) => value,
        Err(ConfigError::NotFound(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let entries = value
        .as_mapping()
        .with_context(|| format!("{LOCAL_MODEL_SETTINGS_KEY} must be a mapping"))?;
    entries
        .get(model_id)
        .map(|entry| {
            serde_path_to_error::deserialize(entry).map_err(|error| {
                anyhow!("Invalid {LOCAL_MODEL_SETTINGS_KEY} entry for {model_id}: {error}")
            })
        })
        .transpose()
}

fn write_model_settings(config: &Config, model_id: &str, settings: &ModelSettings) -> Result<()> {
    config.update_write_config(|values| {
        let entries = values
            .entry(Value::from(LOCAL_MODEL_SETTINGS_KEY))
            .or_insert_with(|| Value::Mapping(Mapping::new()))
            .as_mapping_mut()
            .with_context(|| format!("{LOCAL_MODEL_SETTINGS_KEY} must be a mapping"))?;
        entries.insert(Value::from(model_id), serde_yaml::to_value(settings)?);
        Ok(())
    })
}

pub fn configure_local_inference() {
    huggingface_auth::set_token_resolver(resolve_huggingface_token);
    config_resolver::set_string_param_resolver(resolve_string_param);
    config_resolver::set_bool_param_resolver(resolve_bool_param);
    config_resolver::set_model_settings_resolver(|id| resolve_model_settings(Config::global(), id));
    config_resolver::set_model_settings_writer(|id, settings| {
        write_model_settings(Config::global(), id, settings)
    });
}

pub fn configure_huggingface_auth() {
    configure_local_inference();
}

impl ProviderDef for LocalInferenceProvider {
    type Provider = Self;

    fn from_env(
        _extensions: Vec<ExtensionConfig>,
        _tls_config: Option<TlsConfig>,
    ) -> BoxFuture<'static, Result<Self::Provider>>
    where
        Self: Sized,
    {
        configure_local_inference();
        Box::pin(Self::from_env())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn model_settings_can_be_read_saved_and_repaired_independently() -> Result<()> {
        let _env = env_lock::lock_env([(LOCAL_MODEL_SETTINGS_KEY, None::<&str>)]);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.yaml");
        let config = Config::new_with_file_secrets(&path, dir.path().join("secrets.yaml"))?;
        assert!(resolve_model_settings(&config, "working")?.is_none());
        let legacy = serde_json::json!({"chat_template": {"type": "builtin", "name": "chatml"}});
        config.set_param(
            LOCAL_MODEL_SETTINGS_KEY,
            serde_json::json!({
                "legacy": legacy,
                "working": {"context_size": 8192, "sampling": {"type": "Greedy"}},
            }),
        )?;
        assert!(resolve_model_settings(&config, "missing")?.is_none());
        let error = resolve_model_settings(&config, "legacy")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("legacy") && error.contains("chat_template"),
            "{error}"
        );
        let mut working = resolve_model_settings(&config, "working")?.unwrap();
        assert_eq!(working.context_size, Some(8192));
        assert!(matches!(working.sampling, model::SamplingConfig::Greedy));
        working.context_size = Some(16384);
        write_model_settings(&config, "working", &working)?;
        let saved = config.get_param_strict::<serde_json::Value>(LOCAL_MODEL_SETTINGS_KEY)?;
        assert_eq!(saved["legacy"], legacy);
        assert_eq!(saved["working"]["context_size"], 16384);
        write_model_settings(&config, "legacy", &ModelSettings::default())?;
        assert!(resolve_model_settings(&config, "legacy")?.is_some());
        assert_eq!(
            config.get_param_strict::<serde_json::Value>(LOCAL_MODEL_SETTINGS_KEY)?["working"],
            saved["working"]
        );
        Ok(())
    }

    #[test]
    fn malformed_settings_map_is_reported_and_left_intact() -> Result<()> {
        let _env = env_lock::lock_env([(LOCAL_MODEL_SETTINGS_KEY, None::<&str>)]);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.yaml");
        let config = Config::new_with_file_secrets(&path, dir.path().join("secrets.yaml"))?;
        config.set_param(LOCAL_MODEL_SETTINGS_KEY, "broken")?;
        let original = fs::read(&path)?;
        assert!(resolve_model_settings(&config, "model").is_err());
        assert!(write_model_settings(&config, "model", &ModelSettings::default()).is_err());
        assert_eq!(fs::read(path)?, original);
        Ok(())
    }
}
