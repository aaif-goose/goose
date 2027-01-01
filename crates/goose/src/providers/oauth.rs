use crate::config::paths::Paths;
use crate::providers::api_client::{AuthMethod, AuthProvider};
use crate::providers::private_file::write_private_file;
use crate::utils::bytes_to_hex;
use anyhow::Result;
use async_trait::async_trait;
use axum::{extract::Query, response::Html, routing::get, Router};
use base64::Engine;
use chrono::{DateTime, Utc};
use oi_kit_providers::declarative::OAuthConfig;
use oi_kit_providers::errors::ProviderError;
use once_cell::sync::Lazy;
use reqwest::{redirect::Policy, Client};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest;
use std::{
    collections::HashMap,
    fs,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};
use tokio::sync::{oneshot, Mutex as TokioMutex};
use url::{Host, Url};

/// Serializes Databricks token reads, refreshes and saves. It holds the `FORCED_REFRESHES` generation
/// each token cache was last read or refreshed at.
static OAUTH_MUTEX: Lazy<TokioMutex<HashMap<PathBuf, u64>>> =
    Lazy::new(|| TokioMutex::new(HashMap::new()));

/// Increased each time a server rejects a request as unauthenticated.
static FORCED_REFRESHES: AtomicU64 = AtomicU64::new(0);

/// Signing out doesn't wait for the OIDC token lock, which a refresh holds while the issuer answers.
/// Both take this lock, and the refresh saves only if the token it refreshed is still there,
/// so a sign-out during a refresh is not undone. It counts the sign-outs of each token directory.
static OIDC_TOKEN_FILES: Lazy<std::sync::Mutex<HashMap<PathBuf, u64>>> =
    Lazy::new(|| std::sync::Mutex::new(HashMap::new()));

// `expires_at` is computed from when the token response arrived, which is later than when the
// server issued the token, so refresh early rather than send a token the server already rejects.
const TOKEN_EXPIRY_MARGIN: chrono::TimeDelta = chrono::TimeDelta::minutes(5);
/// Shorter than the Databricks margin: Keycloak issues five-minute access tokens by default,
/// which the Databricks margin would refresh before every request.
const OIDC_TOKEN_EXPIRY_MARGIN: chrono::TimeDelta = chrono::TimeDelta::minutes(1);

// Token requests run while a token lock is held (`OAUTH_MUTEX` for Databricks, the token file lock
// for OIDC), and provider requests wait on it. Without a limit, one stalled OIDC or token request
// blocks those model calls.
const OAUTH_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const OAUTH_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone, Copy)]
enum EndpointTransport {
    Https,
    LoopbackHttp,
}

fn endpoint_transport(url: &Url) -> Result<EndpointTransport> {
    if url.scheme() == "https" {
        return Ok(EndpointTransport::Https);
    }

    let is_loopback = match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };

    if url.scheme() == "http" && is_loopback {
        Ok(EndpointTransport::LoopbackHttp)
    } else {
        anyhow::bail!("OAuth endpoint must use HTTPS unless it targets loopback")
    }
}

fn secure_client_for_endpoint(endpoint: &Url) -> Result<Client> {
    let builder = Client::builder()
        .connect_timeout(OAUTH_CONNECT_TIMEOUT)
        .timeout(OAUTH_REQUEST_TIMEOUT);
    match endpoint_transport(endpoint)? {
        EndpointTransport::Https => Ok(builder.https_only(true).build()?),
        EndpointTransport::LoopbackHttp => Ok(builder
            .no_proxy()
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() >= 10 {
                    return attempt.error("too many redirects");
                }

                if endpoint_transport(attempt.url()).is_ok() {
                    attempt.follow()
                } else {
                    attempt.error("redirect violates the OAuth endpoint transport policy")
                }
            }))
            .build()?),
    }
}

fn secure_endpoint(raw_endpoint: &str) -> Result<(Url, Client)> {
    let endpoint = Url::parse(raw_endpoint)?;
    let client = secure_client_for_endpoint(&endpoint)?;
    Ok((endpoint, client))
}

#[derive(Debug, Clone)]
struct OidcEndpoints {
    authorization_endpoint: String,
    token_endpoint: String,
}

#[derive(Serialize, Deserialize)]
struct TokenData {
    /// The access token used to authenticate API requests
    access_token: String,

    /// Optional refresh token that can be used to obtain a new access token
    /// when the current one expires, enabling offline access without user interaction
    refresh_token: Option<String>,

    /// When the access token expires (if known)
    /// Used to determine when a token needs to be refreshed
    expires_at: Option<DateTime<Utc>>,
}

impl TokenData {
    fn needs_refresh(&self, now: DateTime<Utc>) -> bool {
        self.expires_within(TOKEN_EXPIRY_MARGIN, now)
    }

    fn expires_within(&self, margin: chrono::TimeDelta, now: DateTime<Utc>) -> bool {
        self.expires_at
            .is_some_and(|expires_at| expires_at - margin <= now)
    }
}

struct TokenCache {
    cache_path: PathBuf,
}

fn get_base_path() -> PathBuf {
    Paths::in_config_dir("databricks/oauth")
}

pub fn cleanup_oauth_cache() -> Result<()> {
    let base_path = get_base_path();
    match fs::remove_dir_all(&base_path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Makes the next OAuth token request refresh its cached access token instead of reusing it.
/// Call it after a server rejects a request as unauthenticated: the cached token can look valid
/// locally after the server has stopped accepting it.
///
/// It only records the request; the refresh itself runs under `OAUTH_MUTEX` with the rest of the
/// token cache's reads and writes, so it cannot overwrite a token that a concurrent refresh saved.
pub fn force_oauth_token_refresh() {
    FORCED_REFRESHES.fetch_add(1, Ordering::SeqCst);
}

impl TokenCache {
    fn new(host: &str, client_id: &str, scopes: &[String]) -> Self {
        let mut hasher = sha2::Sha256::new();
        hasher.update(host.as_bytes());
        hasher.update(client_id.as_bytes());
        hasher.update(scopes.join(",").as_bytes());
        let hash = bytes_to_hex(hasher.finalize());

        fs::create_dir_all(get_base_path()).unwrap();
        let cache_path = get_base_path().join(format!("{}.json", hash));

        Self { cache_path }
    }

    fn load_token(&self) -> Option<TokenData> {
        if let Ok(contents) = fs::read_to_string(&self.cache_path) {
            if let Ok(token_data) = serde_json::from_str::<TokenData>(&contents) {
                // Only return tokens that have a refresh token
                if token_data.refresh_token.is_some() {
                    // If token is not expired, return it for immediate use
                    if let Some(expires_at) = token_data.expires_at {
                        if expires_at > Utc::now() {
                            return Some(token_data);
                        }
                        // If token is expired but has refresh token, return it so we can refresh
                        return Some(token_data);
                    }
                    // No expiration time but has refresh token, return it
                    return Some(token_data);
                }
                // Token doesn't have a refresh token, ignore it to force a new OAuth flow
            }
        }
        None
    }

    fn save_token(&self, token_data: &TokenData) -> Result<()> {
        let contents = serde_json::to_string(token_data)?;
        write_private_file(&self.cache_path, &contents)?;
        Ok(())
    }

    fn read_token(&self) -> Option<TokenData> {
        let contents = fs::read_to_string(&self.cache_path).ok()?;
        serde_json::from_str(&contents).ok()
    }

    fn clear(&self) {
        if let Err(error) = fs::remove_file(&self.cache_path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("Failed to remove OAuth token cache: {}", error);
            }
        }
    }
}

async fn get_workspace_endpoints(host: &str) -> Result<OidcEndpoints> {
    let base_url = Url::parse(host)?;
    let oidc_url = base_url
        .join("oidc/.well-known/oauth-authorization-server")
        .map_err(|error| anyhow::anyhow!("Invalid OIDC URL: {error}"))?;
    discover_endpoints(&oidc_url, None).await
}

async fn discover_endpoints(
    oidc_url: &Url,
    expected_issuer: Option<&str>,
) -> Result<OidcEndpoints> {
    let client = secure_client_for_endpoint(oidc_url)?;
    let resp = client.get(oidc_url.clone()).send().await?;

    if !resp.status().is_success() {
        return Err(anyhow::anyhow!(
            "Failed to get OIDC configuration from {}",
            oidc_url
        ));
    }

    let oidc_config: Value = resp.json().await?;

    if let Some(expected_issuer) = expected_issuer {
        let issuer = oidc_config.get("issuer").and_then(|v| v.as_str());
        if issuer.map(|issuer| issuer.trim_end_matches('/'))
            != Some(expected_issuer.trim_end_matches('/'))
        {
            anyhow::bail!(
                "OIDC configuration at {} names issuer {:?}, expected {}",
                oidc_url,
                issuer,
                expected_issuer
            );
        }
    }

    let authorization_endpoint = oidc_config
        .get("authorization_endpoint")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("authorization_endpoint not found in OIDC configuration"))?
        .to_string();

    let token_endpoint = oidc_config
        .get("token_endpoint")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("token_endpoint not found in OIDC configuration"))?
        .to_string();
    secure_endpoint(&token_endpoint)?;

    Ok(OidcEndpoints {
        authorization_endpoint,
        token_endpoint,
    })
}

const DATABRICKS_CALLBACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
// An explicit sign-in can include a password manager or MFA prompt, so it waits as long as MCP OAuth does.
const OIDC_CALLBACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

struct OAuthFlow {
    endpoints: OidcEndpoints,
    client_id: String,
    redirect_url: String,
    scopes: Vec<String>,
    state: String,
    verifier: String,
    callback_timeout: std::time::Duration,
    fixed_callback_port: Option<u16>,
}

impl OAuthFlow {
    fn new(
        endpoints: OidcEndpoints,
        client_id: String,
        redirect_url: String,
        scopes: Vec<String>,
    ) -> Self {
        Self {
            endpoints,
            client_id,
            redirect_url,
            scopes,
            state: nanoid::nanoid!(16),
            verifier: nanoid::nanoid!(64),
            callback_timeout: DATABRICKS_CALLBACK_TIMEOUT,
            fixed_callback_port: None,
        }
    }

