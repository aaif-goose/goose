use super::download_manager::{get_download_manager, DownloadProgress, DownloadStatus};
use super::hf_models::{
    self, model_id_from_repo, resolve_local_model_selection, resolve_local_model_spec,
};
use anyhow::Result;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::watch;

static DOWNLOAD_CANCELLATIONS: OnceLock<Mutex<HashMap<String, Arc<watch::Sender<bool>>>>> =
    OnceLock::new();

/// Start a download or return the ID of an existing download for the same model.
pub async fn download_model(
    spec: String,
    backend_id: Option<String>,
    variant_id: Option<String>,
) -> Result<String> {
    let model_id = match backend_id.as_deref() {
        Some(backend) => hf_models::selected_model_id(&spec, backend)?,
        None => local_model_id(&spec).await?,
    };
    let download_id = format!("{}-model", model_id);
    let download_reserved = get_download_manager().reserve_download(DownloadProgress {
        model_id: download_id.clone(),
        status: DownloadStatus::Downloading,
        bytes_downloaded: 0,
        total_bytes: 0,
        progress_percent: 0.0,
        speed_bps: None,
        eta_seconds: None,
        error: None,
        task_exited: false,
    })?;
    if !download_reserved {
        return Ok(model_id);
    }

    let model_id_for_task = model_id.clone();
    let cancellation = register_download_cancellation(&download_id);
    let mut cancellation_rx = cancellation.subscribe();
    tokio::spawn(async move {
        let resolve = async {
            if let Some(backend) = backend_id {
                resolve_local_model_selection(&model_id_for_task, &backend, variant_id.as_deref())
                    .await
            } else {
                resolve_local_model_spec(&spec).await
            }
        };
        tokio::pin!(resolve);

        tokio::select! {
            biased;
            _ = cancellation_rx.changed() => {}
            resolved = &mut resolve => {
                if let Err(error) = resolved {
                    mark_download_failed(&model_id_for_task, error);
                }
            }
        }

        unregister_download_cancellation(&download_id, &cancellation);
        mark_download_task_exited(&model_id_for_task);
    });

    Ok(model_id)
}

pub fn cancel_download(model_id: &str) -> Result<()> {
    let download_id = format!("{}-model", model_id);
    get_download_manager().cancel_download(&download_id)?;
    if let Some(cancellation) = download_cancellations()
        .lock()
        .expect("download cancellation lock poisoned")
        .get(&download_id)
        .cloned()
    {
        cancellation.send_replace(true);
    }
    Ok(())
}

async fn local_model_id(spec: &str) -> Result<String> {
    if let Ok((repo_id, quantization)) = hf_models::parse_model_spec(spec) {
        return Ok(model_id_from_repo(
            &repo_id,
            &hf_models::canonicalize_quantization(&quantization),
        ));
    }

    let variants = hf_models::get_repo_local_variants(spec).await?;
    let has_gguf = variants.iter().any(|variant| variant.format == "gguf");
    let mlx_variants: Vec<_> = variants
        .iter()
        .filter(|variant| variant.format == "mlx-safetensors")
        .collect();
    if mlx_variants.len() == 1 && !has_gguf {
        Ok(spec.to_owned())
    } else {
        anyhow::bail!(
            "Model spec '{}' is ambiguous; choose one of: {}",
            spec,
            variants
                .iter()
                .map(|variant| variant.download_id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn mark_download_failed(model_id: &str, error: impl std::fmt::Display) {
    let manager = get_download_manager();
    let download_id = format!("{}-model", model_id);
    if manager.get_progress(&download_id).is_none() {
        manager.set_progress(DownloadProgress {
            model_id: download_id.clone(),
            status: DownloadStatus::Failed,
            bytes_downloaded: 0,
            total_bytes: 0,
            progress_percent: 0.0,
            speed_bps: None,
            eta_seconds: None,
            error: Some(error.to_string()),
            task_exited: true,
        });
        return;
    }

    manager.update_progress(&download_id, |progress| {
        if progress.status != DownloadStatus::Cancelled {
            progress.status = DownloadStatus::Failed;
            progress.error = Some(error.to_string());
        }
        progress.task_exited = true;
    });
}

fn download_cancellations() -> &'static Mutex<HashMap<String, Arc<watch::Sender<bool>>>> {
    DOWNLOAD_CANCELLATIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn register_download_cancellation(download_id: &str) -> Arc<watch::Sender<bool>> {
    let (sender, _) = watch::channel(false);
    let sender = Arc::new(sender);
    download_cancellations()
        .lock()
        .expect("download cancellation lock poisoned")
        .insert(download_id.to_string(), sender.clone());
    sender
}

fn unregister_download_cancellation(download_id: &str, cancellation: &Arc<watch::Sender<bool>>) {
    let mut cancellations = download_cancellations()
        .lock()
        .expect("download cancellation lock poisoned");
    if cancellations
        .get(download_id)
        .is_some_and(|current| Arc::ptr_eq(current, cancellation))
    {
        cancellations.remove(download_id);
    }
}

fn mark_download_task_exited(model_id: &str) {
    get_download_manager().update_progress(&format!("{}-model", model_id), |progress| {
        progress.task_exited = true;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn download_id_normalizes_quantization() {
        assert_eq!(
            local_model_id("test/repo:q4_k_m").await.unwrap(),
            "test/repo:Q4_K_M"
        );
    }
}
