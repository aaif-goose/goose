//! Isolated in its own test binary: `set_user_agent` sets a process-wide value
//! that every provider client built in the same process picks up.

use oi_kit_providers::api_client::{set_user_agent, ApiClient, AuthMethod};
use reqwest::header::{HeaderMap, HeaderValue};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const GOOSE_USER_AGENT: &str = "goose/1.2.3";

async fn server_expecting(user_agent: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("user-agent", user_agent))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    server
}

fn client(server: &MockServer) -> ApiClient {
    set_user_agent(HeaderValue::from_static(GOOSE_USER_AGENT));
    ApiClient::new_with_tls(server.uri(), AuthMethod::NoAuth, None).unwrap()
}

#[tokio::test]
async fn provider_requests_send_the_configured_user_agent() {
    let server = server_expecting(GOOSE_USER_AGENT).await;

    let response = client(&server).response_get("models").await.unwrap();

    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn a_user_agent_header_on_the_client_replaces_the_default() {
    let server = server_expecting("custom-agent").await;

    let response = client(&server)
        .with_header("User-Agent", "custom-agent")
        .unwrap()
        .response_get("models")
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn other_custom_headers_keep_the_default_user_agent() {
    let server = server_expecting(GOOSE_USER_AGENT).await;
    let mut headers = HeaderMap::new();
    headers.insert("x-custom", HeaderValue::from_static("1"));

    let response = client(&server)
        .with_headers(headers)
        .unwrap()
        .response_get("models")
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
}
