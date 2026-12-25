use super::api_client::TlsConfig;
use super::base::{ConfigKey, ModelInfo, Provider, ProviderDef, ProviderMetadata, ProviderType};
use super::inventory::{InventoryIdentityInput, InventoryRegistration, InventoryResolvers};
use super::oauth::OidcSignIn;
use crate::acp::AgentConfig;
use crate::config::{DeclarativeProviderConfig, ExtensionConfig};
use anyhow::{bail, Result};
use futures::future::BoxFuture;
use oi_kit_providers::model::ModelConfig;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

pub type ProviderConstructor = Arc<
    dyn Fn(
            Vec<ExtensionConfig>,
            Option<PathBuf>,
            Option<TlsConfig>,
            bool,
        ) -> BoxFuture<'static, Result<Arc<dyn Provider>>>
        + Send
        + Sync,
>;

pub type ProviderCleanup = Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;

pub type ProviderSignIn = Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Extensions, working directory, and whether to leave the agent on its own default model.
pub type AgentConfigBuilder = fn(&[ExtensionConfig], PathBuf, bool) -> Result<AgentConfig>;

#[derive(Clone)]
enum Constructor {
    Provider(ProviderConstructor),
    Agent(AgentConfigBuilder),
}

#[derive(Clone)]
pub struct ProviderEntry {
    metadata: ProviderMetadata,
    configured_model_list: Vec<ModelInfo>,
    pub(super) maps_all_responses_efforts: bool,
    constructor: Constructor,
    pub(crate) inventory_identity: super::inventory::InventoryIdentityResolver,
    pub(crate) inventory_configured: super::inventory::InventoryConfiguredResolver,
    pub(crate) cleanup: Option<ProviderCleanup>,
    sign_in: Option<ProviderSignIn>,
    provider_type: ProviderType,
    catalog_provider_id: String,
    supports_inventory_refresh: bool,
    tls_config: Option<TlsConfig>,
    toolshim: bool,
    session_bound: bool,
    runs_own_tool_loop: bool,
    has_custom_config_check: bool,
}

impl ProviderEntry {
    pub fn metadata(&self) -> &ProviderMetadata {
        &self.metadata
    }

    pub fn configured_model_list(&self) -> &[ModelInfo] {
        &self.configured_model_list
    }

    pub fn provider_type(&self) -> ProviderType {
        self.provider_type
    }

    pub fn session_bound(&self) -> bool {
        self.session_bound
    }

    pub fn runs_own_tool_loop(&self) -> bool {
        self.runs_own_tool_loop
    }

    pub fn catalog_provider_id(&self) -> &str {
        &self.catalog_provider_id
    }

    pub fn supports_inventory_refresh(&self) -> bool {
        self.supports_inventory_refresh
    }

    pub fn inventory_identity(&self) -> Result<InventoryIdentityInput> {
        (self.inventory_identity)()
    }

    pub fn inventory_configured(&self) -> bool {
        (self.inventory_configured)()
    }

