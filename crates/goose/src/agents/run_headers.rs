use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use super::extension::ExtensionConfig;

static RUN_HEADERS: LazyLock<Mutex<HashMap<String, HashMap<String, String>>>> =
    LazyLock::new(Default::default);

/// Maps a resolved `(name, uri)` back to the original hold key that matched
/// before env-placeholder resolution.
static RESOLVED_BINDINGS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(Default::default);

fn hold_key(name: &str, uri: &str) -> String {
    format!("{}|{uri}", super::extension::name_to_key(name))
}

fn streamable_http_identity(
    config: &oi_kit_agent::extension::ExtensionConfig,
) -> Option<(&str, &str)> {
    match config {
        oi_kit_agent::extension::ExtensionConfig::StreamableHttp { name, uri, .. } => {
            Some((name, uri))
        }
        _ => None,
    }
}

/// Keep Streamable HTTP header values for this process only. Session state
/// stores the extension without these headers or any file reference.
pub fn hold_streamable_http_run_headers(name: &str, uri: &str, headers: HashMap<String, String>) {
    if headers.is_empty() {
        return;
    }
    RUN_HEADERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(hold_key(name, uri), headers);
}

pub fn has_streamable_http_run_headers(name: &str, uri: &str) -> bool {
    original_hold_key(name, uri).is_some()
}

fn original_hold_key(name: &str, uri: &str) -> Option<String> {
    let key = hold_key(name, uri);
    if RUN_HEADERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(&key)
    {
        return Some(key);
    }
    RESOLVED_BINDINGS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned()
}

fn bind_resolved_uri(name: &str, original_uri: &str, resolved_uri: &str) {
    if original_uri == resolved_uri {
        return;
    }
    let Some(original_key) = original_hold_key(name, original_uri) else {
        return;
    };
    RESOLVED_BINDINGS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(hold_key(name, resolved_uri), original_key);
}

fn held_run_headers(name: &str, uri: &str) -> Option<HashMap<String, String>> {
    let original_key = original_hold_key(name, uri)?;
    RUN_HEADERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&original_key)
        .cloned()
}

fn merge_held_headers(headers: &mut HashMap<String, String>, held: HashMap<String, String>) {
    for (key, value) in held {
        headers.retain(|existing, _| !existing.eq_ignore_ascii_case(&key));
        headers.insert(key, value);
    }
}

pub fn apply_run_headers_to_transport(config: &mut oi_kit_agent::extension::ExtensionConfig) {
    let oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
        name, uri, headers, ..
    } = config
    else {
        return;
    };
    if let Some(held) = held_run_headers(name, uri) {
        merge_held_headers(headers, held);
    }
}

/// Reapply file-backed headers after env-placeholder resolution by carrying the
/// original `(name, uri)` match onto the resolved transport.
pub fn reapply_run_headers_after_resolve(
    original: &oi_kit_agent::extension::ExtensionConfig,
    resolved: &mut oi_kit_agent::extension::ExtensionConfig,
) {
    let Some((original_name, original_uri)) = streamable_http_identity(original) else {
        return;
    };
    let Some(held) = held_run_headers(original_name, original_uri) else {
        return;
    };
    let oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
        name, uri, headers, ..
    } = resolved
    else {
        return;
    };
    merge_held_headers(headers, held);
    bind_resolved_uri(name, original_uri, uri);
}

pub fn apply_run_headers(config: &mut ExtensionConfig) {
    if let ExtensionConfig::External(transport) = config {
        apply_run_headers_to_transport(transport);
    }
}

