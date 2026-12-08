use crate::config::{Config, ConfigError};
use crate::conversation::message::Message;
use crate::providers::base::Provider;
use crate::providers::get_from_registry;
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

pub async fn resolve_provider_and_model_config(
    config: &Config,
    requested_provider: Option<String>,
    recipe_settings: Option<&Settings>,
) -> Result<(String, ModelConfig)> {
    let recipe_model = recipe_settings.and_then(|s| s.goose_model.clone());
    let explicit_provider = recipe_settings
        .and_then(|s| s.goose_provider.clone())
        .or(requested_provider);

    let (provider, model) = match explicit_provider {
        Some(provider) => {
            let model = match recipe_model {
                Some(model) => model,
                None => get_from_registry(&provider)
                    .await?
                    .metadata()
                    .default_model
                    .clone(),
            };
            (provider, model)
        }
        None => {
            let provider = config.get_goose_provider()?;
            let model = match recipe_model {
                Some(model) => model,
                None => config.get_goose_model()?,
            };
            (provider, model)
        }
    };

    let mut model_config = model_config_from_user_config(&provider, &model)?;
    if let Some(temperature) = recipe_settings.and_then(|s| s.temperature) {
        model_config = model_config.with_temperature(Some(temperature));
    }
    Ok((provider, model_config))
}

pub fn model_config_from_user_config_with_session_settings(
    provider_name: &str,
    model_name: impl AsRef<str>,
    previous: Option<&ModelConfig>,
    request_params: Option<HashMap<String, Value>>,
    _context_limit: Option<usize>,
) -> Result<ModelConfig> {
    let config = Config::global();
    let model = base_model_config_from_user_config(provider_name, model_name.as_ref())?;
    let model = materialize_model_config_inner(model, provider_name, false)?
        .with_inherited_session_settings_from(previous, request_params)
        .with_default_thinking_effort(config.get_goose_thinking_effort());

    Ok(apply_canonical_limits(provider_name, model))
}

pub fn materialize_model_config(provider_name: &str, model: ModelConfig) -> Result<ModelConfig> {
    let model = materialize_model_config_inner(model, provider_name, true)?;
    Ok(apply_canonical_limits(provider_name, model))
}

fn apply_canonical_limits(provider_name: &str, model: ModelConfig) -> ModelConfig {
    if provider_name == oi_kit_providers::azure_foundry::AZURE_FOUNDRY_PROVIDER_NAME {
        model
    } else {
        // The provider name may have no catalog row of its own, or a different
        // service's row under the same model name, so the declared catalog
        // identity sets the output limit first.
        let catalog_provider_id =
            crate::config::declarative_providers::load_provider(provider_name)
                .ok()
                .and_then(|provider| provider.config.catalog_provider_id);
        let model = match catalog_provider_id.as_deref() {
            Some(catalog_provider_id) => model.with_canonical_output_limit(catalog_provider_id),
            None => model,
        };
        model
            .with_canonical_limits(provider_name)
            .with_canonical_vision_support(provider_name)
    }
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

    model = model.with_default_max_tokens(config.get_goose_max_tokens()?);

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
    } else if provider_name == oi_kit_providers::google::GOOGLE_PROVIDER_NAME {
        model = apply_google_request_params(config, model);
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
    let one_shot_model_config = one_shot_model_config(model_config.clone());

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
    apply_service_tier_request_param(model, config.get_openai_service_tier())
}

fn apply_google_request_params(config: &Config, model: ModelConfig) -> ModelConfig {
    apply_service_tier_request_param(model, config.get_google_service_tier())
}

