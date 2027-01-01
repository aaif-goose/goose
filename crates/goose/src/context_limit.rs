use anyhow::Result;
use oi_kit_providers::context_limit::ContextLimitResolver;
use oi_kit_providers::model::ModelConfig;

use crate::config::declarative_providers::{custom_provider_file_path, load_provider};
use crate::config::Config;
use crate::providers::base::Provider;

pub async fn get_context_limit(provider: &dyn Provider, model: &ModelConfig) -> Result<usize> {
    let override_limit = match model.context_limit {
        Some(limit) => Some(limit),
        None => configured_context_limit(provider.get_name(), &model.model_name)?,
    };
    Ok(provider
        .get_context_limit(&model.model_name, override_limit)
        .await)
}

pub(crate) fn configured_context_limit(provider: &str, model: &str) -> Result<Option<usize>> {
    let config = Config::global();
    let overrides = crate::config::model_overrides::for_model(config, provider, model)?;
    if let Some(limit) = overrides.context_limit {
        return Ok(Some(limit.get()));
    }

    if custom_provider_file_path(provider).is_ok_and(|path| path.is_file()) {
        let limit = load_provider(provider)?
            .config
            .models
            .into_iter()
            .find(|entry| entry.name == model)
            .and_then(|entry| entry.context_limit)
            .filter(|limit| *limit > 0);
        if limit.is_some() {
            return Ok(limit);
        }
    }
    Ok(config.get_goose_context_limit()?)
}

pub fn get_local_context_limit(provider_name: &str, model: &str) -> Result<usize> {
    let override_limit = configured_context_limit(provider_name, model)?;
    let mut configured_limits = Vec::new();

    #[cfg(feature = "local-inference")]
    if provider_name == "local" {
        if let Some(limit) = crate::providers::local_inference::local_context_limit(model) {
            configured_limits.push((model.to_string(), limit));
        }
    }

    configured_limits.extend(
        crate::config::declarative_providers::load_provider(provider_name)
            .ok()
            .into_iter()
            .flat_map(|loaded| loaded.config.models)
            .filter_map(|model| model.context_limit.map(|limit| (model.name, limit))),
    );

    Ok(
        ContextLimitResolver::new(crate::providers::catalog_provider_id(provider_name))
            .with_configured_limits(configured_limits)
            .resolve_local(model, override_limit),
    )
}
