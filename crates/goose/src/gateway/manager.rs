use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use crate::agents::StateMachineServices;
use crate::config::Config;

use super::handler::GatewayHandler;
use super::pairing::PairingStore;
use super::{Gateway, GatewayConfig, PairingState, PlatformUser};

const GATEWAY_CONFIGS_KEY: &str = "gateway_configs";

fn secret_key_for(gateway_type: &str) -> String {
    format!("gateway_platform_config_{}", gateway_type)
}

/// Serialized form stored in goose config (no secrets).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedGatewayEntry {
    gateway_type: String,
    max_sessions: usize,
    #[serde(default)]
    allowed_user_ids: Option<Vec<String>>,
}

/// Extract the operator allowlist from a platform_config value, if present.
fn allowed_user_ids_from_platform_config(
    platform_config: &serde_json::Value,
) -> Option<Vec<String>> {
    platform_config
        .get("allowed_user_ids")
        .and_then(|v| v.as_array())
        .map(|ids| {
            ids.iter()
                .filter_map(|id| {
                    id.as_str()
                        .map(ToOwned::to_owned)
                        .or_else(|| id.as_u64().map(|n| n.to_string()))
                })
                .collect()
        })
        .filter(|ids: &Vec<String>| !ids.is_empty())
}

/// Operator allowlist saved for a gateway type, if any.
pub fn saved_allowed_user_ids(gateway_type: &str) -> Option<Vec<String>> {
    let entries: Vec<SavedGatewayEntry> = match Config::global().get_param(GATEWAY_CONFIGS_KEY) {
        Ok(entries) => entries,
        Err(_) => return None,
    };
    entries
        .into_iter()
        .find(|entry| entry.gateway_type == gateway_type)
        .and_then(|entry| entry.allowed_user_ids)
}