fn apply_service_tier_request_param(
    mut model: ModelConfig,
    service_tier: Option<String>,
) -> ModelConfig {
    match service_tier {
        Some(tier) => {
            model = model.with_merged_request_params(HashMap::from([(
                "service_tier".to_string(),
                serde_json::json!(tier),
            )]));
        }
        None => {
            if let Some(params) = model.request_params.as_mut() {
                params.remove("service_tier");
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
        let config = apply_canonical_limits("openrouter", ModelConfig::new(model));
        assert_eq!(config.max_tokens, None);
    }

    #[test]
    fn openrouter_base_keeps_catalog_output_limit() {
        let config =
            apply_canonical_limits("openrouter", ModelConfig::new("deepseek/deepseek-v4-flash"));
        assert!(config.max_tokens.is_some());
    }
}

#[cfg(test)]
mod canonical_vision_tests {
    use super::*;

    #[test]
    fn apply_canonical_limits_resolves_vision_support() {
        let model = apply_canonical_limits("alibaba-token-plan", ModelConfig::new("qwen3.8-flash"));

        assert_eq!(model.supports_vision, Some(true));
    }

    #[test]
    fn apply_canonical_limits_leaves_unknown_providers_untouched() {
        let model = apply_canonical_limits("my-custom-provider", ModelConfig::new("some-model"));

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
            let child = model_config_from_user_config_with_session_settings(
                OPENAI,
                model_name,
                Some(&parent),
                None,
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
    fn declared_catalog_identity_sets_output_limit_without_reasoning(
        model: &str,
        max_tokens: Option<i32>,
    ) {
        let temp_dir = tempfile::tempdir().unwrap();
        let temp_root = temp_dir.path().display().to_string();
        let _guard = env_lock::lock_env([("GOOSE_PATH_ROOT", Some(temp_root.as_str()))]);
        let reasoning_without_catalog = ModelConfig::new(model)
            .with_canonical_limits("perplexity")
            .reasoning;

        let config = apply_canonical_limits("perplexity", ModelConfig::new(model));

        assert_eq!(config.max_tokens, max_tokens);
        assert_eq!(config.reasoning, reasoning_without_catalog);
    }
}

#[cfg(test)]
mod service_tier_tests {
    use super::*;
    use oi_kit_providers::formats::google::create_request as create_google_request;
    use oi_kit_providers::formats::openai_responses::create_responses_request;

    const OPENAI: &str = oi_kit_providers::openai::OPEN_AI_PROVIDER_NAME;
    const GOOGLE: &str = oi_kit_providers::google::GOOGLE_PROVIDER_NAME;

    fn service_tier(model: &ModelConfig) -> Option<Value> {
        model.request_params.as_ref()?.get("service_tier").cloned()
    }

    fn isolated_config(yaml: &str) -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, yaml).unwrap();
        let config = Config::new(&path, "goose-service-tier-test").unwrap();
        (dir, config)
    }

    #[test]
    fn openai_service_tier_sets_and_removes_when_unset() {
        let _guard = env_lock::lock_env([
            ("OPENAI_DAYBREAK", None::<&str>),
            ("OPENAI_SERVICE_TIER", None::<&str>),
        ]);
        let (_dir, set_cfg) = isolated_config("OPENAI_SERVICE_TIER: flex\n");
        let saved = apply_openai_request_params(&set_cfg, ModelConfig::new("gpt-5.4"));
        assert_eq!(service_tier(&saved), Some(serde_json::json!("flex")));

        for yaml in [
            "{}\n",
            "OPENAI_SERVICE_TIER: \"\"\n",
            "OPENAI_SERVICE_TIER: \"   \"\n",
        ] {
            let (_dir, unset_cfg) = isolated_config(yaml);
            let resumed = apply_openai_request_params(&unset_cfg, saved.clone());
            assert_eq!(service_tier(&resumed), None, "{yaml}");
            assert!(resumed.request_params.is_none());
        }
    }

    #[test]
    fn google_service_tier_sets_and_removes_when_unset() {
        let _guard = env_lock::lock_env([("GOOGLE_SERVICE_TIER", None::<&str>)]);
        let (_dir, set_cfg) = isolated_config("GOOGLE_SERVICE_TIER: flex\n");
        let saved = apply_google_request_params(&set_cfg, ModelConfig::new("gemini-2.5-pro"));
        assert_eq!(service_tier(&saved), Some(serde_json::json!("flex")));

        let (_dir, unset_cfg) = isolated_config("{}\n");
        let resumed = apply_google_request_params(&unset_cfg, saved);
        assert_eq!(service_tier(&resumed), None);
        assert!(resumed.request_params.is_none());
    }

    #[test]
    fn service_tier_is_scoped_to_matching_provider_and_reaches_wire_requests() {
        let _guard = env_lock::lock_env([
            ("OPENAI_DAYBREAK", None::<&str>),
            ("OPENAI_SERVICE_TIER", Some("priority")),
            ("GOOGLE_SERVICE_TIER", None::<&str>),
        ]);
        let openai_model = materialize_model_config(OPENAI, ModelConfig::new("gpt-5.4")).unwrap();
        assert_eq!(
            service_tier(&openai_model),
            Some(serde_json::json!("priority"))
        );
        let openai_body = create_responses_request(&openai_model, "system", &[], &[]).unwrap();
        assert_eq!(openai_body["service_tier"], serde_json::json!("priority"));

        let google_from_fresh =
            materialize_model_config(GOOGLE, ModelConfig::new("gemini-2.5-pro")).unwrap();
        assert_eq!(service_tier(&google_from_fresh), None);

        let google_from_saved = materialize_model_config(GOOGLE, openai_model.clone()).unwrap();
        assert_eq!(service_tier(&google_from_saved), None);

        let openrouter_model =
            materialize_model_config("openrouter", ModelConfig::new("gpt-5.4")).unwrap();
        assert_eq!(service_tier(&openrouter_model), None);
    }

    #[test]
    fn google_env_setting_reaches_gemini_request_body_only() {
        let _guard = env_lock::lock_env([
            ("OPENAI_DAYBREAK", None::<&str>),
            ("OPENAI_SERVICE_TIER", None::<&str>),
            ("GOOGLE_SERVICE_TIER", Some("flex")),
        ]);
        let google_model =
            materialize_model_config(GOOGLE, ModelConfig::new("gemini-2.5-pro")).unwrap();
        assert_eq!(service_tier(&google_model), Some(serde_json::json!("flex")));
        let gemini_body = create_google_request(&google_model, "system", &[], &[]).unwrap();
        assert_eq!(gemini_body["serviceTier"], serde_json::json!("flex"));

        let openai_model = materialize_model_config(OPENAI, ModelConfig::new("gpt-5.4")).unwrap();
        assert_eq!(service_tier(&openai_model), None);
    }
}
