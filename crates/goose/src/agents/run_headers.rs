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

pub fn apply_run_headers(config: &mut ExtensionConfig) {
    let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::StreamableHttp {
        name,
        uri,
        headers,
        ..
    }) = config
    else {
        return;
    };
    let held = RUN_HEADERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&hold_key(name, uri))
        .cloned();
    if let Some(held) = held {
        for (key, value) in held {
            headers.retain(|existing, _| !existing.eq_ignore_ascii_case(&key));
            headers.insert(key, value);
        }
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
}