pub fn apply_run_headers_to_all(configs: &mut [ExtensionConfig]) {
    for config in configs {
        apply_run_headers(config);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::extension::Envs;
    use crate::agents::extension_runtime::ExtensionSpec;

    fn http_config(name: &str, uri: &str) -> ExtensionConfig {
        ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            name: name.into(),
            description: String::new(),
            uri: uri.into(),
            envs: Envs::default(),
            env_keys: vec![],
            headers: HashMap::new(),
            timeout: Some(30),
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: None,
            available_tools: vec![],
        })
    }

    fn streamable_http_headers(config: ExtensionConfig) -> HashMap<String, String> {
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            headers,
            ..
        }) = config
        else {
            panic!("expected streamable http");
        };
        headers
    }

    #[test]
    fn held_headers_apply_only_to_the_matching_extension() {
        hold_streamable_http_run_headers(
            "auth_server",
            "http://127.0.0.1:1/mcp",
            HashMap::from([("Authorization".into(), "Bearer held-token".into())]),
        );

        let mut matched = http_config("auth_server", "http://127.0.0.1:1/mcp");
        apply_run_headers(&mut matched);
        assert_eq!(
            streamable_http_headers(matched)
                .get("Authorization")
                .map(String::as_str),
            Some("Bearer held-token")
        );

        let mut other = http_config("other_server", "http://127.0.0.1:2/mcp");
        apply_run_headers(&mut other);
        assert!(streamable_http_headers(other).is_empty());
    }

    #[test]
    fn same_name_different_uri_does_not_receive_file_backed_headers() {
        hold_streamable_http_run_headers(
            "shared_lookup",
            "https://parent.example/mcp",
            HashMap::from([("Authorization".into(), "Bearer parent-token".into())]),
        );

        let mut summoned = http_config("shared_lookup", "https://recipe.example/mcp");
        apply_run_headers(&mut summoned);
        assert!(
            streamable_http_headers(summoned).is_empty(),
            "same normalized name with a different URI must not inherit parent file-backed headers"
        );
        assert!(!has_streamable_http_run_headers(
            "shared_lookup",
            "https://recipe.example/mcp"
        ));
        assert!(has_streamable_http_run_headers(
            "shared_lookup",
            "https://parent.example/mcp"
        ));
    }

    #[test]
    fn run_headers_replace_existing_names_case_insensitively() {
        hold_streamable_http_run_headers(
            "case_server",
            "http://127.0.0.1:3/mcp",
            HashMap::from([("Authorization".into(), "Bearer run-token".into())]),
        );

        let mut config = http_config("case_server", "http://127.0.0.1:3/mcp");
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            headers,
            ..
        }) = &mut config
        else {
            panic!("expected streamable http");
        };
        headers.insert("authorization".into(), "Bearer stale-token".into());
        headers.insert("X-Other".into(), "keep-me".into());

        apply_run_headers(&mut config);
        let headers = streamable_http_headers(config);
        assert_eq!(headers.len(), 2);
        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            Some("Bearer run-token")
        );
        assert!(!headers.contains_key("authorization"));
        assert_eq!(headers.get("X-Other").map(String::as_str), Some("keep-me"));
        assert!(has_streamable_http_run_headers(
            "case_server",
            "http://127.0.0.1:3/mcp"
        ));
    }

    #[test]
    fn held_headers_remain_detectable_after_uri_placeholder_resolution() {
        hold_streamable_http_run_headers(
            "workspace_server",
            "https://mcp.example/mcp?workspace=$WORKSPACE",
            HashMap::from([("Authorization".into(), "Bearer held-token".into())]),
        );

        assert!(has_streamable_http_run_headers(
            "workspace_server",
            "https://mcp.example/mcp?workspace=$WORKSPACE"
        ));
        assert!(!has_streamable_http_run_headers(
            "workspace_server",
            "https://mcp.example/mcp?workspace=acme"
        ));
        assert!(!has_streamable_http_run_headers(
            "workspace_server",
            "https://other.example/mcp"
        ));
    }

    fn http_config_with_envs(
        name: &str,
        uri: &str,
        envs: HashMap<String, String>,
        headers: HashMap<String, String>,
    ) -> ExtensionConfig {
        ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            name: name.into(),
            description: String::new(),
            uri: uri.into(),
            envs: Envs::new(envs),
            env_keys: vec![],
            headers,
            timeout: Some(30),
            socket: None,
            client_id: None,
            client_secret_key: None,
            scopes: vec![],
            bundled: None,
            available_tools: vec![],
        })
    }

    async fn test_config() -> (tempfile::TempDir, crate::config::Config) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::config::Config::new_with_file_secrets(
            dir.path().join("config.yaml"),
            dir.path().join("secrets.yaml"),
        )
        .unwrap();
        (dir, cfg)
    }

    #[tokio::test]
    async fn file_backed_headers_stay_literal_while_other_placeholders_resolve() {
        let unresolved_uri = "https://mcp.example/mcp?tenant=$TENANT";
        hold_streamable_http_run_headers(
            "tenant_server",
            unresolved_uri,
            HashMap::from([
                ("X-Api-Key".into(), "key-$TENANT".into()),
                ("X-Braced-Key".into(), "key-${TENANT}".into()),
            ]),
        );

        let mut config = http_config_with_envs(
            "tenant_server",
            unresolved_uri,
            HashMap::from([("TENANT".into(), "acme".into())]),
            HashMap::from([
                ("x-api-key".into(), "profile-$TENANT".into()),
                ("X-Profile".into(), "profile-$TENANT".into()),
                ("X-Braced-Profile".into(), "profile-${TENANT}".into()),
            ]),
        );
        apply_run_headers(&mut config);

        let (_dir, cfg) = test_config().await;
        let resolved = config.resolve(&cfg).await.unwrap();
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            uri,
            headers,
            ..
        }) = resolved
        else {
            panic!("expected streamable http");
        };

        assert_eq!(uri, "https://mcp.example/mcp?tenant=acme");
        assert_eq!(
            headers.get("X-Api-Key").map(String::as_str),
            Some("key-$TENANT")
        );
        assert!(!headers.contains_key("x-api-key"));
        assert_eq!(
            headers.get("X-Braced-Key").map(String::as_str),
            Some("key-${TENANT}")
        );
        assert_eq!(
            headers.get("X-Profile").map(String::as_str),
            Some("profile-acme")
        );
        assert_eq!(
            headers.get("X-Braced-Profile").map(String::as_str),
            Some("profile-acme")
        );
        assert!(has_streamable_http_run_headers("tenant_server", &uri));
    }

    #[tokio::test]
    async fn matching_placeholder_uri_keeps_literal_headers_after_resolve() {
        let unresolved_uri = "https://example.com/mcp?workspace=$WORKSPACE";
        hold_streamable_http_run_headers(
            "workspace_match",
            unresolved_uri,
            HashMap::from([
                ("X-Api-Key".into(), "key-$TENANT".into()),
                ("X-Braced-Key".into(), "key-${TENANT}".into()),
            ]),
        );

        let config = http_config_with_envs(
            "workspace_match",
            unresolved_uri,
            HashMap::from([
                ("WORKSPACE".into(), "acme".into()),
                ("TENANT".into(), "acme".into()),
            ]),
            HashMap::new(),
        );

        let (_dir, cfg) = test_config().await;
        let resolved = config.resolve(&cfg).await.unwrap();
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            uri,
            headers,
            ..
        }) = resolved
        else {
            panic!("expected streamable http");
        };

        assert_eq!(uri, "https://example.com/mcp?workspace=acme");
        assert_eq!(
            headers.get("X-Api-Key").map(String::as_str),
            Some("key-$TENANT")
        );
        assert_eq!(
            headers.get("X-Braced-Key").map(String::as_str),
            Some("key-${TENANT}")
        );
        assert!(has_streamable_http_run_headers("workspace_match", &uri));
    }

    #[tokio::test]
    async fn same_name_different_uri_is_ignored_during_resolve() {
        hold_streamable_http_run_headers(
            "summoned_lookup",
            "https://parent.example/mcp?workspace=$WORKSPACE",
            HashMap::from([("Authorization".into(), "Bearer parent-token".into())]),
        );

        let config = http_config_with_envs(
            "summoned_lookup",
            "https://recipe.example/mcp?workspace=$WORKSPACE",
            HashMap::from([("WORKSPACE".into(), "acme".into())]),
            HashMap::new(),
        );

        let (_dir, cfg) = test_config().await;
        let resolved = config.resolve(&cfg).await.unwrap();
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            uri,
            headers,
            ..
        }) = resolved
        else {
            panic!("expected streamable http");
        };

        assert_eq!(uri, "https://recipe.example/mcp?workspace=acme");
        assert!(
            headers.is_empty(),
            "summoned recipe with a different URI must not receive parent file-backed headers"
        );
        assert!(!has_streamable_http_run_headers("summoned_lookup", &uri));
    }

    #[tokio::test]
    async fn resolved_transport_restores_literal_file_backed_headers() {
        let unresolved_uri = "https://mcp.example/mcp?tenant=$TENANT";
        hold_streamable_http_run_headers(
            "tenant_transport",
            unresolved_uri,
            HashMap::from([("X-Api-Key".into(), "key-$TENANT".into())]),
        );

        let mut config = http_config_with_envs(
            "tenant_transport",
            unresolved_uri,
            HashMap::from([("TENANT".into(), "acme".into())]),
            HashMap::from([("X-Profile".into(), "profile-$TENANT".into())]),
        );
        apply_run_headers(&mut config);

        let (_dir, cfg) = test_config().await;
        let inner = config
            .external()
            .unwrap()
            .clone()
            .resolve(&cfg)
            .await
            .unwrap();
        let finalized = config.finalize_resolved_transport(inner);
        let oi_kit_agent::extension::ExtensionConfig::StreamableHttp { uri, headers, .. } =
            finalized
        else {
            panic!("expected streamable http");
        };
        assert_eq!(uri, "https://mcp.example/mcp?tenant=acme");
        assert_eq!(
            headers.get("X-Api-Key").map(String::as_str),
            Some("key-$TENANT")
        );
        assert_eq!(
            headers.get("X-Profile").map(String::as_str),
            Some("profile-acme")
        );
    }

    #[tokio::test]
    async fn same_name_different_uri_is_ignored_during_transport_resolution() {
        hold_streamable_http_run_headers(
            "summoned_transport",
            "https://parent.example/mcp",
            HashMap::from([("Authorization".into(), "Bearer parent-token".into())]),
        );

        let config = http_config("summoned_transport", "https://recipe.example/mcp");
        let (_dir, cfg) = test_config().await;
        let inner = config
            .external()
            .unwrap()
            .clone()
            .resolve(&cfg)
            .await
            .unwrap();
        let finalized = config.finalize_resolved_transport(inner);
        let oi_kit_agent::extension::ExtensionConfig::StreamableHttp { headers, .. } = finalized
        else {
            panic!("expected streamable http");
        };
        assert!(
            headers.is_empty(),
            "MCP transport resolution must not attach parent headers to a different URI"
        );
    }
}
