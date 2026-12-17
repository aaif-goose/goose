pub use super::downloads::cancel_download;
use super::hf_models::{self, CachedLocalModel, HfModelInfo, HfModelVariant};
use super::model::{ChatTemplate, ModelSettings, SamplingConfig};
use super::{available_inference_memory_bytes, recommend_local_model, InferenceRuntime};
use super::{download_manager, downloads};
use anyhow::{anyhow, Result};
use download_manager::{get_download_manager, DownloadProgress, DownloadStatus};
use goose_acp_types::custom_requests::{
    LocalInferenceChatTemplate, LocalInferenceDownloadProgressDto, LocalInferenceDownloadState,
    LocalInferenceHfGgufFileDto, LocalInferenceHfModelInfoDto, LocalInferenceHfModelVariantDto,
    LocalInferenceHuggingFaceRepoVariantsResponse, LocalInferenceHuggingFaceSearchResponse,
    LocalInferenceModelDownloadRequest, LocalInferenceModelDownloadResponse,
    LocalInferenceModelDownloadStatusDto, LocalInferenceModelDto, LocalInferenceModelSettingsDto,
    LocalInferenceModelSettingsReadResponse, LocalInferenceModelSettingsUpdateResponse,
    LocalInferenceModelsListResponse, LocalInferenceSamplingConfig,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

static MANAGEMENT_RUNTIME: OnceLock<Arc<InferenceRuntime>> = OnceLock::new();

pub async fn list_models() -> Result<LocalInferenceModelsListResponse> {
    let runtime = management_runtime()?;
    let mut active_downloads: HashMap<_, _> = get_download_manager()
        .list_progress()
        .into_iter()
        .filter(|progress| progress.status == DownloadStatus::Downloading)
        .filter_map(|progress| {
            let model_id = progress.model_id.strip_suffix("-model")?.to_string();
            Some((model_id, progress))
        })
        .collect();
    let cached_models = hf_models::cached_local_models().await?;
    let recommended_id = recommend_local_model(&runtime, &cached_models);

    let loaded_model_ids = super::loaded_model_ids()
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    let mut models: Vec<LocalInferenceModelDto> = cached_models
        .iter()
        .map(|model| {
            let mut dto = local_model_to_dto(model, recommended_id.as_deref(), &loaded_model_ids);
            if let Some(progress) = active_downloads.remove(&model.id) {
                dto.status = active_download_status(&progress);
            }
            dto
        })
        .collect();
    models.extend(
        active_downloads
            .into_iter()
            .map(|(model_id, progress)| active_download_to_dto(model_id, &progress)),
    );
    models.sort_by(|a, b| a.id.cmp(&b.id));

    Ok(LocalInferenceModelsListResponse { models })
}

pub async fn search_huggingface_models(
    query: String,
    limit: Option<usize>,
) -> Result<LocalInferenceHuggingFaceSearchResponse> {
    let limit = limit.unwrap_or(20).min(50);
    let models = hf_models::search_local_models(&query, limit)
        .await?
        .into_iter()
        .map(hf_model_info_to_dto)
        .collect();
    Ok(LocalInferenceHuggingFaceSearchResponse { models })
}

pub async fn huggingface_repo_variants(
    repo_id: String,
) -> Result<LocalInferenceHuggingFaceRepoVariantsResponse> {
    let variants = hf_models::get_repo_local_variants(&repo_id).await?;

    let runtime = management_runtime()?;
    let available_memory = available_inference_memory_bytes(&runtime);
    let gguf_variants: Vec<_> = variants
        .iter()
        .filter(|variant| variant.format == "gguf")
        .map(|variant| hf_models::HfQuantVariant {
            quantization: variant.variant_id.clone(),
            size_bytes: variant.size_bytes,
            filename: variant.filename.clone().unwrap_or_default(),
            download_url: variant.download_url.clone().unwrap_or_default(),
            description: "",
            quality_rank: variant.quality_rank,
            sharded: variant.sharded,
        })
        .collect();
    let recommended_index = hf_models::recommend_variant(&gguf_variants, available_memory)
        .and_then(|index| {
            variants.iter().position(|v| {
                v.format == "gguf"
                    && v.supported
                    && v.variant_id == gguf_variants[index].quantization
            })
        });

    let cached_models = hf_models::cached_local_models().await?;
    let downloaded: Vec<_> = cached_models
        .iter()
        .filter(|model| model.repo_id == repo_id)
        .collect();
    let downloaded_quants = downloaded
        .iter()
        .filter(|model| model.id != model.repo_id)
        .map(|model| model.quantization.clone())
        .collect();
    let downloaded_variants = downloaded.iter().map(|model| model.id.clone()).collect();

    Ok(LocalInferenceHuggingFaceRepoVariantsResponse {
        variants: variants.into_iter().map(hf_model_variant_to_dto).collect(),
        recommended_index,
        available_memory_bytes: available_memory,
        downloaded_quants,
        downloaded_variants,
    })
}

pub async fn download_model(
    req: LocalInferenceModelDownloadRequest,
) -> Result<LocalInferenceModelDownloadResponse> {
    let model_id = downloads::download_model(req.spec, req.backend_id, req.variant_id).await?;
    Ok(LocalInferenceModelDownloadResponse { model_id })
}

pub fn download_progress(model_id: &str) -> Result<Option<LocalInferenceDownloadProgressDto>> {
    Ok(get_download_manager()
        .get_progress(&format!("{}-model", model_id))
        .map(download_progress_to_dto))
}

pub async fn delete_model(model_id: &str) -> Result<()> {
    if super::explicit_model_path(model_id)?.is_some() {
        anyhow::bail!(
            "Model '{}' was loaded from a user-owned path and cannot be deleted by Goose",
            model_id
        );
    }
    hf_models::delete_cached_local_model(model_id).await
}

pub async fn model_exists(model_id: &str) -> Result<bool> {
    if super::explicit_model_path(model_id)?.is_some() {
        return Ok(true);
    }
    Ok(hf_models::cached_local_model(model_id).await?.is_some())
}

pub async fn evict_model(model_id: &str) -> Result<()> {
    super::evict_model(model_id)
        .await
        .map(|_| ())
        .map_err(|error| anyhow!(error.to_string()))
}

pub fn get_model_settings(model_id: &str) -> Result<LocalInferenceModelSettingsReadResponse> {
    let settings = super::config_resolver::model_settings(model_id)?;
    Ok(LocalInferenceModelSettingsReadResponse {
        settings: model_settings_to_dto(&settings),
    })
}

pub fn update_model_settings(
    model_id: &str,
    settings: LocalInferenceModelSettingsDto,
) -> Result<LocalInferenceModelSettingsUpdateResponse> {
    let settings = model_settings_from_dto(settings);
    super::config_resolver::write_model_settings(model_id, &settings)?;
    Ok(LocalInferenceModelSettingsUpdateResponse {
        settings: model_settings_to_dto(&settings),
    })
}

fn management_runtime() -> Result<Arc<InferenceRuntime>> {
    if let Some(runtime) = MANAGEMENT_RUNTIME.get() {
        return Ok(runtime.clone());
    }

    let runtime = InferenceRuntime::get_or_init()?;
    match MANAGEMENT_RUNTIME.set(runtime.clone()) {
        Ok(()) => Ok(runtime),
        Err(_) => Ok(MANAGEMENT_RUNTIME
            .get()
            .expect("local inference management runtime initialized by another thread")
            .clone()),
    }
}

fn local_model_to_dto(
    model: &CachedLocalModel,
    recommended_id: Option<&str>,
    loaded_model_ids: &HashSet<String>,
) -> LocalInferenceModelDto {
    let mut settings = super::config_resolver::model_settings(&model.id).unwrap_or_default();
    settings.backend_id = Some(model.backend_id.clone());
    settings.vision_capable = model.mmproj_path.is_some();
    settings.mmproj_size_bytes = model.mmproj_size_bytes;
    LocalInferenceModelDto {
        id: model.id.clone(),
        repo_id: model.repo_id.clone(),
        filename: model.filename.clone(),
        quantization: model.quantization.clone(),
        size_bytes: model.size_bytes,
        status: LocalInferenceModelDownloadStatusDto {
            state: LocalInferenceDownloadState::Downloaded,
            ..Default::default()
        },
        recommended: recommended_id == Some(model.id.as_str()),
        is_loaded: loaded_model_ids.contains(&model.id),
        settings: model_settings_to_dto(&settings),
        vision_capable: settings.vision_capable,
        mmproj_status: settings
            .vision_capable
            .then_some(LocalInferenceModelDownloadStatusDto {
                state: LocalInferenceDownloadState::Downloaded,
                ..Default::default()
            }),
    }
}

fn active_download_to_dto(model_id: String, progress: &DownloadProgress) -> LocalInferenceModelDto {
    let (repo_id, quantization) = match hf_models::parse_model_spec(&model_id) {
        Ok(parsed) => parsed,
        Err(_) => (model_id.clone(), "default".to_string()),
    };
    let mut settings = super::config_resolver::model_settings(&model_id).unwrap_or_default();
    settings.backend_id = Some(super::MLX_BACKEND_ID.into());
    LocalInferenceModelDto {
        id: model_id,
        repo_id,
        filename: String::new(),
        quantization,
        size_bytes: progress.total_bytes,
        status: active_download_status(progress),
        recommended: false,
        is_loaded: false,
        settings: model_settings_to_dto(&settings),
        vision_capable: false,
        mmproj_status: None,
    }
}

fn active_download_status(progress: &DownloadProgress) -> LocalInferenceModelDownloadStatusDto {
    LocalInferenceModelDownloadStatusDto {
        state: LocalInferenceDownloadState::Downloading,
        progress_percent: Some(progress.progress_percent),
        bytes_downloaded: Some(progress.bytes_downloaded),
        total_bytes: Some(progress.total_bytes),
        speed_bps: progress.speed_bps,
    }
}

fn download_progress_to_dto(progress: DownloadProgress) -> LocalInferenceDownloadProgressDto {
    LocalInferenceDownloadProgressDto {
        model_id: progress.model_id,
        status: serde_json::to_value(progress.status)
            .ok()
            .and_then(|value| value.as_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| "unknown".to_string()),
        bytes_downloaded: progress.bytes_downloaded,
        total_bytes: progress.total_bytes,
        progress_percent: progress.progress_percent,
        speed_bps: progress.speed_bps,
        eta_seconds: progress.eta_seconds,
        error: progress.error,
        task_exited: progress.task_exited,
    }
}

fn hf_model_info_to_dto(model: HfModelInfo) -> LocalInferenceHfModelInfoDto {
    LocalInferenceHfModelInfoDto {
        repo_id: model.repo_id,
        author: model.author,
        model_name: model.model_name,
        downloads: model.downloads,
        gguf_files: model
            .gguf_files
            .into_iter()
            .map(|file| LocalInferenceHfGgufFileDto {
                filename: file.filename,
                size_bytes: file.size_bytes,
                quantization: file.quantization,
                download_url: file.download_url,
            })
            .collect(),
        variants: model
            .variants
            .into_iter()
            .map(hf_model_variant_to_dto)
            .collect(),
    }
}

fn hf_model_variant_to_dto(variant: HfModelVariant) -> LocalInferenceHfModelVariantDto {
    LocalInferenceHfModelVariantDto {
        variant_id: variant.variant_id,
        label: variant.label,
        backend_id: variant.backend_id,
        format: variant.format,
        model_id: variant.model_id,
        download_id: variant.download_id,
        size_bytes: variant.size_bytes,
        filename: variant.filename,
        download_url: variant.download_url,
        description: variant.description,
        quality_rank: variant.quality_rank,
        sharded: variant.sharded,
        supported: variant.supported,
        unsupported_reason: variant.unsupported_reason,
    }
}

pub fn model_settings_to_dto(settings: &ModelSettings) -> LocalInferenceModelSettingsDto {
    LocalInferenceModelSettingsDto {
        backend_id: settings.backend_id.clone(),
        context_size: settings.context_size,
        max_output_tokens: settings.max_output_tokens,
        draft_model: settings.draft_model.clone(),
        sampling: sampling_to_dto(&settings.sampling),
        repeat_penalty: settings.repeat_penalty,
        repeat_last_n: settings.repeat_last_n,
        frequency_penalty: settings.frequency_penalty,
        presence_penalty: settings.presence_penalty,
        chat_template: chat_template_to_dto(&settings.chat_template),
        enable_thinking: settings.enable_thinking,
        vision_capable: settings.vision_capable,
        image_token_estimate: settings.image_token_estimate,
        mmproj_size_bytes: settings.mmproj_size_bytes,
    }
}

pub fn model_settings_from_dto(settings: LocalInferenceModelSettingsDto) -> ModelSettings {
    ModelSettings {
        backend_id: settings.backend_id,
        context_size: settings.context_size,
        max_output_tokens: settings.max_output_tokens,
        draft_model: settings.draft_model,
        sampling: sampling_from_dto(settings.sampling),
        repeat_penalty: settings.repeat_penalty,
        repeat_last_n: settings.repeat_last_n,
        frequency_penalty: settings.frequency_penalty,
        presence_penalty: settings.presence_penalty,
        chat_template: chat_template_from_dto(settings.chat_template),
        enable_thinking: settings.enable_thinking,
        vision_capable: settings.vision_capable,
        image_token_estimate: settings.image_token_estimate,
        mmproj_size_bytes: settings.mmproj_size_bytes,
    }
}

fn sampling_to_dto(sampling: &SamplingConfig) -> LocalInferenceSamplingConfig {
    match sampling {
        SamplingConfig::Greedy => LocalInferenceSamplingConfig::Greedy,
        SamplingConfig::Temperature {
            temperature,
            top_k,
            top_p,
            min_p,
            seed,
        } => LocalInferenceSamplingConfig::Temperature {
            temperature: *temperature,
            top_k: *top_k,
            top_p: *top_p,
            min_p: *min_p,
            seed: *seed,
        },
        SamplingConfig::MirostatV2 { tau, eta, seed } => LocalInferenceSamplingConfig::MirostatV2 {
            tau: *tau,
            eta: *eta,
            seed: *seed,
        },
    }
}

fn sampling_from_dto(sampling: LocalInferenceSamplingConfig) -> SamplingConfig {
    match sampling {
        LocalInferenceSamplingConfig::Greedy => SamplingConfig::Greedy,
        LocalInferenceSamplingConfig::Temperature {
            temperature,
            top_k,
            top_p,
            min_p,
            seed,
        } => SamplingConfig::Temperature {
            temperature,
            top_k,
            top_p,
            min_p,
            seed,
        },
        LocalInferenceSamplingConfig::MirostatV2 { tau, eta, seed } => {
            SamplingConfig::MirostatV2 { tau, eta, seed }
        }
    }
}

fn chat_template_to_dto(template: &ChatTemplate) -> LocalInferenceChatTemplate {
    match template {
        ChatTemplate::Embedded => LocalInferenceChatTemplate::Embedded,
        ChatTemplate::CustomInline { template } => LocalInferenceChatTemplate::CustomInline {
            template: template.clone(),
        },
    }
}

fn chat_template_from_dto(template: LocalInferenceChatTemplate) -> ChatTemplate {
    match template {
        LocalInferenceChatTemplate::Embedded => ChatTemplate::Embedded,
        LocalInferenceChatTemplate::CustomInline { template } => {
            ChatTemplate::CustomInline { template }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn download_request_preserves_backend_validation() {
        let request = serde_json::from_value(serde_json::json!({
            "spec": "test/repo:q4_k_m",
            "backendId": "unsupported",
            "variantId": "Q4_K_M"
        }))
        .unwrap();
        let error = download_model(request).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Unknown local inference backend 'unsupported'"
        );
    }

    #[test]
    fn settings_round_trip_preserves_defaults() {
        let settings = ModelSettings::default();
        let dto = model_settings_to_dto(&settings);
        let round_trip = model_settings_from_dto(dto);
        assert_eq!(round_trip.repeat_penalty, settings.repeat_penalty);
        assert_eq!(round_trip.repeat_last_n, settings.repeat_last_n);
        assert_eq!(round_trip.enable_thinking, settings.enable_thinking);
        assert_eq!(
            round_trip.image_token_estimate,
            settings.image_token_estimate
        );
    }
}
