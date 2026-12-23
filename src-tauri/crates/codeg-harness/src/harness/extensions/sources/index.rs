//! HTTPS indexes (extensions plan §10.1 "HTTPS 索引", "索引格式", §10.4
//! "发现页", "扩展来源"; plan deltas D41). Stream I5.
//!
//! - [`IndexEntrySource`] implements `Source` for `SourceSpec::Index`: it
//!   delegates the entry's `inner` spec to the registry of the other
//!   sources (resolve, fetch), then requires the package to be the entry
//!   (`IndexExpectation::matches`, else `SourceError::index_mismatch`). An
//!   index entry is movable: confirm resolves it again. check_update
//!   refetches the index and compares versions. An entry picked at its
//!   newest version (not a recorded version installed again) follows the
//!   entry: at confirm the installer asks [`newest_listed`] whether the
//!   index has published a newer one since (plan §3.3, E2E-A S1).
//! - The subscribed indexes (`IndexSubscription`) are a system setting in
//!   the database (key [`INDEXES_SETTINGS_KEY`], D41: they go into backups
//!   with the database, not with the extensions root). The last fetch of
//!   each is kept in memory ([`IndexCache`]) for the "extension sources"
//!   view and the discovery page.
//! - Index files are fetched through `fetch::get_json` (proxy, no
//!   allow-list; `http://` is allowed and shown "not encrypted") and parsed
//!   with `codeg_extension::install::parse_index`. `CODEG_HARNESS=off`
//!   does not touch indexes (D39 as revised: only SRN is refused).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use codeg_extension::ids::ExtensionId;
use codeg_extension::install::{
    entry_spec, now_ms, parse_index, shown_index_url, IndexEntry, IndexExpectation, IndexFile,
    IndexSubscription, IndexVersion, ResolvedSource, Source, SourceContext, SourceError,
    SourceKind, SourceProvenance, SourceRegistry, SourceSpec, StagedPackage, UpdateCheck,
};
// CCR(K0b-rt-1): `IndexStatus`, `IndexListing` are in `codeg_extension::install::view`.
use codeg_extension::install::{IndexListing, IndexListingEntry, IndexStatus};
use codeg_extension::manifest::PackageVersion;
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::super::{store, ExtensionsCtx, InstallError};
use super::fetch::{self, remove_quietly, METADATA_CAP, METADATA_TIMEOUT};
use crate::db::service::app_metadata_service;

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

    /// Resolves an entry against an index already fetched: the index must
    /// still list `expect` with `inner` as its source ([`check_entry`]),
    /// then the inner spec is resolved by the other sources.
    async fn resolve_in(
        &self,
        index: &IndexFile,
        index_url: &str,
        inner: &SourceSpec,
        expect: &IndexExpectation,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        check_entry(index, index_url, inner, expect)?;
        let resolved = self.inner.resolve(inner, ctx).await?;
        Ok(ResolvedSource::Index {
            index_url: index_url.to_owned(),
            id: expect.id.clone(),
            version: expect.version.clone(),
            inner: Box::new(resolved),
        })
    }
}

/// The parts of an index spec, or `InvalidSpec` for any other spec.
fn index_parts(spec: &SourceSpec) -> Result<(&str, &SourceSpec, &IndexExpectation), SourceError> {
    match spec {
        SourceSpec::Index {
            index_url,
            inner,
            expect,
        } => Ok((index_url.as_str(), inner.as_ref(), expect)),
        other => Err(SourceError::InvalidSpec {
            message: format!("the index source does not handle {other}"),
        }),
    }
}

/// Whether `index` still lists `expect` with `inner` as its source. Anything
/// else means the entry moved since the spec was made (the preview, or the
/// discovery page): `SourceError::Drift`, which confirm reads as
/// `selectorMoved`.
fn check_entry(
    index: &IndexFile,
    index_url: &str,
    inner: &SourceSpec,
    expect: &IndexExpectation,
) -> Result<(), SourceError> {
    let shown = shown_url(index_url);
    let drift = |message: String| SourceError::Drift { message };
    let entry = index
        .entry(&expect.id)
        .ok_or_else(|| drift(format!("the index {shown} no longer lists {}", expect.id)))?;
    let version = entry.version(&expect.version).ok_or_else(|| {
        drift(format!(
            "the index {shown} no longer lists {} {}",
            expect.id, expect.version
        ))
    })?;
    match version.source.to_spec() {
        Ok(listed) if listed == *inner => Ok(()),
        Ok(listed) => Err(drift(format!(
            "the index {shown} now gets {} {} from {listed}, not {inner}",
            expect.id, expect.version
        ))),
        Err(message) => Err(drift(format!(
            "the index {shown} no longer has a usable source for {} {}: {message}",
            expect.id, expect.version
        ))),
    }
}

/// The newest version of `entry` (SemVer precedence) whose source is usable,
/// with its `Index` spec.
fn newest_usable<'a>(
    index_url: &str,
    entry: &'a IndexEntry,
) -> Option<(&'a IndexVersion, SourceSpec)> {
    let mut versions: Vec<&IndexVersion> = entry.versions.iter().collect();
    versions.sort_by(|a, b| b.version.cmp_precedence(&a.version));
    versions.into_iter().find_map(|version| {
        entry_spec(index_url, entry, version)
            .ok()
            .map(|spec| (version, spec))
    })
}

#[async_trait]
impl Source for IndexEntrySource {
    fn kind(&self) -> SourceKind {
        SourceKind::Index
    }

    /// Fetches the index again (an entry is movable: this is also the
    /// confirm's drift check) and requires it to still list the entry with
    /// the same source, then resolves the inner spec.
    async fn resolve(
        &self,
        spec: &SourceSpec,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        let (index_url, inner, expect) = index_parts(spec)?;
        let index = fetch_index(index_url, &ctx.cancel).await?;
        self.resolve_in(&index, index_url, inner, expect, ctx).await
    }

