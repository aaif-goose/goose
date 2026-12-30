use rmcp::transport::auth::{AuthError, CredentialStore, StoredCredentials};
use serde::{Deserialize, Serialize};

use crate::config::Config;

#[derive(Serialize, Deserialize)]
struct PersistedCredentials {
    #[serde(flatten)]
    credentials: StoredCredentials,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    requested_scopes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resource_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trusted_issuer: Option<String>,
}

/// Goose-specific credential store that uses the Config system
///
/// This implementation stores OAuth credentials in the goose configuration
/// system, which handles secure storage (e.g., keychain integration).

#[derive(Clone)]
pub struct GooseCredentialStore {
    name: String,
    resource_url: Option<String>,
    trusted_issuer: Option<String>,
}

impl GooseCredentialStore {
    pub fn new(name: String) -> Self {
        Self {
            name,
            resource_url: None,
            trusted_issuer: None,
        }
    }

    pub(super) fn for_resource(name: String, url: &str) -> Self {
        Self {
            name,
            resource_url: Some(url.to_owned()),
            trusted_issuer: None,
        }
    }

    pub(super) fn with_trusted_issuer(mut self, issuer: Option<String>) -> Self {
        self.trusted_issuer = issuer;
        self
    }

    #[cfg(feature = "mcp-connection-test")]
    pub(super) fn bound_credentials(&self) -> Option<(StoredCredentials, Option<Vec<String>>)> {
        let resource = self.resource_url.as_ref()?;
        let stored = self.load_for_policy().ok()??;
        (stored.resource_url.as_ref() == Some(resource))
            .then_some((stored.credentials, stored.requested_scopes))
    }

    fn secret_key(&self) -> String {
        format!("oauth_creds_{}", self.name)
    }

    fn load_persisted(&self) -> Result<Option<PersistedCredentials>, AuthError> {
        let config = Config::global();
        let key = self.secret_key();

        match config.get_secret::<PersistedCredentials>(&key) {
            Ok(credentials) => Ok(Some(credentials)),
            Err(_) => Ok(None),
        }
    }

    fn load_for_policy(&self) -> Result<Option<PersistedCredentials>, AuthError> {
        Ok(self.load_persisted()?.filter(|stored| {
            self.resource_url.is_none()
                || (stored.trusted_issuer == self.trusted_issuer
                    && self.trusted_issuer.as_ref().is_none_or(|issuer| {
                        stored.resource_url == self.resource_url
                            && stored.credentials.issuer.as_ref() == Some(issuer)
                    }))
        }))
    }

    fn save_persisted(&self, credentials: PersistedCredentials) -> Result<(), AuthError> {
        let config = Config::global();
        let key = self.secret_key();

        config
            .set_secret(&key, &credentials)
            .map_err(|e| AuthError::InternalError(format!("Failed to save credentials: {}", e)))
    }

    pub fn load_requested_scopes(&self) -> Result<Option<Vec<String>>, AuthError> {
        Ok(self
            .load_for_policy()?
            .and_then(|credentials| credentials.requested_scopes))
    }

    pub fn save_with_requested_scopes(
        &self,
        credentials: StoredCredentials,
        requested_scopes: Option<Vec<String>>,
    ) -> Result<(), AuthError> {
        // A refresh can retain a binding established during authorization. It
        // cannot establish one for a legacy grant or a different destination.
        let resource_url = self
            .load_for_policy()?
            .and_then(|stored| stored.resource_url)
            .filter(|url| Some(url) == self.resource_url.as_ref());
        self.save_persisted(PersistedCredentials {
            credentials,
            requested_scopes,
            resource_url,
            trusted_issuer: self.trusted_issuer.clone(),
        })
    }

    pub(super) fn save_authorized_grant(
        &self,
        credentials: StoredCredentials,
        requested_scopes: Option<Vec<String>>,
    ) -> Result<(), AuthError> {
        self.save_persisted(PersistedCredentials {
            credentials,
            requested_scopes,
            resource_url: self.resource_url.clone(),
            trusted_issuer: self.trusted_issuer.clone(),
        })
    }
}

#[async_trait::async_trait]
impl CredentialStore for GooseCredentialStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        Ok(self
            .load_for_policy()?
            .map(|credentials| credentials.credentials))
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let requested_scopes = self.load_requested_scopes()?;
        self.save_with_requested_scopes(credentials, requested_scopes)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        let config = Config::global();
        let key = self.secret_key();

        config
            .delete_secret(&key)
            .map_err(|e| AuthError::InternalError(format!("Failed to clear credentials: {}", e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> StoredCredentials {
        StoredCredentials::new(
            "client-id".to_string(),
            None,
            vec!["scope.read".to_string()],
            Some(123),
        )
    }

    #[test]
    fn persisted_credentials_read_the_legacy_shape() {
        let legacy = serde_json::to_value(credentials()).unwrap();
        let persisted: PersistedCredentials = serde_json::from_value(legacy).unwrap();

        assert_eq!(persisted.credentials.client_id, "client-id");
        assert_eq!(persisted.credentials.granted_scopes, vec!["scope.read"]);
        assert_eq!(persisted.requested_scopes, None);
        assert_eq!(persisted.resource_url, None);
    }

    #[test]
    fn persisted_credentials_remain_readable_as_stored_credentials() {
        let persisted = PersistedCredentials {
            credentials: credentials(),
            requested_scopes: Some(vec!["scope.read".to_string(), "scope.write".to_string()]),
            resource_url: Some("https://example.com/mcp".into()),
            trusted_issuer: None,
        };
        let value = serde_json::to_value(persisted).unwrap();
        let credentials: StoredCredentials = serde_json::from_value(value).unwrap();

        assert_eq!(credentials.client_id, "client-id");
        assert_eq!(credentials.granted_scopes, vec!["scope.read"]);
    }
}
