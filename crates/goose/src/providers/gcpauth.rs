use async_trait::async_trait;
#[cfg(all(feature = "aws-lc-rs", not(feature = "native-tls")))]
use aws_lc_rs::signature::RsaKeyPair;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fmt, io};
use tokio::sync::RwLock;

/// Represents errors that can occur during GCP authentication.
///
/// This enum encompasses various error conditions that might arise during
/// the authentication process, including credential loading, token creation,
/// and token exchange operations.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// Error when loading credentials from the filesystem or environment
    #[error("Failed to load credentials: {0}")]
    Credentials(String),

    /// Error during JWT token creation
    #[error("Token creation failed: {0}")]
    TokenCreation(String),

    /// Error during OAuth token exchange
    #[error("Token exchange failed: {0}")]
    TokenExchange(String),
}

/// Represents an authentication token with its type and value.
///
/// This structure holds both the token type (e.g., "Bearer") and its
/// actual value, typically used for authentication with GCP services.
/// The token is obtained either through service account or user credentials.
#[derive(Debug, Clone)]
pub struct AuthToken {
    /// The type of the token (e.g., "Bearer")
    pub token_type: String,
    /// The actual token value
    pub token_value: String,
}

impl fmt::Display for AuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.token_type, self.token_value)
    }
}

/// Represents the types of Application Default Credentials (ADC) supported.
///
/// GCP supports multiple credential types for authentication. This enum
/// represents the two main types: authorized user and service account.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AdcCredentials {
    /// Credentials for an authorized user (typically from gcloud auth)
    AuthorizedUser(AuthorizedUserCredentials),
    /// Credentials for a service account
    ServiceAccount(ServiceAccountCredentials),
    /// Credentials for the GCP native default account
    #[serde(skip)]
    DefaultAccount(String),
}

#[derive(Debug)]
enum AdcSource {
    File(PathBuf),
    Metadata(String),
}

fn absolute_credentials_path(path: impl AsRef<Path>) -> Result<PathBuf, AuthError> {
    std::path::absolute(path)
        .map_err(|error| AuthError::Credentials(format!("Invalid credential path: {error}")))
}

impl AdcSource {
    async fn load(&self, fs_ops: &impl FilesystemOps) -> Result<AdcCredentials, AuthError> {
        match self {
            Self::File(path) => AdcCredentials::load_from_file(fs_ops, path).await,
            Self::Metadata(base_url) => AdcCredentials::load_from_metadata_server(base_url).await,
        }
    }
}

/// Credentials for an authorized user account.
///
/// These credentials are typically obtained through interactive login
/// with the gcloud CLI tool.
#[derive(Debug, Deserialize)]
struct AuthorizedUserCredentials {
    /// OAuth 2.0 client ID
    client_id: String,
    /// OAuth 2.0 client secret
    client_secret: String,
    /// OAuth 2.0 refresh token
    refresh_token: String,
    /// URI for token refresh requests
    #[serde(default = "default_token_uri")]
    token_uri: String,
}

/// Credentials for a service account.
///
/// These credentials are typically obtained from a JSON key file
/// downloaded from the Google Cloud Console.
#[derive(Debug, Deserialize)]
struct ServiceAccountCredentials {
    /// Service account email address
    client_email: String,
    /// The private key from JSON credential for signing JWT tokens
    private_key: String,
    /// URI for token exchange requests
    token_uri: String,
}

#[cfg(all(feature = "aws-lc-rs", not(feature = "native-tls")))]
fn rsa_key_pair_from_pem(private_key: &str) -> Result<RsaKeyPair, AuthError> {
    let invalid_key =
        |e: &dyn fmt::Display| AuthError::TokenCreation(format!("Invalid private key: {}", e));
    let pem = pem::parse(private_key).map_err(|e| invalid_key(&e))?;
    match pem.tag() {
        "PRIVATE KEY" => RsaKeyPair::from_pkcs8(pem.contents()),
        "RSA PRIVATE KEY" => RsaKeyPair::from_der(pem.contents()),
        tag => return Err(invalid_key(&format!("unsupported PEM type {}", tag))),
    }
    .map_err(|e| invalid_key(&e))
}

#[cfg(all(feature = "aws-lc-rs", not(feature = "native-tls")))]
fn sign_rs256(private_key: &str, message: &[u8]) -> Result<Vec<u8>, AuthError> {
    use aws_lc_rs::{rand::SystemRandom, signature::RSA_PKCS1_SHA256};

    let key_pair = rsa_key_pair_from_pem(private_key)?;
    let mut signature = vec![0; key_pair.public_modulus_len()];
    key_pair
        .sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            message,
            &mut signature,
        )
        .map_err(|e| AuthError::TokenCreation(format!("Failed to sign JWT: {e}")))?;
    Ok(signature)
}

#[cfg(feature = "native-tls")]
fn sign_rs256(private_key: &str, message: &[u8]) -> Result<Vec<u8>, AuthError> {
    use openssl::{
        hash::MessageDigest,
        pkey::{Id, PKey},
        rsa::Padding,
        sign::Signer,
    };

    let invalid_key =
        |e: &dyn fmt::Display| AuthError::TokenCreation(format!("Invalid private key: {e}"));
    let pem = pem::parse(private_key).map_err(|e| invalid_key(&e))?;
    let key = match pem.tag() {
        "PRIVATE KEY" => PKey::private_key_from_pkcs8(pem.contents()),
        "RSA PRIVATE KEY" => PKey::private_key_from_der(pem.contents()),
        tag => return Err(invalid_key(&format!("unsupported PEM type {tag}"))),
    }
    .map_err(|e| invalid_key(&e))?;
    if key.id() != Id::RSA || !(2048..=8192).contains(&key.bits()) {
        return Err(invalid_key(&"RS256 requires a 2048–8192 bit RSA key"));
    }

    let signing_error = |e| AuthError::TokenCreation(format!("Failed to sign JWT: {e}"));
    let mut signer = Signer::new(MessageDigest::sha256(), &key).map_err(signing_error)?;
    signer
        .set_rsa_padding(Padding::PKCS1)
        .map_err(signing_error)?;
    signer.update(message).map_err(signing_error)?;
    signer.sign_to_vec().map_err(signing_error)
}

#[cfg(not(any(feature = "native-tls", feature = "aws-lc-rs")))]
fn sign_rs256(_: &str, _: &[u8]) -> Result<Vec<u8>, AuthError> {
    Err(AuthError::TokenCreation(
        "Service account signing requires a crypto backend".into(),
    ))
}

