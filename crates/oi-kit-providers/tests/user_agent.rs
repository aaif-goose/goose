//! Isolated in its own test binary: the User-Agent is process-wide and can
//! be set only once.

use std::sync::Once;

use oi_kit_providers::api_client::{set_user_agent, ApiClient, AuthMethod};
use reqwest::header::{HeaderMap, HeaderValue, USER_AGENT};
use wiremock::matchers::header;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer) -> ApiClient {
    static SET_USER_AGENT: Once = Once::new();
    SET_USER_AGENT.call_once(|| set_user_agent(HeaderValue::from_static("goose/1.2.3")).unwrap());
    ApiClient::new_with_tls(server.uri(), AuthMethod::NoAuth, None).unwrap()
}

async fn assert_sends_user_agent(client: ApiClient, server: &MockServer, expected: &str) {
    Mock::given(header("user-agent", expected))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(server)
        .await;
    let response = client.response_get("models").await.unwrap();
    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn sends_the_configured_user_agent() {
    let server = MockServer::start().await;
    assert_sends_user_agent(client(&server), &server, "goose/1.2.3").await;
}

#[tokio::test]
async fn provider_user_agent_takes_precedence() {
    let server = MockServer::start().await;
    let client = client(&server).with_header("User-Agent", "goose").unwrap();
    assert_sends_user_agent(client, &server, "goose").await;
}

#[tokio::test]
async fn custom_user_agent_header_takes_precedence() {
    let server = MockServer::start().await;
    let custom_headers = HeaderMap::from_iter([(USER_AGENT, HeaderValue::from_static("my-app"))]);
    let client = client(&server).with_headers(custom_headers).unwrap();
    assert_sends_user_agent(client, &server, "my-app").await;
}
