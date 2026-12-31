pub mod catalog;
mod model;
pub mod models_dev;
mod name_builder;
mod registry;

pub use model::{CanonicalModel, Limit, Modalities, Modality, Pricing, PricingTier, ThinkingMode};
pub use name_builder::{
    canonical_name, map_to_canonical_model, strip_ollama_cloud_tag, strip_openrouter_variant,
    strip_version_suffix,
};
pub use registry::{
    fetch_remote_catalog, load_cached_catalog, CanonicalModelRegistry, RemoteCatalog,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModelMapping {
    pub provider_model: String,
    pub canonical_model: String,
}

impl ModelMapping {
    pub fn new(provider_model: impl Into<String>, canonical_model: impl Into<String>) -> Self {
        Self {
            provider_model: provider_model.into(),
            canonical_model: canonical_model.into(),
        }
    }
}

/// Return provider-facing model IDs from the active models.dev catalog, newest first.
/// The active registry starts with the bundled snapshot and may be replaced by a refresh.
pub fn catalog_model_names(catalog_provider_id: &str) -> Vec<String> {
    let Ok(registry) = CanonicalModelRegistry::bundled() else {
        return vec![];
    };
    model_names_from_catalog(&registry, catalog_provider_id)
}

fn model_names_from_catalog(registry: &CanonicalModelRegistry, provider: &str) -> Vec<String> {
    sorted_wire_names(registry.provider_models(provider).collect())
}

pub(crate) fn is_chat_recommendation(
    provider: &str,
    model_id: &str,
    canonical: Option<&CanonicalModel>,
    toolshim: bool,
) -> bool {
    let chat_route = match provider {
        "openai" => !model_id.contains("realtime"),
        "google" => !model_id.contains("deep-research") && !model_id.contains("live"),
        _ => true,
    };
    chat_route
        && canonical.is_none_or(|model| {
            model.modalities.input.contains(&Modality::Text) && (model.tool_call || toolshim)
        })
}

/// Catalog models suitable for interactive use with the provider's chat API.
pub fn recommended_models_from_catalog(provider: &str, toolshim: bool) -> Vec<String> {
    let Ok(registry) = CanonicalModelRegistry::bundled() else {
        return vec![];
    };
    sorted_wire_names(
        registry
            .provider_models(provider)
            .filter(|model| is_chat_recommendation(provider, &model.id, Some(model), toolshim))
            .collect(),
    )
}

/// Prefer text-only output for setup, without hiding specialized models from search.
pub fn setup_suggestions(
    provider: &str,
    toolshim: bool,
    available: impl Fn(&str) -> bool,
) -> Vec<String> {
    let Ok(registry) = CanonicalModelRegistry::bundled() else {
        return vec![];
    };
    let models = sorted_models(
        registry
            .provider_models(provider)
            .filter(|model| is_chat_recommendation(provider, &model.id, Some(model), toolshim))
            .filter(|model| model.modalities.output == [Modality::Text])
            .collect(),
    );
    let mut candidates: Vec<_> = models
        .into_iter()
        .map(|model| {
            let base = same_family_base(&registry, provider, model).map(str::to_owned);
            (model.wire_id().to_owned(), base)
        })
        .collect();
    drop(registry);
    candidates.retain(|(id, _)| available(id));

    // Only demote a variant if its base is itself an eligible, available suggestion.
    let ids: std::collections::HashSet<_> = candidates.iter().map(|(id, _)| id.clone()).collect();
    candidates.sort_by_key(|(_, base)| base.as_ref().is_some_and(|id| ids.contains(id)));
    candidates.into_iter().map(|(id, _)| id).collect()
}

fn same_family_base<'a>(
    registry: &'a CanonicalModelRegistry,
    provider: &str,
    model: &CanonicalModel,
) -> Option<&'a str> {
    let family = model.family.as_deref().filter(|f| !f.is_empty())?;
    let (_, name) = model.id.split_once('/')?;
    let (base, _) = name.rsplit_once('-')?;
    let base = registry.get(provider, base)?;
    (base.family.as_deref() == Some(family)).then(|| base.wire_id())
}

