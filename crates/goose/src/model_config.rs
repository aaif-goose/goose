use crate::config::{Config, ConfigError};
use crate::conversation::message::Message;
use crate::providers::base::Provider;
use crate::recipe::Settings;
use anyhow::{anyhow, Result};
use oi_kit_providers::conversation::token_usage::ProviderUsage;
use oi_kit_providers::errors::ProviderError;
use oi_kit_providers::model::ModelConfig;
use oi_kit_providers::thinking::ThinkingEffort;
use rmcp::model::Tool;
use serde_json::Value;
use std::collections::HashMap;

pub fn model_config_from_user_config(
    provider_name: &str,
    model_name: impl AsRef<str>,
) -> Result<ModelConfig> {
    let model = base_model_config_from_user_config(provider_name, model_name.as_ref())?;
    materialize_model_config(provider_name, model)
}

pub fn session_model_config_from_user_config(
    provider_name: &str,
    model_name: impl AsRef<str>,
) -> Result<ModelConfig> {
    let model = base_model_config_from_user_config(provider_name, model_name.as_ref())?;
    materialize_session_model_config(provider_name, model)
}

pub(crate) fn materialize_session_model_config(
    provider_name: &str,
    model: ModelConfig,
) -> Result<ModelConfig> {
    // An absent cap is inherited. Keep it absent in the saved selection so
    // resume can use the current provider/model settings.
    let explicit_cap = model.max_tokens;
    Ok(materialize_model_config(provider_name, model)?.with_max_tokens(explicit_cap))
}

pub async fn resolve_provider_and_model_config(
    config: &Config,
    requested_provider: Option<String>,
    requested_model: Option<String>,
    recipe_settings: Option<&Settings>,
) -> Result<(String, ModelConfig)> {
    let requested_provider =
        requested_provider.or_else(|| crate::config::get_active_provider(config));
    let provider = recipe_settings
        .and_then(|s| s.goose_provider.clone())
        .or_else(|| requested_provider.clone())
        .ok_or_else(|| ConfigError::NotFound("GOOSE_PROVIDER".to_string()))?;
    let recipe_model = recipe_settings.and_then(|s| s.goose_model.clone());
    let requested_model =
        requested_model.filter(|_| requested_provider.as_ref() == Some(&provider));
    let model = [recipe_model, requested_model]
        .into_iter()
        .flatten()
        .find(|model| crate::config::model_is_selectable(&provider, model))
        .or_else(|| crate::config::configured_model_for_provider(config, &provider))
        .ok_or_else(|| {
            if recipe_settings.is_some() {
                anyhow!("No model configured for {provider}; specify goose_model in the recipe")
            } else {
                anyhow!("No model selected for {provider}. Select a model to start chatting.")
            }
        })?;
    let mut model_config = session_model_config_from_user_config(&provider, &model)?;
    if let Some(temperature) = recipe_settings.and_then(|s| s.temperature) {
        model_config = model_config.with_temperature(Some(temperature));
    }
    Ok((provider, model_config))
}

pub(crate) fn session_model_config_with_inherited_settings(
    provider_name: &str,
    model_name: impl AsRef<str>,
    previous: Option<&ModelConfig>,
    request_params: Option<HashMap<String, Value>>,
) -> Result<ModelConfig> {
    let config = Config::global();
    let model = base_model_config_from_user_config(provider_name, model_name.as_ref())?;
    let model = materialize_model_config_inner(model, provider_name, false)?
        .with_inherited_session_settings_from(previous, request_params)
        .with_default_thinking_effort(config.get_goose_thinking_effort());

    // The destination's inherited limits are resolved when it is used.
    Ok(resolve_output_limit(
        provider_name,
        &crate::providers::catalog_provider_id(provider_name),
        model,
    )?
    .with_max_tokens(None))
}

pub fn materialize_model_config(provider_name: &str, model: ModelConfig) -> Result<ModelConfig> {
    materialize_catalog_model_config(
        provider_name,
        &crate::providers::catalog_provider_id(provider_name),
        model,
    )
}