/// Returns the default OAuth 2.0 token endpoint.
fn default_token_uri() -> String {
    "https://oauth2.googleapis.com/token".to_string()
}

/// A trait that defines operations for interacting with the filesystem.
///
/// This trait provides an abstraction over filesystem operations, primarily
/// for reading credential files. It enables testing through mock implementations.
#[async_trait]
pub trait FilesystemOps {
    /// Reads the contents of a file into a string.
    ///
    /// # Arguments
    /// * `path` - The path to the file to read
    ///
    /// # Returns
    /// * `Result<String, io::Error>` - The contents of the file or an error
    async fn read_to_string(&self, path: &Path) -> Result<String, io::Error>;
}

/// A trait that defines operations for accessing environment variables.
///
/// This trait provides an abstraction over environment variable access,
/// enabling testing through mock implementations.
pub trait EnvOps {
    /// Retrieves the value of an environment variable.
    ///
    /// # Arguments
    /// * `key` - The name of the environment variable
    ///
    /// # Returns
    /// * `Result<String, env::VarError>` - The value of the variable or an error if not found
    fn get_var(&self, key: &str) -> Result<String, env::VarError>;
}

/// A concrete implementation of FilesystemOps using the actual filesystem.
///
/// This implementation uses tokio's async filesystem operations for
/// reading files in an asynchronous manner.
pub struct RealFilesystemOps;

/// A concrete implementation of EnvOps using the actual environment.
///
/// This implementation directly accesses system environment variables
/// through the standard library.
pub struct RealEnvOps;

#[async_trait]
impl FilesystemOps for RealFilesystemOps {
    async fn read_to_string(&self, path: &Path) -> Result<String, io::Error> {
        tokio::fs::read_to_string(path).await
    }
}

impl EnvOps for RealEnvOps {
    fn get_var(&self, key: &str) -> Result<String, env::VarError> {
        env::var(key)
    }
}

impl AdcCredentials {
    /// Loads credentials from the default locations.
    /// https://cloud.google.com/docs/authentication/application-default-credentials#personal
    ///
    /// Attempts to load credentials in the following order:
    /// 1. GOOGLE_APPLICATION_CREDENTIALS environment variable
    /// 2. Default gcloud credentials path (~/.config/gcloud/application_default_credentials.json)
    /// 3. Metadata server if running in GCP
    async fn load_impl(
        fs_ops: &impl FilesystemOps,
        env_ops: &impl EnvOps,
        metadata_base_url: &str,
    ) -> Result<(AdcSource, Self), AuthError> {
        match env_ops.get_var("GOOGLE_APPLICATION_CREDENTIALS") {
            Ok(cred_path) => {
                let source = AdcSource::File(absolute_credentials_path(&cred_path)?);
                let credentials = source.load(fs_ops).await?;
                return Ok((source, credentials));
            }
            Err(env::VarError::NotPresent) => {}
            Err(error) => {
                return Err(AuthError::Credentials(format!(
                    "Failed to read GOOGLE_APPLICATION_CREDENTIALS: {}",
                    error
                )));
            }
        }

        // Try default gcloud credentials path
        if let Ok(default_path) = Self::get_default_credentials_path(env_ops) {
            let path = absolute_credentials_path(default_path)?;
            match fs_ops.read_to_string(&path).await {
                Ok(content) => {
                    return Ok((AdcSource::File(path), Self::parse_file_contents(&content)?))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(AuthError::Credentials(format!(
                        "Failed to read credentials from {}: {}",
                        path.display(),
                        error
                    )));
                }
            }
        }

        // Try metadata server if running on GCP
        if let Ok(creds) = Self::load_from_metadata_server(metadata_base_url).await {
            return Ok((AdcSource::Metadata(metadata_base_url.to_owned()), creds));
        }

        Err(AuthError::Credentials(
            "No valid credentials found in any location".to_string(),
        ))
    }

    async fn load_from_file(fs_ops: &impl FilesystemOps, path: &Path) -> Result<Self, AuthError> {
        let content = fs_ops.read_to_string(path).await.map_err(|e| {
            AuthError::Credentials(format!(
                "Failed to read credentials from {}: {}",
                path.display(),
                e
            ))
        })?;

        Self::parse_file_contents(&content)
    }

    fn parse_file_contents(content: &str) -> Result<Self, AuthError> {
        serde_json::from_str(content)
            .map_err(|e| AuthError::Credentials(format!("Invalid credentials format: {}", e)))
    }

    fn get_default_credentials_path(env_ops: &impl EnvOps) -> Result<PathBuf, AuthError> {
        let (env_var, subpath) = if cfg!(windows) {
            ("APPDATA", "gcloud\\application_default_credentials.json")
        } else {
            (
                "HOME",
                ".config/gcloud/application_default_credentials.json",
            )
        };

        env_ops
            .get_var(env_var)
            .map(|dir| PathBuf::from(dir).join(subpath))
            .map_err(|_| {
                AuthError::Credentials("Could not determine user home directory".to_string())
            })
    }

    async fn load_from_metadata_server(base_url: &str) -> Result<Self, AuthError> {
        let client = reqwest::Client::new();
        let metadata_path = "/computeMetadata/v1/instance/service-accounts/default/token";

        let response = client
            .get(format!("{}{}", base_url, metadata_path))
            .header("Metadata-Flavor", "Google")
            .send()
            .await
            .map_err(|e| {
                AuthError::Credentials(format!("Metadata server request failed: {}", e))
            })?;

        if !response.status().is_success() {
            return Err(AuthError::Credentials(
                "Not running on GCP or metadata server unavailable".to_string(),
            ));
        }

        // Note: When using metadata server, we have access to the OAuth2 access token
        // that can be used to authenticate applications.
        // However, this token expires. Better to keep the base_url, and fetch a new token
        // when needed
        Ok(AdcCredentials::DefaultAccount(base_url.to_string()))
    }
}

/// Claims structure for JWT tokens.
///
/// These claims are included in the JWT token used for service account
/// authentication.
#[derive(Debug, Serialize)]
struct JwtClaims {
    /// Token issuer (service account email)
    iss: String,
    /// Token subject (service account email)
    sub: String,
    /// Service account scope within role
    scope: String,
    /// Token audience (OAuth endpoint)
    aud: String,
    /// Token issued at timestamp
    iat: u64,
    /// Token expiration timestamp
    exp: u64,
}

