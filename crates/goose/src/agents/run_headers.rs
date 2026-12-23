use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use super::extension::ExtensionConfig;

static RUN_HEADERS: LazyLock<Mutex<HashMap<String, HashMap<String, String>>>> =
    LazyLock::new(Default::default);

fn hold_key(name: &str, uri: &str) -> String {
    format!("{}|{uri}", super::extension::name_to_key(name))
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
    RUN_HEADERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(&hold_key(name, uri))
}

/// True when this process holds file-backed headers for the extension name,
/// even if the URI later changed through env-placeholder resolution.
pub fn has_streamable_http_run_headers_for_name(name: &str) -> bool {
    let prefix = format!("{}|", super::extension::name_to_key(name));
    RUN_HEADERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .keys()
        .any(|held| held.starts_with(&prefix))
}

fn held_run_headers(name: &str, uri: &str) -> Option<HashMap<String, String>> {
    let held = RUN_HEADERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(headers) = held.get(&hold_key(name, uri)) {
        return Some(headers.clone());
    }
    // After env-placeholder resolution the URI may no longer match the hold key.
    let prefix = format!("{}|", super::extension::name_to_key(name));
    let mut matched = None;
    for (key, headers) in held.iter() {
        if key.starts_with(&prefix) {
            if matched.is_some() {
                return None;
            }
            matched = Some(headers.clone());
        }
    }
    matched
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

    #[test]
    fn held_headers_apply_only_to_the_matching_extension() {
        hold_streamable_http_run_headers(
            "auth_server",
            "http://127.0.0.1:1/mcp",
            HashMap::from([("Authorization".into(), "Bearer held-token".into())]),
        );

        let mut matched = http_config("auth_server", "http://127.0.0.1:1/mcp");
        apply_run_headers(&mut matched);
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            headers,
            ..
        }) = matched
        else {
            panic!("expected streamable http");
        };
        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            Some("Bearer held-token")
        );

        let mut other = http_config("other_server", "http://127.0.0.1:2/mcp");
        apply_run_headers(&mut other);
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            headers,
            ..
        }) = other
        else {
            panic!("expected streamable http");
        };
        assert!(headers.is_empty());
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
        let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
            headers,
            ..
        }) = config
        else {
            panic!("expected streamable http");
        };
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
        assert!(has_streamable_http_run_headers_for_name("workspace_server"));
        assert!(!has_streamable_http_run_headers_for_name("other_server"));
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

        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::config::Config::new_with_file_secrets(
            dir.path().join("config.yaml"),
            dir.path().join("secrets.yaml"),
        )
        .unwrap();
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
    }

    #[tokio::test]
    async fn resolved_transport_restores_literal_file_backed_headers() {
        use crate::agents::extension_runtime::ExtensionSpec;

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

        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::config::Config::new_with_file_secrets(
            dir.path().join("config.yaml"),
            dir.path().join("secrets.yaml"),
        )
        .unwrap();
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
}
