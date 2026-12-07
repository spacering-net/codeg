//! npm packages (extensions plan §10.1 "npm", "凭据"; plan deltas D41).
//! Stream I2.
//!
//! - resolve: `GET <registry>/<name>` (scoped names as `@scope%2Fname`),
//!   the exact version, or the dist-tag (`latest` when none was written);
//!   gives `ResolvedSource::Npm { registry, package, version, tarball,
//!   integrity }`. A mirror missing the version is `NotFound` with a hint to
//!   switch back to the public registry.
//! - fetch: downloads `dist.tarball` through `fetch::download` (bearer token
//!   of a private registry, only to its origin), checks `dist.integrity`
//!   (`fetch::check_sri`), unpacks the tarball's `package/` directory
//!   through `codeg_extension::unpack`, inspects it
//!   (`StagedPackage::inspect`, execute bits from the archive).
//! - check_update: an exact version is `Pinned`; a dist-tag is followed.
//! - The registry setting ([`NpmRegistrySettings`]) is a system setting in
//!   the database (key [`NPM_SETTINGS_KEY`]); the token is in Codeg's own
//!   secret store (`keyring_store::{set,get,delete}_secret` under
//!   `credentials::npm_registry_token_account(url)`), never in an
//!   extension's. [`DbNpmRegistry`] reads both for every request, so a
//!   change applies at once. The test override `CODEG_EXT_NPM_REGISTRY`
//!   wins over the setting.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::install::{
    CredentialError, NpmRegistryConfig, NpmRegistryProvider, NpmRegistrySettings, ResolvedSource,
    Source, SourceContext, SourceError, SourceKind, SourceOverrides, SourceProvenance, SourceSpec,
    StagedPackage, UpdateCheck,
};
// CCR(K0b-rt-1): `NpmRegistryView` is in `codeg_extension::install::view`.
use codeg_extension::install::NpmRegistryView;
use codeg_extension::settings::SecretValue;
use codeg_extension::ExtError;
use sea_orm::DatabaseConnection;

use super::super::{ExtensionsCtx, InstallError};

/// The system setting (`app_metadata`) holding [`NpmRegistrySettings`] as
/// JSON. Renaming it orphans the stored value.
pub const NPM_SETTINGS_KEY: &str = "extensions.npm_registry";

/// The npm source.
pub struct NpmSource {
    /// The registry and token to use, asked per request.
    pub registry: Arc<dyn NpmRegistryProvider>,
}

impl NpmSource {
    /// The source using `registry`.
    pub fn new(registry: Arc<dyn NpmRegistryProvider>) -> Self {
        Self { registry }
    }
}

#[async_trait]
impl Source for NpmSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Npm
    }

    async fn resolve(
        &self,
        spec: &SourceSpec,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        // NOT_IMPLEMENTED(I2)
        let _ = (spec, ctx);
        Err(ExtError::not_implemented("I2").into())
    }

    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        // NOT_IMPLEMENTED(I2)
        let _ = (spec, resolved, staging, ctx);
        Err(ExtError::not_implemented("I2").into())
    }

    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        // NOT_IMPLEMENTED(I2)
        let _ = (provenance, ctx);
        Err(ExtError::not_implemented("I2").into())
    }
}

/// The npm registry from the database setting and Codeg's secret store.
pub struct DbNpmRegistry {
    /// The database.
    pub db: DatabaseConnection,
    /// Test address overrides.
    pub overrides: SourceOverrides,
}

impl DbNpmRegistry {
    /// The registry configured in `db`.
    pub fn new(db: DatabaseConnection, overrides: SourceOverrides) -> Self {
        Self { db, overrides }
    }
}

#[async_trait]
impl NpmRegistryProvider for DbNpmRegistry {
    async fn registry(&self) -> Result<NpmRegistryConfig, CredentialError> {
        // NOT_IMPLEMENTED(I2)
        Err(ExtError::not_implemented("I2").into())
    }
}

/// The stored setting (missing = npm's public registry).
pub async fn load_settings(db: &DatabaseConnection) -> Result<NpmRegistrySettings, InstallError> {
    // NOT_IMPLEMENTED(I2)
    let _ = db;
    Err(ExtError::not_implemented("I2").into())
}

/// Stores the registry URL (`None`: back to the public registry). A URL
/// that is not `http(s)://` is `InvalidRequest`.
pub async fn set_registry(
    ctx: &Arc<ExtensionsCtx>,
    url: Option<String>,
) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I2)
    let _ = (ctx, url);
    Err(ExtError::not_implemented("I2").into())
}

/// Stores (or clears) the token of the registry in effect in Codeg's own
/// secret store (blocking keyring call off the async threads).
pub async fn set_token(
    ctx: &Arc<ExtensionsCtx>,
    token: Option<SecretValue>,
) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I2)
    let _ = (ctx, token);
    Err(ExtError::not_implemented("I2").into())
}

/// The registry part of the "extension sources" view.
pub async fn view(ctx: &Arc<ExtensionsCtx>) -> Result<NpmRegistryView, InstallError> {
    // NOT_IMPLEMENTED(I2)
    let _ = ctx;
    Err(ExtError::not_implemented("I2").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I2: pending"]
    async fn npm_exact_version_resolves_and_is_pinned() {
        // §11.10 npm "确切版本": `npm:@acme/board@1.2.0` against a local fake
        // registry: Npm { version 1.2.0 }; check_update is Pinned; the
        // preview is not movable.
    }

    #[tokio::test]
    #[ignore = "I2: pending"]
    async fn npm_dist_tag_resolves_and_follows_updates() {
        // §11.10 npm "dist-tag": `npm:@acme/board@next` (and no tag =
        // latest) resolves through dist-tags; moving the tag makes
        // check_update Available.
    }

    #[tokio::test]
    #[ignore = "I2: pending"]
    async fn npm_integrity_mismatch_is_refused() {
        // §11.10 npm "integrity 不符": the tarball does not match
        // dist.integrity: `Integrity`, staging left empty.
    }

    #[tokio::test]
    #[ignore = "I2: pending"]
    async fn npm_private_registry_sends_the_token() {
        // §11.10 npm "私有 registry": a registry requiring
        // `Authorization: Bearer t`: with the token set, resolve and fetch
        // succeed; without it, `AuthRequired`; the token never shows in
        // errors.
    }

    #[tokio::test]
    #[ignore = "I2: pending"]
    async fn npm_package_root_is_the_package_directory() {
        // The tarball's `package/` directory is the package root
        // (`codeg-extension.json` directly in it); other top-level entries
        // are ignored.
    }

    #[tokio::test]
    #[ignore = "I2: pending"]
    async fn npm_mirror_missing_version_suggests_the_public_registry() {
        // A mirror answering 404 for the version: NotFound whose message
        // names the public registry.
    }

    #[tokio::test]
    #[ignore = "I2: pending"]
    async fn npm_registry_setting_round_trips_and_override_wins() {
        // set_registry(Some(mirror)) → view shows it as effective; with
        // CODEG_EXT_NPM_REGISTRY in the overrides the override is effective.
    }
}