pub(crate) fn materialize_catalog_model_config(
    provider_name: &str,
    catalog_provider_id: &str,
    model: ModelConfig,
) -> Result<ModelConfig> {
    let model = materialize_model_config_inner(model, provider_name, true)?;
    resolve_output_limit(provider_name, catalog_provider_id, model)
}

fn apply_canonical_limits(
    provider_name: &str,
    catalog_provider_id: &str,
    model: ModelConfig,
) -> ModelConfig {
    if provider_name == oi_kit_providers::azure_foundry::AZURE_FOUNDRY_PROVIDER_NAME {
        model
    } else {
        model.with_canonical_limits(catalog_provider_id)
    }
}

pub(crate) fn resolve_output_limit(
    provider_name: &str,
    catalog_provider_id: &str,
    mut model: ModelConfig,
) -> Result<ModelConfig> {
    if model.max_tokens.is_none() {
        let config = Config::global();
        let overrides =
            crate::config::model_overrides::for_model(config, provider_name, &model.model_name)?;
        let cap = match overrides.max_output_tokens {
            Some(cap) => Some(cap),
            None => config.get_goose_max_tokens()?,
        };
        model = model.with_max_tokens(cap);
    }
    Ok(apply_canonical_limits(
        provider_name,
        catalog_provider_id,
        model,
    ))
}

fn materialize_model_config_inner(
    mut model: ModelConfig,
    provider_name: &str,
    include_default_thinking_effort: bool,
) -> Result<ModelConfig> {
    let config = Config::global();

    if model.temperature.is_none() {
        model = model.with_temperature(get_goose_temperature(config)?);
    }

    if model.toolshim && model.toolshim_model.is_none() {
        model = model.with_toolshim_model(get_goose_toolshim_model(config)?);
    }

    if include_default_thinking_effort {
        model = model.with_default_thinking_effort(config.get_goose_thinking_effort());
    }

    if model.cache_ttl().is_none() {
        if let Some(ttl) = get_goose_cache_ttl(config)? {
            model = model.with_cache_ttl(&ttl);
        }
    }

    if provider_name == oi_kit_providers::openai::OPEN_AI_PROVIDER_NAME {
        model = apply_openai_request_params(config, model);
    }

    Ok(model)
}

fn one_shot_model_config(model_config: ModelConfig) -> ModelConfig {
    model_config
        .with_thinking_effort(ThinkingEffort::Off)
        .with_prompt_cache_disabled()
}

/// Run a completion for a one-shot auxiliary task on the main session model.
/// Thinking is disabled and prompt-cache writes are skipped because this prompt
/// will not recur.
pub async fn complete_one_shot(
    provider: &dyn Provider,
    model_config: &ModelConfig,
    session_id: &str,
    system: &str,
    messages: &[Message],
    tools: &[Tool],
) -> Result<(Message, ProviderUsage), ProviderError> {
    let model_config = resolve_output_limit(
        provider.get_name(),
        provider.catalog_provider_id(),
        model_config.clone(),
    )
    .map_err(|error| ProviderError::InvalidValue(error.to_string()))?;
    let one_shot_model_config = one_shot_model_config(model_config);

    crate::session_context::with_session_id(
        Some(session_id.to_string()),
        provider.complete(&one_shot_model_config, system, messages, tools),
    )
    .await
}

fn apply_openai_request_params(config: &Config, mut model: ModelConfig) -> ModelConfig {
    if let Some(store) = config.get_openai_store() {
        model = model.with_merged_request_params(HashMap::from([(
            "store".to_string(),
            serde_json::json!(store),
        )]));
    }
    match daybreak_access_program(&model.model_name).filter(|_| config.get_openai_daybreak()) {
        Some(cyber) => {
            model = model.with_merged_request_params(HashMap::from([(
                "access_programs".to_string(),
                serde_json::json!({ "cyber": cyber }),
            )]));
        }
        None => {
            if let Some(params) = model.request_params.as_mut() {
                params.remove("access_programs");
                if params.is_empty() {
                    model.request_params = None;
                }
            }
        }
    }
    model
}