    /// Sign-in that goose runs itself instead of the provider's `configure_oauth`,
    /// for declarative providers with `oauth`, whose engines don't sign in.
    pub fn sign_in(&self) -> Option<BoxFuture<'static, Result<()>>> {
        self.sign_in.as_ref().map(|sign_in| sign_in())
    }

    pub(crate) fn is_configured(&self, available: bool) -> bool {
        let config = crate::config::Config::global();
        let name = &self.metadata.name;
        if super::is_acp_provider(name) {
            return crate::config::provider_is_set_up(config, name);
        }
        if !available {
            return false;
        }
        if let Some(entry) = crate::config::get_provider_entry(config, name) {
            return entry.enabled && entry.configured;
        }
        // Catalog providers are added to the inventory only through a saved setup entry.
        if self.provider_type == ProviderType::Catalog {
            return false;
        }
        // Older installs saved credentials without a setup entry. Defaults alone aren't evidence of setup.
        crate::config::get_active_provider(config).as_ref() == Some(name)
            || self.has_custom_config_check
            || self
                .metadata
                .config_keys
                .iter()
                .any(|key| key.required && key.default.is_none())
    }

    pub fn toolshim_enabled(&self, fallback: bool) -> bool {
        self.toolshim || fallback
    }

    pub fn normalize_model_config(&self, mut model: ModelConfig) -> Result<ModelConfig> {
        if self.toolshim_enabled(model.toolshim) {
            model = model.with_toolshim(true);
        }
        // Canonical detection may already have populated supports_vision earlier
        // in materialization, so declared metadata has to overwrite it here.
        model = model.with_declared_vision_support(&self.configured_model_list);
        crate::model_config::materialize_catalog_model_config(
            &self.metadata.name,
            &self.catalog_provider_id,
            model,
        )
    }

    pub fn agent(&self) -> Option<AgentConfigBuilder> {
        match self.constructor {
            Constructor::Agent(agent_config) => Some(agent_config),
            Constructor::Provider(_) => None,
        }
    }

    pub async fn create_with_default_model(
        &self,
        extensions: Vec<ExtensionConfig>,
    ) -> Result<Arc<dyn Provider>> {
        self.construct(extensions, None, true).await
    }

    pub async fn create(&self, extensions: Vec<ExtensionConfig>) -> Result<Arc<dyn Provider>> {
        self.construct(extensions, None, false).await
    }

    pub async fn create_with_working_dir(
        &self,
        extensions: Vec<ExtensionConfig>,
        working_dir: PathBuf,
    ) -> Result<Arc<dyn Provider>> {
        self.construct(extensions, Some(working_dir), false).await
    }

    async fn construct(
        &self,
        extensions: Vec<ExtensionConfig>,
        working_dir: Option<PathBuf>,
        use_default_model: bool,
    ) -> Result<Arc<dyn Provider>> {
        match &self.constructor {
            Constructor::Provider(constructor) => {
                constructor(
                    extensions,
                    working_dir,
                    self.tls_config.clone(),
                    use_default_model,
                )
                .await
            }
            Constructor::Agent(_) => bail!(
                "'{}' is an ACP agent and has no model provider",
                self.metadata.name
            ),
        }
    }
}

#[derive(Default)]
pub struct ProviderRegistry {
    pub(crate) entries: HashMap<String, ProviderEntry>,
    tls_config: Option<TlsConfig>,
}

impl ProviderRegistry {
    pub fn new(tls_config: Option<TlsConfig>) -> Self {
        Self {
            entries: HashMap::new(),
            tls_config,
        }
    }

    pub fn register<F>(&mut self, featured: bool)
    where
        F: ProviderDef + 'static,
    {
        self.register_with_inventory::<F>(featured, None);
    }

    pub fn register_with_inventory<F>(
        &mut self,
        featured: bool,
        inventory_registration: Option<InventoryRegistration>,
    ) where
        F: ProviderDef + 'static,
    {
        let metadata = ProviderMetadata {
            featured,
            ..F::metadata()
        };
        let name = metadata.name.clone();

        let catalog_provider_id = metadata
            .catalog_provider_id
            .clone()
            .unwrap_or_else(|| name.clone());
        let has_custom_config_check = inventory_registration
            .as_ref()
            .is_some_and(|r| r.configured.is_some());
        let inventory = InventoryResolvers::for_metadata(&metadata, inventory_registration);

        self.entries.insert(
            name,
            ProviderEntry {
                metadata,
                configured_model_list: vec![],
                maps_all_responses_efforts: false,
                constructor: Constructor::Provider(Arc::new(
                    |extensions, working_dir, tls_config, use_default_model| {
                        Box::pin(async move {
                            let provider = if use_default_model {
                                F::from_env_with_default_model(extensions, tls_config).await?
                            } else if let Some(working_dir) = working_dir {
                                F::from_env_with_working_dir(extensions, working_dir, tls_config)
                                    .await?
                            } else {
                                F::from_env(extensions, tls_config).await?
                            };
                            Ok(Arc::new(provider) as Arc<dyn Provider>)
                        })
                    },
                )),
                inventory_identity: inventory.identity,
                has_custom_config_check,
                inventory_configured: inventory.configured,
                cleanup: None,
                sign_in: None,
                provider_type: ProviderType::Builtin,
                catalog_provider_id,
                supports_inventory_refresh: inventory.supports_refresh,
                tls_config: self.tls_config.clone(),
                toolshim: false,
                session_bound: F::SESSION_BOUND,
                runs_own_tool_loop: F::RUNS_OWN_TOOL_LOOP,
            },
        );
    }