    /// Fetches the inner resolution through the other sources, then requires
    /// the package to be the entry; a package that is not is removed from
    /// the staging directory and refused ("索引与包不一致").
    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        let (index_url, inner_spec, expect) = index_parts(spec)?;
        let inner_resolved = match resolved {
            ResolvedSource::Index {
                index_url: resolved_url,
                id,
                version,
                inner,
            } if resolved_url == index_url && *id == expect.id && *version == expect.version => {
                inner.as_ref()
            }
            ResolvedSource::Index { .. } => {
                return Err(SourceError::InvalidSpec {
                    message: format!("the resolution is not the one of {spec}"),
                })
            }
            other => {
                return Err(SourceError::InvalidSpec {
                    message: format!(
                        "the index source cannot fetch a {:?} resolution",
                        other.kind()
                    ),
                })
            }
        };
        let mut staged = self
            .inner
            .fetch(inner_spec, inner_resolved, staging, ctx)
            .await?;
        if !expect.matches(&staged.manifest) {
            let error = SourceError::index_mismatch(expect, &staged.manifest);
            tracing::warn!(
                target: "codeg_lib::extensions::sources",
                index = %shown_url(index_url),
                %error,
                "index entry and package disagree"
            );
            remove_quietly(&staged.root).await;
            return Err(error);
        }
        // The inner source may have filled in values while downloading (an
        // archive's computed SHA-256): keep its resolution, wrapped.
        let inner_now = staged.resolved.clone();
        staged.resolved = ResolvedSource::Index {
            index_url: index_url.to_owned(),
            id: expect.id.clone(),
            version: expect.version.clone(),
            inner: Box::new(inner_now),
        };
        Ok(staged)
    }

    /// Fetches the index again and offers the newest usable version of the
    /// entry when it is newer than the installed one.
    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        let ResolvedSource::Index {
            index_url,
            id,
            version: installed,
            ..
        } = &provenance.resolved
        else {
            return Err(SourceError::InvalidSpec {
                message: format!(
                    "the index source cannot check a {:?} installation",
                    provenance.resolved.kind()
                ),
            });
        };
        let index = fetch_index_for_check(index_url, &ctx.cancel).await?;
        let entry = index.entry(id).ok_or_else(|| SourceError::NotFound {
            message: format!("the index {} no longer lists {id}", shown_url(index_url)),
        })?;
        let Some((newest, spec)) = newest_usable(index_url, entry) else {
            return Ok(UpdateCheck::UpToDate);
        };
        if newest.version.cmp_precedence(installed) != Ordering::Greater {
            return Ok(UpdateCheck::UpToDate);
        }
        let version = newest.version.clone();
        let (_, inner, expect) = index_parts(&spec)?;
        let resolved = self
            .resolve_in(&index, index_url, inner, expect, ctx)
            .await?;
        Ok(UpdateCheck::Available {
            version: Some(version),
            resolved: Box::new(resolved),
        })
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
///
/// The two maps are only locked together in the order `fetched`, then
/// `last_good`, never across an await.
#[derive(Debug, Default)]
pub struct IndexCache {
    /// By index URL: the latest fetch, successful or not.
    pub fetched: Mutex<BTreeMap<String, IndexFetch>>,
    /// By index URL: the last successful fetch of an index whose latest
    /// fetch (in `fetched`) failed, so the status keeps the index's name,
    /// entry count and time next to the new error. Always `Ok`.
    pub last_good: Mutex<BTreeMap<String, IndexFetch>>,
    /// Serializes the read-modify-write of the subscription list (add,
    /// remove). A `tokio` mutex because it is held across the database
    /// read and write, which are awaits.
    pub settings: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl IndexCache {
    /// Keeps `fetch` as the latest fetch of `url`; a failure keeps the
    /// previous success aside.
    fn record(&self, url: &str, fetch: IndexFetch) {
        let mut fetched = lock(&self.fetched);
        let mut last_good = lock(&self.last_good);
        let previous = fetched.remove(url);
        if fetch.outcome.is_ok() {
            last_good.remove(url);
        } else if let Some(previous) = previous {
            if previous.outcome.is_ok() {
                last_good.insert(url.to_owned(), previous);
            }
        }
        fetched.insert(url.to_owned(), fetch);
    }

    /// Runs `read` on the last successful fetch of `url`, if any (the
    /// latest fetch when it succeeded, `last_good` otherwise).
    pub(crate) fn with_good<R>(
        &self,
        url: &str,
        read: impl FnOnce(u64, &IndexFile) -> R,
    ) -> Option<R> {
        let fetched = lock(&self.fetched);
        if let Some(IndexFetch {
            at_ms,
            outcome: Ok(index),
        }) = fetched.get(url)
        {
            return Some(read(*at_ms, index));
        }
        let last_good = lock(&self.last_good);
        match last_good.get(url) {
            Some(IndexFetch {
                at_ms,
                outcome: Ok(index),
            }) => Some(read(*at_ms, index)),
            _ => None,
        }
    }

    /// Why the latest fetch of `url` failed, when it did.
    fn last_error(&self, url: &str) -> Option<String> {
        match lock(&self.fetched).get(url) {
            Some(IndexFetch {
                outcome: Err(message),
                ..
            }) => Some(message.clone()),
            _ => None,
        }
    }

    /// Whether `url` was fetched at all (successfully or not).
    fn has_fetch(&self, url: &str) -> bool {
        lock(&self.fetched).contains_key(url)
    }

    /// Drops everything kept for `url`.
    fn forget(&self, url: &str) {
        let mut fetched = lock(&self.fetched);
        let mut last_good = lock(&self.last_good);
        fetched.remove(url);
        last_good.remove(url);
    }

    /// The status of `subscription` from what is kept (no fetch).
    fn status(&self, subscription: &IndexSubscription) -> IndexStatus {
        let good = self.with_good(&subscription.url, |at_ms, index| {
            (
                index.name.clone(),
                u32::try_from(index.extensions.len()).unwrap_or(u32::MAX),
                at_ms,
            )
        });
        // Not fetched in this run (or never successfully): the name kept
        // from an earlier one.
        let (index_name, entries, fetched_at_ms) = match good {
            Some((name, entries, at_ms)) => (name, Some(entries), Some(at_ms)),
            None => (subscription.index_name.clone(), None, None),
        };
        IndexStatus {
            subscription: subscription.clone(),
            index_name,
            insecure: is_insecure(&subscription.url),
            entries,
            fetched_at_ms,
            error: self.last_error(&subscription.url),
        }
    }
}

/// An index URL as stored and compared: without surrounding whitespace, and
/// without trailing `/` when it has no query or fragment (a token in a
/// query may end in `/`).
fn normalize_url(url: &str) -> String {
    let url = url.trim();
    if url.contains(['?', '#']) {
        url.to_owned()
    } else {
        url.trim_end_matches('/').to_owned()
    }
}

/// Whether `url` starts with `prefix`, ignoring ASCII case.
fn has_prefix(url: &str, prefix: &str) -> bool {
    url.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// [`normalize_url`], refusing anything but an URL written with `http://`
/// or `https://` and a host (`InvalidRequest`). The written prefix is
/// required so that [`is_insecure`] reads the same scheme the URL parser
/// does (`http:example.com` parses as http).
fn checked_url(url: &str) -> Result<String, InstallError> {
    let url = normalize_url(url);
    let invalid = |why: String| InstallError::InvalidRequest {
        message: format!("an index must be an http(s) URL: {why}"),
    };
    if !has_prefix(&url, "http://") && !has_prefix(&url, "https://") {
        return Err(invalid("write it with http:// or https://".to_owned()));
    }
    let parsed = Url::parse(&url).map_err(|error| invalid(error.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(invalid(format!("{}: is not supported", parsed.scheme())));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(invalid("it has no host".to_owned()));
    }
    Ok(url)
}

/// `http://`: shown as "not encrypted".
fn is_insecure(url: &str) -> bool {
    has_prefix(url, "http://")
}

/// The URL as messages and logs name it, without anything that may carry a
/// credential.
fn shown_url(url: &str) -> String {
    shown_index_url(url)
}

/// The subscribed indexes, in the order they were added (missing = none).
/// A stored value that is not a valid list is an error (`Storage`), never
/// read as an empty list that the next write would replace.
pub async fn load_subscriptions(
    db: &DatabaseConnection,
) -> Result<Vec<IndexSubscription>, InstallError> {
    let raw = app_metadata_service::get_value(db, INDEXES_SETTINGS_KEY)
        .await
        .map_err(|error| InstallError::Storage {
            message: format!("cannot read the index list: {error}"),
        })?;
    match raw {
        None => Ok(Vec::new()),
        Some(raw) => serde_json::from_str(&raw).map_err(|error| InstallError::Storage {
            message: format!("the stored index list is not valid: {error}"),
        }),
    }
}

/// Stores the subscribed indexes.
pub async fn save_subscriptions(
    db: &DatabaseConnection,
    subscriptions: &[IndexSubscription],
) -> Result<(), InstallError> {
    let json = serde_json::to_string(subscriptions).map_err(|error| InstallError::Storage {
        message: format!("cannot encode the index list: {error}"),
    })?;
    app_metadata_service::upsert_value(db, INDEXES_SETTINGS_KEY, &json)
        .await
        .map_err(|error| InstallError::Storage {
            message: format!("cannot store the index list: {error}"),
        })
}

/// Fetches the index at `index_url` again, requires it to still list
/// `expect` with `inner` as its source ([`check_entry`]: else
/// `SourceError::Drift`, read as `selectorMoved`), and returns the newest
/// usable version it lists for the entry (what the discovery page and the
/// update check offer). From the index metadata alone: nothing of a
/// version's own source is asked.
pub async fn newest_listed(
    index_url: &str,
    inner: &SourceSpec,
    expect: &IndexExpectation,
    cancel: &CancellationToken,
) -> Result<Option<PackageVersion>, SourceError> {
    let index = fetch_index(index_url, cancel).await?;
    check_entry(&index, index_url, inner, expect)?;
    Ok(index
        .entry(&expect.id)
        .and_then(|entry| newest_usable(index_url, entry))
        .map(|(version, _)| version.version.clone()))
}

/// Fetches and parses one index file (also with `CODEG_HARNESS=off`: an
/// index is a self-installed source, D39 as revised); an answer that is not
/// a usable index is `SourceError::InvalidSpec`.
pub async fn fetch_index(url: &str, cancel: &CancellationToken) -> Result<IndexFile, SourceError> {
    let value = fetch::get_json(url, None, METADATA_TIMEOUT, METADATA_CAP, cancel).await?;
    // Encoded again and parsed off the async threads, like the JSON itself
    // (`fetch::get_json`): an index may list many extensions.
    let parsed = tokio::task::spawn_blocking(move || {
        let bytes = serde_json::to_vec(&value).map_err(|error| SourceError::InvalidSpec {
            message: format!("not an extension index: {error}"),
        })?;
        parse_index(&bytes).map_err(|error| SourceError::InvalidSpec {
            message: error.to_string(),
        })
    })
    .await;
    match parsed {
        Ok(result) => result,
        Err(error) => Err(SourceError::Network {
            message: format!("reading the index {} failed: {error}", shown_url(url)),
        }),
    }
}

/// One fetch of an index, shared by the update checks of a round
/// ([`in_one_check_round`]); a failure is shared too.
type RoundFetch = Arc<tokio::sync::OnceCell<Result<Arc<IndexFile>, SourceError>>>;

tokio::task_local! {
    /// The indexes fetched in the current round of update checks, by URL.
    static CHECK_ROUND: Arc<Mutex<BTreeMap<String, RoundFetch>>>;
}

/// Runs `round` (the update checks of several installs,
/// `update::check_all`, all polled in this task) with one fetch of each
/// index for all of them: an index lists many extensions, and each one's
/// `check_update` would download the whole file again otherwise. Nothing is
/// kept after the round (the next round fetches again).
pub async fn in_one_check_round<F: std::future::Future>(round: F) -> F::Output {
    CHECK_ROUND.scope(Arc::default(), round).await
}

/// [`fetch_index`] for an update check: within [`in_one_check_round`], the
/// round's one fetch of `url` (a concurrent check of the same index waits
/// for it); outside one, a fetch of its own.
async fn fetch_index_for_check(
    url: &str,
    cancel: &CancellationToken,
) -> Result<Arc<IndexFile>, SourceError> {
    let shared = CHECK_ROUND
        .try_with(|fetched| Arc::clone(lock(fetched.as_ref()).entry(url.to_owned()).or_default()));
    let Ok(shared) = shared else {
        return fetch_index(url, cancel).await.map(Arc::new);
    };
    let fetched = shared
        .get_or_init(|| async { fetch_index(url, cancel).await.map(Arc::new) })
        .await;
    match fetched {
        Ok(index) => Ok(Arc::clone(index)),
        Err(error) => Err(copy_fetch_error(error)),
    }
}

/// A failed fetch of the round, for another check of the same index
/// (`SourceError` is not `Clone`): the same error for what a fetch gives,
/// any other as a network error with its message.
fn copy_fetch_error(error: &SourceError) -> SourceError {
    match error {
        SourceError::InvalidSpec { message } => SourceError::InvalidSpec {
            message: message.clone(),
        },
        SourceError::NotFound { message } => SourceError::NotFound {
            message: message.clone(),
        },
        SourceError::Network { message } => SourceError::Network {
            message: message.clone(),
        },
        SourceError::RateLimited {
            retry_after_secs,
            message,
        } => SourceError::RateLimited {
            retry_after_secs: *retry_after_secs,
            message: message.clone(),
        },
        SourceError::AuthRequired { host, hint } => SourceError::AuthRequired {
            host: host.clone(),
            hint: hint.clone(),
        },
        SourceError::Cancelled => SourceError::Cancelled,
        other => SourceError::Network {
            message: other.to_string(),
        },
    }
}

/// Fetches `url` and keeps the outcome in the cache.
async fn fetch_and_record(ctx: &Arc<ExtensionsCtx>, url: &str) -> Result<IndexFile, SourceError> {
    let cancel = ctx.shutdown.child_token();
    let result = fetch_index(url, &cancel).await;
    let outcome = match &result {
        Ok(index) => {
            tracing::debug!(
                target: "codeg_lib::extensions::sources",
                index = %shown_url(url),
                entries = index.extensions.len(),
                "index fetched"
            );
            Ok(index.clone())
        }
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::extensions::sources",
                index = %shown_url(url),
                %error,
                "cannot fetch an index"
            );
            Err(error.to_string())
        }
    };
    let fetched_name = outcome.as_ref().ok().map(|index| index.name.clone());
    ctx.indexes.record(
        url,
        IndexFetch {
            at_ms: now_ms(),
            outcome,
        },
    );
    if let Some(name) = fetched_name {
        remember_index_name(ctx, url, name).await;
    }
    result
}

/// Keeps `name` (the index's own, from a successful fetch) with the
/// subscription of `url`, so the index is named after a restart before it
/// is fetched again. Nothing is written when it did not change or `url` is
/// no longer added; a failed write is logged, not returned (the fetch
/// itself succeeded).
async fn remember_index_name(ctx: &Arc<ExtensionsCtx>, url: &str, name: Option<String>) {
    let _settings = ctx.indexes.settings.lock().await;
    let result = async {
        let mut subscriptions = load_subscriptions(&ctx.db).await?;
        let Some(subscription) = subscriptions
            .iter_mut()
            .find(|subscription| subscription.url == url)
        else {
            return Ok(());
        };
        if subscription.index_name == name {
            return Ok(());
        }
        subscription.index_name = name;
        save_subscriptions(&ctx.db, &subscriptions).await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(
            target: "codeg_lib::extensions::sources",
            index = %shown_url(url),
            %error,
            "cannot keep an index's name"
        );
    }
}

/// The subscription of `url` (normalized), or `InvalidRequest`.
async fn subscription_of(
    ctx: &Arc<ExtensionsCtx>,
    url: &str,
) -> Result<IndexSubscription, InstallError> {
    load_subscriptions(&ctx.db)
        .await?
        .into_iter()
        .find(|subscription| subscription.url == url)
        .ok_or_else(|| InstallError::InvalidRequest {
            message: format!("{} is not an added index", shown_url(url)),
        })
}

/// Adds `url` (an `http(s)://` URL; adding it twice is fine) and fetches it
/// once; a failed first fetch still adds it, with the error in the status.
pub async fn add(ctx: &Arc<ExtensionsCtx>, url: &str) -> Result<IndexStatus, InstallError> {
    let url = checked_url(url)?;
    let (subscription, added) = {
        let _settings = ctx.indexes.settings.lock().await;
        let mut subscriptions = load_subscriptions(&ctx.db).await?;
        let existing = subscriptions
            .iter()
            .find(|existing| existing.url == url)
            .cloned();
        match existing {
            Some(existing) => (existing, false),
            None => {
                let subscription = IndexSubscription {
                    url: url.clone(),
                    name: None,
                    index_name: None,
                    added_at_ms: now_ms(),
                };
                subscriptions.push(subscription.clone());
                save_subscriptions(&ctx.db, &subscriptions).await?;
                tracing::info!(
                    target: "codeg_lib::extensions::sources",
                    index = %shown_url(&url),
                    "index added"
                );
                (subscription, true)
            }
        }
    };
    // Adding an index already added and fetched does not fetch it again
    // (refresh does). A failure is kept in the cache and shown in the
    // status.
    if added || !ctx.indexes.has_fetch(&url) {
        let _ = fetch_and_record(ctx, &url).await;
    }
    Ok(ctx.indexes.status(&subscription))
}

/// Removes `url`; unknown URLs are fine.
pub async fn remove(ctx: &Arc<ExtensionsCtx>, url: &str) -> Result<(), InstallError> {
    let url = normalize_url(url);
    {
        let _settings = ctx.indexes.settings.lock().await;
        let mut subscriptions = load_subscriptions(&ctx.db).await?;
        let before = subscriptions.len();
        subscriptions.retain(|subscription| subscription.url != url);
        if subscriptions.len() != before {
            save_subscriptions(&ctx.db, &subscriptions).await?;
            tracing::info!(
                target: "codeg_lib::extensions::sources",
                index = %shown_url(&url),
                "index removed"
            );
        }
    }
    ctx.indexes.forget(&url);
    Ok(())
}

/// Fetches one subscribed index, or every one. A failed fetch is in its
/// status, not an error; an index that is not added is `InvalidRequest`.
pub async fn refresh(
    ctx: &Arc<ExtensionsCtx>,
    url: Option<&str>,
) -> Result<Vec<IndexStatus>, InstallError> {
    let subscriptions = match url {
        Some(url) => {
            let url = checked_url(url)?;
            vec![subscription_of(ctx, &url).await?]
        }
        None => load_subscriptions(&ctx.db).await?,
    };
    futures::future::join_all(
        subscriptions
            .iter()
            .map(|subscription| fetch_and_record(ctx, &subscription.url)),
    )
    .await;
    Ok(subscriptions
        .iter()
        .map(|subscription| ctx.indexes.status(subscription))
        .collect())
}

/// The index names kept with the subscriptions
/// (`IndexSubscription::index_name`), by URL: what names an installed
/// extension's index before this run fetched it. A failed read is logged
/// and reads as none (a label is not worth failing a list for).
pub async fn stored_index_names(ctx: &Arc<ExtensionsCtx>) -> BTreeMap<String, String> {
    match load_subscriptions(&ctx.db).await {
        Ok(subscriptions) => subscriptions
            .into_iter()
            .filter_map(|subscription| subscription.index_name.map(|name| (subscription.url, name)))
            .collect(),
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::extensions::sources",
                %error,
                "cannot read the stored index names"
            );
            BTreeMap::new()
        }
    }
}

