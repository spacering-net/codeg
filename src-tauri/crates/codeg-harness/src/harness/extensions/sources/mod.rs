//! Where packages come from (extensions plan §10.1): one file per source,
//! each implementing `codeg_extension::install::Source`, and [`Sources`],
//! the `SourceRegistry` the installer talks to, dispatching on the spec's
//! kind.
//!
//! | File | Source | Owner |
//! |---|---|---|
//! | [`srn`] | SRN, the official extension center | I1 |
//! | [`npm`] | npm packages (and the npm registry setting) | I2 |
//! | [`github`] | GitHub and GitHub Enterprise repositories | I3 |
//! | [`dir`] | a directory on the backend's machine (a snapshot copy) | I4 |
//! | [`archive`] | an archive URL (`.zip`, `.tgz`) | I4 |
//! | [`fetch`] | the shared download (proxy, streaming hash, timeouts) | I4 |
//! | [`index`] | HTTPS index entries (and the index list) | I5 |
//!
//! Self-installed sources never use `harness::client::send` (it only talks
//! to SRN, D28): they download through [`fetch`], unpack through
//! `codeg_extension::unpack`, and finish with `StagedPackage::inspect`.
//! Their network errors are `SourceError`s, never `HarnessError` (whose
//! text names SRN). Test address overrides come from
//! `codeg_extension::install::SourceOverrides` (debug and test builds only,
//! D29).

pub mod archive;
pub mod dir;
pub mod fetch;
pub mod github;
pub mod index;
pub mod npm;
pub mod srn;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
// CCR(K0b-rt-1): `ExtensionSourcesView` is in `codeg_extension::install::view`.
use codeg_extension::install::{
    ExtensionSourcesView, GitCredentialProvider, NpmRegistryProvider, ResolvedSource, Source,
    SourceContext, SourceError, SourceKind, SourceOverrides, SourceProvenance, SourceRegistry,
    SourceSpec, StagedPackage, UpdateCheck,
};
use sea_orm::DatabaseConnection;

use super::{ExtensionsCtx, HarnessFactory, InstallError};

/// Every source by kind; implements `SourceRegistry`.
#[derive(Default)]
pub struct Sources {
    /// The registered sources.
    pub by_kind: BTreeMap<SourceKind, Arc<dyn Source>>,
}

/// What [`Sources::standard`] needs.
pub struct StandardSources {
    /// The database (the npm registry setting, D41).
    pub db: DatabaseConnection,
    /// The SRN catalog client.
    pub harness: HarnessFactory,
    /// GitHub accounts by host (D20, D40).
    pub git_credentials: Arc<dyn GitCredentialProvider>,
    /// Test address overrides.
    pub overrides: SourceOverrides,
}

impl Sources {
    /// Registers `source` for its kind (replacing an earlier one).
    pub fn with(mut self, source: Arc<dyn Source>) -> Self {
        self.by_kind.insert(source.kind(), source);
        self
    }

    /// The six production sources; the index source delegates its entries
    /// to a registry of the other five.
    pub fn standard(deps: StandardSources) -> Arc<Self> {
        let npm_registry: Arc<dyn NpmRegistryProvider> =
            Arc::new(npm::DbNpmRegistry::new(deps.db, deps.overrides.clone()));
        let srn: Arc<dyn Source> = Arc::new(srn::SrnSource::new(deps.harness));
        let npm: Arc<dyn Source> = Arc::new(npm::NpmSource::new(npm_registry));
        let github: Arc<dyn Source> = Arc::new(github::GithubSource::new(
            deps.git_credentials,
            deps.overrides,
        ));
        let dir: Arc<dyn Source> = Arc::new(dir::DirSource);
        let archive: Arc<dyn Source> = Arc::new(archive::ArchiveSource);
        let inner = Sources::default()
            .with(srn.clone())
            .with(npm.clone())
            .with(github.clone())
            .with(dir.clone())
            .with(archive.clone());
        let index: Arc<dyn Source> = Arc::new(index::IndexEntrySource::new(Arc::new(inner)));
        Arc::new(
            Sources::default()
                .with(srn)
                .with(npm)
                .with(github)
                .with(dir)
                .with(archive)
                .with(index),
        )
    }

    /// The source of `kind`.
    pub fn source_for(&self, kind: SourceKind) -> Result<&Arc<dyn Source>, SourceError> {
        self.by_kind
            .get(&kind)
            .ok_or_else(|| SourceError::Unsupported {
                message: format!("no {kind:?} source is configured"),
            })
    }
}

#[async_trait]
impl SourceRegistry for Sources {
    async fn resolve(
        &self,
        spec: &SourceSpec,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        self.source_for(spec.kind())?.resolve(spec, ctx).await
    }

    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        self.source_for(spec.kind())?
            .fetch(spec, resolved, staging, ctx)
            .await
    }

    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        self.source_for(provenance.kind())?
            .check_update(provenance, ctx)
            .await
    }
}

/// The "extension sources" settings view: the indexes with their last
/// fetch, the npm registry, the GitHub hosts and their accounts.
pub async fn sources_view(ctx: &Arc<ExtensionsCtx>) -> Result<ExtensionSourcesView, InstallError> {
    Ok(ExtensionSourcesView {
        indexes: index::statuses(ctx).await?,
        npm: npm::view(ctx).await?,
        github: github::hosts_view(ctx).await?,
    })
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn sources_dispatch_on_the_spec_kind() {
        // A Sources with fake sources for npm and dir: resolve/fetch of an
        // npm spec reach the npm fake only; check_update follows the
        // provenance's kind.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn sources_missing_kind_is_unsupported() {
        // A Sources without github: resolve of a github spec is
        // `SourceError::Unsupported`.
    }
}
