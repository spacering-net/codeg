//! GitHub and GitHub Enterprise repositories (extensions plan §10.1
//! "GitHub", "凭据"; plan deltas D20, D40). Stream I3.
//!
//! - Credentials: `GitCredentialProvider::credential_for(host)` before every
//!   API call. `Ok(None)` → anonymous (rate-limited; the error suggests
//!   adding an account); an `Err` (an account whose token cannot be read)
//!   fails, never falls back to anonymous (D40). A private repository
//!   without an account is `AuthRequired`.
//! - API base: the credential's `api_base`, else
//!   `credentials::github_api_base(host, overrides)`
//!   (`CODEG_EXT_GITHUB_API_BASE` for github.com in tests); source tarballs
//!   from `overrides.codeload_base()` for github.com, the host's own
//!   `/{owner}/{repo}/archive/{sha}.tar.gz`-style endpoint for Enterprise
//!   (the API's `tarball` URL).
//! - resolve: a ref (branch, tag or commit) to its commit SHA; no ref → the
//!   latest release when it has a [`RELEASE_ASSET_NAME`] asset, else the
//!   default branch.
//! - fetch: the source tarball of exactly that commit (top directory
//!   `<repo>-<sha>/` stripped, then the subdirectory), or the release asset
//!   (its SHA-256 computed and recorded); unpacked through
//!   `codeg_extension::unpack`.
//! - check_update: branch / default branch → a new commit; tag or SHA →
//!   `Pinned`; latest release → a newer release.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::install::{
    GitCredentialProvider, ResolvedSource, Source, SourceContext, SourceError, SourceKind,
    SourceOverrides, SourceProvenance, SourceSpec, StagedPackage, UpdateCheck,
};
// CCR(K0b-rt-1): `GithubHostView` is in `codeg_extension::install::view`.
use codeg_extension::install::GithubHostView;
use codeg_extension::ExtError;

use super::super::{ExtensionsCtx, InstallError};

/// The release asset preferred over the source tarball when no ref is
/// given.
pub const RELEASE_ASSET_NAME: &str = "codeg-extension.zip";

/// The GitHub source.
pub struct GithubSource {
    /// Accounts by host.
    pub credentials: Arc<dyn GitCredentialProvider>,
    /// Test address overrides.
    pub overrides: SourceOverrides,
}

impl GithubSource {
    /// The source using `credentials`.
    pub fn new(credentials: Arc<dyn GitCredentialProvider>, overrides: SourceOverrides) -> Self {
        Self {
            credentials,
            overrides,
        }
    }
}

#[async_trait]
impl Source for GithubSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Github
    }

    async fn resolve(
        &self,
        spec: &SourceSpec,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        // NOT_IMPLEMENTED(I3)
        let _ = (spec, ctx);
        Err(ExtError::not_implemented("I3").into())
    }

    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        // NOT_IMPLEMENTED(I3)
        let _ = (spec, resolved, staging, ctx);
        Err(ExtError::not_implemented("I3").into())
    }

    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        // NOT_IMPLEMENTED(I3)
        let _ = (provenance, ctx);
        Err(ExtError::not_implemented("I3").into())
    }
}

/// The GitHub part of the "extension sources" view: github.com and every
/// host of an installed GitHub source, each with the account the provider
/// gives (or its problem). The provider cannot list hosts that have an
/// account but no installed source (see the K0b-hc report).
pub async fn hosts_view(ctx: &Arc<ExtensionsCtx>) -> Result<Vec<GithubHostView>, InstallError> {
    // NOT_IMPLEMENTED(I3)
    let _ = ctx;
    Err(ExtError::not_implemented("I3").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I3: pending"]
    async fn github_branch_resolves_to_commit_and_is_movable() {
        // §11.10 GitHub "分支": `github:acme/board#main` against fake API and
        // codeload servers: Github { git_ref: Branch, commit }; a new commit
        // on main makes check_update Available.
    }

    #[tokio::test]
    #[ignore = "I3: pending"]
    async fn github_tag_is_pinned() {
        // §11.10 GitHub "tag": `#v1.0.0` resolves to Tag and check_update is
        // Pinned.
    }

    #[tokio::test]
    #[ignore = "I3: pending"]
    async fn github_sha_is_pinned() {
        // §11.10 GitHub "sha": a 40-hex ref resolves to Commit and is Pinned.
    }

    #[tokio::test]
    #[ignore = "I3: pending"]
    async fn github_subdirectory_is_the_package_root() {
        // §11.10 GitHub "子目录": `github:acme/mono/packages/board#main`: the
        // tarball's `<repo>-<sha>/packages/board` becomes the package root.
    }

    #[tokio::test]
    #[ignore = "I3: pending"]
    async fn github_release_asset_preferred_without_ref() {
        // §11.10 GitHub "Release 资产": no ref and a latest release with
        // codeg-extension.zip: LatestRelease, the asset downloaded and its
        // sha256 recorded.
    }

    #[tokio::test]
    #[ignore = "I3: pending"]
    async fn github_private_repository_needs_an_account() {
        // §11.10 GitHub "私有仓库": 404 anonymously → AuthRequired; with
        // FakeGitCredentials for the host the request carries the token and
        // succeeds.
    }

    #[tokio::test]
    #[ignore = "I3: pending"]
    async fn github_anonymous_rate_limit_is_reported() {
        // §11.10 GitHub "匿名访问被限流": 403 with x-ratelimit-remaining: 0
        // and a reset time: RateLimited with retry_after_secs; the message
        // suggests adding an account.
    }

    #[tokio::test]
    #[ignore = "I3: pending"]
    async fn github_unusable_account_does_not_fall_back_to_anonymous() {
        // D40: the provider answers CredentialError::Unusable: resolve fails
        // with Credential and no anonymous request is made.
    }

    #[tokio::test]
    #[ignore = "I3: pending"]
    async fn github_enterprise_uses_its_api_base() {
        // `https://ghe.example/acme/board/tree/main`: requests go to the
        // credential's api_base (or https://ghe.example/api/v3).
    }
}