/// Holds a cached token and its expiration time.
///
/// Used internally to implement token caching and automatic refresh.
#[derive(Debug, Clone)]
struct CachedToken {
    /// The cached authentication token
    token: AuthToken,
    /// When the token will expire
    expires_at: Instant,
}

/// Response structure for token exchange requests.
#[derive(Debug, Deserialize, Clone)]
struct TokenResponse {
    /// The access token string
    access_token: String,
    /// Token lifetime in seconds
    expires_in: u64,
    /// Token type (e.g., "Bearer")
    #[serde(default)]
    token_type: String,
}

/// Handles authentication with Google Cloud Platform services.
///
/// This struct manages the complete authentication lifecycle including:
/// - Loading and validating credentials
/// - Creating and refreshing tokens
/// - Caching tokens for efficient reuse
/// - Managing concurrent access through atomic operations
///
/// It supports both service account and authorized user authentication methods,
/// automatically selecting the appropriate method based on available credentials.
/// ```
#[derive(Debug)]
pub struct GcpAuth {
    source: AdcSource,
    /// The loaded credentials (service account or authorized user)
    credentials: RwLock<AdcCredentials>,
    /// HTTP client for making token exchange requests
    client: reqwest::Client,
    /// Thread-safe cache for the current token
    cached_token: Arc<RwLock<Option<CachedToken>>>,
}

impl GcpAuth {
    /// Creates a new GCP authentication handler.
    ///
    /// Initializes the authentication handler by:
    /// 1. Loading credentials from default locations
    /// 2. Setting up an HTTP client for token requests
    /// 3. Initializing the token cache
    ///
    /// The credentials are loaded in the following order:
    /// 1. GOOGLE_APPLICATION_CREDENTIALS environment variable
    /// 2. Default gcloud credentials path
    /// 3. GCP metadata server (when running on GCP)
    ///
    /// # Returns
    /// * `Result<Self, AuthError>` - A new GcpAuth instance or an error if initialization fails
    pub async fn new() -> Result<Self, AuthError> {
        Self::new_impl(
            &RealFilesystemOps,
            &RealEnvOps,
            "http://metadata.google.internal",
        )
        .await
    }

    pub(super) async fn new_impl(
        fs_ops: &impl FilesystemOps,
        env_ops: &impl EnvOps,
        metadata_base_url: &str,
    ) -> Result<Self, AuthError> {
        let (source, credentials) =
            AdcCredentials::load_impl(fs_ops, env_ops, metadata_base_url).await?;
        Ok(Self {
            source,
            credentials: RwLock::new(credentials),
            client: reqwest::Client::new(),
            cached_token: Arc::new(RwLock::new(None)),
        })
    }

    /// Reloads the initially selected source, allowing replacement credentials at the same path.
    /// A missing or invalid file is an error, never a reason to discover another identity.
    pub async fn refresh_credentials(&self) -> Result<(), AuthError> {
        let reloaded = self.source.load(&RealFilesystemOps).await?;
        *self.credentials.write().await = reloaded;
        *self.cached_token.write().await = None;
        Ok(())
    }

    /// Retrieves a valid authentication token.
    ///
    /// This method implements an efficient token management strategy:
    /// 1. Checks the cache for a valid token
    /// 2. Returns the cached token if not expired
    /// 3. Obtains a new token if needed or expired
    /// 4. Uses double-checked locking for thread safety
    ///
    /// The returned token includes a type (usually "Bearer") and the actual
    /// token value used for authentication with GCP services.
    ///
    /// # Returns
    /// * `Result<AuthToken, AuthError>` - A valid authentication token or an error
    pub async fn get_token(&self) -> Result<AuthToken, AuthError> {
        // Try read lock first for better concurrency
        if let Some(cached) = self.cached_token.read().await.as_ref() {
            if cached.expires_at > Instant::now() {
                return Ok(cached.token.clone());
            }
        }

        // Take write lock only if needed
        let mut token_guard = self.cached_token.write().await;

        // Double-check expiration after acquiring write lock
        if let Some(cached) = token_guard.as_ref() {
            if cached.expires_at > Instant::now() {
                return Ok(cached.token.clone());
            }
        }

        // Get new token
        let token_response = match &*self.credentials.read().await {
            AdcCredentials::ServiceAccount(creds) => self.get_service_account_token(creds).await?,
            AdcCredentials::AuthorizedUser(creds) => self.get_authorized_user_token(creds).await?,
            AdcCredentials::DefaultAccount(creds) => self.get_default_access_token(creds).await?,
        };

        let auth_token = AuthToken {
            token_type: if token_response.token_type.is_empty() {
                "Bearer".to_string()
            } else {
                token_response.token_type
            },
            token_value: token_response.access_token,
        };

        let expires_at = Instant::now()
            + Duration::from_secs(
                token_response.expires_in.saturating_sub(30), // 30 second buffer
            );

        *token_guard = Some(CachedToken {
            token: auth_token.clone(),
            expires_at,
        });

        Ok(auth_token)
    }