/// The status of every subscribed index from the cache (no fetch).
pub async fn statuses(ctx: &Arc<ExtensionsCtx>) -> Result<Vec<IndexStatus>, InstallError> {
    Ok(load_subscriptions(&ctx.db)
        .await?
        .iter()
        .map(|subscription| ctx.indexes.status(subscription))
        .collect())
}

/// One index's entries for the discovery page, each with the `Index` spec of
/// its newest usable version and the version installed under its id now
/// (fetches when the cache has nothing).
pub async fn entries(ctx: &Arc<ExtensionsCtx>, url: &str) -> Result<IndexListing, InstallError> {
    let url = checked_url(url)?;
    let subscription = subscription_of(ctx, &url).await?;
    let cached = ctx.indexes.with_good(&url, |_, index| index.clone());
    let index = match cached {
        Some(index) => index,
        None => fetch_and_record(ctx, &url).await?,
    };
    let records = store::load_records(ctx).await?;
    let name = subscription.name.clone().or_else(|| index.name.clone());
    let entries = index
        .extensions
        .into_iter()
        .map(|entry| {
            let latest = newest_usable(&url, &entry).map(|(_, spec)| spec);
            let installed_version = records
                .get(&entry.id)
                .map(|record| record.version.to_string());
            IndexListingEntry {
                entry,
                latest,
                installed_version,
            }
        })
        .collect();
    Ok(IndexListing { url, name, entries })
}