#[allow(dead_code)]
pub struct GatewayInstance {
    pub config: GatewayConfig,
    pub gateway: Arc<dyn Gateway>,
    pub cancel: CancellationToken,
    pub handle: tokio::task::JoinHandle<()>,
    handler: GatewayHandler,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedUserInfo {
    pub platform: String,
    pub user_id: String,
    pub display_name: Option<String>,
    pub session_id: String,
    pub paired_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayStatus {
    pub gateway_type: String,
    pub running: bool,
    pub configured: bool,
    pub paired_users: Vec<PairedUserInfo>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub info: HashMap<String, String>,
}

pub struct GatewayManager {
    gateways: RwLock<HashMap<String, GatewayInstance>>,
    pairing_store: Arc<PairingStore>,
    services: Arc<StateMachineServices>,
}

impl GatewayManager {
    pub fn new(services: Arc<StateMachineServices>) -> anyhow::Result<Self> {
        let pairing_store = Arc::new(PairingStore::new()?);

        Ok(Self {
            gateways: RwLock::new(HashMap::new()),
            pairing_store,
            services,
        })
    }

    #[allow(dead_code)]
    pub fn pairing_store(&self) -> &Arc<PairingStore> {
        &self.pairing_store
    }

    /// Load saved gateway configs and start them. Called once at server startup.
    pub async fn check_auto_start(&self) {
        let configs = match Self::load_saved_configs() {
            Ok(configs) => configs,
            Err(e) => {
                tracing::warn!(error = %e, "failed to load saved gateway configs");
                return;
            }
        };

        for mut config in configs {
            let gateway = match super::create_gateway(&mut config) {
                Ok(gw) => gw,
                Err(e) => {
                    tracing::error!(
                        gateway = %config.gateway_type,
                        error = %e,
                        "failed to create saved gateway"
                    );
                    continue;
                }
            };

            if let Err(e) = self.start_gateway_internal(config.clone(), gateway).await {
                tracing::error!(
                    gateway = %config.gateway_type,
                    error = %e,
                    "failed to auto-start gateway"
                );
            } else {
                tracing::info!(gateway = %config.gateway_type, "gateway auto-started");
            }
        }
    }

    /// Start a gateway and persist its config for auto-start on next launch.
    pub async fn start_gateway(
        &self,
        config: GatewayConfig,
        gateway: Arc<dyn Gateway>,
    ) -> anyhow::Result<()> {
        self.start_gateway_internal(config.clone(), gateway).await?;
        Self::save_config(Config::global(), &config)?;
        Ok(())
    }

    /// Stop a gateway while preserving pairings so it can be restarted.
    pub async fn stop_gateway(&self, gateway_type: &str) -> anyhow::Result<()> {
        let instance = self
            .gateways
            .write()
            .await
            .remove(gateway_type)
            .ok_or_else(|| anyhow::anyhow!("Gateway '{}' is not running", gateway_type))?;

        instance.handler.deny_pending_confirmations().await;
        instance.cancel.cancel();
        let _ = instance.handle.await;

        tracing::info!(gateway = %gateway_type, "gateway stopped");
        Ok(())
    }

    /// Stop a gateway (if running), clear pairings, and remove its saved config entirely.
    pub async fn remove_gateway(&self, gateway_type: &str) -> anyhow::Result<()> {
        // Stop if running (ignore error if not running).
        if let Some(instance) = self.gateways.write().await.remove(gateway_type) {
            instance.handler.deny_pending_confirmations().await;
            instance.cancel.cancel();
            let _ = instance.handle.await;
        }

        if let Err(e) = self
            .pairing_store
            .remove_all_for_platform(gateway_type)
            .await
        {
            tracing::warn!(gateway = %gateway_type, error = %e, "failed to clear pairings on remove");
        }

        Self::remove_saved_config(Config::global(), gateway_type);
        tracing::info!(gateway = %gateway_type, "gateway removed");
        Ok(())
    }

    /// Restart a stopped gateway using its saved config.
    pub async fn restart_gateway(&self, gateway_type: &str) -> anyhow::Result<()> {
        if self.gateways.read().await.contains_key(gateway_type) {
            anyhow::bail!("Gateway '{}' is already running", gateway_type);
        }

        let configs = Self::load_saved_configs()?;
        let mut config = configs
            .into_iter()
            .find(|c| c.gateway_type == gateway_type)
            .ok_or_else(|| anyhow::anyhow!("No saved config for gateway '{}'", gateway_type))?;

        let gateway = super::create_gateway(&mut config)?;
        self.start_gateway_internal(config, gateway).await?;
        tracing::info!(gateway = %gateway_type, "gateway restarted");
        Ok(())
    }

    async fn start_gateway_internal(
        &self,
        config: GatewayConfig,
        gateway: Arc<dyn Gateway>,
    ) -> anyhow::Result<()> {
        let gw_type = config.gateway_type.clone();

        if self.gateways.read().await.contains_key(&gw_type) {
            anyhow::bail!("Gateway '{}' is already running", gw_type);
        }

        gateway.validate_config().await?;

        let cancel = CancellationToken::new();
        let handler = GatewayHandler::new(
            self.services.clone(),
            self.pairing_store.clone(),
            gateway.clone(),
            config.clone(),
        );
        let handler_for_task = handler.clone();

        let gateway_clone = gateway.clone();
        let cancel_clone = cancel.clone();
        let gateway_type_for_task = gw_type.clone();

        let handle = tokio::spawn(async move {
            if let Err(e) = gateway_clone.start(handler_for_task, cancel_clone).await {
                tracing::error!(gateway = %gateway_type_for_task, error = %e, "gateway stopped with error");
            }
        });

        let instance = GatewayInstance {
            config,
            gateway,
            cancel,
            handle,
            handler,
        };

        self.gateways.write().await.insert(gw_type, instance);
        Ok(())
    }

    #[allow(dead_code)]
    pub async fn stop_all(&self) {
        let instances: Vec<(String, GatewayInstance)> =
            self.gateways.write().await.drain().collect();
        for (gateway_type, instance) in instances {
            instance.handler.deny_pending_confirmations().await;
            instance.cancel.cancel();
            let _ = instance.handle.await;
            tracing::info!(gateway = %gateway_type, "gateway stopped");
        }
    }

    #[allow(dead_code)]
    pub async fn is_running(&self, gateway_type: &str) -> bool {
        self.gateways.read().await.contains_key(gateway_type)
    }

    #[allow(dead_code)]
    pub async fn list_running(&self) -> Vec<String> {
        self.gateways.read().await.keys().cloned().collect()
    }

    pub async fn status(&self) -> Vec<GatewayStatus> {
        let running = self.gateways.read().await;
        let mut statuses = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for (gw_type, instance) in running.iter() {
            seen.insert(gw_type.clone());
            let paired_users = self
                .pairing_store
                .list_paired_users(gw_type)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|(user, session_id, paired_at)| PairedUserInfo {
                    platform: user.platform,
                    user_id: user.user_id,
                    display_name: user.display_name,
                    session_id,
                    paired_at,
                })
                .collect();

            statuses.push(GatewayStatus {
                gateway_type: gw_type.clone(),
                running: true,
                configured: true,
                paired_users,
                info: instance.gateway.info(),
            });
        }

        // Include configured-but-stopped gateways.
        if let Ok(saved) = Self::load_saved_configs() {
            for config in saved {
                if seen.contains(&config.gateway_type) {
                    continue;
                }
                statuses.push(GatewayStatus {
                    gateway_type: config.gateway_type,
                    running: false,
                    configured: true,
                    paired_users: Vec::new(),
                    info: HashMap::new(),
                });
            }
        }

        statuses.sort_by(|a, b| a.gateway_type.cmp(&b.gateway_type));
        statuses
    }

    pub async fn unpair_user(&self, platform: &str, user_id: &str) -> anyhow::Result<bool> {
        let user = PlatformUser {
            platform: platform.to_string(),
            user_id: user_id.to_string(),
            display_name: None,
        };
        let state = self.pairing_store.get(&user).await?;
        if matches!(state, PairingState::Paired { .. }) {
            self.pairing_store.remove(&user).await?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub async fn generate_pairing_code(&self, gateway_type: &str) -> anyhow::Result<(String, i64)> {
        let code = PairingStore::generate_code();
        let expires_at = chrono::Utc::now().timestamp() + 300;
        self.pairing_store
            .store_pending_code(&code, gateway_type, expires_at)
            .await?;
        Ok((code, expires_at))
    }

    // --- Config persistence ---

    fn load_saved_configs() -> anyhow::Result<Vec<GatewayConfig>> {
        let config = Config::global();

        let entries: Vec<SavedGatewayEntry> = match config.get_param(GATEWAY_CONFIGS_KEY) {
            Ok(entries) => entries,
            Err(_) => return Ok(Vec::new()),
        };

        let mut configs = Vec::new();
        for entry in entries {
            let platform_config: serde_json::Value =
                match config.get_secret(&secret_key_for(&entry.gateway_type)) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!(
                            gateway = %entry.gateway_type,
                            error = %e,
                            "skipping gateway with missing platform config secret"
                        );
                        continue;
                    }
                };

            let mut platform_config = platform_config;
            if let Some(ids) = &entry.allowed_user_ids {
                platform_config["allowed_user_ids"] = serde_json::json!(ids);
            }

            configs.push(GatewayConfig {
                gateway_type: entry.gateway_type,
                platform_config,
                max_sessions: entry.max_sessions,
            });
        }

        Ok(configs)
    }

    fn save_config(config: &Config, gw_config: &GatewayConfig) -> anyhow::Result<()> {
        // Save platform_config (contains secrets like bot tokens) to the secret store.
        config
            .set_secret(
                &secret_key_for(&gw_config.gateway_type),
                &gw_config.platform_config,
            )
            .map_err(|e| anyhow::anyhow!("failed to save gateway secret: {}", e))?;

        Self::update_saved_configs(config, |entries| {
            entries.retain(|entry| entry.gateway_type != gw_config.gateway_type);
            entries.push(SavedGatewayEntry {
                gateway_type: gw_config.gateway_type.clone(),
                max_sessions: gw_config.max_sessions,
                allowed_user_ids: allowed_user_ids_from_platform_config(&gw_config.platform_config),
            });
        })
        .map_err(|e| anyhow::anyhow!("failed to save gateway config: {}", e))
    }

    fn remove_saved_config(config: &Config, gateway_type: &str) {
        // Remove the secret.
        if let Err(e) = config.delete_secret(&secret_key_for(gateway_type)) {
            tracing::warn!(error = %e, "failed to remove gateway secret");
        }

        if let Err(e) = Self::update_saved_configs(config, |entries| {
            entries.retain(|entry| entry.gateway_type != gateway_type);
        }) {
            tracing::warn!(error = %e, "failed to update gateway config list");
        }
    }

    fn update_saved_configs(
        config: &Config,
        update: impl FnOnce(&mut Vec<SavedGatewayEntry>),
    ) -> anyhow::Result<()> {
        config.update_write_config(|values| {
            let mut entries = config.param_for_update(values, GATEWAY_CONFIGS_KEY);
            update(&mut entries);
            values.insert(GATEWAY_CONFIGS_KEY.into(), serde_yaml::to_value(entries)?);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn independent_gateway_saves_preserve_both_types() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let open_config = || {
            Config::new_with_file_secrets(
                directory.path().join("config.yaml"),
                directory.path().join("secrets.yaml"),
            )
        };
        let first_config = open_config()?;
        let second_config = open_config()?;
        let gateway = |gateway_type: &str, max_sessions| GatewayConfig {
            gateway_type: gateway_type.to_string(),
            platform_config: serde_json::json!({"token": format!("test-{gateway_type}")}),
            max_sessions,
        };
        let start = Barrier::new(2);
        std::thread::scope(|scope| -> anyhow::Result<()> {
            let second = scope.spawn(|| {
                start.wait();
                GatewayManager::save_config(&second_config, &gateway("matrix", 2))
            });
            start.wait();
            let first = GatewayManager::save_config(&first_config, &gateway("telegram", 1));
            second.join().unwrap()?;
            first
        })?;

        let reopened = open_config()?;
        let mut saved: Vec<SavedGatewayEntry> = reopened.get_param(GATEWAY_CONFIGS_KEY)?;
        saved.sort_by(|left, right| left.gateway_type.cmp(&right.gateway_type));
        assert_eq!(
            saved
                .iter()
                .map(|entry| (entry.gateway_type.as_str(), entry.max_sessions))
                .collect::<Vec<_>>(),
            [("matrix", 2), ("telegram", 1)]
        );

        GatewayManager::remove_saved_config(&first_config, "telegram");
        let remaining: Vec<SavedGatewayEntry> = reopened.get_param(GATEWAY_CONFIGS_KEY)?;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].gateway_type, "matrix");
        Ok(())
    }
}