/// The `access_programs.cyber` value each model accepts, from the model table in
/// <https://developers.openai.com/api/docs/guides/daybreak>. Models not listed get no field.
fn daybreak_access_program(model_name: &str) -> Option<&'static str> {
    let (model, _) = oi_kit_providers::formats::openai::extract_reasoning_effort(model_name);
    match model.to_lowercase().as_str() {
        "gpt-6-sol" | "gpt-6-luna" | "gpt-6-astra" | "gpt-6.1-sol" | "gpt-6.1-terra"
        | "gpt-6.2-sol" | "gpt-6.2-astra" => Some("daybreak_blue"),
        "gpt-6-cyber" | "gpt-5.6-cyber" | "gpt-5.5-cyber-preview" => Some("daybreak_red"),
        _ => None,
    }
}

fn base_model_config_from_user_config(
    provider_name: &str,
    model_name: &str,
) -> Result<ModelConfig> {
    let config = Config::global();
    let mut model = ModelConfig {
        model_name: model_name.to_string(),
        context_limit: None,
        temperature: get_goose_temperature(config)?,
        max_tokens: None,
        toolshim: get_goose_toolshim(config)?.unwrap_or(false),
        toolshim_model: get_goose_toolshim_model(config)?,
        request_params: None,
        reasoning: None,
        supports_vision: None,
        request_headers: None,
    };
    if provider_name != oi_kit_providers::azure_foundry::AZURE_FOUNDRY_PROVIDER_NAME {
        model.normalize_effort_suffix();
    }
    Ok(model)
}

/// Re-derive the prompt-cache TTL from the current configuration, discarding
/// any value stored on the model config. The TTL is configuration state, not
/// session state: a resumed session must reflect the user's current opt-in,
/// not a value persisted by an earlier (possibly clamped) run.
pub fn with_rederived_cache_ttl(model: ModelConfig) -> Result<ModelConfig> {
    let mut model = model.without_cache_ttl();
    if let Some(ttl) = get_goose_cache_ttl(Config::global())? {
        model = model.with_cache_ttl(&ttl);
    }
    Ok(model)
}

