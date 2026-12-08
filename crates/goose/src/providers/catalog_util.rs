use crate::config::declarative_providers::DeclarativeProviderConfig;
use crate::config::{get_provider_entry, set_provider_entry, Config, ProviderEntry};
use anyhow::Result;
pub use oi_kit_providers::canonical::catalog::registrable_domain;
pub use oi_kit_providers::canonical::catalog::{
    ModelCapabilities, ModelTemplate, ProviderCatalogEntry, ProviderFormat,
    ProviderSetupCapabilities, ProviderSetupCatalogEntry, ProviderSetupCategory,
    ProviderSetupField, ProviderSetupFieldOverride, ProviderSetupGroup, ProviderSetupMetadata,
    ProviderSetupMethod, ProviderTemplate,
};
pub use oi_kit_providers::declarative::CATALOG_PROVIDER_PREFIX;

pub fn catalog_provider_definition(provider_id: &str) -> Option<DeclarativeProviderConfig> {
    use oi_kit_providers::declarative::{catalog_provider_api_key_name, catalog_provider_config};

    let set_up = get_provider_entry(Config::global(), provider_id).is_some();
    let mut definition = match catalog_provider_config(provider_id) {
        Some(definition) => definition,
        None if set_up => serde_json::from_value(serde_json::json!({
            "name": provider_id,
            "engine": "openai",
            "display_name": provider_id.strip_prefix(CATALOG_PROVIDER_PREFIX)?,
            "api_key_env": catalog_provider_api_key_name(provider_id),
            "base_url": "",
            "models": [],
        }))
        .ok()?,
        None => return None,
    };
    if set_up {
        if let Some(problem) = catalog_provider_problem(&definition) {
            definition.description = Some(problem);
        }
    }
    Some(definition)
}

pub fn catalog_provider_problem(definition: &DeclarativeProviderConfig) -> Option<String> {
    let name = &definition.display_name;
    let approved =
        get_provider_entry(Config::global(), &definition.name).and_then(|entry| entry.domain);
    match (approved, registrable_domain(&definition.base_url)) {
        (_, None) => Some(format!("{name} is no longer in the models.dev catalog")),
        (None, Some(_)) => Some(format!("{name} has not been set up")),
        (Some(approved), Some(current)) if approved != current => Some(format!(
            "The catalog now lists {current} for {name}, but its key was approved for {approved}. \
             Set the provider up again to use it with {current}."
        )),
        _ => None,
    }
}

pub fn remove_catalog_provider(config: &Config, provider_id: &str) -> Result<()> {
    config.delete_secret(
        &oi_kit_providers::declarative::catalog_provider_api_key_name(provider_id),
    )?;
    crate::config::remove_provider_entry(config, provider_id)?;
    Ok(())
}

pub fn approve_catalog_provider_domain(config: &Config, provider_id: &str) -> Result<()> {
    let definition = oi_kit_providers::declarative::catalog_provider_config(provider_id)
        .ok_or_else(|| anyhow::anyhow!("Unknown catalog provider: {provider_id}"))?;
    if config
        .get_secret::<String>(&definition.api_key_env)
        .is_err()
    {
        anyhow::bail!("{} needs an API key", definition.display_name);
    }
    let entry = ProviderEntry {
        enabled: true,
        model: get_provider_entry(config, provider_id)
            .map(|entry| entry.model)
            .unwrap_or_default(),
        configured: true,
        domain: registrable_domain(&definition.base_url),
    };
    set_provider_entry(config, provider_id, &entry)?;
    Ok(())
}

pub async fn catalog_directory() -> Vec<ProviderCatalogEntry> {
    let bundled = super::init::catalog_ids_with_a_bundled_provider().await;
    oi_kit_providers::canonical::catalog::catalog_entries()
        .into_iter()
        .filter(|entry| !bundled.contains(&entry.id))
        .collect()
}

pub async fn get_setup_catalog_entries() -> Vec<ProviderSetupCatalogEntry> {
    oi_kit_providers::canonical::catalog::get_setup_catalog_entries(
        super::providers()
            .await
            .into_iter()
            .map(|(metadata, _)| metadata),
    )
}

