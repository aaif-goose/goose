use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::extract::{Query, State};
use axum::response::Redirect;
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use goose::config::Config;
use goose::oauth::oauth_flow_with_challenge;
use oi_kit_agent::mcp::StaticOAuthClientConfig;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use url::Url;

#[derive(Clone)]
struct Fixture {
    resource: String,
    issuer: String,
    advertised_issuer: Arc<Mutex<String>>,
    requests: Arc<Mutex<Vec<String>>>,
}

async fn resource_metadata(State(fixture): State<Fixture>) -> Json<Value> {
    Json(json!({
        "resource": fixture.resource,
        "authorization_servers": [*fixture.advertised_issuer.lock().unwrap()],
    }))
}

async fn issuer_metadata(State(fixture): State<Fixture>) -> Json<Value> {
    fixture.requests.lock().unwrap().push("metadata".into());
    Json(json!({
        "issuer": fixture.issuer,
        "authorization_endpoint": format!("{}/protocol/openid-connect/auth", fixture.issuer),
        "token_endpoint": format!("{}/protocol/openid-connect/token", fixture.issuer),
        "code_challenge_methods_supported": ["S256"],
    }))
}

async fn authorize(
    State(fixture): State<Fixture>,
    Query(query): Query<HashMap<String, String>>,
) -> Redirect {
    fixture.requests.lock().unwrap().push("authorize".into());
    assert_eq!(query["client_id"], "registered-client");
    assert_eq!(query["resource"], fixture.resource);
    assert_eq!(query["code_challenge_method"], "S256");
    let mut callback = Url::parse(&query["redirect_uri"]).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("code", "test-code")
        .append_pair("state", &query["state"])
        .append_pair("iss", &fixture.issuer);
    Redirect::to(callback.as_str())
}

async fn token(
    State(fixture): State<Fixture>,
    Form(form): Form<HashMap<String, String>>,
) -> Json<Value> {
    let grant = &form["grant_type"];
    assert_eq!(form["resource"], fixture.resource);
    match grant.as_str() {
        "authorization_code" => {
            assert_eq!(form["code"], "test-code");
            assert!(!form["code_verifier"].is_empty());
        }
        "refresh_token" => assert_eq!(form["refresh_token"], "test-refresh"),
        _ => panic!("Unexpected grant type {grant}"),
    }
    fixture.requests.lock().unwrap().push(grant.clone());
    Json(json!({
        "access_token": format!("test-access-{grant}"),
        "refresh_token": "test-refresh",
        "token_type": "Bearer",
        "expires_in": 1,
    }))
}

#[tokio::test]
async fn private_oauth_requires_the_configured_realm_for_sign_in_and_refresh() -> Result<()> {
    let root = tempfile::tempdir()?;
    let _env = env_lock::lock_env([
        ("GOOSE_PATH_ROOT", root.path().to_str()),
        ("GOOSE_DISABLE_KEYRING", Some("1")),
        ("GOOSE_OAUTH_AUTOMATIC_CALLBACK", Some("1")),
    ]);
    let host = std::env::var("GOOSE_TEST_PRIVATE_IP")
        .ok()
        .map(|host| host.parse())
        .transpose()?
        .unwrap_or(Ipv4Addr::LOCALHOST);
    let mcp = TcpListener::bind((host, 0)).await?;
    let keycloak = TcpListener::bind((host, 0)).await?;
    let issuer_origin = format!("http://{}", keycloak.local_addr()?);
    let fixture = Fixture {
        resource: format!("http://{}/mcp", mcp.local_addr()?),
        issuer: format!("{issuer_origin}/realms/team"),
        advertised_issuer: Arc::new(Mutex::new(format!(
            "http://{}:{}/realms/team",
            if host.is_private() {
                host
            } else {
                Ipv4Addr::new(10, 253, 0, 5)
            },
            keycloak.local_addr()?.port()
        ))),
        requests: Arc::default(),
    };
    let resource_app = Router::new()
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(resource_metadata),
        )
        .with_state(fixture.clone());
    let keycloak_app = Router::new()
        .route(
            "/realms/team/.well-known/openid-configuration",
            get(issuer_metadata),
        )
        .route("/realms/team/protocol/openid-connect/auth", get(authorize))
        .route("/realms/team/protocol/openid-connect/token", post(token))
        .route(
            "/realms/other/.well-known/openid-configuration",
            get(issuer_metadata),
        )
        .with_state(fixture.clone());
    tokio::spawn(async move { axum::serve(mcp, resource_app).await.unwrap() });
    tokio::spawn(async move { axum::serve(keycloak, keycloak_app).await.unwrap() });

    let config = Config::global();
    let extension_name = "keycloak-test".to_string();
    let static_client = StaticOAuthClientConfig {
        client_id: "registered-client".into(),
        client_secret: Some("test-secret".into()),
        scopes: vec![],
    };
    let challenge = format!(
        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
        fixture.resource.trim_end_matches("/mcp")
    );
    let sign_in = |challenge| {
        oauth_flow_with_challenge(
            &fixture.resource,
            &extension_name,
            Some(&static_client),
            challenge,
        )
    };

    let rejected = sign_in(Some(challenge.clone())).await.err().unwrap();
    assert!(
        rejected.to_string().contains("trusted_oauth_issuer"),
        "{rejected:#}"
    );
    assert!(fixture.requests.lock().unwrap().is_empty());

    config.set_param(
        "extensions",
        json!({
            "keycloak-test": {
                "name": extension_name,
                "enabled": true,
                "type": "streamable_http",
                "uri": fixture.resource,
                "trusted_oauth_issuer": fixture.issuer,
            },
        }),
    )?;
    let different_realm = format!("{issuer_origin}/realms/other");
    *fixture.advertised_issuer.lock().unwrap() = different_realm.clone();
    let rejected = sign_in(Some(challenge.clone())).await.err().unwrap();
    assert!(rejected.to_string().contains("OAuth issuer mismatch"));
    assert!(fixture.requests.lock().unwrap().is_empty());

    *fixture.advertised_issuer.lock().unwrap() = fixture.issuer.clone();
    sign_in(Some(challenge)).await?;
    sign_in(None).await?;
    assert_eq!(
        *fixture.requests.lock().unwrap(),
        [
            "metadata",
            "authorize",
            "authorization_code",
            "metadata",
            "refresh_token"
        ],
    );

    *fixture.advertised_issuer.lock().unwrap() = different_realm.clone();
    let rejected = sign_in(None).await.err().unwrap().to_string();
    assert!(rejected.contains("OAuth issuer mismatch"), "{rejected}");
    assert!(rejected.contains(&fixture.issuer), "{rejected}");
    assert!(rejected.contains(&different_realm), "{rejected}");
    assert_eq!(fixture.requests.lock().unwrap().len(), 5);
    Ok(())
}
