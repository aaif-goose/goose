use anyhow::Result;
use goose::agents::{StateMachineServices, StateMachineServicesConfig};
use goose::config::{paths::Paths, Config};
use goose::gateway::manager::GatewayManager;
use serde_json::json;

#[tokio::test]
async fn unpair_rejects_environment_managed_pairings() -> Result<()> {
    let root = tempfile::tempdir()?;
    let root_path = root.path().to_str().unwrap();
    let pairing = |session_id: &str| {
        json!([{
            "platform": "telegram",
            "user_id": "test-user",
            "state": { "state": "paired", "session_id": session_id, "paired_at": 1 },
        }])
    };
    let override_value = pairing("env-session").to_string();
    let (manager, config_path) = {
        let _env = env_lock::lock_env([
            ("GOOSE_PATH_ROOT", Some(root_path)),
            ("GOOSE_DISABLE_KEYRING", Some("1")),
            ("GATEWAY_PAIRINGS", Some(override_value.as_str())),
        ]);
        let config_path = Paths::config_dir().join("config.yaml");
        Config::global().set_param("gateway_pairings", pairing("saved-session"))?;
        let saved = std::fs::read_to_string(&config_path)?;
        let manager = GatewayManager::new(StateMachineServices::with_config(
            StateMachineServicesConfig::cli(),
        ))?;

        let error = manager
            .unpair_user("telegram", "test-user")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("GATEWAY_PAIRINGS"));
        assert_eq!(std::fs::read_to_string(&config_path)?, saved);
        let pairings = manager
            .pairing_store()
            .list_paired_users("telegram")
            .await?;
        assert_eq!(pairings.len(), 1);
        assert_eq!(pairings[0].1, "env-session");
        (manager, config_path)
    };

    let _env = env_lock::lock_env([
        ("GOOSE_PATH_ROOT", Some(root_path)),
        ("GOOSE_DISABLE_KEYRING", Some("1")),
        ("GATEWAY_PAIRINGS", None),
    ]);
    assert!(manager.unpair_user("telegram", "test-user").await?);
    let saved: serde_yaml::Value = serde_yaml::from_str(&std::fs::read_to_string(config_path)?)?;
    assert!(saved["gateway_pairings"].as_sequence().unwrap().is_empty());
    Ok(())
}