    /// The fixed port, else the port of the redirect URL, else `GOOSE_OAUTH_CALLBACK_PORT`, else 0
    /// for the OS to pick. The fixed port is kept as a number because parsing the URL drops port
    /// 80 as the default for `http`.
    fn callback_port(&self) -> Result<u16> {
        let requested_port = Url::parse(&self.redirect_url)?.port();
        let env_port: Option<u16> = std::env::var("GOOSE_OAUTH_CALLBACK_PORT")
            .ok()
            .and_then(|p| p.parse().ok());
        Ok(self
            .fixed_callback_port
            .or(requested_port)
            .or(env_port)
            .unwrap_or(0))
    }

    /// Extracts token data from an OAuth 2.0 token response.
    ///
    /// This helper method consolidates the common logic for processing token responses
    /// from both initial token requests and refresh token requests.
    ///
    /// # Parameters
    /// * `token_response` - The JSON response from the OAuth server's token endpoint
    /// * `old_refresh_token` - Optional previous refresh token to use as fallback if the
    ///   response doesn't contain a new refresh token. This handles token rotation where
    ///   some providers don't return a new refresh token with every refresh operation.
    ///
    /// # Returns
    /// A Result containing the TokenData with access_token, refresh_token (if available)
    ///
    /// # Error
    /// Returns an error if the required access_token is missing from the response.
    fn extract_token_data(
        &self,
        token_response: &Value,
        old_refresh_token: Option<&str>,
    ) -> Result<TokenData> {
        // Extract access token (required)
        let access_token = token_response
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("access_token not found in token response"))?
            .to_string();

        // Extract refresh token if available
        let refresh_token = token_response
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| old_refresh_token.map(|s| s.to_string()));

        // Handle token expiration
        let expires_at =
            if let Some(expires_in) = token_response.get("expires_in").and_then(|v| v.as_u64()) {
                // Traditional OAuth flow with expires_in seconds
                Some(Utc::now() + chrono::Duration::seconds(expires_in as i64))
            } else {
                // If the server doesn't provide any expiration info, log it but don't set an expiration
                // This will make us rely on the refresh token for renewal rather than expiration time
                tracing::debug!(
                    "No expiration information provided by server, token expiration unknown."
                );
                None
            };

        Ok(TokenData {
            access_token,
            refresh_token,
            expires_at,
        })
    }

    fn get_authorization_url_with_redirect(&self, redirect_url: &str) -> String {
        let challenge = {
            let digest = sha2::Sha256::digest(self.verifier.as_bytes());
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
        };

        let params = [
            ("response_type", "code"),
            ("client_id", &self.client_id),
            ("redirect_uri", redirect_url),
            ("scope", &self.scopes.join(" ")),
            ("state", &self.state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ];

        // An issuer can publish the endpoint with a query of its own (Azure AD B2C adds `?p=`).
        let separator = if self.endpoints.authorization_endpoint.contains('?') {
            '&'
        } else {
            '?'
        };
        format!(
            "{}{separator}{}",
            self.endpoints.authorization_endpoint,
            serde_urlencoded::to_string(params).unwrap()
        )
    }

    async fn exchange_code_for_token_with_redirect(
        &self,
        code: &str,
        redirect_url: &str,
    ) -> Result<TokenData> {
        let params = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_url),
            ("code_verifier", &self.verifier),
            ("client_id", &self.client_id),
        ];

        let (token_endpoint, client) = secure_endpoint(&self.endpoints.token_endpoint)?;
        let resp = client
            .post(token_endpoint)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .form(&params)
            .send()
            .await?;

        if !resp.status().is_success() {
            let err_text = resp.text().await?;
            return Err(anyhow::anyhow!(
                "Failed to exchange code for token: {}",
                err_text
            ));
        }

        let token_response: Value = resp.json().await?;
        self.extract_token_data(&token_response, None)
    }

    async fn refresh_token(&self, refresh_token: &str) -> Result<TokenData> {
        self.refresh(refresh_token)
            .await
            .map_err(|error| anyhow::anyhow!("Failed to refresh token: {}", error))
    }

    /// Refreshes the token, telling a rejected refresh token (`Authentication`) apart from
    /// failures that are worth retrying.
    async fn refresh(&self, refresh_token: &str) -> Result<TokenData, ProviderError> {
        let params = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", &self.client_id),
        ];

        tracing::debug!("Refreshing token using refresh_token");

        let (token_endpoint, client) = secure_endpoint(&self.endpoints.token_endpoint)
            .map_err(|error| ProviderError::RequestFailed(error.to_string()))?;
        let resp = client
            .post(token_endpoint)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .form(&params)
            .send()
            .await
            .map_err(ProviderError::from)?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(token_refresh_error(status, body));
        }

        let token_response: Value = resp
            .json()
            .await
            .map_err(|error| ProviderError::RequestFailed(error.to_string()))?;
        self.extract_token_data(&token_response, Some(refresh_token))
            .map_err(|error| ProviderError::RequestFailed(error.to_string()))
    }

    async fn execute(&self) -> Result<TokenData> {
        // Create a channel that will send the auth code from the app process
        let (tx, rx) = oneshot::channel();
        let state = self.state.clone();
        // Axum can theoretically spawn multiple threads, so we need this to be in an Arc even
        // though it will ultimately only get used once
        let tx = Arc::new(tokio::sync::Mutex::new(Some(tx)));

        // Set up a server that will receive the redirect, capture the code, and display success/failure
        let app = Router::new().route(
            "/",
            get(move |Query(params): Query<HashMap<String, String>>| {
                let tx = Arc::clone(&tx);
                let state = state.clone();
                async move {
                    let code = params.get("code").cloned();
                    let received_state = params.get("state").cloned();

                    if let (Some(code), Some(received_state)) = (code, received_state) {
                        if received_state == state {
                            if let Some(sender) = tx.lock().await.take() {
                                if sender.send(code).is_ok() {
                                    // Use the improved HTML response
                                    return Html(
                                        "<h2>Login Success</h2><p>You can close this window</p>",
                                    );
                                }
                            }
                            Html("<h2>Error</h2><p>Authentication already completed.</p>")
                        } else {
                            Html("<h2>Error</h2><p>State mismatch.</p>")
                        }
                    } else {
                        Html("<h2>Error</h2><p>Authentication failed.</p>")
                    }
                }
            }),
        );

        // Start the server to accept the oauth code
        let addr = SocketAddr::from(([127, 0, 0, 1], self.callback_port()?));
        let listener = tokio::net::TcpListener::bind(addr).await?;

        let actual_port = listener.local_addr()?.port();

        let server_handle = tokio::spawn(async move {
            let server = axum::serve(listener, app);
            server.await.unwrap();
        });

        let actual_redirect_url = format!("http://localhost:{}", actual_port);

        // Open the browser which will redirect with the code to the server
        let authorization_url = self.get_authorization_url_with_redirect(&actual_redirect_url);
        if webbrowser::open(&authorization_url).is_err() {
            println!(
                "Please open this URL in your browser:\n{}",
                authorization_url
            );
        }

        // Wait for the authorization code with a timeout
        let code = tokio::time::timeout(self.callback_timeout, rx)
            .await
            .map_err(|_| anyhow::anyhow!("Authentication timed out"))??;

        // Stop the server
        server_handle.abort();

        // Exchange the code for a token using the actual redirect URL
        self.exchange_code_for_token_with_redirect(&code, &actual_redirect_url)
            .await
    }
}

pub(crate) async fn get_oauth_token_async(
    host: &str,
    client_id: &str,
    redirect_url: &str,
    scopes: &[String],
) -> Result<String> {
    // Acquire the global mutex to ensure only one OAuth flow runs at a time
    let mut seen_refreshes = OAUTH_MUTEX.lock().await;

    let token_cache = TokenCache::new(host, client_id, scopes);
    get_oauth_token_tracking_refreshes(
        &mut seen_refreshes,
        FORCED_REFRESHES.load(Ordering::SeqCst),
        &token_cache,
        host,
        client_id,
        redirect_url,
        scopes,
    )
    .await
}

/// Forces a refresh when `forced_refreshes` has grown since this cache was last read. A cache this
/// process has not read yet is not forced, because the rejected token came from another cache.
async fn get_oauth_token_tracking_refreshes(
    seen_refreshes: &mut HashMap<PathBuf, u64>,
    forced_refreshes: u64,
    token_cache: &TokenCache,
    host: &str,
    client_id: &str,
    redirect_url: &str,
    scopes: &[String],
) -> Result<String> {
    let force_refresh = seen_refreshes
        .get(&token_cache.cache_path)
        .is_some_and(|&seen| seen < forced_refreshes);
    let token = get_oauth_token_with_cache(
        token_cache,
        host,
        client_id,
        redirect_url,
        scopes,
        force_refresh,
    )
    .await?;
    seen_refreshes.insert(token_cache.cache_path.clone(), forced_refreshes);
    Ok(token)
}

