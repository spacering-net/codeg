//! Credentials for self-installed sources (plan §10.1 "凭据").
//!
//! - GitHub: the accounts configured in Codeg's forge settings, matched by
//!   host (GitHub Enterprise too). `codeg-harness` cannot see them (they are
//!   in `codeg-work`), so the root crate injects a [`GitCredentialProvider`]
//!   wrapping `local_account_for` and `resolve_forge_auth`
//!   (`plan/deltas.md` D20). No account means anonymous access; an account
//!   whose token cannot be read is an error, not a silent fallback to
//!   anonymous (D40).
//! - npm: the registry (default <https://registry.npmjs.org>, changeable to a
//!   mirror or a private registry in "extension sources") and its token, kept
//!   in Codeg's own secret store, never in an extension's.

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ExtError;
use crate::settings::SecretValue;

use super::overrides::SourceOverrides;

/// npm's public registry.
pub const NPM_PUBLIC_REGISTRY: &str = "https://registry.npmjs.org";

/// The account name of a private registry's token in Codeg's own secret
/// store (`codeg_core::keyring_store`): `extensions.npm:<registry url>`.
pub fn npm_registry_token_account(registry_url: &str) -> String {
    format!(
        "extensions.npm:{}",
        registry_url.trim().trim_end_matches('/')
    )
}

/// A GitHub account's credential for one host.
#[derive(Clone, PartialEq, Eq)]
pub struct GitCredential {
    /// The host, lowercase (`github.com`, `ghe.corp.example`).
    pub host: String,
    /// The REST API base for it (`https://api.github.com`,
    /// `https://ghe.corp.example/api/v3`).
    pub api_base: String,
    /// The account's login.
    pub username: String,
    /// The token. Never logged.
    pub token: SecretValue,
}

impl std::fmt::Debug for GitCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitCredential")
            .field("host", &self.host)
            .field("api_base", &self.api_base)
            .field("username", &self.username)
            .field("token", &self.token)
            .finish()
    }
}

/// Credentials could not be read (as opposed to: there are none).
#[derive(Debug, Clone, thiserror::Error)]
pub enum CredentialError {
    /// An account exists for the host but its token cannot be read; the user
    /// must fix the account.
    #[error("the account for {host} cannot be used: {message}")]
    Unusable {
        /// The host.
        host: String,
        /// What went wrong (no secrets).
        message: String,
    },
    /// The stored accounts or settings cannot be read.
    #[error("credentials cannot be read: {message}")]
    Unreadable {
        /// What went wrong.
        message: String,
    },
    /// An extension-boundary error (skeletons return `not_implemented`).
    #[error(transparent)]
    Ext(Box<ExtError>),
}

impl From<ExtError> for CredentialError {
    fn from(error: ExtError) -> Self {
        CredentialError::Ext(Box::new(error))
    }
}

/// GitHub credentials by host. Injected into the installer by the root
/// crate; the GitHub source (stream I3) asks it before every API call.
#[async_trait]
pub trait GitCredentialProvider: Send + Sync {
    /// The credential for `host` (lowercase), `Ok(None)` when no account is
    /// configured for it (then the source goes anonymous and the interface
    /// suggests adding an account when it hits the rate limit).
    async fn credential_for(&self, host: &str) -> Result<Option<GitCredential>, CredentialError>;
}

/// No accounts: everything is anonymous. What `codeg-cli` and tests use when
/// nothing else is injected.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoGitCredentials;

#[async_trait]
impl GitCredentialProvider for NoGitCredentials {
    async fn credential_for(&self, _host: &str) -> Result<Option<GitCredential>, CredentialError> {
        Ok(None)
    }
}

/// The REST API base for a GitHub host when no account gives one:
/// `https://api.github.com` for github.com (or its test override), and
/// `https://<host>/api/v3` for GitHub Enterprise.
pub fn github_api_base(host: &str, overrides: &SourceOverrides) -> String {
    let host = host.trim().to_ascii_lowercase();
    if host == super::source::GITHUB_HOST {
        overrides
            .github_api_base
            .clone()
            .unwrap_or_else(|| super::overrides::GITHUB_API_BASE.to_owned())
    } else {
        format!("https://{host}/api/v3")
    }
}