fn get_goose_cache_ttl(config: &Config) -> Result<Option<String>> {
    match config.get_param::<String>("GOOSE_CACHE_TTL") {
        Ok(ttl) => {
            let ttl = ttl.trim().to_lowercase();
            match ttl.as_str() {
                "5m" | "1h" => Ok(Some(ttl)),
                other => Err(anyhow!(
                    "GOOSE_CACHE_TTL must be '5m' or '1h', got '{other}'"
                )),
            }
        }
        Err(ConfigError::NotFound(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn get_goose_temperature(config: &Config) -> Result<Option<f32>> {
    match config.get_param::<f32>("GOOSE_TEMPERATURE") {
        Ok(temp) if temp < 0.0 => Err(anyhow!(
            "Value for 'GOOSE_TEMPERATURE' is out of valid range: {temp}"
        )),
        Ok(temp) => Ok(Some(temp)),
        Err(ConfigError::NotFound(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn get_goose_toolshim(config: &Config) -> Result<Option<bool>> {
    match config.get_param::<serde_yaml::Value>("GOOSE_TOOLSHIM") {
        Ok(value) => parse_yaml_bool_config("GOOSE_TOOLSHIM", value).map(Some),
        Err(ConfigError::NotFound(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Resolve the global toolshim setting, defaulting to false when unset.
pub fn global_toolshim() -> bool {
    get_goose_toolshim(Config::global())
        .ok()
        .flatten()
        .unwrap_or(false)
}

fn get_goose_toolshim_model(config: &Config) -> Result<Option<String>> {
    match config.get_param::<String>("GOOSE_TOOLSHIM_OLLAMA_MODEL") {
        Ok(value) if value.trim().is_empty() => Err(anyhow!(
            "Invalid value for 'GOOSE_TOOLSHIM_OLLAMA_MODEL': '{value}' - cannot be empty if set"
        )),
        Ok(value) => Ok(Some(value)),
        Err(ConfigError::NotFound(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn parse_bool_config(key: &str, value: &str) -> Result<bool> {
    match value.to_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(anyhow!(
            "Invalid value for '{key}': '{value}' - must be one of: 1, true, yes, on, 0, false, no, off"
        )),
    }
}

fn parse_yaml_bool_config(key: &str, value: serde_yaml::Value) -> Result<bool> {
    match value {
        serde_yaml::Value::Bool(value) => Ok(value),
        serde_yaml::Value::Number(value) => parse_bool_config(key, &value.to_string()),
        serde_yaml::Value::String(value) => parse_bool_config(key, &value),
        other => {
            Err(anyhow!(
            "Invalid value for '{key}': '{}' - must be one of: 1, true, yes, on, 0, false, no, off",
            serde_yaml::to_string(&other).unwrap_or_else(|_| "<unprintable>".to_string()).trim()
        ))
        }
    }
}

#[cfg(test)]
mod one_shot_tests {
    use super::*;

    #[test]
    fn thinking_and_prompt_cache_are_disabled() {
        let config = one_shot_model_config(
            ModelConfig::new("claude-haiku-4-5").with_thinking_effort(ThinkingEffort::High),
        );

        assert_eq!(config.thinking_effort(), Some(ThinkingEffort::Off));
        assert!(config.prompt_cache_disabled());
    }
}

#[cfg(test)]
mod cache_ttl_tests {
    use super::*;

    #[test]
    fn env_var_populates_cache_ttl() {
        let _guard = env_lock::lock_env([("GOOSE_CACHE_TTL", Some("1h"))]);
        let model = materialize_model_config_inner(
            ModelConfig::new("claude-sonnet-4-5"),
            "anthropic",
            false,
        )
        .unwrap();
        assert_eq!(model.cache_ttl().as_deref(), Some("1h"));
    }

    #[test]
    fn absent_env_var_leaves_cache_ttl_unset() {
        let _guard = env_lock::lock_env([("GOOSE_CACHE_TTL", None::<&str>)]);
        let model = materialize_model_config_inner(
            ModelConfig::new("claude-sonnet-4-5"),
            "anthropic",
            false,
        )
        .unwrap();
        assert!(model.cache_ttl().is_none());
    }

    #[test]
    fn invalid_env_var_is_rejected() {
        let _guard = env_lock::lock_env([("GOOSE_CACHE_TTL", Some("2h"))]);
        let result = materialize_model_config_inner(
            ModelConfig::new("claude-sonnet-4-5"),
            "anthropic",
            false,
        );
        assert!(result.is_err());
    }

    #[test]
    fn rederive_replaces_stored_ttl_with_configured_value() {
        let _guard = env_lock::lock_env([("GOOSE_CACHE_TTL", Some("1h"))]);
        let model =
            with_rederived_cache_ttl(ModelConfig::new("claude-sonnet-4-5").with_cache_ttl("5m"))
                .unwrap();
        assert_eq!(model.cache_ttl().as_deref(), Some("1h"));
    }

    #[test]
    fn rederive_drops_stored_ttl_when_config_absent() {
        let _guard = env_lock::lock_env([("GOOSE_CACHE_TTL", None::<&str>)]);
        let model =
            with_rederived_cache_ttl(ModelConfig::new("claude-sonnet-4-5").with_cache_ttl("1h"))
                .unwrap();
        assert!(model.cache_ttl().is_none());
    }

    #[test]
    fn explicit_model_ttl_wins_over_env_var() {
        let _guard = env_lock::lock_env([("GOOSE_CACHE_TTL", Some("1h"))]);
        let model = materialize_model_config_inner(
            ModelConfig::new("claude-sonnet-4-5").with_cache_ttl("5m"),
            "anthropic",
            false,
        )
        .unwrap();
        assert_eq!(model.cache_ttl().as_deref(), Some("5m"));
    }
}

#[cfg(test)]
mod azure_foundry_tests {
    use super::*;

    #[test]
    fn deployment_name_survives_thinking_effort_changes() {
        let config = base_model_config_from_user_config("azure_foundry", "gpt-5-high")
            .unwrap()
            .with_thinking_effort(ThinkingEffort::Off);

        assert_eq!(config.model_name, "gpt-5-high");
        assert_eq!(config.context_limit, None);
        assert_eq!(config.thinking_effort(), Some(ThinkingEffort::Off));
    }

    #[test]
    fn none_suffixed_deployment_name_is_preserved() {
        let config = base_model_config_from_user_config("azure_foundry", "gpt-5-none").unwrap();

        assert_eq!(config.model_name, "gpt-5-none");
        assert_eq!(config.thinking_effort(), None);
    }
}

#[cfg(test)]
mod openrouter_tests {
    use super::*;

    #[test_case::test_case("deepseek/deepseek-v4-flash:free"; "free")]
    #[test_case::test_case("deepseek/deepseek-v4-flash:batch"; "batch")]
    fn openrouter_variant_does_not_inherit_base_output_limit(model: &str) {
        let config = apply_canonical_limits("openrouter", "openrouter", ModelConfig::new(model));
        assert_eq!(config.max_tokens, None);
    }

    #[test]
    fn openrouter_base_keeps_catalog_output_limit() {
        let config = apply_canonical_limits(
            "openrouter",
            "openrouter",
            ModelConfig::new("deepseek/deepseek-v4-flash"),
        );
        assert!(config.max_tokens.is_some());
    }
}

#[cfg(test)]
mod canonical_vision_tests {
    use super::*;

    #[test]
    fn apply_canonical_limits_resolves_vision_support() {
        let model = apply_canonical_limits(
            "alibaba-token-plan",
            "alibaba-token-plan",
            ModelConfig::new("qwen3.8-flash"),
        );

        assert_eq!(model.supports_vision, Some(true));
    }

    #[test]
    fn apply_canonical_limits_leaves_unknown_providers_untouched() {
        let model = apply_canonical_limits(
            "my-custom-provider",
            "my-custom-provider",
            ModelConfig::new("some-model"),
        );

        assert_eq!(model.supports_vision, None);
    }
}

#[cfg(test)]
mod daybreak_tests {
    use super::*;
    use oi_kit_providers::formats::openai_responses::create_responses_request;

    const OPENAI: &str = oi_kit_providers::openai::OPEN_AI_PROVIDER_NAME;

    fn access_programs(model: &ModelConfig) -> Option<Value> {
        model
            .request_params
            .as_ref()?
            .get("access_programs")
            .cloned()
    }

    /// A config backed only by a temp `config.yaml`, so the machine's own goose
    /// config can't leak into the result.
    fn isolated_config(yaml: &str) -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, yaml).unwrap();
        let config = Config::new(&path, "goose-daybreak-test").unwrap();
        (dir, config)
    }

    fn apply(yaml: &str, model: ModelConfig) -> ModelConfig {
        let _guard = env_lock::lock_env([("OPENAI_DAYBREAK", None::<&str>)]);
        let (_dir, config) = isolated_config(yaml);
        apply_openai_request_params(&config, model)
    }

    #[test]
    fn on_picks_the_value_from_the_model() {
        for (model_name, cyber) in [
            ("gpt-6.1-sol", "daybreak_blue"),
            ("gpt-6-luna", "daybreak_blue"),
            ("gpt-6.1-sol-high", "daybreak_blue"),
            ("gpt-6-cyber", "daybreak_red"),
            ("gpt-5.6-cyber", "daybreak_red"),
            ("gpt-6-cyber-xhigh", "daybreak_red"),
            ("GPT-6-Cyber", "daybreak_red"),
        ] {
            let model = apply("OPENAI_DAYBREAK: true\n", ModelConfig::new(model_name));
            assert_eq!(
                access_programs(&model),
                Some(serde_json::json!({ "cyber": cyber })),
                "{model_name}"
            );
        }
    }

    #[test]
    fn off_or_unset_sends_nothing() {
        for yaml in ["OPENAI_DAYBREAK: false\n", "{}\n"] {
            let model = apply(yaml, ModelConfig::new("gpt-6.1-sol"));
            assert_eq!(access_programs(&model), None, "{yaml}");
        }
    }

    #[test]
    fn on_with_a_model_outside_the_table_sends_nothing() {
        for model_name in ["gpt-4o", "gpt-5"] {
            let model = apply("OPENAI_DAYBREAK: true\n", ModelConfig::new(model_name));
            assert_eq!(access_programs(&model), None, "{model_name}");
        }
    }

    #[test]
    fn turning_it_off_removes_the_field_from_a_saved_config() {
        let saved = apply("OPENAI_DAYBREAK: true\n", ModelConfig::new("gpt-6.1-sol"));
        assert!(access_programs(&saved).is_some());

        let resumed = apply("OPENAI_DAYBREAK: false\n", saved);
        assert_eq!(access_programs(&resumed), None);
    }

    // The tests below go through the global config. Setting the env var keeps
    // them independent of the machine's config.yaml, since env is read first.

    #[test]
    fn env_setting_reaches_the_request_body() {
        let _guard = env_lock::lock_env([("OPENAI_DAYBREAK", Some("true"))]);
        let model = materialize_model_config(OPENAI, ModelConfig::new("gpt-6.1-sol")).unwrap();
        let body = create_responses_request(&model, "system", &[], &[]).unwrap();
        assert_eq!(
            body["access_programs"],
            serde_json::json!({ "cyber": "daybreak_blue" })
        );
    }

    #[test]
    fn other_providers_ignore_it() {
        let _guard = env_lock::lock_env([("OPENAI_DAYBREAK", Some("true"))]);
        let model =
            materialize_model_config("openrouter", ModelConfig::new("gpt-6.1-sol")).unwrap();
        assert_eq!(access_programs(&model), None);
    }

    #[test]
    fn subagents_get_the_value_for_their_own_model() {
        let _guard = env_lock::lock_env([("OPENAI_DAYBREAK", Some("true"))]);
        let parent = materialize_model_config(OPENAI, ModelConfig::new("gpt-6.1-sol")).unwrap();
        assert_eq!(
            access_programs(&parent),
            Some(serde_json::json!({ "cyber": "daybreak_blue" }))
        );

        for (model_name, expected) in [
            (
                "gpt-6-cyber",
                Some(serde_json::json!({ "cyber": "daybreak_red" })),
            ),
            ("gpt-4o", None),
        ] {
            let child = session_model_config_with_inherited_settings(
                OPENAI,
                model_name,
                Some(&parent),
                None,
            )
            .unwrap();
            assert_eq!(access_programs(&child), expected, "{model_name}");
        }
    }
}

#[cfg(test)]
mod catalog_output_limit_tests {
    use super::*;

    // Bundled perplexity declares catalog_provider_id perplexity-agent, whose
    // rows differ from the ones the provider name falls back to.
    #[test_case::test_case("perplexity/deepseek-v4-pro-0813", Some(384000); "native row disagrees")]
    #[test_case::test_case("perplexity/nemotron-3.5-super-120b-a12b", Some(131072); "only catalog row")]
    fn declared_catalog_identity_sets_output_limit(model: &str, max_tokens: Option<i32>) {
        let temp_dir = tempfile::tempdir().unwrap();
        let temp_root = temp_dir.path().display().to_string();
        let _guard = env_lock::lock_env([("GOOSE_PATH_ROOT", Some(temp_root.as_str()))]);

        let config =
            apply_canonical_limits("perplexity", "perplexity-agent", ModelConfig::new(model));

        assert_eq!(config.max_tokens, max_tokens);
    }
}