/// Prefer the newest compatible base model for setup, never as a runtime fallback.
pub fn default_model_suggestion(
    provider: &str,
    toolshim: bool,
    available: impl Fn(&str) -> bool,
) -> Option<String> {
    setup_suggestions(provider, toolshim, available)
        .into_iter()
        .next()
}

fn sorted_models(mut models: Vec<&CanonicalModel>) -> Vec<&CanonicalModel> {
    models.sort_by(|a, b| {
        b.release_date
            .cmp(&a.release_date)
            .then_with(|| a.id.cmp(&b.id))
    });
    models
}

fn sorted_wire_names(models: Vec<&CanonicalModel>) -> Vec<String> {
    sorted_models(models)
        .into_iter()
        .map(|model| model.wire_id().to_string())
        .collect()
}

fn decode_bundled_json<T: serde::de::DeserializeOwned>(data: &[u8]) -> anyhow::Result<T> {
    let json = zstd::decode_all(data)?;
    Ok(serde_json::from_slice(&json)?)
}

/// Catalog pricing is not valid for local inference: models served via ollama or a
/// local runtime are actually free to run, so any catalog price would be misleading.
///
/// Azure Foundry is different: it's a meta-provider that proxies models from third-party
/// providers (Anthropic, OpenAI, Meta, etc.). `map_to_canonical_model` already infers the
/// real underlying provider from the model name (e.g. "claude-sonnet-5" -> anthropic,
/// "gpt-5" -> openai) and resolves its public catalog price. That price is a reasonable
/// estimate of the real cost even though it's not guaranteed to match exactly, since Azure
/// billing can vary by deployment region, SKU, offer, and contract/discounts. Callers should
/// treat this as `CostSource::Estimated` rather than `CostSource::ProviderReported`.
fn should_clear_catalog_pricing(provider: &str) -> bool {
    matches!(provider, "ollama" | "llmman" | "local")
}

pub fn maybe_get_canonical_model(provider: &str, model: &str) -> Option<CanonicalModel> {
    maybe_get_canonical_model_with_variant_fallback(provider, model).map(|(canonical, _)| canonical)
}

/// Resolve model metadata and report whether an OpenRouter variant used its base row.
pub fn maybe_get_canonical_model_with_variant_fallback(
    provider: &str,
    model: &str,
) -> Option<(CanonicalModel, bool)> {
    let registry = CanonicalModelRegistry::bundled().ok()?;

    let (canonical_id, is_variant_fallback) =
        match map_to_canonical_model(provider, model, &registry) {
            Some(id) => (id, false),
            None if provider == "openrouter" => (
                map_to_canonical_model(provider, strip_openrouter_variant(model)?, &registry)?,
                true,
            ),
            None => return None,
        };
    let mut canonical = if let Some((canon_provider, canon_model)) = canonical_id.split_once('/') {
        registry.get(canon_provider, canon_model).cloned()?
    } else {
        return None;
    };

    if is_variant_fallback {
        // Variants share capabilities, but endpoint output caps and prices can differ.
        canonical.limit.output = None;
        // `:thinking` is the one tag that changes capabilities: it serves the reasoning mode.
        if model.ends_with(":thinking") {
            canonical.reasoning = Some(true);
        }
        canonical.cost = if model.ends_with(":free") {
            Pricing {
                input: Some(0.0),
                output: Some(0.0),
                ..Pricing::default()
            }
        } else {
            Pricing::default()
        };
    } else if should_clear_catalog_pricing(provider) {
        canonical.cost = Pricing::default();
    } else if name_builder::is_meta_provider(provider) && canonical.cost.has_no_usable_rate() {
        // A meta-provider model can infer to a first-party catalog entry that carries literal
        // 0.0 prices (open-weights publishers such as meta-llama do). The host's own catalog
        // row carries the rate it actually charges to proxy that model, so prefer it. Where
        // there is no such row, report nothing: billing paid proxied inference as free is
        // worse than showing no estimate at all.
        canonical.cost = host_catalog_pricing(provider, model, &registry).unwrap_or_default();
    }

    Some((canonical, is_variant_fallback))
}

