use anyhow::{bail, ensure, Context, Result};
use rmcp::transport::auth::{
    default_oauth_http_client, AuthorizationMetadata, OAuthHttpClient, OAuthHttpClientFuture,
    OAuthHttpRedirectPolicy, OAuthHttpRequest, WWWAuthenticateParams,
};
use rmcp::transport::AuthorizationManager;
use serde::{de::DeserializeOwned, Deserialize};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

const METADATA_LIMIT: usize = 1024 * 1024;

#[derive(Deserialize)]
struct ResourceMetadata {
    resource: String,
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
}

pub(super) struct TrustedIssuer {
    pub manager: AuthorizationManager,
    pub scopes: Vec<String>,
}

impl TrustedIssuer {
    pub async fn discover(resource: &str, issuer: &str, challenge: Option<&str>) -> Result<Self> {
        let resource = oauth_url(resource).context("Invalid MCP resource URL")?;
        let issuer_url = oauth_url(issuer).context("Invalid trusted_oauth_issuer")?;
        ensure!(
            issuer_url.query().is_none(),
            "trusted_oauth_issuer cannot contain a query"
        );
        ensure!(
            resource.scheme() != "https" || issuer_url.scheme() == "https",
            "An HTTPS MCP resource requires an HTTPS trusted OAuth issuer"
        );

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let protected = discover_resource(&client, &resource, challenge).await?;
        ensure!(
            Url::parse(&protected.resource)
                .as_ref()
                .is_ok_and(|url| url == &resource),
            "OAuth protected resource metadata does not describe {resource}"
        );
        ensure!(
            protected
                .authorization_servers
                .iter()
                .any(|advertised| advertised == issuer),
            "OAuth issuer mismatch for {resource}: expected {issuer}, advertised {}",
            protected.authorization_servers.join(", ")
        );

        let metadata = discover_issuer(&client, issuer, &issuer_url).await?;
        validate_endpoint(&issuer_url, &metadata.authorization_endpoint)?;
        let endpoint = validate_endpoint(&issuer_url, &metadata.token_endpoint)?;

        // A pinned client performs token exchanges only. Discovery uses the
        // endpoints above, and the token client never follows a redirect.
        let token_client = TokenEndpointClient {
            endpoint: endpoint.as_str().parse()?,
            client: default_oauth_http_client()?,
        };
        let mut manager =
            AuthorizationManager::new_with_oauth_http_client(resource, Arc::new(token_client))
                .await?;
        manager.set_metadata(metadata);
        Ok(Self {
            manager,
            scopes: protected.scopes_supported,
        })
    }
}

fn oauth_url(value: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "Expected an HTTP or HTTPS URL without credentials or a fragment"
    );
    Ok(url)
}

fn validate_endpoint(issuer: &Url, endpoint: &str) -> Result<Url> {
    let endpoint = oauth_url(endpoint)?;
    let realm = issuer.path().trim_end_matches('/');
    let path = endpoint.path();
    let lower_path = path.to_ascii_lowercase();
    ensure!(
        endpoint.origin() == issuer.origin()
            && !lower_path.contains("%2f")
            && !lower_path.contains("%5c")
            && path
                .strip_prefix(realm)
                .is_some_and(|suffix| suffix.starts_with('/')),
        "OAuth endpoint {endpoint} is outside the trusted issuer {issuer}"
    );
    Ok(endpoint)
}

async fn read_metadata<T: DeserializeOwned>(
    client: &reqwest::Client,
    url: &Url,
) -> Result<Option<T>> {
    let mut response = client
        .get(url.clone())
        .send()
        .await
        .with_context(|| format!("Could not read OAuth metadata from {url}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "OAuth metadata at {url} returned {}",
        response.status()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= METADATA_LIMIT - bytes.len(),
            "OAuth metadata at {url} exceeds the size limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(serde_json::from_slice(&bytes).with_context(|| {
        format!("Invalid OAuth metadata at {url}")
    })?))
}

fn discovery_url(base: &Url, path: &str) -> Url {
    let mut url = base.clone();
    url.set_path(path);
    url.set_query(None);
    url
}

async fn discover_resource(
    client: &reqwest::Client,
    resource: &Url,
    challenge: Option<&str>,
) -> Result<ResourceMetadata> {
    let pointer =
        |header: &str| WWWAuthenticateParams::parse(header, resource).resource_metadata_url;
    let read_pointer = |url: Url| async move {
        let url = oauth_url(url.as_str())?;
        ensure!(
            url.origin() == resource.origin(),
            "OAuth resource metadata must be on the MCP resource origin"
        );
        read_metadata(client, &url)
            .await?
            .with_context(|| format!("No OAuth protected resource metadata at {url}"))
    };
    if let Some(url) = challenge.and_then(pointer) {
        return read_pointer(url).await;
    }

    let path = resource.path().trim_end_matches('/');
    let well_known = "/.well-known/oauth-protected-resource";
    if !path.is_empty() {
        let path_metadata = discovery_url(resource, &format!("{well_known}{path}"));
        if let Some(metadata) = read_metadata(client, &path_metadata).await? {
            return Ok(metadata);
        }
    }
    if let Some(metadata) = read_metadata(client, &discovery_url(resource, well_known)).await? {
        return Ok(metadata);
    }

    let probe = client.get(resource.clone()).send().await?;
    if let Some(url) = probe
        .headers()
        .get_all(reqwest::header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(pointer)
    {
        return read_pointer(url).await;
    }
    bail!("No OAuth protected resource metadata was found for {resource}");
}

async fn discover_issuer(
    client: &reqwest::Client,
    expected: &str,
    issuer: &Url,
) -> Result<AuthorizationMetadata> {
    let path = issuer.path().trim_end_matches('/');
    for path in [
        format!("/.well-known/oauth-authorization-server{path}"),
        format!("{path}/.well-known/openid-configuration"),
    ] {
        if let Some(metadata) =
            read_metadata::<AuthorizationMetadata>(client, &discovery_url(issuer, &path)).await?
        {
            ensure!(
                metadata.issuer.as_deref() == Some(expected),
                "OAuth issuer mismatch: expected {expected}, received {}",
                metadata.issuer.as_deref().unwrap_or("no issuer")
            );
            return Ok(metadata);
        }
    }
    bail!("Trusted OAuth issuer {expected} did not publish authorization metadata");
}

struct TokenEndpointClient<C> {
    endpoint: axum::http::Uri,
    client: C,
}

impl<C: OAuthHttpClient> OAuthHttpClient for TokenEndpointClient<C> {
    fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
        Box::pin(async move {
            if request.request.method() != reqwest::Method::POST
                || request.redirect_policy != OAuthHttpRedirectPolicy::Stop
                || request.request.uri() != &self.endpoint
            {
                return Err(std::io::Error::other(
                    "OAuth request does not match the trusted token endpoint",
                )
                .into());
            }
            self.client.execute(request).await
        })
    }
}
