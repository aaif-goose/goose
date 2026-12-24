use crate::config::{Config, ConfigError};
use anyhow::{Context, Result};
use oi_kit_providers::canonical::load_local_catalog;
use std::path::PathBuf;

#[cfg(feature = "online-model-meta")]
use crate::config::paths::Paths;
#[cfg(feature = "online-model-meta")]
use futures::future::{BoxFuture, FutureExt, Shared};
#[cfg(feature = "online-model-meta")]
use oi_kit_providers::canonical::{fetch_remote_catalog, load_cached_catalog};
#[cfg(feature = "online-model-meta")]
use std::sync::OnceLock;

const CATALOG_PATH_KEY: &str = "GOOSE_MODEL_CATALOG_PATH";
#[cfg(feature = "online-model-meta")]
const CATALOG_URL: &str = "https://models.dev/api.json";

#[cfg(feature = "online-model-meta")]
static DOWNLOAD: OnceLock<Shared<BoxFuture<'static, ()>>> = OnceLock::new();

pub fn initialize() -> Result<()> {
    match Config::global().get_param::<PathBuf>(CATALOG_PATH_KEY) {
        Ok(path) => {
            return load_local_catalog(&path).with_context(|| {
                format!("Fix or remove {CATALOG_PATH_KEY} in your environment or config.yaml")
            });
        }
        Err(ConfigError::NotFound(_)) => {}
        Err(error) => return Err(error).context(format!("Reading {CATALOG_PATH_KEY}")),
    }

    #[cfg(feature = "online-model-meta")]
    start_remote_refresh();
    Ok(())
}

#[cfg(feature = "online-model-meta")]
fn start_remote_refresh() {
    let cache_dir = Paths::in_data_dir("model_catalog");
    if let Err(error) = load_cached_catalog(&cache_dir) {
        tracing::warn!(%error, "ignoring invalid cached model catalog");
    }

    let download = tokio::spawn(async move {
        if let Err(error) = refresh(cache_dir).await {
            tracing::warn!(%error, "failed to refresh remote model catalog");
        }
    });
    let _ = DOWNLOAD.set(download.map(|_| ()).boxed().shared());
}

#[cfg(feature = "online-model-meta")]
pub async fn wait_for_download() {
    if let Some(download) = DOWNLOAD.get() {
        download.clone().await;
    }
}

#[cfg(feature = "online-model-meta")]
async fn refresh(cache_dir: PathBuf) -> Result<()> {
    let Some(catalog) = fetch_remote_catalog(CATALOG_URL, &cache_dir).await? else {
        return Ok(());
    };
    // Parsing the catalog is slow enough to stall the runtime's timers. Only
    // this step goes to the blocking pool, so shutting the runtime down still
    // cancels the download instead of waiting for it.
    tokio::task::spawn_blocking(move || catalog.install(&cache_dir)).await?
}
