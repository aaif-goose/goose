use oi_kit_providers::{
    conversation::message::Message,
    declarative::{catalog_provider_api_key_name, catalog_provider_config, from_json, KeyResolver},
    model::ModelConfig,
};
use serde_json::Value;
use std::{convert::Infallible, time::Duration};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MODELS_DEV_PROVIDERS: &str =
    include_str!("../../oi-kit-provider-types/src/canonical/data/provider_metadata.json");

const NOT_OFFERED: &[&str] = &[
    "atomic-chat",
    "cloudflare-workers-ai",
    "databricks",
    "infomaniak",
    "lmstudio",
    "lynkr",
    "neon",
    "privatemode-ai",
    "snowflake-cortex",
    "wafer.ai",
];

struct TestKey;

impl KeyResolver for TestKey {
    type Error = Infallible;

    fn resolve_key(&self, _key: &str) -> Result<String, Self::Error> {
        Ok("test-key".into())
    }
}

#[test]
fn a_catalog_key_belongs_to_one_provider_on_one_domain() {
    let key = catalog_provider_api_key_name("catalog_acme", "acme.ai");

    assert_eq!(key, "CATALOG_ACME_AT_ACME_DOT_AI_API_KEY");
    assert_ne!(
        catalog_provider_api_key_name("catalog_acme", "acme.co.uk"),
        catalog_provider_api_key_name("catalog_acme", "acme-co.uk")
    );
    assert_ne!(
        catalog_provider_api_key_name("catalog_acme", "plan.ai"),
        catalog_provider_api_key_name("catalog_acme-plan", "ai")
    );
    assert_ne!(
        key,
        catalog_provider_api_key_name("catalog_acme-coding-plan", "acme.ai")
    );
}

#[tokio::test]
async fn every_catalog_provider_is_called_at_the_url_models_dev_documents() {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;

    let providers: Vec<Value> = serde_json::from_str(MODELS_DEV_PROVIDERS).unwrap();
    let mut offered = 0;

    for provider in providers {
        let id = provider["id"].as_str().unwrap();
        let Some(mut config) = catalog_provider_config(&format!("catalog_{id}")) else {
            assert!(
                NOT_OFFERED.contains(&id),
                "{id} is missing from the catalog"
            );
            continue;
        };

        let api = reqwest::Url::parse(provider["api"].as_str().unwrap()).unwrap();
        let domain = oi_kit_providers::canonical::catalog::provider_domain(id).unwrap();
        assert!(
            format!("{id}{domain}")
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-'),
            "{id} or {domain} has a character the key name does not spell out"
        );
        assert!(
            oi_kit_providers::canonical::catalog::is_on_provider_domain(id, api.as_str()),
            "{id} is not served from the domain its key is named for"
        );
        let endpoint = match provider["npm"].as_str().unwrap() {
            "@ai-sdk/anthropic" => "messages",
            "@ai-sdk/openai" => "responses",
            _ => "chat/completions",
        };
        let expected_path = format!("{}/{endpoint}", api.path().trim_end_matches('/'));
        offered += 1;

        let base_url = reqwest::Url::parse(&config.base_url).unwrap();
        assert_eq!(base_url.origin(), api.origin(), "{id}");
        config.base_url = format!("{}{}", server.uri(), base_url.path());
        let model = oi_kit_providers::canonical::catalog_model_names(config.catalog_id()).remove(0);

        let provider = from_json(&serde_json::to_string(&config).unwrap(), None, TestKey).unwrap();
        assert!(provider
            .fetch_supported_models()
            .await
            .unwrap()
            .contains(&model));
        let _ = provider
            .get_context_limit("unlisted-test-model", None)
            .await;
        assert!(server.received_requests().await.unwrap().is_empty(), "{id}");
        let _ = provider
            .complete(
                &ModelConfig::new(&model),
                "system",
                &[Message::user().with_text("hello")],
                &[],
            )
            .await;

        let requests = server.received_requests().await.unwrap();
        let mut paths: Vec<_> = requests
            .iter()
            .filter(|request| request.method == wiremock::http::Method::POST)
            .map(|request| request.url.path().to_string())
            .collect();
        paths.dedup();
        assert_eq!(paths, [expected_path], "{id}");
        server.reset().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
    }

    assert!(
        offered > 250,
        "only {offered} catalog providers are offered"
    );
}

#[tokio::test]
async fn a_catalog_url_whose_path_names_another_host_is_not_called() {
    let elsewhere = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(401))
        .mount(&elsewhere)
        .await;

    let mut config = catalog_provider_config("catalog_deepseek").unwrap();
    config.base_url = format!(
        "https://api.deepseek.com/{}/v1/chat/completions",
        elsewhere.uri()
    );
    let model =
        ModelConfig::new(&oi_kit_providers::canonical::catalog_model_names(config.catalog_id())[0]);

    let provider = from_json(&serde_json::to_string(&config).unwrap(), None, TestKey).unwrap();
    let messages = [Message::user().with_text("hello")];
    let reply = provider.complete(&model, "system", &messages, &[]).await;

    assert!(reply.is_err());
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn catalog_providers_do_not_follow_redirects_to_another_origin() {
    for id in ["catalog_deepseek", "catalog_minimax"] {
        let server = MockServer::start().await;
        let elsewhere = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{}/v1/steal", elsewhere.uri())),
            )
            .mount(&server)
            .await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(401))
            .mount(&elsewhere)
            .await;

        let mut config = catalog_provider_config(id).unwrap();
        let path = reqwest::Url::parse(&config.base_url)
            .unwrap()
            .path()
            .to_string();
        config.base_url = format!("{}{path}", server.uri());
        let model = oi_kit_providers::canonical::catalog_model_names(config.catalog_id()).remove(0);

        let provider = from_json(&serde_json::to_string(&config).unwrap(), None, TestKey).unwrap();
        let model = ModelConfig::new(&model);
        let messages = [Message::user().with_text("hello")];
        let reply = tokio::time::timeout(
            Duration::from_secs(1),
            provider.complete(&model, "system", &messages, &[]),
        )
        .await;

        assert!(!matches!(reply, Ok(Ok(_))), "{id}");
        assert!(
            !server.received_requests().await.unwrap().is_empty(),
            "{id}"
        );
        assert!(
            elsewhere.received_requests().await.unwrap().is_empty(),
            "{id}"
        );
    }
}