    /// Creates a JWT token for service account authentication.
    ///
    /// # Arguments
    /// * `creds` - Service account credentials for signing the token
    ///
    /// # Returns
    /// * `Result<String>` - A signed JWT token
    fn create_jwt_token(&self, creds: &ServiceAccountCredentials) -> Result<String, AuthError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| AuthError::TokenCreation(e.to_string()))?
            .as_secs();

        let claims = JwtClaims {
            iss: creds.client_email.clone(),
            sub: creds.client_email.clone(),
            scope: "https://www.googleapis.com/auth/cloud-platform".to_string(),
            aud: creds.token_uri.clone(),
            iat: now,
            exp: now + 3600, // 1 hours validity
        };

        let claims = serde_json::to_vec(&claims)
            .map_err(|e| AuthError::TokenCreation(format!("Failed to create JWT: {}", e)))?;
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(r#"{"typ":"JWT","alg":"RS256"}"#),
            URL_SAFE_NO_PAD.encode(claims)
        );

        let signature = sign_rs256(&creds.private_key, signing_input.as_bytes())?;

        Ok(format!(
            "{}.{}",
            signing_input,
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }

    /// Exchanges a token or assertion for an access token.
    ///
    /// # Arguments
    /// * `token_uri` - The token exchange endpoint
    /// * `params` - Parameters for the token exchange request
    ///
    /// # Returns
    /// * `Result<TokenResponse>` - The token exchange response
    async fn exchange_token(
        &self,
        token_uri: &str,
        params: &[(&str, &str)],
    ) -> Result<TokenResponse, AuthError> {
        let response = self
            .client
            .post(token_uri)
            .form(params)
            .send()
            .await
            .map_err(|e| AuthError::TokenExchange(e.to_string()))?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(AuthError::TokenExchange(format!(
                "Status {}: {}",
                status, error_text
            )));
        }

        response
            .json::<TokenResponse>()
            .await
            .map_err(|e| AuthError::TokenExchange(format!("Invalid response: {}", e)))
    }

    /// Gets a token using service account credentials.
    ///
    /// # Arguments
    /// * `creds` - Service account credentials
    ///
    /// # Returns
    /// * `Result<TokenResponse>` - The token response
    async fn get_service_account_token(
        &self,
        creds: &ServiceAccountCredentials,
    ) -> Result<TokenResponse, AuthError> {
        let jwt = self.create_jwt_token(creds)?;
        let params = [
            ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
            ("assertion", &jwt),
            ("scope", "https://www.googleapis.com/auth/cloud-platform"),
        ];

        self.exchange_token(&creds.token_uri, &params).await
    }

    /// Gets a token using authorized user credentials.
    ///
    /// # Arguments
    /// * `creds` - Authorized user credentials
    ///
    /// # Returns
    /// * `Result<TokenResponse>` - The token response
    async fn get_authorized_user_token(
        &self,
        creds: &AuthorizedUserCredentials,
    ) -> Result<TokenResponse, AuthError> {
        let params = [
            ("client_id", creds.client_id.as_str()),
            ("client_secret", creds.client_secret.as_str()),
            ("refresh_token", creds.refresh_token.as_str()),
            ("grant_type", "refresh_token"),
            ("scope", "https://www.googleapis.com/auth/cloud-platform"),
        ];

        self.exchange_token(&creds.token_uri, &params).await
    }

    /// Gets a token directly from the GCP metadata endpoint.
    ///
    /// # Arguments
    /// * `base_url` - Default Access Token base url
    ///
    /// # Returns
    /// * `Result<TokenResponse>` - The token response
    async fn get_default_access_token(&self, base_url: &str) -> Result<TokenResponse, AuthError> {
        let metadata_path = "/computeMetadata/v1/instance/service-accounts/default/token";
        let response = self
            .client
            .get(format!("{}{}", base_url, metadata_path))
            .header("Metadata-Flavor", "Google")
            .send()
            .await
            .map_err(|e| AuthError::TokenExchange(e.to_string()))?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(AuthError::TokenExchange(format!(
                "Status {}: {}",
                status, error_text
            )));
        }

        response
            .json::<TokenResponse>()
            .await
            .map_err(|e| AuthError::TokenExchange(format!("Invalid response: {}", e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockall::predicate::eq;
    use wiremock::matchers::{header, method, path};
    // Only import what we need
    use wiremock::{Mock, MockServer, ResponseTemplate};

    mockall::mock! {
        #[derive(Debug)]
        FilesystemOpsMock {}

        #[async_trait]
        impl FilesystemOps for FilesystemOpsMock {
            async fn read_to_string(&self, path: &Path) -> Result<String, std::io::Error>;
        }
    }

    mockall::mock! {
        #[derive(Debug)]
        EnvOpsMock {}

        impl EnvOps for EnvOpsMock {
            fn get_var(&self, key: &str) -> Result<String, env::VarError>;
        }
    }

    struct TestContext {
        fs_mock: MockFilesystemOpsMock,
        env_mock: MockEnvOpsMock,
        mock_server: Option<MockServer>,
    }

    impl TestContext {
        fn new() -> Self {
            Self {
                fs_mock: MockFilesystemOpsMock::new(),
                env_mock: MockEnvOpsMock::new(),
                mock_server: None,
            }
        }

        async fn with_metadata_server(mut self) -> Self {
            self.mock_server = Some(MockServer::start().await);
            self
        }
    }

    fn default_credentials_path(home: impl AsRef<Path>) -> PathBuf {
        let suffix = if cfg!(windows) {
            "gcloud\\application_default_credentials.json"
        } else {
            ".config/gcloud/application_default_credentials.json"
        };
        std::path::absolute(home.as_ref().join(suffix)).unwrap()
    }

    #[cfg(any(feature = "native-tls", feature = "aws-lc-rs"))]
    static SERVICE_ACCOUNT_TEST_KEY: std::sync::LazyLock<Vec<u8>> =
        std::sync::LazyLock::new(|| {
            #[cfg(feature = "native-tls")]
            {
                use openssl::{pkey::Id, pkey_ctx::PkeyCtx};
                let mut ctx = PkeyCtx::new_id(Id::RSA).unwrap();
                ctx.keygen_init().unwrap();
                ctx.set_rsa_keygen_bits(2048).unwrap();
                ctx.keygen().unwrap().private_key_to_pkcs8().unwrap()
            }
            #[cfg(not(feature = "native-tls"))]
            {
                use aws_lc_rs::{
                    encoding::AsDer,
                    rsa::{KeyPair, KeySize},
                };
                let key = KeyPair::generate(KeySize::Rsa2048).unwrap();
                key.as_der().unwrap().as_ref().to_vec()
            }
        });

    fn mock_service_account() -> ServiceAccountCredentials {
        ServiceAccountCredentials {
            client_email: "test@test.com".to_string(),
            #[cfg(any(feature = "native-tls", feature = "aws-lc-rs"))]
            private_key: {
                use pkcs8::der::Decode;
                let key = pkcs8::PrivateKeyInfoRef::from_der(&SERVICE_ACCOUNT_TEST_KEY).unwrap();
                pem::encode(&pem::Pem::new(
                    "RSA PRIVATE KEY",
                    key.private_key.as_bytes(),
                ))
            },
            #[cfg(not(any(feature = "native-tls", feature = "aws-lc-rs")))]
            private_key: String::new(),
            token_uri: "https://oauth2.googleapis.com/token".to_string(),
        }
    }

    fn mock_authorized_user() -> AuthorizedUserCredentials {
        AuthorizedUserCredentials {
            client_id: "test_client".to_string(),
            client_secret: "test_secret".to_string(),
            refresh_token: "test_refresh".to_string(),
            token_uri: "https://oauth2.googleapis.com/token".to_string(),
        }
    }

    // Helper function to create a test GcpAuth instance with credentials
    async fn create_test_auth_with_creds(creds: AdcCredentials) -> GcpAuth {
        GcpAuth {
            source: AdcSource::File(PathBuf::from("unused-test-credentials.json")),
            credentials: RwLock::new(creds),
            client: reqwest::Client::new(),
            cached_token: Arc::new(RwLock::new(None)),
        }
    }

    #[tokio::test]
    async fn test_token_caching() {
        let auth = GcpAuth {
            source: AdcSource::File(PathBuf::from("unused-test-credentials.json")),
            credentials: RwLock::new(AdcCredentials::ServiceAccount(mock_service_account())),
            client: reqwest::Client::new(),
            cached_token: Arc::new(RwLock::new(Some(CachedToken {
                token: AuthToken {
                    token_type: "Bearer".to_string(),
                    token_value: "cached_token".to_string(),
                },
                expires_at: Instant::now() + Duration::from_secs(3600),
            }))),
        };

        // First call should return cached token
        let token1 = auth.get_token().await.unwrap();
        assert_eq!(token1.token_value, "cached_token");

        // Second call should return same cached token
        let token2 = auth.get_token().await.unwrap();
        assert_eq!(token2.token_value, "cached_token");
    }

    #[tokio::test]
    async fn test_token_expiration() {
        let auth = GcpAuth {
            source: AdcSource::File(PathBuf::from("unused-test-credentials.json")),
            credentials: RwLock::new(AdcCredentials::ServiceAccount(mock_service_account())),
            client: reqwest::Client::new(),
            cached_token: Arc::new(RwLock::new(Some(CachedToken {
                token: AuthToken {
                    token_type: "Bearer".to_string(),
                    token_value: "expired_token".to_string(),
                },
                expires_at: Instant::now() - Duration::from_secs(1),
            }))),
        };

        // Should fail as token is expired and real credentials aren't available
        let result = auth.get_token().await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_invalid_credentials() {
        let auth = create_test_auth_with_creds(AdcCredentials::ServiceAccount(
            ServiceAccountCredentials {
                client_email: "".to_string(),
                private_key: "invalid".to_string(),
                token_uri: "https://invalid.example.com".to_string(),
            },
        ))
        .await;

        let result = auth.get_token().await;
        assert!(result.is_err());
        match result {
            Err(AuthError::TokenCreation(_)) => (),
            _ => panic!("Expected TokenCreationError"),
        }
    }

    #[tokio::test]
    async fn test_concurrent_token_access() {
        let auth = Arc::new(GcpAuth {
            source: AdcSource::File(PathBuf::from("unused-test-credentials.json")),
            credentials: RwLock::new(AdcCredentials::ServiceAccount(mock_service_account())),
            client: reqwest::Client::new(),
            cached_token: Arc::new(RwLock::new(Some(CachedToken {
                token: AuthToken {
                    token_type: "Bearer".to_string(),
                    token_value: "concurrent_token".to_string(),
                },
                expires_at: Instant::now() + Duration::from_secs(3600),
            }))),
        });

        let mut handles = vec![];

        // Spawn multiple concurrent token requests
        for _ in 0..10 {
            let auth_clone = Arc::clone(&auth);
            handles.push(tokio::spawn(async move {
                auth_clone.get_token().await.unwrap()
            }));
        }

        // All requests should return the same cached token
        for handle in handles {
            let token = handle.await.unwrap();
            assert_eq!(token.token_value, "concurrent_token");
        }
    }

    #[cfg(any(feature = "native-tls", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn test_token_refresh_race_condition() {
        let tokens = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "refreshed",
                "expires_in": 3600,
            })))
            .expect(1)
            .mount(&tokens)
            .await;

        let credentials = ServiceAccountCredentials {
            token_uri: format!("{}/token", tokens.uri()),
            ..mock_service_account()
        };
        let auth = Arc::new(GcpAuth {
            source: AdcSource::File(PathBuf::from("unused-test-credentials.json")),
            credentials: RwLock::new(AdcCredentials::ServiceAccount(credentials)),
            client: reqwest::Client::new(),
            cached_token: Arc::new(RwLock::new(Some(CachedToken {
                token: AuthToken {
                    token_type: "Bearer".to_string(),
                    token_value: "expired".to_string(),
                },
                expires_at: Instant::now(),
            }))),
        });

        let mut handles = vec![];
        for _ in 0..5 {
            let auth = Arc::clone(&auth);
            handles.push(tokio::spawn(async move { auth.get_token().await.unwrap() }));
        }
        for handle in handles {
            assert_eq!(handle.await.unwrap().token_value, "refreshed");
        }
    }

    #[tokio::test]
    async fn test_authorized_user_token() {
        let auth = GcpAuth {
            source: AdcSource::File(PathBuf::from("unused-test-credentials.json")),
            credentials: RwLock::new(AdcCredentials::AuthorizedUser(mock_authorized_user())),
            client: reqwest::Client::new(),
            cached_token: Arc::new(RwLock::new(None)),
        };

        // This should fail since we can't actually make the token exchange request
        let result = auth.get_token().await;
        assert!(result.is_err());
        match result {
            Err(AuthError::TokenExchange(_)) => (),
            _ => panic!("Expected TokenExchangeError"),
        }
    }

    #[cfg(not(any(feature = "native-tls", feature = "aws-lc-rs")))]
    #[test]
    fn service_account_signing_requires_a_backend() {
        let err = sign_rs256("", b"test").unwrap_err();
        assert!(
            matches!(err, AuthError::TokenCreation(message) if message.contains("crypto backend"))
        );
    }

    #[cfg(feature = "native-tls")]
    #[test]
    fn rs256_rejects_non_rsa_pkcs8() {
        use openssl::{nid::Nid, pkey::Id, pkey_ctx::PkeyCtx};

        let mut ctx = PkeyCtx::new_id(Id::EC).unwrap();
        ctx.keygen_init().unwrap();
        ctx.set_ec_paramgen_curve_nid(Nid::X9_62_PRIME256V1)
            .unwrap();
        let key = ctx.keygen().unwrap();
        let pem = String::from_utf8(key.private_key_to_pem_pkcs8().unwrap()).unwrap();
        assert!(matches!(
            sign_rs256(&pem, b"test"),
            Err(AuthError::TokenCreation(_))
        ));
    }

    #[cfg(any(feature = "native-tls", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn test_service_account_jwt_creation() {
        let auth = GcpAuth {
            source: AdcSource::File(PathBuf::from("unused-test-credentials.json")),
            credentials: RwLock::new(AdcCredentials::ServiceAccount(mock_service_account())),
            client: reqwest::Client::new(),
            cached_token: Arc::new(RwLock::new(None)),
        };

        let creds = mock_service_account();
        let jwt = auth.create_jwt_token(&creds);
        assert!(jwt.is_ok(), "JWT creation failed: {:?}", jwt.err());
        assert_jwt_signed_by(&jwt.unwrap(), &creds);
    }

    #[cfg(any(feature = "native-tls", feature = "aws-lc-rs"))]
    #[tokio::test]
    async fn test_service_account_jwt_creation_with_pkcs8_key() {
        let auth = GcpAuth {
            source: AdcSource::File(PathBuf::from("unused-test-credentials.json")),
            credentials: RwLock::new(AdcCredentials::ServiceAccount(mock_service_account())),
            client: reqwest::Client::new(),
            cached_token: Arc::new(RwLock::new(None)),
        };
        let mock = mock_service_account();
        let creds = ServiceAccountCredentials {
            private_key: pem::encode(&pem::Pem::new(
                "PRIVATE KEY",
                SERVICE_ACCOUNT_TEST_KEY.as_slice(),
            )),
            ..mock
        };

        let jwt = auth.create_jwt_token(&creds).unwrap();
        assert_jwt_signed_by(&jwt, &creds);
    }

    #[cfg(any(feature = "native-tls", feature = "aws-lc-rs"))]
    fn assert_jwt_signed_by(jwt: &str, creds: &ServiceAccountCredentials) {
        let (signing_input, signature) = jwt.rsplit_once('.').unwrap();
        let (header, claims) = signing_input.split_once('.').unwrap();

        assert_eq!(
            URL_SAFE_NO_PAD.decode(header).unwrap(),
            br#"{"typ":"JWT","alg":"RS256"}"#
        );

        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap();
        assert_eq!(claims["iss"], creds.client_email);
        assert_eq!(claims["sub"], creds.client_email);
        assert_eq!(claims["aud"], creds.token_uri);
        assert_eq!(
            claims["scope"],
            "https://www.googleapis.com/auth/cloud-platform"
        );

        let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
        #[cfg(feature = "native-tls")]
        {
            use openssl::{hash::MessageDigest, pkey::PKey, sign::Verifier};
            let key = PKey::private_key_from_pkcs8(&SERVICE_ACCOUNT_TEST_KEY).unwrap();
            let mut verifier = Verifier::new(MessageDigest::sha256(), &key).unwrap();
            verifier.update(signing_input.as_bytes()).unwrap();
            assert!(verifier.verify(&signature).unwrap());
        }
        #[cfg(not(feature = "native-tls"))]
        {
            use aws_lc_rs::signature::{
                KeyPair as _, UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256,
            };
            let key_pair = rsa_key_pair_from_pem(&creds.private_key).unwrap();
            UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key_pair.public_key().as_ref())
                .verify(signing_input.as_bytes(), &signature)
                .expect("JWT signature should verify with the service account public key");
        }
    }

    #[tokio::test]
    async fn test_load_from_env_credentials() {
        let mut context = TestContext::new();

        // Mock environment variable
        context
            .env_mock
            .expect_get_var()
            .with(eq("GOOGLE_APPLICATION_CREDENTIALS"))
            .times(1)
            .return_once(|_| Ok("/path/to/credentials.json".to_string()));

        // Mock file content - convert &str to String for comparison
        let creds_content = r#"{
            "type": "service_account",
            "client_email": "test@example.com",
            "private_key": "-----BEGIN PRIVATE KEY-----\nMIIE...test...key\n-----END PRIVATE KEY-----\n",
            "token_uri": "https://oauth2.googleapis.com/token"
        }"#;

        context
            .fs_mock
            .expect_read_to_string()
            .with(eq(
                absolute_credentials_path("/path/to/credentials.json").unwrap()
            ))
            .times(1)
            .return_once(move |_| Ok(creds_content.to_string()));

        let result = AdcCredentials::load_impl(
            &context.fs_mock,
            &context.env_mock,
            "http://metadata.example.com",
        )
        .await;

        assert!(result.is_ok());
        if let Ok((_, AdcCredentials::ServiceAccount(sa))) = result {
            assert_eq!(sa.client_email, "test@example.com");
            assert!(sa.private_key.contains("test...key"));
        } else {
            panic!("Expected ServiceAccount credentials");
        }
    }

    #[tokio::test]
    async fn test_valid_default_credentials_load() {
        let mut context = TestContext::new();

        // Mock environment variables
        context
            .env_mock
            .expect_get_var()
            .with(eq("GOOGLE_APPLICATION_CREDENTIALS"))
            .times(1)
            .return_once(|_| Err(env::VarError::NotPresent));

        let home_var = if cfg!(windows) { "APPDATA" } else { "HOME" };
        context
            .env_mock
            .expect_get_var()
            .with(eq(home_var))
            .times(1)
            .return_once(|_| Ok("/home/testuser".to_string()));

        // Mock file content
        let creds_content = r#"{
        "type": "authorized_user",
        "client_id": "test_client",
        "client_secret": "test_secret",
        "refresh_token": "test_refresh"
    }"#;

        let expected_path = default_credentials_path("/home/testuser");

        context
            .fs_mock
            .expect_read_to_string()
            .with(eq(expected_path.clone()))
            .times(1)
            .return_once(move |_| Ok(creds_content.to_string()));

        let result = AdcCredentials::load_impl(
            &context.fs_mock,
            &context.env_mock,
            "http://metadata.example.com",
        )
        .await;

        if let Ok((_, AdcCredentials::AuthorizedUser(au))) = result {
            assert_eq!(au.client_id, "test_client");
            assert_eq!(au.client_secret, "test_secret");
            assert_eq!(au.refresh_token, "test_refresh");
        } else {
            panic!("Expected AuthorizedUser credentials");
        }
    }

    #[tokio::test]
    async fn test_absent_default_credentials_fall_back_to_metadata() {
        let mut context = TestContext::new();

        // Mock environment variable lookups to fail
        context
            .env_mock
            .expect_get_var()
            .with(eq("GOOGLE_APPLICATION_CREDENTIALS"))
            .times(1)
            .return_once(|_| Err(env::VarError::NotPresent));

        let home_var = if cfg!(windows) { "APPDATA" } else { "HOME" };
        context
            .env_mock
            .expect_get_var()
            .with(eq(home_var))
            .times(1)
            .return_once(|_| Ok("/home/testuser".to_string()));

        context
            .fs_mock
            .expect_read_to_string()
            .with(eq(default_credentials_path("/home/testuser")))
            .times(1)
            .return_once(|_| Err(io::Error::new(io::ErrorKind::NotFound, "missing")));

        // Initialize mock server
        let context = context.with_metadata_server().await;
        let mock_server = context
            .mock_server
            .as_ref()
            .expect("Mock server should be initialized");

        // Define expected token values
        let expected_token = "test_token";
        let expected_type = "Bearer";
        let expected_expires = 3600;

        // Configure mock response
        Mock::given(method("GET"))
            .and(path(
                "/computeMetadata/v1/instance/service-accounts/default/token",
            ))
            .and(header("Metadata-Flavor", "Google"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": expected_token,
                "expires_in": expected_expires,
                "token_type": expected_type,
            })))
            .mount(mock_server)
            .await;

        let result =
            AdcCredentials::load_impl(&context.fs_mock, &context.env_mock, &mock_server.uri())
                .await;

        if let Ok((_, AdcCredentials::DefaultAccount(base_url))) = result {
            assert_eq!(base_url, mock_server.uri());
        } else {
            panic!("Expected DefaultAccount credentials");
        }

        assert_eq!(mock_server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_malformed_default_credentials_do_not_fall_back_to_metadata() {
        let mut context = TestContext::new();

        context
            .env_mock
            .expect_get_var()
            .with(eq("GOOGLE_APPLICATION_CREDENTIALS"))
            .times(1)
            .return_once(|_| Err(env::VarError::NotPresent));
        context
            .env_mock
            .expect_get_var()
            .with(eq(if cfg!(windows) { "APPDATA" } else { "HOME" }))
            .times(1)
            .return_once(|_| Ok("/home/testuser".to_string()));
        context
            .fs_mock
            .expect_read_to_string()
            .with(eq(default_credentials_path("/home/testuser")))
            .times(1)
            .return_once(|_| Ok("invalid json".to_string()));

        let context = context.with_metadata_server().await;
        let mock_server = context.mock_server.as_ref().unwrap();
        let result =
            AdcCredentials::load_impl(&context.fs_mock, &context.env_mock, &mock_server.uri())
                .await;

        assert!(
            matches!(result, Err(AuthError::Credentials(message)) if message.contains("Invalid credentials format"))
        );
        assert!(mock_server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_unreadable_default_credentials_do_not_fall_back_to_metadata() {
        let mut context = TestContext::new();

        context
            .env_mock
            .expect_get_var()
            .with(eq("GOOGLE_APPLICATION_CREDENTIALS"))
            .times(1)
            .return_once(|_| Err(env::VarError::NotPresent));
        context
            .env_mock
            .expect_get_var()
            .with(eq(if cfg!(windows) { "APPDATA" } else { "HOME" }))
            .times(1)
            .return_once(|_| Ok("/home/testuser".to_string()));
        context
            .fs_mock
            .expect_read_to_string()
            .with(eq(default_credentials_path("/home/testuser")))
            .times(1)
            .return_once(|_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "permission denied",
                ))
            });

        let context = context.with_metadata_server().await;
        let mock_server = context.mock_server.as_ref().unwrap();
        let result =
            AdcCredentials::load_impl(&context.fs_mock, &context.env_mock, &mock_server.uri())
                .await;

        assert!(
            matches!(result, Err(AuthError::Credentials(message)) if message.contains("Failed to read credentials"))
        );
        assert!(mock_server.received_requests().await.unwrap().is_empty());
    }

    async fn assert_explicit_credentials_error(
        file_result: Result<String, io::Error>,
        expected_message: &str,
    ) {
        let mut context = TestContext::new();
        context
            .env_mock
            .expect_get_var()
            .with(eq("GOOGLE_APPLICATION_CREDENTIALS"))
            .times(1)
            .return_once(|_| Ok("/path/to/credentials.json".to_string()));
        context
            .fs_mock
            .expect_read_to_string()
            .with(eq(
                absolute_credentials_path("/path/to/credentials.json").unwrap()
            ))
            .times(1)
            .return_once(move |_| file_result);

        let context = context.with_metadata_server().await;
        let mock_server = context.mock_server.as_ref().unwrap();
        let result =
            AdcCredentials::load_impl(&context.fs_mock, &context.env_mock, &mock_server.uri())
                .await;

        assert!(
            matches!(result, Err(AuthError::Credentials(message)) if message.contains(expected_message))
        );
        assert!(mock_server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_malformed_explicit_credentials_do_not_fall_back() {
        assert_explicit_credentials_error(
            Ok("invalid json".to_string()),
            "Invalid credentials format",
        )
        .await;
    }

    #[tokio::test]
    async fn test_unreadable_explicit_credentials_do_not_fall_back() {
        assert_explicit_credentials_error(
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "permission denied",
            )),
            "Failed to read credentials",
        )
        .await;
    }

    #[tokio::test]
    async fn test_missing_explicit_credentials_do_not_fall_back() {
        assert_explicit_credentials_error(
            Err(io::Error::new(io::ErrorKind::NotFound, "missing")),
            "Failed to read credentials",
        )
        .await;
    }

    #[tokio::test]
    async fn test_no_credentials_found() {
        let mut context = TestContext::new();

        // Mock all credential sources to fail
        context
            .env_mock
            .expect_get_var()
            .with(eq("GOOGLE_APPLICATION_CREDENTIALS"))
            .times(1)
            .return_once(|_| Err(env::VarError::NotPresent));

        context
            .env_mock
            .expect_get_var()
            .with(eq(if cfg!(windows) { "APPDATA" } else { "HOME" }))
            .times(1)
            .return_once(|_| Err(env::VarError::NotPresent));

        let context = context.with_metadata_server().await;
        let result = AdcCredentials::load_impl(
            &context.fs_mock,
            &context.env_mock,
            &context.mock_server.as_ref().unwrap().uri(),
        )
        .await;
        assert!(matches!(result, Err(AuthError::Credentials(_))));
    }

    fn file_environment(directory: &std::path::Path, explicit: bool) -> MockEnvOpsMock {
        let mut env = MockEnvOpsMock::new();
        let home = directory.to_string_lossy().into_owned();
        let path = default_credentials_path(directory);
        env.expect_get_var()
            .with(eq("GOOGLE_APPLICATION_CREDENTIALS"))
            .times(1)
            .return_once(move |_| {
                if explicit {
                    Ok(path.to_str().unwrap().to_owned())
                } else {
                    Err(env::VarError::NotPresent)
                }
            });
        if !explicit {
            env.expect_get_var()
                .with(eq(if cfg!(windows) { "APPDATA" } else { "HOME" }))
                .times(1)
                .return_once(move |_| Ok(home));
        }
        env
    }

    fn user_credentials(client_id: &str, token_uri: &str) -> String {
        serde_json::json!({
            "type": "authorized_user",
            "client_id": client_id,
            "client_secret": "test-secret",
            "refresh_token": "test-refresh",
            "token_uri": token_uri,
        })
        .to_string()
    }

    #[test_case::test_case(false; "well_known_file")]
    #[test_case::test_case(true; "explicit_file")]
    #[tokio::test]
    async fn refresh_missing_file_preserves_source_and_cache(explicit: bool) {
        let directory = tempfile::tempdir().unwrap();
        let path = default_credentials_path(directory.path());
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(&path, user_credentials("original", "http://unused.invalid"))
            .await
            .unwrap();
        let metadata = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&metadata)
            .await;
        let auth = GcpAuth::new_impl(
            &RealFilesystemOps,
            &file_environment(directory.path(), explicit),
            &metadata.uri(),
        )
        .await
        .unwrap();
        *auth.cached_token.write().await = Some(CachedToken {
            token: AuthToken {
                token_type: "Bearer".into(),
                token_value: "original-token".into(),
            },
            expires_at: Instant::now() + Duration::from_secs(3600),
        });

        tokio::fs::remove_file(&path).await.unwrap();
        assert!(matches!(
            auth.refresh_credentials().await,
            Err(AuthError::Credentials(_))
        ));
        assert!(matches!(&*auth.credentials.read().await,
            AdcCredentials::AuthorizedUser(user) if user.client_id == "original"));
        assert_eq!(
            auth.get_token().await.unwrap().token_value,
            "original-token"
        );
        assert!(metadata.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn refresh_reloads_replacement_file_and_invalidates_cached_token() {
        let directory = tempfile::tempdir().unwrap();
        let path = default_credentials_path(directory.path());
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        let tokens = MockServer::start().await;
        for account in ["original", "replacement"] {
            Mock::given(method("POST"))
                .and(wiremock::matchers::body_string_contains(format!(
                    "client_id={account}"
                )))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "access_token": account, "expires_in": 3600,
                })))
                .expect(1)
                .mount(&tokens)
                .await;
        }
        tokio::fs::write(&path, user_credentials("original", &tokens.uri()))
            .await
            .unwrap();
        let metadata = MockServer::start().await;
        let auth = GcpAuth::new_impl(
            &RealFilesystemOps,
            &file_environment(directory.path(), false),
            &metadata.uri(),
        )
        .await
        .unwrap();
        assert_eq!(auth.get_token().await.unwrap().token_value, "original");

        tokio::fs::write(&path, "invalid json").await.unwrap();
        assert!(auth.refresh_credentials().await.is_err());
        assert_eq!(auth.get_token().await.unwrap().token_value, "original");
        tokio::fs::write(&path, user_credentials("replacement", &tokens.uri()))
            .await
            .unwrap();
        auth.refresh_credentials().await.unwrap();
        assert_eq!(auth.get_token().await.unwrap().token_value, "replacement");
        assert!(metadata.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn refresh_metadata_source_ignores_new_file_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let metadata = MockServer::start().await;
        Mock::given(method("GET"))
            .and(header("Metadata-Flavor", "Google"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "metadata-token", "expires_in": 3600,
            })))
            .expect(5)
            .mount(&metadata)
            .await;
        let auth = GcpAuth::new_impl(
            &RealFilesystemOps,
            &file_environment(directory.path(), false),
            &metadata.uri(),
        )
        .await
        .unwrap();
        assert_eq!(
            auth.get_token().await.unwrap().token_value,
            "metadata-token"
        );
        let path = default_credentials_path(directory.path());
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(path, user_credentials("new-file", "http://unused.invalid"))
            .await
            .unwrap();
        auth.refresh_credentials().await.unwrap();
        assert!(auth.cached_token.read().await.is_none());
        assert_eq!(
            auth.get_token().await.unwrap().token_value,
            "metadata-token"
        );
        auth.cached_token.write().await.as_mut().unwrap().expires_at =
            Instant::now() - Duration::from_secs(1);
        assert_eq!(
            auth.get_token().await.unwrap().token_value,
            "metadata-token"
        );
    }

    #[tokio::test]
    async fn selected_relative_file_path_is_anchored_at_creation() {
        let mut fs = MockFilesystemOpsMock::new();
        let mut env = MockEnvOpsMock::new();
        env.expect_get_var()
            .with(eq("GOOGLE_APPLICATION_CREDENTIALS"))
            .times(1)
            .return_once(|_| Ok("relative-credentials.json".into()));
        let expected = std::env::current_dir()
            .unwrap()
            .join("relative-credentials.json");
        fs.expect_read_to_string()
            .with(eq(expected.clone()))
            .times(1)
            .return_once(|_| Ok(user_credentials("original", "http://unused.invalid")));
        let auth = GcpAuth::new_impl(&fs, &env, "http://unused.invalid")
            .await
            .unwrap();
        assert!(matches!(auth.source, AdcSource::File(path) if path == expected));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn selected_adc_file_preserves_non_utf8_path_at_read() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let expected = Path::new("/fixture")
            .join(OsStr::from_bytes(b"workspace-\xff"))
            .join("selection.json");
        let source = AdcSource::File(expected.clone());
        let mut fs = MockFilesystemOpsMock::new();
        fs.expect_read_to_string()
            .with(eq(expected))
            .times(1)
            .return_once(|_| Err(io::ErrorKind::NotFound.into()));

        assert!(matches!(
            source.load(&fs).await,
            Err(AuthError::Credentials(_))
        ));
    }
}
