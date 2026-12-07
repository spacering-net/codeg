//! GitHub credentials for the GitHub source (extensions plan §10.1
//! "凭据", §11.4.1 "安装"; deltas D20, D40): the root crate's
//! `GitCredentialProvider`, wrapping Codeg's forge accounts (`codeg-work`,
//! which `codeg-harness` cannot depend on).
//!
//! Owner: integrator (real implementation).
//!
//! Two steps (D20): `local_account_for(conn, host)` says whether an account
//! serves the host and as which forge; only for a GitHub account does
//! `resolve_forge_auth(conn, GitHub, host, None)` read its token. No account
//! means anonymous access (`Ok(None)`); an account whose token cannot be read
//! is an error the user must fix, never a silent fallback to anonymous
//! (D40).

use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::install::{CredentialError, GitCredential, GitCredentialProvider};
use codeg_extension::settings::SecretValue;
use sea_orm::DatabaseConnection;

use crate::forge::auth::local_account_for;
use crate::forge::{resolve_forge_auth, ForgeError, ForgeProvider};

/// GitHub credentials from the forge accounts in the database. One per host.
pub struct ForgeGitCredentials {
    conn: DatabaseConnection,
}

impl ForgeGitCredentials {
    /// Credentials read from `conn`'s stored accounts.
    pub fn new(conn: DatabaseConnection) -> Arc<Self> {
        Arc::new(Self { conn })
    }
}

#[async_trait]
impl GitCredentialProvider for ForgeGitCredentials {
    async fn credential_for(&self, host: &str) -> Result<Option<GitCredential>, CredentialError> {
        let host = host.trim().to_ascii_lowercase();
        match local_account_for(&self.conn, &host).await {
            Ok(Some(ForgeProvider::GitHub)) => {}
            // No account, or one that serves another forge on this host:
            // GitHub sources go anonymous.
            Ok(_) => return Ok(None),
            Err(error) => {
                return Err(CredentialError::Unreadable {
                    message: error.to_string(),
                })
            }
        }
        match resolve_forge_auth(&self.conn, ForgeProvider::GitHub, &host, None).await {
            Ok(auth) => Ok(Some(GitCredential {
                host,
                api_base: auth.api_base.clone(),
                username: auth.username.clone(),
                token: SecretValue::new(auth.token.clone()),
            })),
            Err(ForgeError::NoAccount { .. } | ForgeError::UnsupportedHost { .. }) => Ok(None),
            Err(ForgeError::Auth(message)) => Err(CredentialError::Unusable { host, message }),
            Err(error) => Err(CredentialError::Unreadable {
                message: error.to_string(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn git_credentials_without_accounts_are_anonymous() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let provider = ForgeGitCredentials::new(db.conn.clone());
        let credential = provider
            .credential_for("github.com")
            .await
            .expect("no accounts is not an error");
        assert!(credential.is_none());
    }

    #[tokio::test]
    #[ignore = "INT: pending"]
    async fn git_credentials_account_with_token_is_returned_and_missing_token_is_unusable() {
        // Server build only (the keyring is the desktop's): write a
        // github_accounts setting for ghe.example.com with a token in
        // tokens.json under a temp CODEG_DATA_DIR: credential_for returns the
        // login, api_base https://ghe.example.com/api/v3 and the token; with
        // the token removed: CredentialError::Unusable (deltas D40).
    }
}