/// Pricing from the meta-provider's own catalog rows (`azure/*`, `databricks/*`,
/// `amazon-bedrock/*`), which price proxied inference directly rather than by inferring the
/// upstream publisher. Only the rate is taken: model identity and capabilities stay on the
/// canonical entry that `map_to_canonical_model` resolved.
fn host_catalog_pricing(
    provider: &str,
    model: &str,
    registry: &CanonicalModelRegistry,
) -> Option<Pricing> {
    let host = provider;
    let stripped = name_builder::strip_version_suffix(model);
    let cost = registry
        .get(host, &stripped)
        .or_else(|| registry.get(host, model))
        .or_else(|| registry.get(host, &stripped.to_ascii_lowercase()))?
        .cost
        .clone();
    (!cost.has_no_usable_rate()).then_some(cost)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case::test_case("deepseek/deepseek-v4-flash:free"; "free")]
    #[test_case::test_case("deepseek/deepseek-v4-flash-0731:free"; "dated free")]
    #[test_case::test_case("deepseek/deepseek-v4-flash-0731:nitro"; "dated nitro")]
    #[test_case::test_case("deepseek/deepseek-v4-flash:floor"; "floor")]
    #[test_case::test_case("deepseek/deepseek-v4-flash:online"; "online")]
    #[test_case::test_case("deepseek/deepseek-v4-flash:batch"; "batch")]
    fn openrouter_variants_resolve_to_base_model(model: &str) {
        let canonical = maybe_get_canonical_model("openrouter", model).unwrap();
        let base = maybe_get_canonical_model("openrouter", "deepseek/deepseek-v4-flash").unwrap();
        assert_eq!(canonical.id, base.id);
        assert_eq!(canonical.limit.context, base.limit.context);
        assert_eq!(canonical.reasoning, base.reasoning);
        assert_eq!(canonical.modalities.input, base.modalities.input);
    }

    #[test]
    fn openrouter_exact_free_model_keeps_its_catalog_entry() {
        let model = "google/gemma-4-31b-it:free";
        let row = CanonicalModelRegistry::bundled()
            .unwrap()
            .get("openrouter", model)
            .cloned()
            .unwrap();
        let (canonical, is_variant_fallback) =
            maybe_get_canonical_model_with_variant_fallback("openrouter", model).unwrap();
        assert!(!is_variant_fallback);
        assert_eq!(canonical.id, row.id);
        assert!(row.limit.output.is_some());
        assert_eq!(canonical.limit.output, row.limit.output);
    }

    #[test]
    fn openrouter_thinking_variant_is_reasoning() {
        let base = maybe_get_canonical_model("openrouter", "qwen/qwen-plus-2025-07-28").unwrap();
        assert_eq!(base.reasoning, Some(false));

        let (thinking, is_variant_fallback) = maybe_get_canonical_model_with_variant_fallback(
            "openrouter",
            "qwen/qwen-plus-2025-07-28:thinking",
        )
        .unwrap();
        assert!(is_variant_fallback);
        assert_eq!(thinking.id, base.id);
        assert_eq!(thinking.reasoning, Some(true));
    }

    #[test]
    fn non_openrouter_colon_model_does_not_resolve_to_base_model() {
        assert!(maybe_get_canonical_model("deepseek", "deepseek-v4-flash").is_some());
        assert!(maybe_get_canonical_model("deepseek", "deepseek-v4-flash:free").is_none());
    }

    #[test_case::test_case("deepseek/deepseek-v4-flash:free"; "free")]
    #[test_case::test_case("deepseek/deepseek-v4-flash-0731:free"; "dated free")]
    fn openrouter_free_fallback_has_zero_cost(model: &str) {
        let paid = maybe_get_canonical_model("openrouter", "deepseek/deepseek-v4-flash").unwrap();
        assert!(paid.cost.input.is_some_and(|price| price > 0.0));
        assert!(paid.cost.output.is_some_and(|price| price > 0.0));

        let free = maybe_get_canonical_model("openrouter", model).unwrap();
        assert_eq!(free.id, paid.id);
        assert_eq!(free.limit.context, paid.limit.context);
        assert_eq!(free.cost.input, Some(0.0));
        assert_eq!(free.cost.output, Some(0.0));
        assert_eq!(free.cost.cache_read, None);
        assert_eq!(free.cost.cache_write, None);
        assert!(free.cost.tiers.is_empty());
        let usage = crate::conversation::token_usage::Usage {
            input_tokens: Some(1_000_000),
            output_tokens: Some(1_000_000),
            total_tokens: None,
            cache_read_input_tokens: Some(100_000),
            cache_write_input_tokens: Some(100_000),
            cache_write_1h_input_tokens: None,
        };
        assert_eq!(free.cost.estimate_cost(&usage), Some(0.0));
    }

    #[test_case::test_case("deepseek/deepseek-v4-flash:batch"; "batch")]
    #[test_case::test_case("deepseek/deepseek-v4-flash:nitro"; "nitro")]
    fn openrouter_variant_fallback_has_no_catalog_price(model: &str) {
        let canonical = maybe_get_canonical_model("openrouter", model).unwrap();
        assert_eq!(canonical.cost.input, None);
        assert_eq!(canonical.cost.output, None);
        assert_eq!(canonical.cost.cache_read, None);
        assert_eq!(canonical.cost.cache_write, None);
        assert!(canonical.cost.tiers.is_empty());
        assert_eq!(
            canonical
                .cost
                .estimate_cost(&crate::conversation::token_usage::Usage::default()),
            None
        );
    }

    #[test_case::test_case("ollama")]
    #[test_case::test_case("local")]
    #[test_case::test_case("llmman")]
    fn local_models_have_no_catalog_cost(provider: &str) {
        let cloud = maybe_get_canonical_model("mistralai", "ministral-3b")
            .expect("ministral-3b should resolve for its first-party provider");
        assert!(cloud.cost.input.is_some_and(|price| price > 0.0));
        assert!(cloud.cost.output.is_some_and(|price| price > 0.0));

        let canonical = maybe_get_canonical_model(provider, "ministral-3b")
            .expect("ministral-3b should resolve for local inference");
        assert_eq!(canonical.id, cloud.id);
        assert_eq!(canonical.cost.input, None);
        assert_eq!(canonical.cost.output, None);
        assert_eq!(canonical.limit.context, cloud.limit.context);
    }

    #[test]
    fn azure_foundry_models_use_inferred_provider_pricing() {
        let canonical = maybe_get_canonical_model("azure", "gpt-5.2")
            .expect("gpt-5.2 should resolve through the Azure catalog");
        assert_eq!(canonical.limit.context, 400_000);
        let openai = maybe_get_canonical_model("openai", "gpt-5.2")
            .expect("gpt-5.2 should resolve for its first-party provider");
        assert_eq!(canonical.id, openai.id);
        assert_eq!(canonical.cost.input, openai.cost.input);
        assert_eq!(canonical.cost.output, openai.cost.output);
        assert!(canonical.cost.input.is_some_and(|price| price > 0.0));
        assert!(canonical.cost.output.is_some_and(|price| price > 0.0));
    }

    #[test]
    fn azure_foundry_models_use_host_catalog_pricing_without_a_publisher_entry() {
        let canonical = maybe_get_canonical_model("azure", "llama-3.3-70b-instruct")
            .expect("llama-3.3-70b-instruct should resolve through the Azure catalog");
        assert_eq!(canonical.id, "azure/llama-3.3-70b-instruct");
        assert_eq!(canonical.cost.input, Some(0.71));
        assert_eq!(canonical.cost.output, Some(0.71));
        assert!(canonical.limit.context > 0);
    }

    #[test]
    fn cloud_provider_retains_cost() {
        let canonical = maybe_get_canonical_model("anthropic", "claude-opus-4-5-20251101")
            .expect("claude-opus-4.5 should resolve");
        assert!(canonical.cost.input.is_some());
        assert!(canonical.cost.output.is_some());
    }

    #[test]
    fn anthropic_opus_5_resolves() {
        let canonical = maybe_get_canonical_model("anthropic", "claude-opus-5")
            .expect("claude-opus-5 should resolve");
        assert_eq!(canonical.limit.context, 1_000_000);
        assert_eq!(canonical.limit.output, Some(128_000));
        assert!(canonical.cost.input.is_some());
        assert!(canonical.cost.output.is_some());
    }

    #[test]
    fn anthropic_opus_5_5_resolves_with_always_on_adaptive_thinking() {
        let canonical = maybe_get_canonical_model("anthropic", "claude-opus-5-5")
            .expect("claude-opus-5-5 should resolve");
        assert_eq!(canonical.id, "anthropic/claude-opus-5.5");
        assert_eq!(canonical.limit.context, 1_000_000);
        assert_eq!(canonical.limit.output, Some(128_000));
        assert_eq!(
            canonical.thinking_mode(),
            Some(ThinkingMode::AlwaysOnAdaptive)
        );
        assert_eq!(canonical.cost.input, Some(4.0));
        assert_eq!(canonical.cost.output, Some(20.0));
    }

    #[test]
    fn minimax_m3_1_flash_resolves_with_always_on_adaptive_thinking() {
        // MiniMax rejects `thinking: {type: disabled}` and requires adaptive
        // thinking, so it must never be sent an explicit disable.
        let canonical = maybe_get_canonical_model("minimax", "MiniMax-M3.1-Flash")
            .expect("MiniMax-M3.1-Flash should resolve");
        assert_eq!(canonical.id, "minimax/MiniMax-M3.1-Flash");
        assert_eq!(
            canonical.thinking_mode(),
            Some(ThinkingMode::AlwaysOnAdaptive)
        );
    }

    #[test]
    fn openai_gpt_6_sol_and_luna_resolve() {
        for (model, input_cost) in [("gpt-6-sol", 2.0), ("gpt-6-luna", 0.1)] {
            let canonical = maybe_get_canonical_model("openai", model)
                .unwrap_or_else(|| panic!("{model} should resolve"));
            assert_eq!(canonical.limit.context, 1_050_000);
            assert_eq!(canonical.limit.output, Some(128_000));
            assert_eq!(canonical.cost.input, Some(input_cost));
            assert!(canonical.tool_call);
        }
    }

    #[test]
    fn kimi_code_k3_resolves_with_reasoning_and_context_limit() {
        let canonical = maybe_get_canonical_model("kimi-code-plan-cn", "k3")
            .expect("kimi_code/k3 should resolve via kimi-code-plan-cn provider mapping");
        assert_eq!(canonical.limit.context, 1_048_576);
        assert_eq!(canonical.reasoning, Some(true));
        assert_eq!(canonical.temperature, Some(false));
    }

    #[test]
    fn setup_prefers_a_same_family_base_only_when_available() {
        let base = "gpt-6.2-astra";
        let variant = "gpt-6.2-astra-healthcare";
        let other = "gpt-6-astra";
        let suggestions =
            setup_suggestions("openai", false, |id| [base, variant, other].contains(&id));
        assert_eq!(suggestions, [base, other, variant]);
        let suggestions = setup_suggestions("openai", false, |id| [variant, other].contains(&id));
        assert_eq!(suggestions, [variant, other]);
    }

    #[test]
    fn fallback_uses_provider_ids_from_the_active_catalog() {
        let registry = models_dev::from_models_dev(
            r#"{
            "example": {"models": {"claude-opus-4-6-20260101": {"name": "Opus"}}}
        }"#,
        )
        .unwrap();
        assert_eq!(
            model_names_from_catalog(&registry, "example"),
            ["claude-opus-4-6-20260101"]
        );
        assert!(model_names_from_catalog(&registry, "unlisted").is_empty());
    }
}
