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
        headers.extend(held);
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
}