pub fn get_provider_template(provider_id: &str) -> Option<ProviderTemplate> {
    oi_kit_providers::canonical::catalog::get_provider_template(provider_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::base::ProviderType;

    #[tokio::test]
    async fn test_zai_provider() {
        let zai = crate::providers::get_from_registry("zai")
            .await
            .expect("z.ai should be registered as a declarative provider");
        assert_eq!(zai.provider_type(), ProviderType::Declarative);

        let metadata = zai.metadata();
        assert_eq!(metadata.display_name, "Z.AI");
        assert!(
            !metadata.known_models.is_empty(),
            "z.ai should have known models"
        );
        assert!(
            metadata
                .config_keys
                .iter()
                .any(|key| key.name == "ZHIPU_API_KEY"),
            "z.ai should expose its API key config"
        );

        let setup_entries = get_setup_catalog_entries().await;
        let setup_entry = setup_entries
            .iter()
            .find(|entry| entry.provider_id == "zai")
            .expect("z.ai should be in the setup catalog");
        assert_eq!(setup_entry.setup_method, ProviderSetupMethod::SingleApiKey);

        let template = get_provider_template("zai");
        assert!(template.is_some(), "z.ai should have a template");

        let template = template.unwrap();
        println!("Z.AI template: {} models", template.models.len());
        for model in template.models.iter().take(3) {
            println!(
                "  - {} ({}K context)",
                model.name,
                model.context_limit / 1000
            );
        }
        assert!(
            !template.models.is_empty(),
            "z.ai template should have models"
        );
    }

    #[tokio::test]
    async fn groq_uses_its_canonical_display_name() {
        let groq = crate::providers::get_from_registry("groq").await.unwrap();
        assert_eq!(groq.metadata().display_name, "Groq");
    }

    #[tokio::test]
    async fn setup_catalog_includes_goose_and_curated_fields() {
        let entries = get_setup_catalog_entries().await;

        let goose = entries
            .iter()
            .find(|entry| entry.provider_id == "goose")
            .expect("setup catalog should include synthetic goose");
        assert_eq!(goose.category, ProviderSetupCategory::Agent);
        assert!(!goose.acp);
        assert_eq!(goose.setup_method, ProviderSetupMethod::None);
        assert!(goose.fields.is_empty());

        let cursor = entries
            .iter()
            .find(|entry| entry.provider_id == "cursor-agent")
            .expect("setup catalog should include cursor-agent");
        assert_eq!(cursor.category, ProviderSetupCategory::Agent);
        assert!(!cursor.acp);

        let claude = entries
            .iter()
            .find(|entry| entry.provider_id == "claude-acp")
            .expect("setup catalog should include claude-acp");
        assert_eq!(claude.category, ProviderSetupCategory::Agent);
        assert!(claude.acp);

        let ollama = entries
            .iter()
            .find(|entry| entry.provider_id == "ollama")
            .expect("setup catalog should include ollama");
        assert_eq!(ollama.setup_method, ProviderSetupMethod::ConfigFields);
        assert_eq!(ollama.fields.len(), 1);
        assert_eq!(ollama.fields[0].key, "OLLAMA_HOST");
        assert_eq!(ollama.fields[0].label, "Host");
        assert_eq!(
            ollama.fields[0].default_value.as_deref(),
            Some("http://localhost:11434")
        );

        let databricks = entries
            .iter()
            .find(|entry| entry.provider_id == "databricks")
            .expect("setup catalog should include databricks");
        assert_eq!(
            databricks.setup_method,
            ProviderSetupMethod::HostWithOauthFallback
        );
        assert_eq!(
            databricks
                .fields
                .iter()
                .map(|field| field.key.as_str())
                .collect::<Vec<_>>(),
            ["DATABRICKS_HOST", "DATABRICKS_TOKEN"]
        );

        let huggingface = entries
            .iter()
            .find(|entry| entry.provider_id == "huggingface")
            .expect("setup catalog should include huggingface");
        assert_eq!(huggingface.setup_method, ProviderSetupMethod::SingleApiKey);
        assert_eq!(
            huggingface
                .fields
                .iter()
                .map(|field| field.key.as_str())
                .collect::<Vec<_>>(),
            ["HF_TOKEN"]
        );

        let atomic_chat = entries
            .iter()
            .find(|entry| entry.provider_id == "atomic_chat")
            .expect("setup catalog should include atomic_chat declarative provider");
        assert_eq!(atomic_chat.setup_method, ProviderSetupMethod::ConfigFields);
        let host_field = atomic_chat
            .fields
            .iter()
            .find(|field| field.key == "ATOMIC_CHAT_HOST")
            .expect("atomic_chat should expose ATOMIC_CHAT_HOST");
        assert_eq!(host_field.label, "Host URL");
        assert_eq!(
            host_field.default_value.as_deref(),
            Some("http://localhost:1337")
        );
    }

    #[tokio::test]
    async fn setup_catalog_preserves_curated_providers_and_hides_deprecated_ones() {
        let provider_ids = get_setup_catalog_entries()
            .await
            .into_iter()
            .map(|entry| entry.provider_id)
            .collect::<std::collections::HashSet<_>>();

        for provider_id in ["goose", "claude-acp", "openai"] {
            assert!(provider_ids.contains(provider_id), "missing {provider_id}");
        }

        for (provider_id, replacement) in [
            ("claude-code", "claude-acp"),
            ("codex", "codex-acp"),
            ("gemini-cli", "gemini_oauth"),
        ] {
            assert!(!provider_ids.contains(provider_id));
            let metadata = crate::providers::get_from_registry(provider_id)
                .await
                .unwrap()
                .metadata()
                .clone();
            assert_eq!(
                metadata.deprecated.and_then(|value| value.replacement),
                Some(replacement.to_string())
            );
        }
    }
}
