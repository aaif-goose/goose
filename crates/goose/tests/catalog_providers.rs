use goose::config::{
    get_provider_entry, provider_entry_ids, set_active_provider, set_provider_entry, Config,
    ProviderEntry,
};
use goose::providers::base::ProviderType;
use goose::providers::catalog::{
    approve_catalog_provider_domain, catalog_directory, get_provider_template,
    remove_catalog_provider,
};
use goose::providers::get_from_registry;
use goose::providers::inventory::{ProviderInventoryEntry, ProviderInventoryService};
use goose::session::session_manager::SessionStorage;
use std::sync::Arc;

const PROVIDER: &str = "catalog_302ai";
const API_KEY: &str = "CATALOG_302AI_API_KEY";

async fn listed(inventory: &ProviderInventoryService) -> Vec<ProviderInventoryEntry> {
    inventory.entries(&[]).await.unwrap()
}

async fn entry(inventory: &ProviderInventoryService, id: &str) -> ProviderInventoryEntry {
    inventory
        .entries(&[id.to_string()])
        .await
        .unwrap()
        .pop()
        .unwrap()
}

#[tokio::test]
async fn a_catalog_provider_is_set_up_used_and_removed_like_any_other_provider() {
    let root = tempfile::tempdir().unwrap();
    let _guard = env_lock::lock_env([
        ("GOOSE_PATH_ROOT", Some(root.path().to_str().unwrap())),
        ("GOOSE_DISABLE_KEYRING", Some("1")),
        (API_KEY, None),
    ]);
    let config = Config::global();
    let inventory =
        ProviderInventoryService::new(Arc::new(SessionStorage::new(root.path().join("data"))));

    let directory: Vec<String> = catalog_directory()
        .await
        .into_iter()
        .map(|entry| entry.id)
        .collect();
    assert!(directory.contains(&"302ai".to_string()));
    for bundled in ["deepseek", "groq", "mistralai", "zai-coding-plan", "meta"] {
        assert!(!directory.contains(&bundled.to_string()), "{bundled}");
    }

    assert!(!listed(&inventory)
        .await
        .iter()
        .any(|e| e.provider_id == PROVIDER));
    let before_setup = entry(&inventory, PROVIDER).await;
    assert_eq!(before_setup.provider_type, ProviderType::Catalog);
    assert!(!before_setup.configured);
    let keys: Vec<_> = before_setup
        .config_keys
        .iter()
        .map(|key| (key.name.as_str(), key.secret, key.required))
        .collect();
    assert_eq!(keys, [(API_KEY, true, true)]);
    assert!(get_from_registry(PROVIDER)
        .await
        .unwrap()
        .create(vec![])
        .await
        .is_err());

    assert!(approve_catalog_provider_domain(config, PROVIDER).is_err());
    assert!(provider_entry_ids(config).is_empty());
    config.set_secret(API_KEY, &"sk-test").unwrap();
    assert!(!entry(&inventory, PROVIDER).await.configured);
    approve_catalog_provider_domain(config, PROVIDER).unwrap();

    let models = get_provider_template("302ai").unwrap().models;
    assert!(models.is_sorted_by(|a, b| a.id < b.id));
    let model = models
        .into_iter()
        .find(|model| model.capabilities.reasoning)
        .unwrap();
    set_active_provider(config, PROVIDER, &model.id).unwrap();
    assert_eq!(
        get_provider_entry(config, PROVIDER)
            .unwrap()
            .domain
            .as_deref(),
        Some("302.ai")
    );
    let set_up = listed(&inventory)
        .await
        .into_iter()
        .find(|e| e.provider_id == PROVIDER)
        .unwrap();
    assert!(set_up.configured);
    let provider = get_from_registry(PROVIDER)
        .await
        .unwrap()
        .create(vec![])
        .await
        .unwrap();
    assert_eq!(
        provider.get_context_limit(&model.id, None).await,
        model.context_limit
    );
    let offered = provider.fetch_supported_model_info().await.unwrap();
    assert!(
        offered
            .iter()
            .find(|offered| offered.name == model.id)
            .unwrap()
            .reasoning
    );

    let mut moved = get_provider_entry(config, PROVIDER).unwrap();
    moved.domain = Some("example.com".to_string());
    set_provider_entry(config, PROVIDER, &moved).unwrap();
    let needs_setup = entry(&inventory, PROVIDER).await;
    assert!(!needs_setup.configured);
    assert!(needs_setup.description.contains("302.ai"));
    assert!(needs_setup.description.contains("example.com"));
    let refused = get_from_registry(PROVIDER)
        .await
        .unwrap()
        .create(vec![])
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(refused.contains("example.com"), "{refused}");

    set_provider_entry(
        config,
        "catalog_withdrawn",
        &ProviderEntry {
            enabled: true,
            model: "some-model".to_string(),
            configured: true,
            domain: Some("withdrawn.example".to_string()),
        },
    )
    .unwrap();
    let withdrawn = listed(&inventory)
        .await
        .into_iter()
        .find(|e| e.provider_id == "catalog_withdrawn")
        .unwrap();
    assert!(!withdrawn.configured);
    assert!(withdrawn
        .description
        .contains("no longer in the models.dev catalog"));

    for id in [PROVIDER, "catalog_withdrawn"] {
        remove_catalog_provider(config, id).unwrap();
    }
    assert!(!provider_entry_ids(config)
        .iter()
        .any(|id| id.starts_with("catalog_")));
    assert!(config.get_secret::<String>(API_KEY).is_err());
    assert!(!listed(&inventory)
        .await
        .iter()
        .any(|e| e.provider_id.starts_with("catalog_")));
}

#[test]
fn providers_named_differently_from_their_catalog_entry_still_get_catalog_limits() {
    let root = tempfile::tempdir().unwrap();
    let _guard = env_lock::lock_env([
        ("GOOSE_PATH_ROOT", Some(root.path().to_str().unwrap())),
        ("GOOSE_DISABLE_KEYRING", Some("1")),
        ("GOOSE_CONTEXT_LIMIT", None),
    ]);

    for (provider, model) in [
        ("xai", "grok-4.5"),
        ("xai_oauth", "grok-4.5"),
        ("chatgpt_codex", "gpt-5.6-sol"),
        ("gcp_vertex_ai", "gemini-2.5-pro"),
        ("kimi_code", "k3"),
        ("azure_openai", "gpt-4o"),
        ("databricks_v2", "databricks-gpt-oss-120b"),
        ("zai_coding_plan", "glm-5"),
        ("zhipu", "glm-5"),
        ("catalog_deepseek", "deepseek-v4-flash"),
    ] {
        let catalog_provider_id = goose::providers::catalog_provider_id(provider);
        assert_ne!(catalog_provider_id, provider);
        let catalog =
            goose::providers::canonical::maybe_get_canonical_model(&catalog_provider_id, model)
                .unwrap_or_else(|| panic!("{provider}/{model} is not in the catalog"));
        assert_eq!(
            goose::context_limit::get_local_context_limit(provider, model).unwrap(),
            catalog.limit.context,
            "{provider}/{model}"
        );
    }
}