    pub fn register_agent(
        &mut self,
        metadata: ProviderMetadata,
        inventory_registration: InventoryRegistration,
        agent_config: AgentConfigBuilder,
    ) {
        let name = metadata.name.clone();
        let catalog_provider_id = metadata
            .catalog_provider_id
            .clone()
            .unwrap_or_else(|| name.clone());
        let has_custom_config_check = inventory_registration.configured.is_some();
        let inventory = InventoryResolvers::for_metadata(&metadata, Some(inventory_registration));

        self.entries.insert(
            name,
            ProviderEntry {
                metadata,
                configured_model_list: vec![],
                maps_all_responses_efforts: false,
                constructor: Constructor::Agent(agent_config),
                inventory_identity: inventory.identity,
                has_custom_config_check,
                inventory_configured: inventory.configured,
                cleanup: None,
                sign_in: None,
                provider_type: ProviderType::Builtin,
                catalog_provider_id,
                supports_inventory_refresh: inventory.supports_refresh,
                tls_config: None,
                toolshim: false,
                session_bound: true,
                runs_own_tool_loop: true,
            },
        );
    }

    pub fn register_with_name<P, F, G>(
        &mut self,
        config: &DeclarativeProviderConfig,
        provider_type: ProviderType,
        supports_inventory_refresh: bool,
        constructor: F,
        inventory_identity: G,
    ) where
        P: ProviderDef + 'static,
        F: Fn(Option<TlsConfig>) -> Result<P::Provider> + Send + Sync + 'static,
        G: Fn() -> Result<InventoryIdentityInput> + Send + Sync + 'static,
    {
        self.register_with_name_impl::<P, F, G>(
            config,
            provider_type,
            supports_inventory_refresh,
            constructor,
            inventory_identity,
            None,
        );
    }

    pub fn register_with_name_and_inventory_configured<P, F, G, H>(
        &mut self,
        config: &DeclarativeProviderConfig,
        provider_type: ProviderType,
        supports_inventory_refresh: bool,
        constructor: F,
        inventory_identity: G,
        inventory_configured: H,
    ) where
        P: ProviderDef + 'static,
        F: Fn(Option<TlsConfig>) -> Result<P::Provider> + Send + Sync + 'static,
        G: Fn() -> Result<InventoryIdentityInput> + Send + Sync + 'static,
        H: Fn() -> bool + Send + Sync + 'static,
    {
        self.register_with_name_impl::<P, F, G>(
            config,
            provider_type,
            supports_inventory_refresh,
            constructor,
            inventory_identity,
            Some(Arc::new(inventory_configured)),
        );
    }

