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
    use std::sync::Mutex;

    use codeg_extension::install::{NpmSelector, ResolvedSource};
    use tokio_util::sync::CancellationToken;

    use super::*;

    /// A source of one kind that records what reached it.
    struct Recording {
        kind: SourceKind,
        seen: Mutex<Vec<&'static str>>,
    }

    impl Recording {
        fn new(kind: SourceKind) -> Arc<Self> {
            Arc::new(Self {
                kind,
                seen: Mutex::new(Vec::new()),
            })
        }

        fn seen(&self) -> Vec<&'static str> {
            self.seen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        fn note(&self, call: &'static str) {
            self.seen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(call);
        }
    }

    #[async_trait]
    impl Source for Recording {
        fn kind(&self) -> SourceKind {
            self.kind
        }

        async fn resolve(
            &self,
            _spec: &SourceSpec,
            _ctx: &SourceContext,
        ) -> Result<ResolvedSource, SourceError> {
            self.note("resolve");
            Ok(ResolvedSource::Dir {
                path: "/x".to_owned(),
            })
        }

        async fn fetch(
            &self,
            _spec: &SourceSpec,
            _resolved: &ResolvedSource,
            _staging: &Path,
            _ctx: &SourceContext,
        ) -> Result<StagedPackage, SourceError> {
            self.note("fetch");
            Err(SourceError::Cancelled)
        }

        async fn check_update(
            &self,
            _provenance: &SourceProvenance,
            _ctx: &SourceContext,
        ) -> Result<UpdateCheck, SourceError> {
            self.note("check_update");
            Ok(UpdateCheck::UpToDate)
        }
    }

    fn npm() -> SourceSpec {
        SourceSpec::Npm {
            package: "@acme/board".to_owned(),
            selector: NpmSelector::default(),
        }
    }

    #[tokio::test]
    async fn sources_dispatch_on_the_spec_kind() {
        let npm_source = Recording::new(SourceKind::Npm);
        let dir_source = Recording::new(SourceKind::Dir);
        let sources = Sources::default()
            .with(npm_source.clone())
            .with(dir_source.clone());
        let ctx = SourceContext::new(CancellationToken::new());
        let resolved = sources.resolve(&npm(), &ctx).await.expect("resolve");
        let fetched = sources
            .fetch(&npm(), &resolved, Path::new("/staging"), &ctx)
            .await;
        assert!(matches!(fetched, Err(SourceError::Cancelled)));
        assert_eq!(npm_source.seen(), ["resolve", "fetch"]);
        assert!(dir_source.seen().is_empty());

        let provenance = SourceProvenance {
            spec: SourceSpec::Dir {
                path: "/x".to_owned(),
            },
            input: "/x".to_owned(),
            resolved,
        };
        let check = sources
            .check_update(&provenance, &ctx)
            .await
            .expect("check");
        assert_eq!(check, UpdateCheck::UpToDate);
        assert_eq!(dir_source.seen(), ["check_update"]);
        assert_eq!(npm_source.seen().len(), 2);
    }

    #[tokio::test]
    async fn sources_missing_kind_is_unsupported() {
        let sources = Sources::default().with(Recording::new(SourceKind::Npm));
        let github = SourceSpec::Github {
            host: "github.com".to_owned(),
            owner: "acme".to_owned(),
            repo: "board".to_owned(),
            subdir: None,
            git_ref: None,
        };
        let ctx = SourceContext::new(CancellationToken::new());
        let refused = sources.resolve(&github, &ctx).await;
        assert!(matches!(refused, Err(SourceError::Unsupported { .. })));
        assert!(sources.source_for(SourceKind::Npm).is_ok());
    }
}