/// The `Index` spec that installs `version` of `id` from the index at
/// `index_url` (the update `check_update` found). Always fetches the index
/// (and keeps the fetch in the cache): `check_update` cannot fill the cache,
/// and a cached copy may be older than the check (missing the version, or
/// listing it with a source since replaced, which the preview's resolve
/// would refuse as drift). An index that does not list it is
/// `InvalidRequest`. Used by `update::preview_update`.
pub async fn version_spec(
    ctx: &Arc<ExtensionsCtx>,
    index_url: &str,
    id: &ExtensionId,
    version: &PackageVersion,
) -> Result<SourceSpec, InstallError> {
    let index = fetch_and_record(ctx, index_url).await?;
    let missing = || InstallError::InvalidRequest {
        message: format!(
            "the index {} does not list {id} {version}",
            shown_url(index_url)
        ),
    };
    let entry = index.entry(id).ok_or_else(missing)?;
    let listed = entry.version(version).ok_or_else(missing)?;
    entry_spec(index_url, entry, listed).map_err(InstallError::from)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::future::Future;
    use std::path::PathBuf;

    use axum::response::Response;
    use codeg_extension::ids::RecordGeneration;
    use codeg_extension::install::{
        GitCredentialProvider, GitRefResolution, InstallRecord, InstallRecords, Integrity,
        NpmSelector, SourceOverrides,
    };
    use codeg_extension::layout::ExtensionsLayout;
    use codeg_extension::manifest::{HostCompat, PackageRules, PackageVersion};
    use codeg_extension::runtime::ExtensionLifecycle;
    use codeg_extension::testing::install::{
        minimal_manifest_json, write_package, FakeGitCredentials, FakeSourceRegistry, SourceCall,
    };
    use codeg_extension::testing::runtime::FakeLifecycle;
    use codeg_extension::tree_hash::ExecutableBits;
    use serde_json::{json, Value};

    use super::super::super::secrets_index::MemorySecrets;
    use super::super::super::{ExtensionInstaller, InstallerDeps};
    use super::super::fetch::test_server::{bytes_reply, status_reply, TestServer};
    use super::super::Sources;
    use super::*;
    use crate::harness::test_support::harness_factory;
    use crate::web::event_bridge::EventEmitter;

    const ID: &str = "acme.board";

    fn version(text: &str) -> PackageVersion {
        PackageVersion::parse(text).expect("version")
    }

    fn id() -> codeg_extension::ids::ExtensionId {
        ID.parse().expect("id")
    }

    /// Runs `work` with loopback exempt from any proxy and Harness on
    /// (holding temp_env's lock, so a test switching it off cannot overlap).
    async fn online<F: Future>(work: F) -> F::Output {
        let loopback = Some("127.0.0.1,localhost,::1");
        temp_env::async_with_vars(
            [
                ("NO_PROXY", loopback),
                ("no_proxy", loopback),
                (crate::harness::SWITCH_ENV, None),
            ],
            work,
        )
        .await
    }

    /// A package `id` at `version` in `dir`.
    fn package(dir: &Path, id: &str, at: &str) -> PathBuf {
        let mut manifest = minimal_manifest_json(id);
        manifest["version"] = json!(at);
        write_package(dir, &manifest, &[]).expect("package");
        dir.to_path_buf()
    }

    fn npm_spec(at: &str) -> SourceSpec {
        SourceSpec::Npm {
            package: "@acme/board".to_owned(),
            selector: NpmSelector::Exact {
                version: version(at),
            },
        }
    }

    fn npm_resolved(at: &str) -> ResolvedSource {
        ResolvedSource::Npm {
            registry: "https://registry.npmjs.org".to_owned(),
            package: "@acme/board".to_owned(),
            version: version(at),
            tarball: format!("https://registry.npmjs.org/@acme/board/-/board-{at}.tgz"),
            integrity: "sha512-AAAA".to_owned(),
        }
    }

    fn github_spec(tag: &str) -> SourceSpec {
        SourceSpec::Github {
            host: "github.com".to_owned(),
            owner: "acme".to_owned(),
            repo: "board".to_owned(),
            subdir: None,
            git_ref: Some(tag.to_owned()),
        }
    }

    fn github_resolved(tag: &str) -> ResolvedSource {
        ResolvedSource::Github {
            host: "github.com".to_owned(),
            owner: "acme".to_owned(),
            repo: "board".to_owned(),
            subdir: None,
            git_ref: GitRefResolution::Tag {
                name: tag.to_owned(),
            },
            commit: "a".repeat(40),
            asset: None,
        }
    }

    const ARCHIVE_URL: &str = "https://example.com/board-1.0.0.zip";

    fn archive_spec() -> SourceSpec {
        SourceSpec::Archive {
            url: ARCHIVE_URL.to_owned(),
            sha256: Some("b".repeat(64)),
        }
    }

    fn archive_resolved() -> ResolvedSource {
        ResolvedSource::Archive {
            url: ARCHIVE_URL.to_owned(),
            sha256: Some("b".repeat(64)),
        }
    }

    /// An index with `acme.board` at the given versions (each `(version,
    /// source)`).
    fn index_json(name: &str, versions: &[(&str, Value)]) -> Value {
        json!({
            "format": 1,
            "name": name,
            "extensions": [{
                "id": ID,
                "title": { "en": "Board" },
                "versions": versions
                    .iter()
                    .map(|(at, source)| json!({ "version": at, "source": source }))
                    .collect::<Vec<_>>(),
            }]
        })
    }

    /// The three versions of the plan's example.
    fn three_versions() -> Vec<(&'static str, Value)> {
        vec![
            ("1.2.0", json!({ "npm": "@acme/board@1.2.0" })),
            ("1.1.0", json!({ "github": "acme/board#v1.1.0" })),
            (
                "1.0.0",
                json!({ "archive": ARCHIVE_URL, "sha256": "b".repeat(64) }),
            ),
        ]
    }

    /// A server answering every request with the current `index` (`None`:
    /// 500).
    async fn index_server(index: Arc<Mutex<Option<Value>>>) -> TestServer {
        TestServer::start(move |_| -> Response {
            match lock(&index).clone() {
                Some(value) => bytes_reply(value.to_string().into_bytes()),
                None => status_reply(500, &[]),
            }
        })
        .await
    }

    fn index_spec(index_url: &str, inner: SourceSpec, at: &str) -> SourceSpec {
        SourceSpec::Index {
            index_url: index_url.to_owned(),
            inner: Box::new(inner),
            expect: IndexExpectation {
                id: id(),
                version: version(at),
            },
        }
    }

    fn index_resolved(index_url: &str, inner: ResolvedSource, at: &str) -> ResolvedSource {
        ResolvedSource::Index {
            index_url: index_url.to_owned(),
            id: id(),
            version: version(at),
            inner: Box::new(inner),
        }
    }

    /// The installer's state over `dir` (nothing is started).
    async fn installer_ctx(dir: &Path) -> Arc<ExtensionsCtx> {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let lifecycle: Arc<dyn ExtensionLifecycle> = FakeLifecycle::new();
        let credentials: Arc<dyn GitCredentialProvider> = Arc::new(FakeGitCredentials::new());
        let installer = ExtensionInstaller::new(InstallerDeps {
            layout: ExtensionsLayout::new(dir.join("extensions")),
            data_dir: dir.to_path_buf(),
            db: db.conn,
            emitter: EventEmitter::Noop,
            harness: harness_factory("http://127.0.0.1:9", dir),
            lifecycle,
            sources: Arc::new(Sources::default()),
            git_credentials: credentials,
            secrets: Arc::new(MemorySecrets::default()),
            overrides: SourceOverrides::default(),
            host: HostCompat::current(),
        });
        installer.ctx().clone()
    }

    /// An install record of the package in `dir` from `spec`.
    fn record_of(dir: &Path, spec: SourceSpec, resolved: ResolvedSource) -> InstallRecord {
        let staged = StagedPackage::inspect(
            dir,
            ExecutableBits::FromDisk,
            resolved.clone(),
            Integrity::LocalCopy,
            &HostCompat::current(),
            &PackageRules::self_installed(),
        )
        .expect("inspect");
        InstallRecord {
            id: staged.manifest.id.clone(),
            generation: RecordGeneration::new(1),
            version: staged.manifest.version.clone(),
            content_sha256: staged.content_sha256.clone(),
            consent_sha256: staged.consent_sha256.clone(),
            grants: staged.grants.clone(),
            executables: BTreeSet::new(),
            source: SourceProvenance {
                input: spec.to_string(),
                spec,
                resolved,
            },
            enabled: true,
            auto_answer_permissions: true,
            open_url_origins: Default::default(),
            keep_pages_alive: None,
            stop_intent: None,
            settings: None,
            settings_repair: None,
            previous: None,
            installed_at_ms: 1,
            updated_at_ms: 1,
            extra: serde_json::Map::new(),
        }
    }

    #[tokio::test]
    async fn index_entry_mismatch_is_refused() {
        // §11.10 索引 "条目与包不一致时拒绝": an entry saying acme.board
        // 1.2.0 whose package (FakeSourceRegistry) is 1.1.0: fetch is
        // IndexMismatch ("索引与包不一致") and nothing is staged.
        let dir = tempfile::tempdir().expect("tempdir");
        let served = package(&dir.path().join("pkg"), ID, "1.1.0");
        let registry = Arc::new(FakeSourceRegistry::new());
        registry.serve_dir(npm_spec("1.2.0"), npm_resolved("1.2.0"), &served);
        let source = IndexEntrySource::new(registry.clone());

        let index_url = "http://127.0.0.1:1/index.json";
        let spec = index_spec(index_url, npm_spec("1.2.0"), "1.2.0");
        let resolved = index_resolved(index_url, npm_resolved("1.2.0"), "1.2.0");
        let staging = dir.path().join("staging");
        let ctx = SourceContext::new(CancellationToken::new());
        let error = source
            .fetch(&spec, &resolved, &staging, &ctx)
            .await
            .expect_err("mismatch");
        assert_eq!(error.code(), "indexMismatch", "{error}");
        match &error {
            SourceError::IndexMismatch {
                expected_id,
                expected_version,
                actual_id,
                actual_version,
            } => {
                assert_eq!(expected_id, ID);
                assert_eq!(expected_version, "1.2.0");
                assert_eq!(actual_id, ID);
                assert_eq!(actual_version, "1.1.0");
            }
            other => panic!("unexpected error {other}"),
        }
        assert!(!staging.exists(), "the staged package is removed");
        // The inner spec, not the index spec, reached the registry.
        assert!(matches!(
            registry.calls().as_slice(),
            [SourceCall::Fetch { spec, .. }] if *spec == npm_spec("1.2.0")
        ));
    }

    #[tokio::test]
    async fn index_delegates_inner_specs_to_the_registry() {
        // An entry pointing at npm, one at github and one at an archive:
        // FakeSourceRegistry sees the inner specs; the resolved source is
        // Index { inner }.
        online(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let current = Arc::new(Mutex::new(Some(index_json("ACME", &three_versions()))));
            let server = index_server(current.clone()).await;
            let index_url = server.url("/index.json");

            let registry = Arc::new(FakeSourceRegistry::new());
            let cases = [
                ("1.2.0", npm_spec("1.2.0"), npm_resolved("1.2.0")),
                ("1.1.0", github_spec("v1.1.0"), github_resolved("v1.1.0")),
                ("1.0.0", archive_spec(), archive_resolved()),
            ];
            for (at, inner, resolved) in &cases {
                let served = package(&dir.path().join(format!("pkg-{at}")), ID, at);
                registry.serve_dir(inner.clone(), resolved.clone(), served);
            }
            let source = IndexEntrySource::new(registry.clone());
            let ctx = SourceContext::new(CancellationToken::new());

            let index = fetch_index(&index_url, &CancellationToken::new())
                .await
                .expect("index");
            let entry = index.entry(&id()).expect("entry");
            for (at, inner, resolved) in &cases {
                let listed = entry.version(&version(at)).expect("listed");
                let spec = entry_spec(&index_url, entry, listed).expect("spec");
                assert_eq!(spec, index_spec(&index_url, inner.clone(), at));

                let now = source.resolve(&spec, &ctx).await.expect("resolve");
                assert_eq!(now, index_resolved(&index_url, resolved.clone(), at));
                assert!(now.is_movable(&spec));

                let staging = dir.path().join(format!("staging-{at}"));
                let staged = source
                    .fetch(&spec, &now, &staging, &ctx)
                    .await
                    .expect("fetch");
                assert_eq!(staged.manifest.version, version(at));
                assert_eq!(staged.resolved, now);
            }

            let calls = registry.calls();
            for (_, inner, resolved) in &cases {
                assert!(calls.contains(&SourceCall::Resolve(inner.clone())));
                assert!(calls.iter().any(|call| matches!(
                    call,
                    SourceCall::Fetch { spec, resolved: given, .. }
                        if spec == inner && given == resolved
                )));
            }
            assert!(calls.iter().all(|call| match call {
                SourceCall::Resolve(spec) | SourceCall::Fetch { spec, .. } =>
                    spec.kind() != SourceKind::Index,
                SourceCall::CheckUpdate(_) => false,
            }));
        })
        .await;
    }

    #[tokio::test]
    async fn index_entry_is_movable_and_rechecked_at_confirm() {
        // The index changes the entry's version between preview and
        // confirm: the confirm's resolve differs and the install is refused
        // (here: the second resolve is `Drift`; I0 turns it into
        // `selectorMoved`).
        online(async {
            let current = Arc::new(Mutex::new(Some(index_json("ACME", &three_versions()))));
            let server = index_server(current.clone()).await;
            let index_url = server.url("/index.json");

            let registry = Arc::new(FakeSourceRegistry::new());
            registry.serve_dir(npm_spec("1.2.0"), npm_resolved("1.2.0"), "/unused");
            let source = IndexEntrySource::new(registry.clone());
            let ctx = SourceContext::new(CancellationToken::new());
            let spec = index_spec(&index_url, npm_spec("1.2.0"), "1.2.0");

            // Preview.
            let previewed = source.resolve(&spec, &ctx).await.expect("preview");
            assert!(previewed.is_movable(&spec));
            // Unchanged index: the confirm's resolve is the same.
            let again = source.resolve(&spec, &ctx).await.expect("unchanged");
            assert!(!previewed.drifted(&again));

            // The index replaces 1.2.0 with 1.3.0.
            *lock(&current) = Some(index_json(
                "ACME",
                &[("1.3.0", json!({ "npm": "@acme/board@1.3.0" }))],
            ));
            let error = source.resolve(&spec, &ctx).await.expect_err("moved");
            assert!(matches!(error, SourceError::Drift { .. }), "{error}");
            assert_eq!(error.code(), "drift");
            assert_eq!(
                InstallError::from(error).code(),
                "selectorMoved",
                "the installer reads it as selectorMoved"
            );

            // The index keeps 1.2.0 but points it at another source.
            *lock(&current) = Some(index_json(
                "ACME",
                &[("1.2.0", json!({ "github": "acme/board#v1.2.0" }))],
            ));
            let error = source.resolve(&spec, &ctx).await.expect_err("moved");
            assert!(matches!(error, SourceError::Drift { .. }), "{error}");

            // The index drops the extension.
            *lock(&current) = Some(json!({ "format": 1, "extensions": [] }));
            let error = source.resolve(&spec, &ctx).await.expect_err("dropped");
            assert!(matches!(error, SourceError::Drift { .. }), "{error}");
        })
        .await;
    }

    #[tokio::test]
    async fn index_check_update_compares_versions() {
        // Installed 1.1.0 from an index now listing 1.2.0: Available.
        online(async {
            let current = Arc::new(Mutex::new(Some(index_json("ACME", &three_versions()))));
            let server = index_server(current.clone()).await;
            let index_url = server.url("/index.json");

            let registry = Arc::new(FakeSourceRegistry::new());
            registry.serve_dir(npm_spec("1.2.0"), npm_resolved("1.2.0"), "/unused");
            let source = IndexEntrySource::new(registry.clone());
            let ctx = SourceContext::new(CancellationToken::new());
            let installed = SourceProvenance {
                spec: index_spec(&index_url, github_spec("v1.1.0"), "1.1.0"),
                input: format!("index:{index_url}#{ID}@1.1.0"),
                resolved: index_resolved(&index_url, github_resolved("v1.1.0"), "1.1.0"),
            };

            let check = source.check_update(&installed, &ctx).await.expect("check");
            assert_eq!(
                check,
                UpdateCheck::Available {
                    version: Some(version("1.2.0")),
                    resolved: Box::new(index_resolved(&index_url, npm_resolved("1.2.0"), "1.2.0")),
                }
            );
            assert!(registry
                .calls()
                .contains(&SourceCall::Resolve(npm_spec("1.2.0"))));

            // The newest listed is the installed one: up to date.
            *lock(&current) = Some(index_json(
                "ACME",
                &[
                    ("1.1.0", json!({ "github": "acme/board#v1.1.0" })),
                    ("1.0.0", json!({ "archive": ARCHIVE_URL })),
                ],
            ));
            let check = source.check_update(&installed, &ctx).await.expect("check");
            assert_eq!(check, UpdateCheck::UpToDate);

            // Not an index installation.
            let other = SourceProvenance {
                spec: npm_spec("1.2.0"),
                input: "npm:@acme/board@1.2.0".to_owned(),
                resolved: npm_resolved("1.2.0"),
            };
            let error = source
                .check_update(&other, &ctx)
                .await
                .expect_err("not an index");
            assert!(matches!(error, SourceError::InvalidSpec { .. }), "{error}");
        })
        .await;
    }

    #[tokio::test]
    async fn index_check_round_fetches_each_index_once() {
        // Several installs from one index, checked in one round: one
        // download of the index for all of them.
        online(async {
            let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counted = hits.clone();
            let server = TestServer::start(move |_| -> Response {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                bytes_reply(
                    index_json("ACME", &three_versions())
                        .to_string()
                        .into_bytes(),
                )
            })
            .await;
            let index_url = server.url("/index.json");
            let registry = Arc::new(FakeSourceRegistry::new());
            registry.serve_dir(npm_spec("1.2.0"), npm_resolved("1.2.0"), "/unused");
            let source = IndexEntrySource::new(registry);
            let ctx = SourceContext::new(CancellationToken::new());
            let installed = SourceProvenance {
                spec: index_spec(&index_url, github_spec("v1.1.0"), "1.1.0"),
                input: format!("index:{index_url}#{ID}@1.1.0"),
                resolved: index_resolved(&index_url, github_resolved("v1.1.0"), "1.1.0"),
            };
            let fetched = || hits.load(std::sync::atomic::Ordering::SeqCst);

            let (first, second) = in_one_check_round(async {
                let first = source.check_update(&installed, &ctx).await.expect("first");
                let second = source.check_update(&installed, &ctx).await.expect("second");
                (first, second)
            })
            .await;
            assert_eq!(first, second);
            assert!(matches!(first, UpdateCheck::Available { .. }));
            assert_eq!(fetched(), 1, "one fetch for the round");

            // Outside a round, each check fetches.
            source.check_update(&installed, &ctx).await.expect("again");
            assert_eq!(fetched(), 2);
        })
        .await;
    }

    #[tokio::test]
    async fn index_subscriptions_live_in_the_database() {
        // add / remove round-trip through app_metadata under
        // INDEXES_SETTINGS_KEY; insecure is true for http://.
        online(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let ctx = installer_ctx(dir.path()).await;
            let current = Arc::new(Mutex::new(Some(index_json("ACME", &three_versions()))));
            let server = index_server(current.clone()).await;
            let first = server.url("/index.json");
            let second = "https://127.0.0.1:1/index.json".to_owned();

            assert!(load_subscriptions(&ctx.db).await.expect("load").is_empty());

            let status = add(&ctx, &format!("  {first}/ ")).await.expect("add");
            assert_eq!(status.subscription.url, first);
            assert_eq!(status.subscription.name, None);
            assert!(status.insecure);
            assert_eq!(status.index_name.as_deref(), Some("ACME"));
            assert_eq!(status.entries, Some(1));
            assert!(status.fetched_at_ms.is_some());
            assert_eq!(status.error, None);

            // Adding it again keeps one entry.
            add(&ctx, &first).await.expect("add again");
            assert_eq!(
                server.seen().len(),
                1,
                "adding it again does not fetch again"
            );
            let status = add(&ctx, &second).await.expect("add https");
            assert!(!status.insecure);
            assert!(status.error.is_some(), "nothing listens on port 1");

            let stored = load_subscriptions(&ctx.db).await.expect("load");
            let urls: Vec<&str> = stored.iter().map(|s| s.url.as_str()).collect();
            assert_eq!(urls, [first.as_str(), second.as_str()]);
            let raw = app_metadata_service::get_value(&ctx.db, INDEXES_SETTINGS_KEY)
                .await
                .expect("read")
                .expect("stored");
            let raw: Value = serde_json::from_str(&raw).expect("json");
            assert_eq!(raw[0]["url"], json!(first));
            assert!(raw[0]["addedAtMs"].is_u64());

            let listed = statuses(&ctx).await.expect("statuses");
            assert_eq!(listed.len(), 2);
            assert_eq!(listed[0].index_name.as_deref(), Some("ACME"));

            assert!(matches!(
                add(&ctx, "ftp://example.com/index.json").await,
                Err(InstallError::InvalidRequest { .. })
            ));

            remove(&ctx, &format!("{first}/")).await.expect("remove");
            remove(&ctx, "https://unknown.example/index.json")
                .await
                .expect("unknown is fine");
            let stored = load_subscriptions(&ctx.db).await.expect("load");
            let urls: Vec<&str> = stored.iter().map(|s| s.url.as_str()).collect();
            assert_eq!(urls, [second.as_str()]);
            assert!(lock(&ctx.indexes.fetched).get(&first).is_none());
            let listed = statuses(&ctx).await.expect("statuses");
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].subscription.url, second);
        })
        .await;
    }

    #[tokio::test]
    async fn index_failed_fetch_is_a_status_not_an_error() {
        // add of an unreachable URL: Ok with `error` set; refresh later
        // clears it.
        online(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let ctx = installer_ctx(dir.path()).await;
            let current = Arc::new(Mutex::new(None));
            let server = index_server(current.clone()).await;
            let url = server.url("/index.json");

            let status = add(&ctx, &url).await.expect("added despite the failure");
            assert!(status.error.is_some());
            assert_eq!(status.index_name, None);
            assert_eq!(status.entries, None);
            assert_eq!(status.fetched_at_ms, None);
            assert_eq!(load_subscriptions(&ctx.db).await.expect("load").len(), 1);

            *lock(&current) = Some(index_json("ACME", &three_versions()));
            let refreshed = refresh(&ctx, Some(url.as_str())).await.expect("refresh");
            assert_eq!(refreshed.len(), 1);
            assert_eq!(refreshed[0].error, None);
            assert_eq!(refreshed[0].index_name.as_deref(), Some("ACME"));
            assert_eq!(refreshed[0].entries, Some(1));

            assert!(matches!(
                refresh(&ctx, Some("https://unknown.example/index.json")).await,
                Err(InstallError::InvalidRequest { .. })
            ));
        })
        .await;
    }

    #[tokio::test]
    async fn index_status_keeps_the_last_good_name_after_a_failed_refresh() {
        online(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let ctx = installer_ctx(dir.path()).await;
            let current = Arc::new(Mutex::new(Some(index_json("ACME", &three_versions()))));
            let server = index_server(current.clone()).await;
            let url = server.url("/index.json");

            let status = add(&ctx, &url).await.expect("add");
            assert_eq!(status.index_name.as_deref(), Some("ACME"));
            let fetched_at = status.fetched_at_ms;

            *lock(&current) = None;
            let refreshed = refresh(&ctx, None).await.expect("refresh");
            assert_eq!(refreshed.len(), 1);
            let cached = statuses(&ctx).await.expect("statuses");
            assert_eq!(cached.len(), 1);
            for status in [&refreshed[0], &cached[0]] {
                assert_eq!(status.index_name.as_deref(), Some("ACME"));
                assert_eq!(status.entries, Some(1));
                assert_eq!(status.fetched_at_ms, fetched_at);
                assert!(status.error.is_some());
            }

            // The failed fetch did not replace the index for the listing.
            let listing = entries(&ctx, &url).await.expect("entries");
            assert_eq!(listing.name.as_deref(), Some("ACME"));
            assert_eq!(listing.entries.len(), 1);
        })
        .await;
    }

    #[tokio::test]
    async fn index_name_is_kept_with_the_subscription_across_restarts() {
        // The fetches are only kept in memory: after a restart the status
        // names the index from what the last successful fetch stored.
        online(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let ctx = installer_ctx(dir.path()).await;
            let current = Arc::new(Mutex::new(Some(index_json("ACME", &three_versions()))));
            let server = index_server(current.clone()).await;
            let url = server.url("/index.json");

            add(&ctx, &url).await.expect("add");
            let stored = load_subscriptions(&ctx.db).await.expect("load");
            assert_eq!(stored[0].index_name.as_deref(), Some("ACME"));
            assert_eq!(stored[0].name, None, "the user's name is left alone");

            // A restart: nothing fetched yet in this run.
            ctx.indexes.forget(&url);
            let listed = statuses(&ctx).await.expect("statuses");
            assert_eq!(listed[0].index_name.as_deref(), Some("ACME"));
            assert_eq!(listed[0].fetched_at_ms, None);
            // Installed extensions from it are labeled with it too.
            use super::super::super::install::index_names_for;
            let entry = index_spec(&url, npm_spec("1.2.0"), "1.2.0");
            let names = index_names_for(&ctx, [&npm_spec("1.2.0"), &entry]).await;
            assert_eq!(names.get(&url).map(String::as_str), Some("ACME"));
            assert!(
                index_names_for(&ctx, [&npm_spec("1.2.0")]).await.is_empty(),
                "not read without an index entry"
            );

            // The index renamed itself: the next successful fetch keeps the
            // new name (here, the discovery page reading its entries).
            *lock(&current) = Some(index_json("ACME tools", &three_versions()));
            entries(&ctx, &url).await.expect("entries");
            let stored = load_subscriptions(&ctx.db).await.expect("load");
            assert_eq!(stored[0].index_name.as_deref(), Some("ACME tools"));

            // A failed fetch keeps what was stored.
            *lock(&current) = None;
            refresh(&ctx, Some(url.as_str())).await.expect("refresh");
            ctx.indexes.forget(&url);
            let listed = statuses(&ctx).await.expect("statuses");
            assert_eq!(listed[0].index_name.as_deref(), Some("ACME tools"));

            // Removed meanwhile: a fetch does not add it back.
            *lock(&current) = Some(index_json("ACME", &three_versions()));
            remove(&ctx, &url).await.expect("remove");
            fetch_and_record(&ctx, &url).await.expect("fetch");
            assert!(load_subscriptions(&ctx.db).await.expect("load").is_empty());
        })
        .await;
    }

    #[tokio::test]
    async fn index_install_preview_names_the_index_after_a_failed_fetch() {
        // The preview's index name comes from the last successful fetch,
        // like the index status, not only from the latest fetch.
        use super::super::super::install::index_name;

        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = installer_ctx(dir.path()).await;
        let url = "https://ext.acme.dev/index.json";
        let spec = index_spec(url, npm_spec("1.2.0"), "1.2.0");
        assert_eq!(
            index_name(&ctx, &spec, &BTreeMap::new()),
            None,
            "never fetched"
        );
        let stored = BTreeMap::from([(url.to_owned(), "Kept".to_owned())]);
        assert_eq!(
            index_name(&ctx, &spec, &stored).as_deref(),
            Some("Kept"),
            "not fetched in this run: the name kept with the subscription"
        );

        let good: IndexFile =
            serde_json::from_value(index_json("ACME", &three_versions())).expect("index");
        ctx.indexes.record(
            url,
            IndexFetch {
                at_ms: 1,
                outcome: Ok(good),
            },
        );
        assert_eq!(
            index_name(&ctx, &spec, &BTreeMap::new()).as_deref(),
            Some("ACME")
        );
        assert_eq!(
            index_name(&ctx, &spec, &stored).as_deref(),
            Some("ACME"),
            "this run's fetch wins"
        );

        ctx.indexes.record(
            url,
            IndexFetch {
                at_ms: 2,
                outcome: Err("HTTP 500".to_owned()),
            },
        );
        assert_eq!(
            index_name(&ctx, &spec, &BTreeMap::new()).as_deref(),
            Some("ACME"),
            "kept after a failure"
        );
        // Not an index entry: no name.
        assert_eq!(index_name(&ctx, &npm_spec("1.2.0"), &BTreeMap::new()), None);
    }

    #[test]
    fn index_urls_hide_credentials_and_keep_queries() {
        assert_eq!(
            shown_url("https://user:secret@ext.acme.dev:8443/index.json?token=abc#x"),
            "https://ext.acme.dev:8443/index.json"
        );
        assert_eq!(
            checked_url(" https://ext.acme.dev/index.json/ ").expect("url"),
            "https://ext.acme.dev/index.json"
        );
        assert_eq!(
            checked_url("https://ext.acme.dev/index.json?token=a/").expect("url"),
            "https://ext.acme.dev/index.json?token=a/"
        );
        assert!(matches!(
            checked_url("http:ext.acme.dev/index.json"),
            Err(InstallError::InvalidRequest { .. })
        ));
        assert!(is_insecure("HTTP://ext.acme.dev/index.json"));
        assert!(!is_insecure("https://ext.acme.dev/index.json"));
    }

    #[tokio::test]
    async fn index_version_spec_refetches_a_stale_cache() {
        // An update found by check_update (which cannot reach the cache)
        // is turned into its spec from the live index, even when the cache
        // predates it or lists the version with a since replaced source.
        online(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let ctx = installer_ctx(dir.path()).await;
            let current = Arc::new(Mutex::new(Some(index_json("ACME", &three_versions()))));
            let server = index_server(current.clone()).await;
            let url = server.url("/index.json");
            let stale: IndexFile = serde_json::from_value(index_json(
                "ACME",
                &[
                    ("1.2.0", json!({ "github": "acme/board#v1.2.0" })),
                    ("1.1.0", json!({ "github": "acme/board#v1.1.0" })),
                ],
            ))
            .expect("index");
            ctx.indexes.record(
                &url,
                IndexFetch {
                    at_ms: 1,
                    outcome: Ok(stale),
                },
            );

            // Same version, source replaced since the cached fetch.
            let spec = version_spec(&ctx, &url, &id(), &version("1.2.0"))
                .await
                .expect("fetched");
            assert_eq!(spec, index_spec(&url, npm_spec("1.2.0"), "1.2.0"));
            assert_eq!(server.seen().len(), 1);
            // The fetch is kept.
            assert_eq!(
                ctx.indexes
                    .with_good(&url, |_, index| index.extensions[0].versions.len()),
                Some(3)
            );

            // A version the cache never had.
            let spec = version_spec(&ctx, &url, &id(), &version("1.0.0"))
                .await
                .expect("fetched");
            assert_eq!(spec, index_spec(&url, archive_spec(), "1.0.0"));

            // Not listed at all.
            assert!(matches!(
                version_spec(&ctx, &url, &id(), &version("9.9.9")).await,
                Err(InstallError::InvalidRequest { .. })
            ));
        })
        .await;
    }

    #[tokio::test]
    async fn index_harness_off_still_fetches() {
        let dir = tempfile::tempdir().expect("tempdir");
        let current = Arc::new(Mutex::new(Some(index_json("ACME", &three_versions()))));
        let loopback = Some("127.0.0.1,localhost,::1");
        temp_env::async_with_vars(
            [
                ("NO_PROXY", loopback),
                ("no_proxy", loopback),
                (crate::harness::SWITCH_ENV, Some("off")),
            ],
            async {
                let ctx = installer_ctx(dir.path()).await;
                let server = index_server(current.clone()).await;
                let url = server.url("/index.json");

                // D39 as revised: the switch closes SRN only.
                let index = fetch_index(&url, &CancellationToken::new())
                    .await
                    .expect("fetched");
                assert_eq!(index.extensions.len(), 1);

                let status = add(&ctx, &url).await.expect("added");
                assert_eq!(status.error, None);
                assert_eq!(status.index_name.as_deref(), Some("ACME"));
                assert_eq!(status.entries, Some(1));
                let stored = load_subscriptions(&ctx.db).await.expect("load");
                assert_eq!(stored.len(), 1);
                assert_eq!(stored[0].url, url);

                assert_eq!(server.seen().len(), 2, "both were asked for");
            },
        )
        .await;
    }

    #[tokio::test]
    async fn index_corrupt_setting_is_an_error_not_an_empty_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = installer_ctx(dir.path()).await;
        app_metadata_service::upsert_value(&ctx.db, INDEXES_SETTINGS_KEY, "{not json")
            .await
            .expect("seed");

        assert!(matches!(
            load_subscriptions(&ctx.db).await,
            Err(InstallError::Storage { .. })
        ));
        assert!(matches!(
            add(&ctx, "http://127.0.0.1:1/index.json").await,
            Err(InstallError::Storage { .. })
        ));
        assert!(matches!(
            remove(&ctx, "http://127.0.0.1:1/index.json").await,
            Err(InstallError::Storage { .. })
        ));
        assert!(matches!(
            statuses(&ctx).await,
            Err(InstallError::Storage { .. })
        ));
        let raw = app_metadata_service::get_value(&ctx.db, INDEXES_SETTINGS_KEY)
            .await
            .expect("read");
        assert_eq!(raw.as_deref(), Some("{not json"), "left as it was");
    }

    #[tokio::test]
    async fn index_listing_offers_the_newest_usable_version() {
        // An entry whose newest version has an unparsable source: `latest`
        // is the next one; installed_version is filled from the records.
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = installer_ctx(dir.path()).await;
        // Nothing listens here: the listing must come from the cache.
        let url = "http://127.0.0.1:1/index.json";
        save_subscriptions(
            &ctx.db,
            &[IndexSubscription {
                url: url.to_owned(),
                name: None,
                index_name: None,
                added_at_ms: 1,
            }],
        )
        .await
        .expect("subscribe");

        // The cached index is built directly (an index is cached as parsed);
        // `parse_index` would accept it too since CCR I5-2.
        let index: IndexFile = serde_json::from_value(json!({
            "format": 1,
            "name": "ACME",
            "extensions": [
                {
                    "id": ID,
                    "title": { "en": "Board" },
                    "versions": [
                        { "version": "1.1.0", "source": { "github": "acme/board#v1.1.0" } },
                        { "version": "2.0.0", "source": { "npm": "@acme/board@2.0.0", "github": "acme/board" } },
                        { "version": "1.2.0", "source": { "npm": "@acme/board@1.2.0" } }
                    ]
                },
                {
                    "id": "acme.other",
                    "title": { "en": "Other" },
                    "versions": [
                        { "version": "1.0.0", "source": {} }
                    ]
                }
            ]
        }))
        .expect("index");
        ctx.indexes.record(
            url,
            IndexFetch {
                at_ms: 1,
                outcome: Ok(index.clone()),
            },
        );

        let mut records = InstallRecords::empty();
        let installed = package(&dir.path().join("installed"), ID, "1.1.0");
        let record = record_of(
            &installed,
            index_spec(url, github_spec("v1.1.0"), "1.1.0"),
            index_resolved(url, github_resolved("v1.1.0"), "1.1.0"),
        );
        records.extensions.insert(record.id.clone(), record);
        std::fs::create_dir_all(ctx.layout.root()).expect("extensions root");
        std::fs::write(
            ctx.layout.records_file(),
            serde_json::to_vec_pretty(&records).expect("records"),
        )
        .expect("write records");

        let listing = entries(&ctx, url).await.expect("entries");
        assert_eq!(listing.url, url);
        assert_eq!(listing.name.as_deref(), Some("ACME"));
        assert_eq!(listing.entries.len(), 2);

        let board = &listing.entries[0];
        assert_eq!(board.entry, index.extensions[0]);
        assert_eq!(
            board.latest,
            Some(index_spec(url, npm_spec("1.2.0"), "1.2.0"))
        );
        assert_eq!(board.installed_version.as_deref(), Some("1.1.0"));

        let other = &listing.entries[1];
        assert_eq!(other.latest, None);
        assert_eq!(other.installed_version, None);

        // The subscription's own name wins over the index's.
        save_subscriptions(
            &ctx.db,
            &[IndexSubscription {
                url: url.to_owned(),
                name: Some("Mine".to_owned()),
                index_name: None,
                added_at_ms: 1,
            }],
        )
        .await
        .expect("rename");
        let listing = entries(&ctx, url).await.expect("entries");
        assert_eq!(listing.name.as_deref(), Some("Mine"));
    }
}