    fn register_with_name_impl<P, F, G>(
        &mut self,
        config: &DeclarativeProviderConfig,
        provider_type: ProviderType,
        supports_inventory_refresh: bool,
        constructor: F,
        inventory_identity: G,
        inventory_configured: Option<super::inventory::InventoryConfiguredResolver>,
    ) where
        P: ProviderDef + 'static,
        F: Fn(Option<TlsConfig>) -> Result<P::Provider> + Send + Sync + 'static,
        G: Fn() -> Result<InventoryIdentityInput> + Send + Sync + 'static,
    {
        let base_metadata = P::metadata();
        let description = config
            .description
            .clone()
            .unwrap_or_else(|| format!("Custom {} provider", config.display_name));

        let mut config_keys = if matches!(
            provider_type,
            ProviderType::Declarative | ProviderType::Catalog
        ) {
            if !config.api_key_env.is_empty() {
                vec![ConfigKey::new(
                    &config.api_key_env,
                    config.requires_auth,
                    true,
                    None,
                    true,
                )]
            } else {
                Vec::new()
            }
        } else {
            let mut config_keys = base_metadata.config_keys.clone();

            if let Some(api_key_index) = config_keys.iter().position(|key| key.secret) {
                if !config.requires_auth || config.auth.is_some() || config.oauth.is_some() {
                    config_keys.remove(api_key_index);
                } else if !config.api_key_env.is_empty() {
                    config_keys[api_key_index] =
                        ConfigKey::new(&config.api_key_env, false, true, None, true);
                }
            }

            config_keys
        };

        let oidc_sign_in = config
            .oauth
            .as_ref()
            .map(|oauth| OidcSignIn::new(&config.name, oauth));
        if oidc_sign_in.is_some() {
            config_keys.insert(
                0,
                ConfigKey::new_oauth(
                    &format!("{}_OAUTH_TOKEN", config.name.to_uppercase()),
                    true,
                    true,
                    None,
                    false,
                ),
            );
        }

        if let Some(ref env_vars) = config.env_vars {
            for ev in env_vars {
                // Default primary to `required` so required fields show prominently in the UI
                let primary = ev.primary.unwrap_or(ev.required);
                config_keys.push(ConfigKey::new(
                    &ev.name,
                    ev.required,
                    ev.secret,
                    ev.default.as_deref(),
                    primary,
                ));
            }
        }

        let custom_metadata = ProviderMetadata {
            name: config.name.clone(),
            display_name: config.display_name.clone(),
            description,
            model_doc_link: config
                .model_doc_link
                .clone()
                .unwrap_or(base_metadata.model_doc_link),
            config_keys,
            setup_steps: config.setup_steps.clone(),
            setup: config.setup.clone(),
            deprecated: None,
            catalog_provider_id: None,
            featured: config.featured,
        };
        let inventory_config_keys = custom_metadata.config_keys.clone();
        let default_inventory_configured = Arc::new(move || {
            super::inventory::default_inventory_configured(
                &inventory_config_keys,
                crate::config::Config::global(),
            )
        });
        let inventory_configured = match oidc_sign_in.clone() {
            Some(oidc) => {
                // The tokens are kept in their own files, not in the config.
                let other_keys: Vec<ConfigKey> = custom_metadata
                    .config_keys
                    .iter()
                    .filter(|key| !key.oauth_flow)
                    .cloned()
                    .collect();
                let signed_in_and_set_up: super::inventory::InventoryConfiguredResolver =
                    Arc::new(move || {
                        oidc.is_signed_in()
                            && super::inventory::default_inventory_configured(
                                &other_keys,
                                crate::config::Config::global(),
                            )
                    });
                Some(signed_in_and_set_up)
            }
            None => inventory_configured,
        };
        let cleanup = oidc_sign_in.clone().map(|oidc| {
            Arc::new(move || {
                let result = oidc.sign_out();
                Box::pin(async move { result }) as BoxFuture<'static, Result<()>>
            }) as ProviderCleanup
        });
        let sign_in = oidc_sign_in.map(|oidc| {
            Arc::new(move || {
                let oidc = oidc.clone();
                Box::pin(async move { oidc.sign_in().await }) as BoxFuture<'static, Result<()>>
            }) as ProviderSignIn
        });

        self.entries.insert(
            config.name.clone(),
            ProviderEntry {
                metadata: custom_metadata,
                configured_model_list: config.models.clone(),
                maps_all_responses_efforts: config.openai_compat.map_responses_effort,
                constructor: Constructor::Provider(Arc::new(
                    move |_extensions, _working_dir, tls_config, _| {
                        let result = constructor(tls_config);
                        Box::pin(async move {
                            let provider = result?;
                            Ok(Arc::new(provider) as Arc<dyn Provider>)
                        })
                    },
                )),
                inventory_identity: Arc::new(inventory_identity),
                has_custom_config_check: inventory_configured.is_some(),
                inventory_configured: inventory_configured.unwrap_or(default_inventory_configured),
                cleanup,
                sign_in,
                provider_type,
                catalog_provider_id: config.catalog_id().to_string(),
                supports_inventory_refresh,
                tls_config: self.tls_config.clone(),
                toolshim: config.toolshim,
                session_bound: false,
                runs_own_tool_loop: false,
            },
        );
    }

    pub fn set_cleanup(&mut self, name: &str, cleanup: ProviderCleanup) {
        if let Some(entry) = self.entries.get_mut(name) {
            entry.cleanup = Some(cleanup);
        }
    }

    pub fn with_providers<F>(mut self, setup: F) -> Self
    where
        F: FnOnce(&mut Self),
    {
        setup(&mut self);
        self
    }

    pub async fn create(
        &self,
        name: &str,
        extensions: Vec<ExtensionConfig>,
    ) -> Result<Arc<dyn Provider>> {
        let entry = self
            .entries
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("Unknown provider: {}", name))?;

