use std::collections::HashMap;
use std::num::NonZeroUsize;

use anyhow::{ensure, Context, Result};
use oi_kit_providers::canonical::Pricing;
use serde::Deserialize;

use super::{Config, ConfigError};

const KEY: &str = "GOOSE_MODEL_OVERRIDES";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelOverrides {
    pub context_limit: Option<NonZeroUsize>,
    pub max_output_tokens: Option<i32>,
    pub pricing: Option<PricingOverride>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PricingOverride {
    input_token_cost: f64,
    output_token_cost: f64,
    cache_read_token_cost: Option<f64>,
    cache_write_token_cost: Option<f64>,
}

impl PricingOverride {
    pub fn into_pricing(self) -> Pricing {
        Pricing {
            input: Some(self.input_token_cost * 1_000_000.0),
            output: Some(self.output_token_cost * 1_000_000.0),
            cache_read: self.cache_read_token_cost.map(|rate| rate * 1_000_000.0),
            cache_write: self.cache_write_token_cost.map(|rate| rate * 1_000_000.0),
            tiers: Vec::new(),
        }
    }
}

pub(crate) fn for_model(config: &Config, provider: &str, model: &str) -> Result<ModelOverrides> {
    let mut overrides =
        match config.get_param::<HashMap<String, HashMap<String, serde_yaml::Value>>>(KEY) {
            Ok(overrides) => overrides,
            Err(ConfigError::NotFound(_)) => return Ok(ModelOverrides::default()),
            Err(error) => return Err(error).context(KEY),
        };
    let Some(entry) = overrides
        .get_mut(provider)
        .and_then(|models| models.remove(model))
    else {
        return Ok(ModelOverrides::default());
    };
    let result: ModelOverrides = serde_yaml::from_value(entry)
        .with_context(|| format!("Invalid {KEY} entry for {provider}/{model}"))?;
    ensure!(
        result.max_output_tokens.is_none_or(|limit| limit > 0),
        "{KEY} max_output_tokens must be positive for {provider}/{model}"
    );
    if let Some(pricing) = &result.pricing {
        let rates = [
            Some(pricing.input_token_cost),
            Some(pricing.output_token_cost),
            pricing.cache_read_token_cost,
            pricing.cache_write_token_cost,
        ];
        ensure!(
            rates
                .into_iter()
                .flatten()
                .all(|rate| rate >= 0.0 && (rate * 1_000_000.0).is_finite()),
            "{KEY} prices must be finite and nonnegative for {provider}/{model}"
        );
    }
    Ok(result)
}
