//! HTTPS indexes (extensions plan §10.1 "HTTPS 索引", "索引格式", §10.4
//! "发现页", "扩展来源"; plan deltas D41). Stream I5.
//!
//! - [`IndexEntrySource`] implements `Source` for `SourceSpec::Index`: it
//!   delegates the entry's `inner` spec to the registry of the other
//!   sources (resolve, fetch), then requires the package to be the entry
//!   (`IndexExpectation::matches`, else `SourceError::index_mismatch`). An
//!   index entry is movable: confirm resolves it again. check_update
//!   refetches the index and compares versions.
//! - The subscribed indexes (`IndexSubscription`) are a system setting in
//!   the database (key [`INDEXES_SETTINGS_KEY`], D41: they go into backups
//!   with the database, not with the extensions root). The last fetch of
//!   each is kept in memory ([`IndexCache`]) for the "extension sources"
//!   view and the discovery page.
//! - Index files are fetched through `fetch::get_json` (proxy, no
//!   allow-list; `http://` is allowed and shown "not encrypted") and parsed
//!   with `codeg_extension::install::parse_index`. `CODEG_HARNESS=off`
//!   refuses fetching (D39).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use codeg_extension::install::{
    IndexFile, IndexSubscription, ResolvedSource, Source, SourceContext, SourceError, SourceKind,
    SourceProvenance, SourceRegistry, SourceSpec, StagedPackage, UpdateCheck,
};
// CCR(K0b-rt-1): `IndexStatus`, `IndexListing` are in `codeg_extension::install::view`.
use codeg_extension::install::{IndexListing, IndexStatus};
use codeg_extension::ExtError;
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;

use super::super::{ExtensionsCtx, InstallError};

/// The system setting (`app_metadata`) holding the subscribed indexes as a
/// JSON array of `IndexSubscription`. Renaming it orphans the stored list.
pub const INDEXES_SETTINGS_KEY: &str = "extensions.indexes";

/// The index-entry source.
pub struct IndexEntrySource {
    /// The other sources, which serve the entries' packages.
    pub inner: Arc<dyn SourceRegistry>,
}

impl IndexEntrySource {
    /// The source delegating entries to `inner`.
    pub fn new(inner: Arc<dyn SourceRegistry>) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl Source for IndexEntrySource {
    fn kind(&self) -> SourceKind {
        SourceKind::Index
    }

    async fn resolve(
        &self,
        spec: &SourceSpec,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        // NOT_IMPLEMENTED(I5)
        let _ = (spec, ctx);
        Err(ExtError::not_implemented("I5").into())
    }

    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        // NOT_IMPLEMENTED(I5)
        let _ = (spec, resolved, staging, ctx);
        Err(ExtError::not_implemented("I5").into())
    }

    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        // NOT_IMPLEMENTED(I5)
        let _ = (provenance, ctx);
        Err(ExtError::not_implemented("I5").into())
    }
}

/// The last fetch of one index.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexFetch {
    /// When (ms since the epoch).
    pub at_ms: u64,
    /// The parsed index, or why it failed.
    pub outcome: Result<IndexFile, String>,
}

/// The last fetch of every subscribed index, by URL.
#[derive(Debug, Default)]
pub struct IndexCache {
    /// By index URL.
    pub fetched: Mutex<BTreeMap<String, IndexFetch>>,
}

/// The subscribed indexes, in the order they were added (missing = none).
pub async fn load_subscriptions(
    db: &DatabaseConnection,
) -> Result<Vec<IndexSubscription>, InstallError> {
    // NOT_IMPLEMENTED(I5)
    let _ = db;
    Err(ExtError::not_implemented("I5").into())
}

/// Stores the subscribed indexes.
pub async fn save_subscriptions(
    db: &DatabaseConnection,
    subscriptions: &[IndexSubscription],
) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I5)
    let _ = (db, subscriptions);
    Err(ExtError::not_implemented("I5").into())
}

/// Fetches and parses one index file.
pub async fn fetch_index(url: &str, cancel: &CancellationToken) -> Result<IndexFile, SourceError> {
    // NOT_IMPLEMENTED(I5)
    let _ = (url, cancel);
    Err(ExtError::not_implemented("I5").into())
}

/// Adds `url` (an `http(s)://` URL; adding it twice is fine) and fetches it
/// once; a failed first fetch still adds it, with the error in the status.
pub async fn add(ctx: &Arc<ExtensionsCtx>, url: &str) -> Result<IndexStatus, InstallError> {
    // NOT_IMPLEMENTED(I5)
    let _ = (ctx, url);
    Err(ExtError::not_implemented("I5").into())
}

/// Removes `url`; unknown URLs are fine.
pub async fn remove(ctx: &Arc<ExtensionsCtx>, url: &str) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I5)
    let _ = (ctx, url);
    Err(ExtError::not_implemented("I5").into())
}

/// Fetches one subscribed index, or every one.
pub async fn refresh(
    ctx: &Arc<ExtensionsCtx>,
    url: Option<&str>,
) -> Result<Vec<IndexStatus>, InstallError> {
    // NOT_IMPLEMENTED(I5)
    let _ = (ctx, url);
    Err(ExtError::not_implemented("I5").into())
}

/// The status of every subscribed index from the cache (no fetch).
pub async fn statuses(ctx: &Arc<ExtensionsCtx>) -> Result<Vec<IndexStatus>, InstallError> {
    // NOT_IMPLEMENTED(I5)
    let _ = ctx;
    Err(ExtError::not_implemented("I5").into())
}

/// One index's entries for the discovery page, each with the `Index` spec of
/// its newest usable version and the version installed under its id now
/// (fetches when the cache has nothing).
pub async fn entries(ctx: &Arc<ExtensionsCtx>, url: &str) -> Result<IndexListing, InstallError> {
    // NOT_IMPLEMENTED(I5)
    let _ = (ctx, url);
    Err(ExtError::not_implemented("I5").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I5: pending"]
    async fn index_entry_mismatch_is_refused() {
        // §11.10 索引 "条目与包不一致时拒绝": an entry saying acme.board
        // 1.2.0 whose package (FakeSourceRegistry) is 1.1.0: fetch is
        // IndexMismatch ("索引与包不一致") and nothing is staged.
    }

    #[tokio::test]
    #[ignore = "I5: pending"]
    async fn index_delegates_inner_specs_to_the_registry() {
        // An entry pointing at npm, one at github and one at an archive:
        // FakeSourceRegistry sees the inner specs; the resolved source is
        // Index { inner }.
    }

    #[tokio::test]
    #[ignore = "I5: pending"]
    async fn index_entry_is_movable_and_rechecked_at_confirm() {
        // The index changes the entry's version between preview and
        // confirm: the confirm's resolve differs and the install is refused.
    }

    #[tokio::test]
    #[ignore = "I5: pending"]
    async fn index_check_update_compares_versions() {
        // Installed 1.1.0 from an index now listing 1.2.0: Available.
    }

    #[tokio::test]
    #[ignore = "I5: pending"]
    async fn index_subscriptions_live_in_the_database() {
        // add / remove round-trip through app_metadata under
        // INDEXES_SETTINGS_KEY; insecure is true for http://.
    }

    #[tokio::test]
    #[ignore = "I5: pending"]
    async fn index_failed_fetch_is_a_status_not_an_error() {
        // add of an unreachable URL: Ok with `error` set; refresh later
        // clears it.
    }

    #[tokio::test]
    #[ignore = "I5: pending"]
    async fn index_listing_offers_the_newest_usable_version() {
        // An entry whose newest version has an unparsable source: `latest`
        // is the next one; installed_version is filled from the records.
    }
}