        entry.create(extensions).await
    }

    pub fn all_metadata_with_types(&self) -> Vec<(ProviderMetadata, ProviderType)> {
        self.entries
            .values()
            .map(|e| (e.metadata.clone(), e.provider_type))
            .collect()
    }

    pub fn catalog_entry(&self, name: &str) -> Option<ProviderEntry> {
        let definition = crate::providers::catalog::catalog_provider_definition(name)?;
        let mut registry = ProviderRegistry::new(self.tls_config.clone());
        crate::config::declarative_providers::register_catalog_provider(&mut registry, definition);
        registry.entries.remove(name)
    }

    pub fn remove_custom_providers(&mut self) {
        self.entries.retain(|name, _| !name.starts_with("custom_"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::declarative_providers::ProviderEngine;
    use crate::providers::azure_foundry_def::AzureFoundryProviderDef;
    use crate::providers::openai_def::OpenAiProviderDef;

    fn test_config() -> DeclarativeProviderConfig {
        DeclarativeProviderConfig {
            name: "custom_hf".to_string(),
            engine: ProviderEngine::OpenAI,
            display_name: "Custom HF".to_string(),
            description: None,
            api_key_env: String::new(),
            base_url: "https://router.huggingface.co/v1".to_string(),
            models: vec![ModelInfo::new("test-model").with_context_limit(128_000)],
            headers: None,
            session_id_header_override: None,
            timeout_seconds: None,
            supports_streaming: Some(true),
            requires_auth: true,
            catalog_provider_id: Some("huggingface".to_string()),
            base_path: None,
            env_vars: None,
            auth: None,
            oauth: None,
            dynamic_models: None,
            skip_canonical_filtering: false,
            model_doc_link: None,
            setup_steps: vec![],
            toolshim: false,
            preserves_thinking: false,
            openai_compat: Default::default(),
            emit_clear_thinking: false,
            reasoning_format: Default::default(),
            featured: false,
            setup: None,
        }
    }

    #[test]
    fn register_with_name_can_override_inventory_configured() {
        let mut registry = ProviderRegistry::new(None);
        registry.register_with_name_and_inventory_configured::<OpenAiProviderDef, _, _, _>(
            &test_config(),
            ProviderType::Declarative,
            false,
            |_| unreachable!("constructor is not used by this test"),
            || Ok(InventoryIdentityInput::new("custom_hf", "huggingface")),
            || false,
        );

        let entry = registry.entries.get("custom_hf").unwrap();

        assert!(!entry.inventory_configured());
        assert!(entry.metadata().setup.is_none());
        assert!(entry.metadata().deprecated.is_none());
    }

    #[test]
    fn custom_provider_toolshim_uses_global_setting_as_fallback() {
        let mut registry = ProviderRegistry::new(None);
        for (name, toolshim) in [("custom_toolshim", true), ("custom_default", false)] {
            let mut config = test_config();
            config.name = name.to_string();
            config.toolshim = toolshim;
            registry.register_with_name::<OpenAiProviderDef, _, _>(
                &config,
                ProviderType::Custom,
                false,
                |_| unreachable!("constructor is not used by this test"),
                move || Ok(InventoryIdentityInput::new(name, name)),
            );
        }

        let toolshim = registry.entries["custom_toolshim"]
            .normalize_model_config(ModelConfig::new("test-model"))
            .unwrap();
        let fallback_enabled = registry.entries["custom_default"]
            .normalize_model_config(ModelConfig::new("test-model").with_toolshim(true))
            .unwrap();
        let fallback_disabled = registry.entries["custom_default"]
            .normalize_model_config(ModelConfig::new("test-model"))
            .unwrap();

        assert!(toolshim.toolshim);
        assert!(fallback_enabled.toolshim);
        assert!(!fallback_disabled.toolshim);
        assert!(registry.entries["custom_toolshim"].toolshim_enabled(false));
        assert!(registry.entries["custom_default"].toolshim_enabled(true));
        assert!(!registry.entries["custom_default"].toolshim_enabled(false));
    }

    #[test]
    fn canonical_metadata_preserves_explicit_vision_overrides() {
        let mut registry = ProviderRegistry::new(None);
        registry.register::<OpenAiProviderDef>(false);
        let entry = &registry.entries["openai"];

        let detected = entry
            .normalize_model_config(ModelConfig::new("gpt-4o"))
            .unwrap();
        assert_eq!(detected.supports_vision, Some(true));

        let overridden = entry
            .normalize_model_config(ModelConfig::new("gpt-4o").with_vision_support(false))
            .unwrap();
        assert_eq!(overridden.supports_vision, Some(false));
    }

    #[test]
    fn renamed_provider_keeps_catalog_vision_support() {
        const KIMI: &str = "accounts/fireworks/models/kimi-k3";
        let mut registry = ProviderRegistry::new(None);
        for (name, catalog_provider_id, base_url) in [
            (
                "custom_fireworks_live",
                Some("fireworks-ai"),
                "https://api.fireworks.ai/inference/v1",
            ),
            (
                "custom_fireworks_elsewhere",
                Some("fireworks-ai"),
                "https://fireworks.example.com/v1",
            ),
            (
                "custom_fireworks_plain",
                None,
                "https://api.fireworks.ai/inference/v1",
            ),
        ] {
            let mut config = test_config();
            config.name = name.to_string();
            config.base_url = base_url.to_string();
            config.catalog_provider_id = catalog_provider_id.map(str::to_string);
            config.models = vec![ModelInfo::new(KIMI)];
            registry.register_with_name::<OpenAiProviderDef, _, _>(
                &config,
                ProviderType::Custom,
                false,
                |_| unreachable!("constructor is not used by this test"),
                move || Ok(InventoryIdentityInput::new(name, name)),
            );
        }

        let with_catalog = registry.entries["custom_fireworks_live"]
            .normalize_model_config(ModelConfig::new(KIMI))
            .unwrap();
        assert_eq!(with_catalog.supports_vision, Some(true));

        let explicit = registry.entries["custom_fireworks_live"]
            .normalize_model_config(ModelConfig::new(KIMI).with_vision_support(false))
            .unwrap();
        assert_eq!(explicit.supports_vision, Some(false));

        for name in ["custom_fireworks_elsewhere", "custom_fireworks_plain"] {
            let without_catalog = registry.entries[name]
                .normalize_model_config(ModelConfig::new(KIMI))
                .unwrap();
            assert_eq!(without_catalog.supports_vision, None, "{name}");
        }
    }

    #[test]
    fn azure_foundry_skips_name_vision_lookup() {
        let mut registry = ProviderRegistry::new(None);
        registry.register::<AzureFoundryProviderDef>(true);

        let model = registry.entries["azure_foundry"]
            .normalize_model_config(ModelConfig::new("gpt-4o"))
            .unwrap();
        assert_eq!(model.supports_vision, None);
    }

    #[test]
    fn case_collisions_do_not_change_the_selected_models_vision() {
        let mut registry = ProviderRegistry::new(None);
        let mut config = test_config();
        config.models = vec![
            ModelInfo::new("Foo").with_vision_support(false),
            ModelInfo::new("foo").with_vision_support(true),
            ModelInfo::new("Bar").with_vision_support(true),
        ];
        registry.register_with_name::<OpenAiProviderDef, _, _>(
            &config,
            ProviderType::Custom,
            false,
            |_| unreachable!("constructor is not used by this test"),
            || Ok(InventoryIdentityInput::new("custom_hf", "custom_hf")),
        );
        let entry = &registry.entries["custom_hf"];

        for (name, expected) in [
            ("Foo", Some(false)),
            ("foo", Some(true)),
            ("FOO", None),
            ("bar", None),
        ] {
            let model = entry
                .normalize_model_config(ModelConfig::new(name))
                .unwrap();
            assert_eq!(model.supports_vision, expected);
        }
    }

    #[test]
    fn declared_supports_vision_overrides_detected_value() {
        let mut registry = ProviderRegistry::new(None);
        let mut config = test_config();
        config.models = vec![
            ModelInfo::new("vision-model").with_vision_support(true),
            ModelInfo::new("text-model").with_vision_support(false),
            ModelInfo::new("undeclared-model"),
        ];
        registry.register_with_name::<OpenAiProviderDef, _, _>(
            &config,
            ProviderType::Custom,
            false,
            |_| unreachable!("constructor is not used by this test"),
            || Ok(InventoryIdentityInput::new("custom_hf", "custom_hf")),
        );
        let entry = &registry.entries["custom_hf"];

        let mut detected_without_vision = ModelConfig::new("vision-model");
        detected_without_vision.supports_vision = Some(false);
        let mut detected_with_vision = ModelConfig::new("text-model");
        detected_with_vision.supports_vision = Some(true);

        let vision = entry
            .normalize_model_config(detected_without_vision)
            .unwrap();
        let text = entry.normalize_model_config(detected_with_vision).unwrap();
        let undeclared = entry
            .normalize_model_config(ModelConfig::new("undeclared-model"))
            .unwrap();

        assert_eq!(vision.supports_vision, Some(true));
        assert_eq!(text.supports_vision, Some(false));
        assert_eq!(undeclared.supports_vision, None);
    }
}