/// The npm registry to use and its token.
#[derive(Clone, PartialEq, Eq)]
pub struct NpmRegistryConfig {
    /// The registry's base URL, without a trailing `/`.
    pub url: String,
    /// The token for a private registry (`Authorization: Bearer`).
    pub token: Option<SecretValue>,
}

impl std::fmt::Debug for NpmRegistryConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NpmRegistryConfig")
            .field("url", &self.url)
            .field("has_token", &self.token.is_some())
            .finish()
    }
}

/// The npm registry settings as stored (in the backend's system settings,
/// `plan/deltas.md` D41; the token is in Codeg's secret store under
/// [`npm_registry_token_account`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NpmRegistrySettings {
    /// A mirror or private registry; `None` for npm's public registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl NpmRegistrySettings {
    /// The registry URL in effect: the test override, else the configured
    /// one, else the public registry; without a trailing `/`.
    pub fn effective_url(&self, overrides: &SourceOverrides) -> String {
        let configured = self
            .url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .unwrap_or(NPM_PUBLIC_REGISTRY);
        overrides
            .npm_registry
            .as_deref()
            .unwrap_or(configured)
            .trim_end_matches('/')
            .to_owned()
    }
}

/// The npm registry configuration, read when needed (stream I2 asks it for
/// each request, so a settings change applies at once).
#[async_trait]
pub trait NpmRegistryProvider: Send + Sync {
    /// The registry and token to use now.
    async fn registry(&self) -> Result<NpmRegistryConfig, CredentialError>;
}

/// npm's public registry, no token (or the test override).
#[derive(Debug, Clone, Default)]
pub struct PublicNpmRegistry {
    overrides: SourceOverrides,
}

impl PublicNpmRegistry {
    /// The public registry with these overrides.
    pub fn new(overrides: SourceOverrides) -> Self {
        Self { overrides }
    }
}

#[async_trait]
impl NpmRegistryProvider for PublicNpmRegistry {
    async fn registry(&self) -> Result<NpmRegistryConfig, CredentialError> {
        Ok(NpmRegistryConfig {
            url: NpmRegistrySettings::default().effective_url(&self.overrides),
            token: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_github_api_base_and_overrides() {
        let none = SourceOverrides::default();
        assert_eq!(
            github_api_base("github.com", &none),
            "https://api.github.com"
        );
        assert_eq!(
            github_api_base("GHE.corp.example", &none),
            "https://ghe.corp.example/api/v3"
        );
        let fake = SourceOverrides {
            github_api_base: Some("http://127.0.0.1:9000".to_owned()),
            ..SourceOverrides::default()
        };
        assert_eq!(
            github_api_base("github.com", &fake),
            "http://127.0.0.1:9000"
        );
    }

    #[test]
    fn credentials_npm_registry_url_and_token_account() {
        let none = SourceOverrides::default();
        assert_eq!(
            NpmRegistrySettings::default().effective_url(&none),
            NPM_PUBLIC_REGISTRY
        );
        let mirror = NpmRegistrySettings {
            url: Some("https://npm.corp.example/".to_owned()),
        };
        assert_eq!(mirror.effective_url(&none), "https://npm.corp.example");
        let fake = SourceOverrides {
            npm_registry: Some("http://127.0.0.1:9001".to_owned()),
            ..SourceOverrides::default()
        };
        assert_eq!(mirror.effective_url(&fake), "http://127.0.0.1:9001");
        assert_eq!(
            npm_registry_token_account("https://npm.corp.example/"),
            "extensions.npm:https://npm.corp.example"
        );
    }

    #[test]
    fn credentials_debug_never_prints_tokens() {
        let credential = GitCredential {
            host: "github.com".to_owned(),
            api_base: "https://api.github.com".to_owned(),
            username: "me".to_owned(),
            token: SecretValue::new("ghp_secret"),
        };
        assert!(!format!("{credential:?}").contains("ghp_secret"));
        let config = NpmRegistryConfig {
            url: NPM_PUBLIC_REGISTRY.to_owned(),
            token: Some(SecretValue::new("npm_secret")),
        };
        assert!(!format!("{config:?}").contains("npm_secret"));
    }

    #[tokio::test]
    async fn credentials_defaults_are_anonymous() {
        assert_eq!(
            NoGitCredentials
                .credential_for("github.com")
                .await
                .expect("ok"),
            None
        );
        let registry = PublicNpmRegistry::default().registry().await.expect("ok");
        assert_eq!(registry.token, None);
    }
}