async fn get_oauth_token_with_cache(
    token_cache: &TokenCache,
    host: &str,
    client_id: &str,
    redirect_url: &str,
    scopes: &[String],
    force_refresh: bool,
) -> Result<String> {
    // Try cache first
    if let Some(token) = token_cache.load_token() {
        // A token refreshed early, inside the expiry margin, still works if the refresh fails.
        let mut fallback_token = None;
        if force_refresh {
            tracing::debug!("Server rejected the cached token, attempting to refresh");
        } else if let Some(expires_at) = token.expires_at {
            let now = Utc::now();
            if !token.needs_refresh(now) {
                return Ok(token.access_token);
            }
            if expires_at > now {
                tracing::debug!("Token expires soon, attempting to refresh");
                fallback_token = Some(token.access_token.clone());
            } else {
                tracing::debug!("Token is expired, attempting to refresh");
            }
        } else {
            // No expiration time was provided by the server
            // We'll use the token without checking expiration
            // This is safe because we'll fall back to refresh token if the server rejects it
            tracing::debug!("Token has no expiration time, using it without expiration check");
            return Ok(token.access_token);
        }

        // Token is expired or has no expiration, try to refresh if we have a refresh token
        if let Some(refresh_token) = token.refresh_token {
            // Get endpoints for token refresh
            match get_workspace_endpoints(host).await {
                Ok(endpoints) => {
                    let flow = OAuthFlow::new(
                        endpoints,
                        client_id.to_string(),
                        redirect_url.to_string(),
                        scopes.to_vec(),
                    );

                    // Try to refresh the token
                    match flow.refresh_token(&refresh_token).await {
                        Ok(new_token) => {
                            // NOTE: Per OAuth 2.0 RFC 6749, the authorization server MAY issue
                            // a new refresh_token. We save the entire token response so that we
                            // capture all updated token data, even if no new refresh_token is returned.
                            if let Err(e) = token_cache.save_token(&new_token) {
                                tracing::warn!("Failed to save refreshed token: {}", e);
                            }
                            tracing::info!("Successfully refreshed token");
                            return Ok(new_token.access_token);
                        }
                        Err(e) => {
                            tracing::warn!(
                                "Failed to refresh token, will try new auth flow: {}",
                                e
                            );
                            // Continue to new auth flow
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("Failed to get endpoints for token refresh: {}", e);
                    // Continue to new auth flow
                }
            }
        }

        if let Some(access_token) = fallback_token {
            tracing::warn!("Could not refresh token early, using it until it expires");
            return Ok(access_token);
        }
    }

    // Get endpoints and execute flow for a new token
    let endpoints = get_workspace_endpoints(host).await?;
    let flow = OAuthFlow::new(
        endpoints,
        client_id.to_string(),
        redirect_url.to_string(),
        scopes.to_vec(),
    );

    // Execute the OAuth flow and get token
    let token = flow.execute().await?;

    // Cache and return
    token_cache.save_token(&token)?;
    Ok(token.access_token)
}

fn token_refresh_error(status: reqwest::StatusCode, body: String) -> ProviderError {
    let details = format!("OAuth token refresh failed ({status}): {body}");
    let oauth_error = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|value| value.get("error")?.as_str().map(str::to_owned));

    if oauth_error.as_deref() == Some("invalid_grant") {
        return ProviderError::Authentication(details);
    }

    match status {
        reqwest::StatusCode::TOO_MANY_REQUESTS => ProviderError::RateLimitExceeded {
            details,
            retry_delay: None,
        },
        _ if status.is_server_error() => ProviderError::ServerError(details),
        _ => ProviderError::RequestFailed(details),
    }
}

/// Signs a declarative provider in with an OpenID Connect issuer and keeps its tokens.
///
/// Getting a token never opens a browser: without a usable token the provider is not
/// configured, and the user signs in again from `goose configure` or the desktop app.
#[derive(Debug, Clone)]
pub(crate) struct OidcSignIn {
    config: OAuthConfig,
    cache_dir: PathBuf,
}

impl OidcSignIn {
    pub(crate) fn new(provider_name: &str, config: &OAuthConfig) -> Self {
        Self::with_cache_dir(
            Paths::in_config_dir("oauth").join(cache_dir_name(provider_name)),
            config,
        )
    }

    fn with_cache_dir(cache_dir: PathBuf, config: &OAuthConfig) -> Self {
        Self {
            config: config.clone(),
            cache_dir,
        }
    }

    /// Next to the token directory, so signing out doesn't delete a file another process holds.
    fn lock_path(&self) -> PathBuf {
        let mut path = self.cache_dir.clone().into_os_string();
        path.push(".lock");
        PathBuf::from(path)
    }

    /// Keyed by the settings, so changing the issuer, client or scopes needs a new sign-in.
    fn token_cache(&self) -> TokenCache {
        let mut hasher = sha2::Sha256::new();
        // Length-prefixed, so that the settings can't run into each other.
        for field in [&self.config.issuer, &self.config.client_id]
            .into_iter()
            .chain(&self.config.scopes)
        {
            hasher.update((field.len() as u64).to_le_bytes());
            hasher.update(field.as_bytes());
        }
        let hash = bytes_to_hex(hasher.finalize());
        TokenCache {
            cache_path: self.cache_dir.join(format!("{}.json", hash)),
        }
    }

    fn discovery_url(&self) -> Result<Url> {
        // The issuer can have a path (`/realms/name` in Keycloak), so append to it.
        let mut issuer = Url::parse(&self.config.issuer)?;
        if !issuer.path().ends_with('/') {
            issuer.set_path(&format!("{}/", issuer.path()));
        }
        Ok(issuer.join(".well-known/openid-configuration")?)
    }

    async fn flow(&self) -> Result<OAuthFlow> {
        let endpoints =
            discover_endpoints(&self.discovery_url()?, Some(&self.config.issuer)).await?;
        // Without a port, sign-in uses `GOOSE_OAUTH_CALLBACK_PORT` or a port the OS picks.
        let redirect_url = match self.config.redirect_port {
            Some(port) => format!("http://localhost:{port}"),
            None => "http://localhost".to_string(),
        };
        let mut flow = OAuthFlow::new(
            endpoints,
            self.config.client_id.clone(),
            redirect_url,
            self.config.scopes.clone(),
        );
        flow.callback_timeout = OIDC_CALLBACK_TIMEOUT;
        flow.fixed_callback_port = self.config.redirect_port;
        Ok(flow)
    }

    /// Runs the browser sign-in and saves the tokens.
    pub(crate) async fn sign_in(&self) -> Result<()> {
        let sign_outs = self.sign_outs();
        let token = self.flow().await?.execute().await?;
        self.save_sign_in(&token, sign_outs).await
    }

    fn sign_outs(&self) -> u64 {
        lock(&OIDC_TOKEN_FILES)
            .get(&self.cache_dir)
            .copied()
            .unwrap_or(0)
    }

    /// The browser sign-in can take minutes, and removing the provider or changing its sign-in
    /// settings in the meantime signs it out, so then the tokens are not saved.
    async fn save_sign_in(&self, token: &TokenData, sign_outs: u64) -> Result<()> {
        let _tokens = self.lock_tokens().await?;
        let files = lock(&OIDC_TOKEN_FILES);
        if files.get(&self.cache_dir).copied().unwrap_or(0) != sign_outs {
            anyhow::bail!(
                "The provider was removed or its sign-in settings changed during sign-in"
            );
        }
        self.token_cache().save_token(token)?;
        write_private_file(&self.sign_in_id_path(), &uuid::Uuid::new_v4().to_string())?;
        Ok(())
    }

    fn sign_in_id_path(&self) -> PathBuf {
        self.cache_dir.join("sign-in-id")
    }

    /// Changes with each sign-in, which can be another account, and stays the same when the
    /// tokens are refreshed.
    pub(crate) fn sign_in_id(&self) -> Option<String> {
        fs::read_to_string(self.sign_in_id_path()).ok()
    }

    /// Each desktop window runs its own backend, and issuers that rotate refresh tokens revoke one
    /// that is used twice. So reading, refreshing and saving the tokens hold a file lock that other
    /// processes wait for too.
    async fn lock_tokens(&self) -> Result<fs::File, ProviderError> {
        let lock_path = self.lock_path();
        tokio::task::spawn_blocking(move || -> std::io::Result<fs::File> {
            if let Some(parent) = lock_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)?;
            fs2::FileExt::lock_exclusive(&file)?;
            Ok(file)
        })
        .await
        .map_err(|error| ProviderError::ExecutionError(error.to_string()))?
        .map_err(|error| {
            ProviderError::ExecutionError(format!("Failed to lock the OIDC tokens: {error}"))
        })
    }

    /// Runs in its own task, so a refresh is saved even if the caller gives up: an issuer that
    /// rotates refresh tokens has already revoked the old one when it answers.
    async fn access_token(&self, rejected_token: Option<&str>) -> Result<String, ProviderError> {
        let sign_in = self.clone();
        let rejected_token = rejected_token.map(str::to_string);
        tokio::spawn(async move {
            let _tokens = sign_in.lock_tokens().await?;
            let token_cache = sign_in.token_cache();
            let force_refresh = rejected_token.is_some_and(|rejected| {
                token_cache
                    .read_token()
                    .is_some_and(|token| token.access_token == rejected)
            });
            sign_in
                .cached_or_refreshed(&token_cache, force_refresh)
                .await
        })
        .await
        .map_err(|error| ProviderError::ExecutionError(error.to_string()))?
    }

    async fn cached_or_refreshed(
        &self,
        token_cache: &TokenCache,
        force_refresh: bool,
    ) -> Result<String, ProviderError> {
        let Some(token) = token_cache.read_token() else {
            return Err(ProviderError::NotConfigured);
        };
        let now = Utc::now();
        if !force_refresh && !token.expires_within(OIDC_TOKEN_EXPIRY_MARGIN, now) {
            return Ok(token.access_token);
        }
        // A token the server rejected is not used again, even if it has not expired.
        let still_valid = !force_refresh && token.expires_at.is_some_and(|expires| expires > now);
        let Some(refresh_token) = token.refresh_token.as_deref() else {
            if still_valid {
                return Ok(token.access_token);
            }
            token_cache.clear();
            return Err(ProviderError::NotConfigured);
        };

        let refreshed = match self.flow().await {
            Ok(flow) => flow.refresh(refresh_token).await,
            Err(error) => Err(ProviderError::RequestFailed(format!(
                "Failed to read the OIDC configuration: {error}"
            ))),
        };
        match refreshed {
            Ok(new_token) => {
                let _files = lock(&OIDC_TOKEN_FILES);
                if token_cache.read_token().is_none() {
                    return Err(ProviderError::NotConfigured);
                }
                token_cache
                    .save_token(&new_token)
                    .map_err(|error| ProviderError::ExecutionError(error.to_string()))?;
                Ok(new_token.access_token)
            }
            Err(error @ ProviderError::Authentication(_)) => {
                token_cache.clear();
                Err(error)
            }
            Err(_) if still_valid => Ok(token.access_token),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn is_signed_in(&self) -> bool {
        self.token_cache().read_token().is_some()
    }

    pub(crate) fn sign_out(&self) -> Result<()> {
        let mut files = lock(&OIDC_TOKEN_FILES);
        *files.entry(self.cache_dir.clone()).or_default() += 1;
        match fs::remove_dir_all(&self.cache_dir) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

/// The name in a hand-written provider file is not validated, and signing out deletes
/// this directory, so the name must not be able to point outside `oauth/`.
// Percent-encodes every byte outside `[a-z0-9_-]`, so distinct provider names never share a
// directory, also on case-insensitive file systems, and no name can leave the oauth directory.
// An empty name gets a lone `%`, which no other name encodes to, instead of the oauth directory.
fn cache_dir_name(provider_name: &str) -> String {
    if provider_name.is_empty() {
        return "%".to_string();
    }
    provider_name
        .bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' => char::from(byte).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// Sends the signed-in token of a declarative provider as `Authorization: Bearer`.
pub(crate) fn oidc_auth(provider_name: &str, config: &OAuthConfig) -> AuthMethod {
    AuthMethod::Custom(Box::new(OidcAuthProvider::new(OidcSignIn::new(
        provider_name,
        config,
    ))))
}

/// Remembers the token the server rejected per provider, unlike the process-wide Databricks
/// counter, so a 401 from one provider doesn't refresh or sign out another. The token counts as
/// rejected only while it is still the saved one: a refresh that failed is tried again on the next
/// request, and a new sign-in, also from another process, is used as is.
struct OidcAuthProvider {
    sign_in: OidcSignIn,
    sent_token: std::sync::Mutex<Option<String>>,
    rejected_token: std::sync::Mutex<Option<String>>,
}

impl OidcAuthProvider {
    fn new(sign_in: OidcSignIn) -> Self {
        Self {
            sign_in,
            sent_token: std::sync::Mutex::new(None),
            rejected_token: std::sync::Mutex::new(None),
        }
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[async_trait]
impl AuthProvider for OidcAuthProvider {
    async fn get_auth_header(&self) -> Result<(String, String)> {
        let rejected_token = lock(&self.rejected_token).clone();
        let token = self.sign_in.access_token(rejected_token.as_deref()).await?;
        *lock(&self.sent_token) = Some(token.clone());
        Ok(("Authorization".to_string(), format!("Bearer {token}")))
    }

    async fn refresh_credentials(&self) -> Result<()> {
        *lock(&self.rejected_token) = lock(&self.sent_token).clone();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oi_kit_providers::declarative::DeclarativeProviderConfig;
    use wiremock::{
        matchers::{method, path},
        Mock, MockServer, ResponseTemplate,
    };

    #[tokio::test]
    async fn test_get_workspace_endpoints() -> Result<()> {
        let mock_server = MockServer::start().await;

        let mock_response = serde_json::json!({
            "authorization_endpoint": "https://example.com/oauth2/authorize",
            "token_endpoint": "https://example.com/oauth2/token"
        });

        Mock::given(method("GET"))
            .and(path("/oidc/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&mock_response))
            .mount(&mock_server)
            .await;

        let endpoints = get_workspace_endpoints(&mock_server.uri()).await?;

        assert_eq!(
            endpoints.authorization_endpoint,
            "https://example.com/oauth2/authorize"
        );
        assert_eq!(endpoints.token_endpoint, "https://example.com/oauth2/token");

        Ok(())
    }

    #[test]
    fn test_token_cache() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let cache = TokenCache {
            cache_path: directory.path().join("token.json"),
        };

        // Test with expiration time
        let token_data = TokenData {
            access_token: "test-token".to_string(),
            refresh_token: Some("test-refresh-token".to_string()),
            expires_at: Some(Utc::now() + chrono::Duration::hours(1)),
        };

        cache.save_token(&token_data)?;

        let loaded_token = cache.load_token().unwrap();
        assert_eq!(loaded_token.access_token, token_data.access_token);
        assert_eq!(loaded_token.refresh_token, token_data.refresh_token);
        assert!(loaded_token.expires_at.is_some());

        // Test without expiration time
        let token_data_no_expiry = TokenData {
            access_token: "test-token-2".to_string(),
            refresh_token: Some("test-refresh-token-2".to_string()),
            expires_at: None,
        };

        cache.save_token(&token_data_no_expiry)?;

        let loaded_token = cache.load_token().unwrap();
        assert_eq!(loaded_token.access_token, token_data_no_expiry.access_token);
        assert_eq!(
            loaded_token.refresh_token,
            token_data_no_expiry.refresh_token
        );
        assert!(loaded_token.expires_at.is_none());

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn token_cache_replaces_loose_file_with_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let cache_path = directory.path().join("token.json");
        fs::write(&cache_path, "{}").unwrap();
        fs::set_permissions(&cache_path, fs::Permissions::from_mode(0o644)).unwrap();
        let cache = TokenCache {
            cache_path: cache_path.clone(),
        };

        cache
            .save_token(&TokenData {
                access_token: "access".to_string(),
                refresh_token: Some("refresh".to_string()),
                expires_at: None,
            })
            .unwrap();

        let mode = fs::metadata(cache_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn test_extract_token_data() -> Result<()> {
        let endpoints = OidcEndpoints {
            authorization_endpoint: "https://example.com/oauth2/authorize".to_string(),
            token_endpoint: "https://example.com/oauth2/token".to_string(),
        };

        let flow = OAuthFlow::new(
            endpoints,
            "test-client".to_string(),
            "http://localhost".to_string(),
            vec!["all-apis".to_string()],
        );

        // Test with expires_in (traditional OAuth)
        let token_response = serde_json::json!({
            "access_token": "test-access-token",
            "refresh_token": "test-refresh-token",
            "expires_in": 3600
        });

        let token_data = flow.extract_token_data(&token_response, None)?;
        assert_eq!(token_data.access_token, "test-access-token");
        assert_eq!(
            token_data.refresh_token,
            Some("test-refresh-token".to_string())
        );
        assert!(token_data.expires_at.is_some());

        // Test with invalid expires_at format
        let token_response = serde_json::json!({
            "access_token": "invalid-format-token",
            "refresh_token": "invalid-format-refresh",
            "expires_at": "invalid-date-format"
        });

        let token_data = flow.extract_token_data(&token_response, None)?;
        assert_eq!(token_data.access_token, "invalid-format-token");
        assert_eq!(
            token_data.refresh_token,
            Some("invalid-format-refresh".to_string())
        );
        assert!(token_data.expires_at.is_none()); // Should be None due to parse error

        Ok(())
    }

    #[tokio::test]
    async fn refresh_token_rejects_plaintext_remote_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "attacker-token",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;

        let flow = OAuthFlow::new(
            OidcEndpoints {
                authorization_endpoint: "https://workspace.example/authorize".to_string(),
                token_endpoint: format!("{}/token", server.uri()).replace("127.0.0.1", "0.0.0.0"),
            },
            "databricks-cli".to_string(),
            "http://localhost".to_string(),
            vec!["all-apis".to_string(), "offline_access".to_string()],
        );

        let result = flow.refresh_token("long-lived-refresh-secret").await;

        assert!(
            result.is_err(),
            "plaintext remote token endpoint was accepted"
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn code_exchange_rejects_plaintext_remote_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "attacker-token",
                "refresh_token": "attacker-refresh",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;

        let flow = OAuthFlow::new(
            OidcEndpoints {
                authorization_endpoint: "https://workspace.example/authorize".to_string(),
                token_endpoint: format!("{}/token", server.uri()).replace("127.0.0.1", "0.0.0.0"),
            },
            "databricks-cli".to_string(),
            "http://localhost".to_string(),
            vec!["all-apis".to_string(), "offline_access".to_string()],
        );

        let result = flow
            .exchange_code_for_token_with_redirect("authorization-code", "http://localhost")
            .await;

        assert!(
            result.is_err(),
            "plaintext remote token endpoint was accepted"
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn refresh_token_accepts_loopback_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "loopback-token",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;

        let flow = OAuthFlow::new(
            OidcEndpoints {
                authorization_endpoint: "https://workspace.example/authorize".to_string(),
                token_endpoint: format!("{}/token", server.uri()),
            },
            "databricks-cli".to_string(),
            "http://localhost".to_string(),
            vec!["all-apis".to_string(), "offline_access".to_string()],
        );

        let token = flow.refresh_token("loopback-refresh-secret").await.unwrap();

        assert_eq!(token.access_token, "loopback-token");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn code_exchange_accepts_loopback_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "loopback-token",
                "refresh_token": "loopback-refresh-token",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;

        let flow = OAuthFlow::new(
            OidcEndpoints {
                authorization_endpoint: "https://workspace.example/authorize".to_string(),
                token_endpoint: format!("{}/token", server.uri()),
            },
            "databricks-cli".to_string(),
            "http://localhost".to_string(),
            vec!["all-apis".to_string(), "offline_access".to_string()],
        );

        let token = flow
            .exchange_code_for_token_with_redirect("authorization-code", "http://localhost")
            .await
            .unwrap();

        assert_eq!(token.access_token, "loopback-token");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn discovery_rejects_plaintext_remote_token_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/oidc/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "authorization_endpoint": "https://workspace.example/authorize",
                "token_endpoint": format!("{}/token", server.uri()).replace("127.0.0.1", "0.0.0.0")
            })))
            .mount(&server)
            .await;

        let result = get_workspace_endpoints(&server.uri()).await;

        assert!(
            result.is_err(),
            "plaintext remote token endpoint was accepted"
        );
    }

    async fn mock_workspace_with_refreshed_token(access_token: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/oidc/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri())
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": access_token,
                "expires_in": 3600
            })))
            .mount(&server)
            .await;
        server
    }

    async fn mock_workspace_with_failing_refresh() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/oidc/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri())
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        server
    }

    fn cache_with_token(
        directory: &tempfile::TempDir,
        expires_in: chrono::TimeDelta,
    ) -> TokenCache {
        let cache = TokenCache {
            cache_path: directory.path().join("token.json"),
        };
        cache
            .save_token(&TokenData {
                access_token: "cached-token".to_string(),
                refresh_token: Some("refresh-token".to_string()),
                expires_at: Some(Utc::now() + expires_in),
            })
            .unwrap();
        cache
    }

    async fn token_from_cache(cache: &TokenCache, server: &MockServer) -> String {
        token_after_refreshes(&mut HashMap::new(), 0, cache, server).await
    }

    async fn token_after_refreshes(
        seen_refreshes: &mut HashMap<PathBuf, u64>,
        forced_refreshes: u64,
        cache: &TokenCache,
        server: &MockServer,
    ) -> String {
        get_oauth_token_tracking_refreshes(
            seen_refreshes,
            forced_refreshes,
            cache,
            &server.uri(),
            "databricks-cli",
            "http://localhost",
            &["all-apis".to_string(), "offline_access".to_string()],
        )
        .await
        .unwrap()
    }

    async fn token_requests(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path() == "/token")
            .count()
    }

    #[test]
    fn token_needs_refresh_within_expiry_margin() {
        let now = Utc::now();
        let token = |expires_at| TokenData {
            access_token: "access".to_string(),
            refresh_token: Some("refresh".to_string()),
            expires_at,
        };

        assert!(token(Some(now - chrono::TimeDelta::seconds(1))).needs_refresh(now));
        assert!(token(Some(now + chrono::TimeDelta::seconds(1))).needs_refresh(now));
        assert!(token(Some(now + TOKEN_EXPIRY_MARGIN)).needs_refresh(now));
        assert!(!token(Some(
            now + TOKEN_EXPIRY_MARGIN + chrono::TimeDelta::seconds(1)
        ))
        .needs_refresh(now));
        assert!(!token(None).needs_refresh(now));
    }

    #[tokio::test]
    async fn cached_token_is_used_until_expiry_margin() {
        let directory = tempfile::tempdir().unwrap();
        let cache = cache_with_token(&directory, chrono::TimeDelta::minutes(30));
        let server = mock_workspace_with_refreshed_token("refreshed-token").await;

        assert_eq!(token_from_cache(&cache, &server).await, "cached-token");
        assert_eq!(token_requests(&server).await, 0);
    }

    #[tokio::test]
    async fn cached_token_about_to_expire_is_refreshed() {
        let directory = tempfile::tempdir().unwrap();
        let cache = cache_with_token(&directory, chrono::TimeDelta::seconds(1));
        let server = mock_workspace_with_refreshed_token("refreshed-token").await;

        assert_eq!(token_from_cache(&cache, &server).await, "refreshed-token");
        assert_eq!(token_requests(&server).await, 1);
        assert_eq!(token_from_cache(&cache, &server).await, "refreshed-token");
        assert_eq!(token_requests(&server).await, 1);
    }

    #[tokio::test]
    async fn cached_token_about_to_expire_is_kept_when_refresh_fails() {
        let directory = tempfile::tempdir().unwrap();
        let cache = cache_with_token(&directory, chrono::TimeDelta::minutes(1));
        let server = mock_workspace_with_failing_refresh().await;

        assert_eq!(token_from_cache(&cache, &server).await, "cached-token");
        assert_eq!(token_requests(&server).await, 1);
    }

    #[tokio::test]
    async fn cached_token_about_to_expire_is_kept_when_discovery_fails() {
        let directory = tempfile::tempdir().unwrap();
        let cache = cache_with_token(&directory, chrono::TimeDelta::minutes(1));
        let server = MockServer::start().await;

        assert_eq!(token_from_cache(&cache, &server).await, "cached-token");
    }

    #[tokio::test]
    async fn forced_refresh_replaces_token_that_looks_valid_once() {
        let directory = tempfile::tempdir().unwrap();
        let cache = cache_with_token(&directory, chrono::TimeDelta::minutes(30));
        let server = mock_workspace_with_refreshed_token("refreshed-token").await;
        let mut seen_refreshes = HashMap::new();

        assert_eq!(
            token_after_refreshes(&mut seen_refreshes, 0, &cache, &server).await,
            "cached-token"
        );
        assert_eq!(token_requests(&server).await, 0);

        // The server rejected "cached-token".
        assert_eq!(
            token_after_refreshes(&mut seen_refreshes, 1, &cache, &server).await,
            "refreshed-token"
        );
        assert_eq!(token_requests(&server).await, 1);

        assert_eq!(
            token_after_refreshes(&mut seen_refreshes, 1, &cache, &server).await,
            "refreshed-token"
        );
        assert_eq!(token_requests(&server).await, 1);
    }

    #[tokio::test]
    async fn forced_refresh_skips_cache_not_read_yet() {
        let directory = tempfile::tempdir().unwrap();
        let cache = cache_with_token(&directory, chrono::TimeDelta::minutes(30));
        let server = mock_workspace_with_refreshed_token("refreshed-token").await;

        assert_eq!(
            token_after_refreshes(&mut HashMap::new(), 1, &cache, &server).await,
            "cached-token"
        );
        assert_eq!(token_requests(&server).await, 0);
    }

    #[tokio::test]
    async fn forced_refresh_refreshes_token_without_expiry() {
        let directory = tempfile::tempdir().unwrap();
        let cache = TokenCache {
            cache_path: directory.path().join("token.json"),
        };
        cache
            .save_token(&TokenData {
                access_token: "cached-token".to_string(),
                refresh_token: Some("refresh-token".to_string()),
                expires_at: None,
            })
            .unwrap();
        let server = mock_workspace_with_refreshed_token("refreshed-token").await;
        let mut seen_refreshes = HashMap::new();

        assert_eq!(
            token_after_refreshes(&mut seen_refreshes, 0, &cache, &server).await,
            "cached-token"
        );
        assert_eq!(
            token_after_refreshes(&mut seen_refreshes, 1, &cache, &server).await,
            "refreshed-token"
        );
        assert_eq!(token_requests(&server).await, 1);
    }

    #[tokio::test]
    async fn loopback_token_endpoint_rejects_remote_plaintext_redirects() {
        for status in [307, 308] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/token"))
                .respond_with(ResponseTemplate::new(status).insert_header(
                    "Location",
                    format!("{}/redirected", server.uri()).replace("127.0.0.1", "0.0.0.0"),
                ))
                .mount(&server)
                .await;

            let flow = OAuthFlow::new(
                OidcEndpoints {
                    authorization_endpoint: "https://workspace.example/authorize".to_string(),
                    token_endpoint: format!("{}/token", server.uri()),
                },
                "databricks-cli".to_string(),
                "http://localhost".to_string(),
                vec!["all-apis".to_string(), "offline_access".to_string()],
            );

            let result = flow.refresh_token("loopback-refresh-secret").await;

            assert!(result.is_err(), "remote plaintext redirect was followed");
            assert_eq!(server.received_requests().await.unwrap().len(), 1);
        }
    }

    fn oidc_config(issuer: &str) -> OAuthConfig {
        OAuthConfig {
            issuer: issuer.to_string(),
            client_id: "goose-gateway".to_string(),
            scopes: vec!["openid".to_string(), "offline_access".to_string()],
            redirect_port: None,
        }
    }

    async fn mock_issuer(token_response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": server.uri(),
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri())
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(token_response)
            .mount(&server)
            .await;
        server
    }

    fn signed_in(
        directory: &tempfile::TempDir,
        issuer: &str,
        expires_in: chrono::TimeDelta,
        refresh_token: Option<&str>,
    ) -> (OidcSignIn, TokenCache) {
        let sign_in =
            OidcSignIn::with_cache_dir(directory.path().join("oauth"), &oidc_config(issuer));
        let cache = sign_in.token_cache();
        cache
            .save_token(&TokenData {
                access_token: "cached-token".to_string(),
                refresh_token: refresh_token.map(str::to_string),
                expires_at: Some(Utc::now() + expires_in),
            })
            .unwrap();
        (sign_in, cache)
    }

    #[tokio::test]
    async fn oidc_callback_server_uses_the_redirect_port_of_the_provider() {
        let issuer = mock_issuer(ResponseTemplate::new(200)).await;
        let directory = tempfile::tempdir().unwrap();
        let callback_port = |redirect_port: Option<u16>| {
            let mut config = oidc_config(&issuer.uri());
            config.redirect_port = redirect_port;
            let sign_in = OidcSignIn::with_cache_dir(directory.path().join("oauth"), &config);
            async move { sign_in.flow().await.unwrap().callback_port().unwrap() }
        };

        {
            let _env = env_lock::lock_env([("GOOSE_OAUTH_CALLBACK_PORT", None::<&str>)]);
            assert_eq!(callback_port(Some(8765)).await, 8765);
            assert_eq!(callback_port(Some(80)).await, 80);
            assert_eq!(callback_port(None).await, 0);
        }
        let _env = env_lock::lock_env([("GOOSE_OAUTH_CALLBACK_PORT", Some("9999"))]);
        assert_eq!(callback_port(None).await, 9999);
    }

    #[tokio::test]
    async fn oidc_redirect_url_has_a_port_only_when_the_provider_sets_one() {
        let issuer = mock_issuer(ResponseTemplate::new(200)).await;
        let directory = tempfile::tempdir().unwrap();

        for (redirect_port, port) in [(None, None), (Some(8765), Some(8765))] {
            let mut config = oidc_config(&issuer.uri());
            config.redirect_port = redirect_port;
            let sign_in = OidcSignIn::with_cache_dir(directory.path().join("oauth"), &config);

            let flow = sign_in.flow().await.unwrap();

            assert_eq!(
                Url::parse(&flow.redirect_url).unwrap().port(),
                port,
                "{redirect_port:?}"
            );
        }
    }

    #[test]
    fn oidc_token_cache_keeps_apart_settings_that_join_the_same() {
        let directory = tempfile::tempdir().unwrap();
        let cache_path = |issuer: &str, client_id: &str, scopes: &[&str]| {
            let config = OAuthConfig {
                issuer: issuer.to_string(),
                client_id: client_id.to_string(),
                scopes: scopes.iter().map(|scope| scope.to_string()).collect(),
                redirect_port: None,
            };
            OidcSignIn::with_cache_dir(directory.path().join("oauth"), &config)
                .token_cache()
                .cache_path
        };

        assert_ne!(
            cache_path("https://idp.example/a", "bc", &["openid"]),
            cache_path("https://idp.example/ab", "c", &["openid"])
        );
        assert_ne!(
            cache_path("https://idp.example", "goose", &["openid,email"]),
            cache_path("https://idp.example", "goose", &["openid", "email"])
        );
    }

    #[test]
    fn oidc_authorization_url_keeps_the_query_of_the_issuer_endpoint() {
        let flow = OAuthFlow::new(
            OidcEndpoints {
                authorization_endpoint: "https://idp.example/authorize?p=b2c_1_signin".to_string(),
                token_endpoint: "https://idp.example/token".to_string(),
            },
            "goose-gateway".to_string(),
            "http://localhost".to_string(),
            vec!["openid".to_string()],
        );

        let url =
            Url::parse(&flow.get_authorization_url_with_redirect("http://localhost:8765")).unwrap();
        let query: HashMap<String, String> = url.query_pairs().into_owned().collect();

        assert_eq!(url.path(), "/authorize");
        assert_eq!(query.get("p").map(String::as_str), Some("b2c_1_signin"));
        assert_eq!(query.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(
            query.get("redirect_uri").map(String::as_str),
            Some("http://localhost:8765")
        );
    }

    #[test]
    fn oidc_discovery_url_keeps_the_issuer_path() {
        for issuer in [
            "https://idp.example/realms/goose",
            "https://idp.example/realms/goose/",
        ] {
            let sign_in = OidcSignIn::with_cache_dir(PathBuf::new(), &oidc_config(issuer));
            assert_eq!(
                sign_in.discovery_url().unwrap().as_str(),
                "https://idp.example/realms/goose/.well-known/openid-configuration"
            );
        }
    }

    #[tokio::test]
    async fn oidc_discovery_rejects_another_issuer() {
        let server = mock_issuer(ResponseTemplate::new(500)).await;
        let url = Url::parse(&format!(
            "{}/.well-known/openid-configuration",
            server.uri()
        ))
        .unwrap();

        let error = discover_endpoints(&url, Some("https://idp.example/realms/goose"))
            .await
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("expected https://idp.example/realms/goose"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn oidc_without_a_saved_token_is_not_configured() {
        let directory = tempfile::tempdir().unwrap();
        let sign_in = OidcSignIn::with_cache_dir(
            directory.path().join("oauth"),
            &oidc_config("https://idp.example"),
        );

        let error = sign_in
            .cached_or_refreshed(&sign_in.token_cache(), false)
            .await
            .unwrap_err();

        assert_eq!(error, ProviderError::NotConfigured);
        assert!(!sign_in.is_signed_in());
    }

    #[tokio::test]
    async fn oidc_uses_a_valid_token_without_requests() {
        // Keycloak issues five-minute access tokens by default.
        for expires_in in [chrono::TimeDelta::hours(1), chrono::TimeDelta::minutes(4)] {
            let server = mock_issuer(ResponseTemplate::new(500)).await;
            let directory = tempfile::tempdir().unwrap();
            let (sign_in, cache) =
                signed_in(&directory, &server.uri(), expires_in, Some("refresh-token"));

            let token = sign_in.cached_or_refreshed(&cache, false).await.unwrap();

            assert_eq!(token, "cached-token", "{expires_in}");
            assert!(
                server.received_requests().await.unwrap().is_empty(),
                "{expires_in}"
            );
        }
    }

    #[tokio::test]
    async fn oidc_refreshes_a_token_about_to_expire() {
        let server = mock_issuer(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "new-token",
            "expires_in": 300
        })))
        .await;
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, cache) = signed_in(
            &directory,
            &server.uri(),
            chrono::TimeDelta::seconds(30),
            Some("refresh-token"),
        );

        let token = sign_in.cached_or_refreshed(&cache, false).await.unwrap();

        assert_eq!(token, "new-token");
        assert_eq!(token_requests(&server).await, 1);
    }

    #[tokio::test]
    async fn oidc_refreshes_an_expired_token() {
        let server = mock_issuer(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "new-token",
            "refresh_token": "new-refresh-token",
            "expires_in": 3600
        })))
        .await;
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, cache) = signed_in(
            &directory,
            &server.uri(),
            chrono::TimeDelta::minutes(-1),
            Some("refresh-token"),
        );

        let token = sign_in.cached_or_refreshed(&cache, false).await.unwrap();

        assert_eq!(token, "new-token");
        let saved = cache.read_token().unwrap();
        assert_eq!(saved.access_token, "new-token");
        assert_eq!(saved.refresh_token.as_deref(), Some("new-refresh-token"));
        let requests = server.received_requests().await.unwrap();
        let refresh = requests
            .iter()
            .find(|request| request.url.path() == "/token")
            .unwrap();
        let body = String::from_utf8_lossy(&refresh.body);
        assert!(body.contains("grant_type=refresh_token"), "{body}");
        assert!(body.contains("refresh_token=refresh-token"), "{body}");
    }

    #[tokio::test]
    async fn oidc_rejected_refresh_signs_out() {
        let server = mock_issuer(
            ResponseTemplate::new(400).set_body_json(serde_json::json!({"error": "invalid_grant"})),
        )
        .await;
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, cache) = signed_in(
            &directory,
            &server.uri(),
            chrono::TimeDelta::minutes(-1),
            Some("refresh-token"),
        );

        let error = sign_in
            .cached_or_refreshed(&cache, false)
            .await
            .unwrap_err();

        assert!(
            matches!(error, ProviderError::Authentication(_)),
            "{error:?}"
        );
        assert!(!sign_in.is_signed_in());
        assert_eq!(
            sign_in
                .cached_or_refreshed(&cache, false)
                .await
                .unwrap_err(),
            ProviderError::NotConfigured
        );
    }

    #[tokio::test]
    async fn oidc_keeps_a_valid_token_when_refresh_fails() {
        let server = mock_issuer(ResponseTemplate::new(503)).await;
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, cache) = signed_in(
            &directory,
            &server.uri(),
            chrono::TimeDelta::minutes(1),
            Some("refresh-token"),
        );

        let token = sign_in.cached_or_refreshed(&cache, false).await.unwrap();

        assert_eq!(token, "cached-token");
        assert_eq!(token_requests(&server).await, 1);
        assert!(sign_in.is_signed_in());
    }

    #[tokio::test]
    async fn oidc_expired_token_with_failing_refresh_is_retryable() {
        let server = mock_issuer(ResponseTemplate::new(503)).await;
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, cache) = signed_in(
            &directory,
            &server.uri(),
            chrono::TimeDelta::minutes(-1),
            Some("refresh-token"),
        );

        let error = sign_in
            .cached_or_refreshed(&cache, false)
            .await
            .unwrap_err();

        assert!(matches!(error, ProviderError::ServerError(_)), "{error:?}");
        assert!(sign_in.is_signed_in());
    }

    #[tokio::test]
    async fn oidc_forced_refresh_does_not_reuse_the_rejected_token() {
        let server = mock_issuer(ResponseTemplate::new(503)).await;
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, cache) = signed_in(
            &directory,
            &server.uri(),
            chrono::TimeDelta::hours(1),
            Some("refresh-token"),
        );

        let error = sign_in.cached_or_refreshed(&cache, true).await.unwrap_err();

        assert!(matches!(error, ProviderError::ServerError(_)), "{error:?}");
        assert_eq!(token_requests(&server).await, 1);
    }

    #[tokio::test]
    async fn oidc_expired_token_without_refresh_token_is_not_configured() {
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, cache) = signed_in(
            &directory,
            "https://idp.example",
            chrono::TimeDelta::minutes(-1),
            None,
        );

        let error = sign_in
            .cached_or_refreshed(&cache, false)
            .await
            .unwrap_err();

        assert_eq!(error, ProviderError::NotConfigured);
        assert!(!sign_in.is_signed_in());
    }

    #[test]
    fn oidc_sign_out_removes_the_tokens() {
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, _cache) = signed_in(
            &directory,
            "https://idp.example",
            chrono::TimeDelta::hours(1),
            Some("refresh-token"),
        );
        assert!(sign_in.is_signed_in());

        sign_in.sign_out().unwrap();

        assert!(!sign_in.is_signed_in());
        sign_in.sign_out().unwrap();
    }

    fn auth_provider(
        directory: &tempfile::TempDir,
        name: &str,
        issuer: &str,
        token: &str,
        refresh_token: Option<&str>,
    ) -> OidcAuthProvider {
        let sign_in = OidcSignIn::with_cache_dir(directory.path().join(name), &oidc_config(issuer));
        sign_in
            .token_cache()
            .save_token(&TokenData {
                access_token: token.to_string(),
                refresh_token: refresh_token.map(str::to_string),
                expires_at: Some(Utc::now() + chrono::TimeDelta::hours(1)),
            })
            .unwrap();
        OidcAuthProvider::new(sign_in)
    }

    #[tokio::test]
    async fn oidc_rejected_token_of_one_provider_does_not_sign_out_another() {
        let directory = tempfile::tempdir().unwrap();
        let rejected = auth_provider(
            &directory,
            "rejected",
            "https://idp.example",
            "rejected-token",
            Some("refresh-token"),
        );
        let other = auth_provider(
            &directory,
            "other",
            "https://idp.example",
            "other-token",
            None,
        );
        other.get_auth_header().await.unwrap();

        rejected.refresh_credentials().await.unwrap();

        let (_, header) = other.get_auth_header().await.unwrap();
        assert_eq!(header, "Bearer other-token");
        assert!(other.sign_in.is_signed_in());
    }

    #[tokio::test]
    async fn oidc_forced_refresh_that_failed_is_tried_again() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": server.uri(),
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri())
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "new-token",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;
        let directory = tempfile::tempdir().unwrap();
        let provider = auth_provider(
            &directory,
            "gateway",
            &server.uri(),
            "rejected-token",
            Some("refresh-token"),
        );

        provider.get_auth_header().await.unwrap();
        provider.refresh_credentials().await.unwrap();
        let unavailable = provider.get_auth_header().await.unwrap_err();
        let (_, header) = provider.get_auth_header().await.unwrap();

        assert!(
            matches!(
                ProviderError::from(unavailable),
                ProviderError::ServerError(_)
            ),
            "the first refresh hit the 503"
        );
        assert_eq!(header, "Bearer new-token");
        assert_eq!(token_requests(&server).await, 2);
    }

    #[tokio::test]
    async fn oidc_token_of_a_new_sign_in_is_not_treated_as_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let provider = auth_provider(
            &directory,
            "gateway",
            "https://idp.example",
            "rejected-token",
            None,
        );

        provider.get_auth_header().await.unwrap();
        provider.refresh_credentials().await.unwrap();
        let signed_out = provider.get_auth_header().await.unwrap_err();
        provider
            .sign_in
            .token_cache()
            .save_token(&TokenData {
                access_token: "new-sign-in-token".to_string(),
                refresh_token: None,
                expires_at: Some(Utc::now() + chrono::TimeDelta::hours(1)),
            })
            .unwrap();
        let (_, header) = provider.get_auth_header().await.unwrap();

        assert!(
            matches!(
                ProviderError::from(signed_out),
                ProviderError::NotConfigured
            ),
            "without a refresh token the rejected token signs out"
        );
        assert_eq!(header, "Bearer new-sign-in-token");
    }

    #[tokio::test]
    async fn oidc_sign_in_that_returns_after_a_sign_out_saves_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let sign_in = OidcSignIn::with_cache_dir(
            directory.path().join("oauth"),
            &oidc_config("https://idp.example"),
        );
        let token = TokenData {
            access_token: "signed-in-token".to_string(),
            refresh_token: Some("refresh-token".to_string()),
            expires_at: Some(Utc::now() + chrono::TimeDelta::hours(1)),
        };

        let before_sign_out = sign_in.sign_outs();
        sign_in.save_sign_in(&token, before_sign_out).await.unwrap();
        assert!(sign_in.is_signed_in());

        let before_sign_out = sign_in.sign_outs();
        sign_in.sign_out().unwrap();
        let saved = sign_in.save_sign_in(&token, before_sign_out).await;

        assert!(saved.is_err());
        assert!(!sign_in.is_signed_in());
        assert!(!directory.path().join("oauth").exists());
    }

    #[tokio::test]
    async fn oidc_waits_for_another_process_that_refreshes_the_token() {
        use fs2::FileExt;

        let server = mock_issuer(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "token-of-this-process",
            "refresh_token": "refresh-token-of-this-process",
            "expires_in": 3600
        })))
        .await;
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, cache) = signed_in(
            &directory,
            &server.uri(),
            chrono::TimeDelta::minutes(-1),
            Some("refresh-token"),
        );
        let other_process = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(sign_in.lock_path())
            .unwrap();
        other_process.lock_exclusive().unwrap();

        let waiting_sign_in = sign_in.clone();
        let waiting = tokio::spawn(async move { waiting_sign_in.access_token(None).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let waited = !waiting.is_finished();
        cache
            .save_token(&TokenData {
                access_token: "token-of-the-other-process".to_string(),
                refresh_token: Some("rotated-refresh-token".to_string()),
                expires_at: Some(Utc::now() + chrono::TimeDelta::hours(1)),
            })
            .unwrap();
        FileExt::unlock(&other_process).unwrap();
        let token = waiting.await.unwrap();

        assert!(waited, "the refresh waits for the other process");
        assert_eq!(token, Ok("token-of-the-other-process".to_string()));
        assert_eq!(token_requests(&server).await, 0);
    }

    #[tokio::test]
    async fn oidc_refresh_is_saved_when_the_caller_gives_up() {
        let server = mock_issuer(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({
                    "access_token": "new-token",
                    "refresh_token": "new-refresh-token",
                    "expires_in": 3600
                }))
                .set_delay(std::time::Duration::from_millis(500)),
        )
        .await;
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, cache) = signed_in(
            &directory,
            &server.uri(),
            chrono::TimeDelta::minutes(-1),
            Some("refresh-token"),
        );

        let gave_up = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            sign_in.access_token(None),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(1000)).await;

        assert!(gave_up.is_err(), "the caller gave up during the refresh");
        let saved = cache.read_token().unwrap();
        assert_eq!(saved.access_token, "new-token");
        assert_eq!(saved.refresh_token.as_deref(), Some("new-refresh-token"));
    }

    #[tokio::test]
    async fn oidc_sign_out_during_a_refresh_is_not_undone() {
        let server = mock_issuer(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({
                    "access_token": "new-token",
                    "refresh_token": "new-refresh-token",
                    "expires_in": 3600
                }))
                .set_delay(std::time::Duration::from_millis(800)),
        )
        .await;
        let directory = tempfile::tempdir().unwrap();
        let (sign_in, cache) = signed_in(
            &directory,
            &server.uri(),
            chrono::TimeDelta::minutes(-1),
            Some("refresh-token"),
        );
        let refreshing = sign_in.clone();
        let refresh = tokio::spawn(async move { refreshing.access_token(None).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        sign_in.sign_out().unwrap();
        let result = refresh.await.unwrap();

        assert_eq!(result, Err(ProviderError::NotConfigured));
        assert!(cache.read_token().is_none());
        assert!(!sign_in.is_signed_in());
    }

    #[test]
    fn oidc_tokens_of_each_provider_name_get_their_own_dir_in_the_oauth_dir() {
        let _root = crate::config::paths::IsolatedPathRoot::new();
        let oauth_dir = Paths::in_config_dir("oauth");

        for (name, directory) in [
            ("custom_gateway", "custom_gateway"),
            ("custom_z_ai", "custom_z_ai"),
            ("custom_z.ai", "custom_z%2Eai"),
            ("custom_Gateway", "custom_%47ateway"),
            ("100%", "100%25"),
            ("custom_ü", "custom_%C3%BC"),
            ("..", "%2E%2E"),
            ("../../outside", "%2E%2E%2F%2E%2E%2Foutside"),
            ("a/b\\c", "a%2Fb%5Cc"),
            ("", "%"),
        ] {
            let sign_in = OidcSignIn::new(name, &oidc_config("https://idp.example"));
            assert_eq!(sign_in.cache_dir, oauth_dir.join(directory), "{name}");
        }
    }

    fn oidc_provider(engine: &str, base_url: &str, issuer: &str) -> DeclarativeProviderConfig {
        oi_kit_providers::declarative::deserialize_provider_config(
            &serde_json::json!({
                "name": format!("custom_{engine}_gateway"),
                "engine": engine,
                "display_name": "Gateway",
                "base_url": base_url,
                "supports_streaming": true,
                "oauth": {
                    "issuer": issuer,
                    "client_id": "goose-gateway",
                    "scopes": ["openid", "offline_access"]
                }
            })
            .to_string(),
        )
        .unwrap()
    }

    fn save_token(config: &DeclarativeProviderConfig, access_token: &str) -> TokenCache {
        let cache = OidcSignIn::new(&config.name, config.oauth.as_ref().unwrap()).token_cache();
        cache
            .save_token(&TokenData {
                access_token: access_token.to_string(),
                refresh_token: Some("refresh-token".to_string()),
                expires_at: Some(Utc::now() + chrono::TimeDelta::hours(1)),
            })
            .unwrap();
        cache
    }

    fn authorization_headers(requests: &[wiremock::Request]) -> Vec<(String, Option<String>)> {
        requests
            .iter()
            .map(|request| {
                let header = |name: &str| {
                    request
                        .headers
                        .get(name)
                        .map(|value| value.to_str().unwrap().to_string())
                };
                (
                    header("authorization").unwrap_or_default(),
                    header("x-api-key"),
                )
            })
            .collect()
    }

    #[test]
    fn oidc_providers_with_the_same_settings_keep_their_own_model_inventory() {
        let first = oidc_provider(
            "openai",
            "https://gateway.example/v1",
            "https://idp.example",
        );
        let mut second = first.clone();
        second.name = "custom_openai_gateway_for_another_account".to_string();
        let inventory_key = |config: &DeclarativeProviderConfig| {
            crate::providers::inventory::declarative_inventory_identity(config)
                .unwrap()
                .into_identity()
                .unwrap()
                .inventory_key
        };

        assert_ne!(inventory_key(&first), inventory_key(&second));
        assert_eq!(inventory_key(&first), inventory_key(&first.clone()));
    }

    #[tokio::test]
    async fn oidc_each_sign_in_keeps_its_own_model_inventory() {
        let _root = crate::config::paths::IsolatedPathRoot::new();
        let config = oidc_provider(
            "openai",
            "https://gateway.example/v1",
            "https://idp.example",
        );
        let sign_in = OidcSignIn::new(&config.name, config.oauth.as_ref().unwrap());
        let inventory_key = || {
            crate::providers::inventory::declarative_inventory_identity(&config)
                .unwrap()
                .into_identity()
                .unwrap()
                .inventory_key
        };
        let token = |access_token: &str| TokenData {
            access_token: access_token.to_string(),
            refresh_token: Some("refresh-token".to_string()),
            expires_at: Some(Utc::now() + chrono::TimeDelta::hours(1)),
        };

        sign_in
            .save_sign_in(&token("account-a-token"), sign_in.sign_outs())
            .await
            .unwrap();
        let account_a = inventory_key();
        sign_in
            .token_cache()
            .save_token(&token("account-a-refreshed-token"))
            .unwrap();
        let account_a_refreshed = inventory_key();
        sign_in.sign_out().unwrap();
        sign_in
            .save_sign_in(&token("account-b-token"), sign_in.sign_outs())
            .await
            .unwrap();
        let account_b = inventory_key();

        assert_eq!(account_a, account_a_refreshed);
        assert_ne!(account_a, account_b);
    }

    #[tokio::test]
    async fn oidc_provider_with_a_missing_required_setting_is_not_configured() {
        let _root = crate::config::paths::IsolatedPathRoot::new();
        let mut config = oidc_provider(
            "openai",
            "https://gateway.example/v1",
            "https://idp.example",
        );
        config.env_vars = Some(vec![oi_kit_providers::declarative::EnvVarConfig {
            name: "OIDC_TEST_GATEWAY_TENANT".to_string(),
            required: true,
            secret: false,
            primary: None,
            description: None,
            default: None,
        }]);
        let mut registry = crate::providers::provider_registry::ProviderRegistry::new(None);
        crate::config::declarative_providers::register_declarative_provider(
            &mut registry,
            config.clone(),
            crate::providers::base::ProviderType::Custom,
        );
        save_token(&config, "cached-token");

        assert!(!registry.entries[&config.name].inventory_configured());
    }

    #[tokio::test]
    async fn oidc_provider_entry_signs_in_and_out_through_goose() {
        let _root = crate::config::paths::IsolatedPathRoot::new();
        let config = oidc_provider(
            "openai",
            "https://gateway.example/v1",
            "https://idp.example",
        );
        let mut plain = config.clone();
        plain.name = "custom_plain".to_string();
        plain.oauth = None;
        let mut registry = crate::providers::provider_registry::ProviderRegistry::new(None);
        for config in [config.clone(), plain] {
            crate::config::declarative_providers::register_declarative_provider(
                &mut registry,
                config,
                crate::providers::base::ProviderType::Custom,
            );
        }
        let entry = &registry.entries[&config.name];

        let keys = &entry.metadata().config_keys;
        assert!(keys.iter().any(|key| key.oauth_flow), "{keys:?}");
        assert!(
            !keys.iter().any(|key| key.name == "OPENAI_API_KEY"),
            "{keys:?}"
        );
        assert!(entry.sign_in().is_some());
        assert!(registry.entries["custom_plain"].sign_in().is_none());
        assert!(!entry.inventory_configured());

        save_token(&config, "cached-token");
        assert!(entry.inventory_configured());

        (entry.cleanup.clone().unwrap())().await.unwrap();
        assert!(!entry.inventory_configured());
    }

    #[tokio::test]
    async fn oidc_providers_send_the_token_as_bearer() {
        let _root = crate::config::paths::IsolatedPathRoot::new();
        let gateway = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [], "models": []})),
            )
            .mount(&gateway)
            .await;

        for engine in ["openai", "anthropic", "ollama"] {
            let config = oidc_provider(engine, &gateway.uri(), "https://idp.example");
            let token = format!("{engine}-token");
            save_token(&config, &token);
            let provider: Box<dyn crate::providers::base::Provider> = match engine {
                "openai" => Box::new(
                    crate::providers::openai_def::from_custom_config(config, None).unwrap(),
                ),
                "anthropic" => Box::new(
                    crate::providers::anthropic_def::from_custom_config(config, None).unwrap(),
                ),
                _ => Box::new(
                    crate::providers::ollama_def::from_custom_config(config, None).unwrap(),
                ),
            };
            let _ = provider.fetch_supported_models().await;

            let requests = gateway.received_requests().await.unwrap();
            gateway.reset().await;
            Mock::given(method("GET"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"data": [], "models": []})),
                )
                .mount(&gateway)
                .await;
            let headers = authorization_headers(&requests);
            assert!(!headers.is_empty(), "{engine}");
            for header in headers {
                assert_eq!(header, (format!("Bearer {token}"), None), "{engine}");
            }
        }
    }

    #[tokio::test]
    async fn oidc_provider_on_the_hugging_face_route_sends_the_token() {
        use crate::providers::huggingface::HuggingFaceProvider;

        let _root = crate::config::paths::IsolatedPathRoot::new();
        let gateway = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(chat_completion_stream())
                    .insert_header("content-type", "text/event-stream"),
            )
            .mount(&gateway)
            .await;
        let mut config = oidc_provider(
            "openai",
            &format!("{}/v1", gateway.uri()),
            "https://idp.example",
        );
        config.catalog_provider_id = Some("huggingface".to_string());
        assert!(HuggingFaceProvider::matches_declarative_config(&config));
        save_token(&config, "hugging-face-route-token");

        let provider = HuggingFaceProvider::from_custom_config(config, None).unwrap();
        complete(&provider).await.unwrap();

        let requests = gateway.received_requests().await.unwrap();
        assert_eq!(
            authorization_headers(&requests),
            [("Bearer hugging-face-route-token".to_string(), None)]
        );
    }

    #[tokio::test]
    async fn oidc_provider_on_the_ollama_cloud_route_sends_the_token_to_the_ollama_api() {
        use crate::providers::base::Provider as _;
        use crate::providers::ollama_cloud::OllamaCloudProvider;

        let _root = crate::config::paths::IsolatedPathRoot::new();
        let gateway = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"models": [{"name": "cloud-model", "model": "cloud-model"}]}),
            ))
            .mount(&gateway)
            .await;
        let mut config = oidc_provider(
            "openai",
            &format!("{}/v1", gateway.uri()),
            "https://idp.example",
        );
        config.catalog_provider_id = Some("ollama_cloud".to_string());
        assert!(OllamaCloudProvider::matches_declarative_config(&config));
        save_token(&config, "ollama-cloud-route-token");

        let provider = OllamaCloudProvider::from_custom_config(config, None).unwrap();
        let models = provider.fetch_supported_models().await;

        let requests = gateway.received_requests().await.unwrap();
        assert_eq!(
            authorization_headers(&requests),
            [("Bearer ollama-cloud-route-token".to_string(), None)]
        );
        assert_eq!(models.unwrap(), ["cloud-model"]);
    }

    #[tokio::test]
    async fn oidc_catalog_routes_refresh_the_token_their_model_list_rejects() {
        use crate::providers::base::Provider;
        use crate::providers::huggingface::HuggingFaceProvider;
        use crate::providers::ollama_cloud::OllamaCloudProvider;

        let _root = crate::config::paths::IsolatedPathRoot::new();
        let issuer = mock_issuer(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "fresh-token",
            "refresh_token": "fresh-refresh-token",
            "expires_in": 3600
        })))
        .await;
        let gateway = MockServer::start().await;
        for (models_path, models) in [
            (
                "/v1/models",
                serde_json::json!({"data": [{"id": "hugging-face-model"}]}),
            ),
            (
                "/api/tags",
                serde_json::json!({"models": [{"name": "cloud-model", "model": "cloud-model"}]}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(models_path))
                .and(wiremock::matchers::header(
                    "authorization",
                    "Bearer fresh-token",
                ))
                .respond_with(ResponseTemplate::new(200).set_body_json(models))
                .with_priority(1)
                .mount(&gateway)
                .await;
        }
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_json(serde_json::json!({"error": {"message": "invalid token"}})),
            )
            .mount(&gateway)
            .await;

        for catalog in ["huggingface", "ollama_cloud"] {
            let mut config =
                oidc_provider("openai", &format!("{}/v1", gateway.uri()), &issuer.uri());
            config.name = format!("custom_{catalog}_gateway");
            config.catalog_provider_id = Some(catalog.to_string());
            save_token(&config, "rejected-token");
            let provider: Box<dyn Provider> = if catalog == "huggingface" {
                Box::new(HuggingFaceProvider::from_custom_config(config, None).unwrap())
            } else {
                Box::new(OllamaCloudProvider::from_custom_config(config, None).unwrap())
            };

            assert!(
                provider.fetch_supported_models().await.is_err(),
                "{catalog}"
            );
            provider.refresh_credentials().await.unwrap();
            let models = provider.fetch_supported_models().await.unwrap();

            assert_eq!(models.len(), 1, "{catalog}");
        }
    }

    fn chat_completion_stream() -> String {
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            serde_json::json!({
                "choices": [{"delta": {"content": "hi", "role": "assistant"}, "index": 0}],
                "created": 1755133833,
                "id": "chatcmpl-test",
                "model": "test-model"
            })
        )
    }

    async fn complete(
        provider: &dyn crate::providers::base::Provider,
    ) -> Result<(), ProviderError> {
        provider
            .complete(
                &oi_kit_providers::model::ModelConfig::new("test-model"),
                "system",
                &[crate::conversation::message::Message::user().with_text("hello")],
                &[],
            )
            .await
            .map(|_| ())
    }

    #[tokio::test]
    async fn oidc_provider_refreshes_the_token_the_gateway_rejects() {
        let _root = crate::config::paths::IsolatedPathRoot::new();
        let issuer = mock_issuer(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "fresh-token",
            "refresh_token": "fresh-refresh-token",
            "expires_in": 3600
        })))
        .await;
        let gateway = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(wiremock::matchers::header(
                "authorization",
                "Bearer fresh-token",
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(chat_completion_stream())
                    .insert_header("content-type", "text/event-stream"),
            )
            .with_priority(1)
            .mount(&gateway)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_json(serde_json::json!({"error": {"message": "invalid token"}})),
            )
            .mount(&gateway)
            .await;
        let config = oidc_provider("openai", &format!("{}/v1", gateway.uri()), &issuer.uri());
        let cache = save_token(&config, "cached-token");
        let provider = crate::providers::openai_def::from_custom_config(config, None).unwrap();

        complete(&provider).await.unwrap();

        let requests = gateway.received_requests().await.unwrap();
        let headers: Vec<String> = authorization_headers(&requests)
            .into_iter()
            .map(|(authorization, _)| authorization)
            .collect();
        assert_eq!(headers, ["Bearer cached-token", "Bearer fresh-token"]);
        assert_eq!(token_requests(&issuer).await, 1);
        assert_eq!(cache.read_token().unwrap().access_token, "fresh-token");
    }

    #[tokio::test]
    async fn oidc_ollama_provider_refreshes_the_token_the_gateway_rejects() {
        let _root = crate::config::paths::IsolatedPathRoot::new();
        let issuer = mock_issuer(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "fresh-token",
            "refresh_token": "fresh-refresh-token",
            "expires_in": 3600
        })))
        .await;
        let gateway = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/show"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"capabilities": ["completion"]})),
            )
            .mount(&gateway)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(wiremock::matchers::header(
                "authorization",
                "Bearer fresh-token",
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(chat_completion_stream())
                    .insert_header("content-type", "text/event-stream"),
            )
            .with_priority(1)
            .mount(&gateway)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_json(serde_json::json!({"error": {"message": "invalid token"}})),
            )
            .mount(&gateway)
            .await;
        let config = oidc_provider("ollama", &gateway.uri(), &issuer.uri());
        let cache = save_token(&config, "cached-token");
        let provider = crate::providers::ollama_def::from_custom_config(config, None).unwrap();

        complete(&provider).await.unwrap();

        let chat_requests: Vec<_> = gateway
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|request| request.url.path() == "/v1/chat/completions")
            .collect();
        let headers: Vec<String> = authorization_headers(&chat_requests)
            .into_iter()
            .map(|(authorization, _)| authorization)
            .collect();
        assert_eq!(headers, ["Bearer cached-token", "Bearer fresh-token"]);
        assert_eq!(token_requests(&issuer).await, 1);
        assert_eq!(cache.read_token().unwrap().access_token, "fresh-token");
    }

    #[tokio::test]
    async fn oidc_ollama_model_list_without_sign_in_is_not_configured() {
        use crate::providers::base::Provider;
        use crate::providers::ollama_cloud::OllamaCloudProvider;

        let _root = crate::config::paths::IsolatedPathRoot::new();
        let gateway = MockServer::start().await;
        let ollama = oidc_provider("ollama", &gateway.uri(), "https://idp.example");
        let mut ollama_cloud = oidc_provider(
            "openai",
            &format!("{}/v1", gateway.uri()),
            "https://idp.example",
        );
        ollama_cloud.name = "custom_ollama_cloud_gateway".to_string();
        ollama_cloud.catalog_provider_id = Some("ollama_cloud".to_string());
        let providers: [Box<dyn Provider>; 2] = [
            Box::new(crate::providers::ollama_def::from_custom_config(ollama, None).unwrap()),
            Box::new(OllamaCloudProvider::from_custom_config(ollama_cloud, None).unwrap()),
        ];

        for provider in providers {
            assert_eq!(
                provider.fetch_supported_models().await,
                Err(ProviderError::NotConfigured),
                "{}",
                provider.get_name()
            );
        }
        assert!(gateway.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn oidc_provider_without_sign_in_is_not_configured() {
        let _root = crate::config::paths::IsolatedPathRoot::new();
        let gateway = MockServer::start().await;
        let config = oidc_provider(
            "openai",
            &format!("{}/v1", gateway.uri()),
            "https://idp.example",
        );
        let provider = crate::providers::openai_def::from_custom_config(config, None).unwrap();

        let error = complete(&provider).await.unwrap_err();

        assert_eq!(error, ProviderError::NotConfigured);
        assert!(gateway.received_requests().await.unwrap().is_empty());
    }
}
