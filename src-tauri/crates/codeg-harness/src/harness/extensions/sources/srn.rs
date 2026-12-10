//! The official extension center (extensions plan §10.1 "SRN", §10.2, §3.3
//! "一致性校验"; v2.2 §6.4; plan deltas D22, D24). Stream I1.
//!
//! Through the Harness catalog client (`harness::Harness`, the same rules as
//! every SRN request: HTTPS, one origin, anonymous, the shared 429 pause,
//! the cache only for what never changes):
//!
//! - resolve: `GET /items/{ref}` for the latest revision when none was
//!   given, `GET /items/{ref}/versions/{revision}` (install info: the
//!   hosted archive, its file listing, `extension` part), then a fresh
//!   `POST /resolve` for the decision fields (`VersionState.extension`:
//!   `consentSha256`, `approved`; `stateSha256`). The item must be of kind
//!   `extension`, public or listed, the revision `ok` and not disabled by an
//!   advisory; a code extension's revision must be approved (a missing field
//!   reads as not approved, D22);
//! - fetch: the hosted archive (a zip; `skills::package` style: size and
//!   SHA-256 checked against the install info, read into memory within the
//!   official size limit), unpacked through `codeg_extension::unpack` into
//!   `<staging>/pkg` with the official limits from `/config`
//!   (`extensions_config`, D24) and inspected with them: the tree hash must
//!   equal `InstallInfo.extension.contentSha256` (never compared with a
//!   GitHub install's, D23) and the manifest id the item's bound id. On any
//!   failure nothing is left in the staging directory;
//! - check_update: `/resolve`'s `latest` against the installed revision; a
//!   newer revision that cannot be installed (yet) is not offered.
//!
//! `CODEG_HARNESS=off` makes every call fail before any request (`Harness`
//! refuses, D39); the SRN origin override is `CODEG_SRN_ORIGIN` in debug
//! builds (D29). Tests point the source at `harness::test_support::Site`
//! through its `HarnessFactory`.

use std::future::Future;
use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use codeg_extension::install::{
    extensions_config, Integrity, ResolvedSource, Source, SourceContext, SourceError, SourceKind,
    SourceProvenance, SourceSpec, SrnExtensionInfo, SrnExtensionState, StagedPackage, UpdateCheck,
};
use codeg_extension::manifest::{
    ExtensionLimits, HostCompat, PackageRules, PackageVersion, VersionRange, HOST_API_MAJOR,
};
use codeg_extension::tree_hash::ExecutableBits;
use codeg_extension::unpack::{
    unpack_zip, UnpackError, UnpackLimitKind, UnpackLimits, UnpackOptions,
};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::harness::client::{self, Expect, Incoming, Outgoing};
use crate::harness::mcp::snapshot::wire;
use crate::harness::skills::{latest_revision, resolve_one};
use crate::harness::types::{
    Archive, InstallInfo, ItemStatus, Kind, Resolved, VersionState, VersionStatus,
};
use crate::harness::{Harness, HarnessError, ItemRef};

use super::super::HarnessFactory;
use super::fetch::{remove_quietly, run_blocking};

/// The package root inside the staging directory (as the other sources).
const PACKAGE_DIR: &str = "pkg";

/// How long the archive download may take, body included (as a skill's or
/// a plugin's archive).
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(180);

/// The SRN source.
pub struct SrnSource {
    /// Makes the catalog client for each call.
    pub harness: HarnessFactory,
}

impl SrnSource {
    /// The source asking the catalogs `harness` makes.
    pub fn new(harness: HarnessFactory) -> Self {
        Self { harness }
    }
}

#[async_trait]
impl Source for SrnSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Srn
    }

    async fn resolve(
        &self,
        spec: &SourceSpec,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        let SourceSpec::Srn { item_ref, revision } = spec else {
            return Err(not_srn(spec.kind()));
        };
        let harness = (self.harness)();
        harness.ensure_enabled().map_err(from_harness)?;
        let item_ref = ItemRef::parse(item_ref).map_err(from_harness)?;
        until_cancelled(&ctx.cancel, resolve_spec(&harness, &item_ref, *revision)).await
    }

    async fn fetch(
        &self,
        _spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        let harness = (self.harness)();
        harness.ensure_enabled().map_err(from_harness)?;
        let root = staging.join(PACKAGE_DIR);
        let outcome = stage(&harness, resolved, &root, ctx).await;
        if outcome.is_err() {
            // The installer deletes the whole staging directory too; this
            // leaves it as it was given, empty.
            remove_quietly(&root).await;
        }
        outcome
    }

    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        let ResolvedSource::Srn {
            item_id,
            item_ref,
            revision,
            ..
        } = &provenance.resolved
        else {
            return Err(not_srn(provenance.resolved.kind()));
        };
        let harness = (self.harness)();
        harness.ensure_enabled().map_err(from_harness)?;
        until_cancelled(
            &ctx.cancel,
            check_latest(&harness, item_id, item_ref, *revision, &ctx.host),
        )
        .await
    }
}

/// The fresh `/resolve` state of one item revision (confirm's three-way
/// consent check, the eligibility check): `Ok(None)` when SRN does not list
/// the revision; the item status and revision status come back in the
/// error's message when they forbid installing.
///
/// Also an error: an item of another kind, and an advisory that disables the
/// revision (the returned state cannot carry it, and the caller must not
/// install or run such a revision). `approved` and `consentSha256` are left
/// to the caller. No request at all when the catalog is switched off.
pub async fn fresh_state(
    harness: &Harness,
    item_id: &str,
    revision: u64,
) -> Result<Option<SrnExtensionState>, SourceError> {
    harness.ensure_enabled().map_err(from_harness)?;
    let resolved = resolve_one(harness, item_id, revision)
        .await
        .map_err(from_harness)?;
    let item = resolved.r#ref.clone().unwrap_or_else(|| item_id.to_owned());
    Ok(standing(&resolved, &item, revision)?
        .map(|state| state.extension.clone().unwrap_or_default()))
}

// ─── Resolve ────────────────────────────────────────────────────────────

/// A revision found installable, and SRN's extension details of it.
struct Resolution {
    source: ResolvedSource,
    extension: SrnExtensionInfo,
}

/// [`Source::resolve`] for a parsed item reference.
async fn resolve_spec(
    harness: &Harness,
    item_ref: &ItemRef,
    revision: Option<u64>,
) -> Result<ResolvedSource, SourceError> {
    let revision = match revision {
        Some(revision) => revision,
        None => latest_revision(harness, item_ref)
            .await
            .map_err(from_harness)?,
    };
    Ok(resolve_revision(harness, item_ref, revision).await?.source)
}

/// The install info of `revision` (through the cache: only what never
/// changes is taken from it) and a fresh `/resolve` of it, checked.
async fn resolve_revision(
    harness: &Harness,
    item_ref: &ItemRef,
    revision: u64,
) -> Result<Resolution, SourceError> {
    let info = harness
        .install_info(item_ref, revision)
        .await
        .map_err(from_harness)?;
    let (extension, archive) = extension_parts(&info)?;
    let resolved = resolve_one(harness, &info.item.id, revision)
        .await
        .map_err(from_harness)?;
    let item = info.item.r#ref.as_str();
    let Some(state) = standing(&resolved, item, revision)? else {
        return Err(SourceError::NotFound {
            message: format!("SRN does not list revision {revision} of {item}"),
        });
    };
    let decision = state.extension.as_ref();
    if extension.is_code() && !decision.is_some_and(|decision| decision.approved) {
        return Err(SourceError::Unsupported {
            message: format!(
                "revision {revision} of {item} runs code and has not been approved by an \
                 SRN maintainer"
            ),
        });
    }
    let Some(vouched) = decision.and_then(|decision| decision.consent_sha256.as_ref()) else {
        return Err(SourceError::Unsupported {
            message: format!("SRN gives no consent fingerprint for revision {revision} of {item}"),
        });
    };
    // What SRN approved is what the install metadata describes; the staged
    // package is then held to the metadata (`stage`), so confirm needs no
    // second look at SRN.
    if *vouched != extension.consent_sha256 {
        return Err(SourceError::Integrity {
            expected: format!("consentSha256 {}", vouched.as_str()),
            actual: extension.consent_sha256.as_str().to_owned(),
        });
    }
    Ok(Resolution {
        source: ResolvedSource::Srn {
            item_id: info.item.id.clone(),
            item_ref: info.item.r#ref.clone(),
            revision,
            version: info.version.version.clone(),
            archive_sha256: archive.sha256.clone(),
            state_sha256: state.state_sha256.clone(),
        },
        extension: extension.clone(),
    })
}

/// What `/resolve` says of `revision`, checked: the item public or listed
/// and of kind extension (SRN always names the kind of a public or listed
/// item; a missing kind is refused), no advisory disabling the revision, the
/// revision `ok` (anything else, `Unknown` included, refuses).
/// `Ok(None)`: the item does not list the revision.
fn standing<'a>(
    resolved: &'a Resolved,
    item: &str,
    revision: u64,
) -> Result<Option<&'a VersionState>, SourceError> {
    if !matches!(resolved.status, ItemStatus::Public | ItemStatus::Listed) {
        return Err(SourceError::NotFound {
            message: format!(
                "SRN item {item} is {} and cannot be installed",
                wire(&resolved.status)
            ),
        });
    }
    match resolved.kind {
        Some(Kind::Extension) => {}
        Some(kind) => return Err(not_an_extension(item, kind)),
        None => {
            return Err(SourceError::InvalidSpec {
                message: format!("SRN does not say what kind of item {item} is"),
            })
        }
    }
    if let Some(advisory) = resolved
        .advisories
        .iter()
        .find(|advisory| advisory.disables(revision))
    {
        return Err(SourceError::Unsupported {
            message: format!(
                "SRN advisory {} disables revision {revision} of {item}",
                advisory.id
            ),
        });
    }
    let Some(state) = resolved.installed.as_ref() else {
        return Ok(None);
    };
    if state.status != VersionStatus::Ok {
        return Err(SourceError::Unsupported {
            message: format!(
                "revision {revision} of SRN item {item} is {} and cannot be installed",
                wire(&state.status)
            ),
        });
    }
    Ok(Some(state))
}

/// The install info's extension part and hosted archive: an extension item
/// has both (an extension installs only from SRN's copy, plan §10.2).
fn extension_parts(info: &InstallInfo) -> Result<(&SrnExtensionInfo, &Archive), SourceError> {
    let item = info.item.r#ref.as_str();
    if info.item.kind != Kind::Extension {
        return Err(not_an_extension(item, info.item.kind));
    }
    let Some(extension) = info.extension.as_ref() else {
        return Err(SourceError::InvalidSpec {
            message: format!(
                "SRN gives no extension details for revision {} of {item}",
                info.version.revision
            ),
        });
    };
    let Some(archive) = info.archive.as_ref() else {
        return Err(SourceError::Unsupported {
            message: format!(
                "revision {} of {item} has no package hosted on SRN; an extension installs \
                 only from SRN's copy",
                info.version.revision
            ),
        });
    };
    Ok((extension, archive))
}

// ─── Fetch ──────────────────────────────────────────────────────────────

/// Downloads, checks, unpacks into `root` and inspects; the caller cleans
/// up on failure.
async fn stage(
    harness: &Harness,
    resolved: &ResolvedSource,
    root: &Path,
    ctx: &SourceContext,
) -> Result<StagedPackage, SourceError> {
    let ResolvedSource::Srn {
        item_id,
        item_ref,
        revision,
        archive_sha256,
        ..
    } = resolved
    else {
        return Err(not_srn(resolved.kind()));
    };
    let revision = *revision;
    let item_ref = ItemRef::parse(item_ref).map_err(from_harness)?;
    let (extension, limits, body) = until_cancelled(
        &ctx.cancel,
        download(harness, &item_ref, item_id, revision, archive_sha256),
    )
    .await?;

    let integrity = Integrity::SrnArchive {
        sha256: archive_sha256.clone(),
    };
    let rules = PackageRules {
        limits: Some(limits),
        ..ctx.rules.clone()
    };
    // Stops the unpacking when this future is dropped as well as when the
    // caller cancels, so a dropped preview does not keep writing.
    let unpack_cancel = ctx.cancel.child_token();
    let _stop_on_drop = unpack_cancel.clone().drop_guard();
    let work = {
        let root = root.to_path_buf();
        let cancel = unpack_cancel.clone();
        let host = ctx.host.clone();
        let resolved = resolved.clone();
        move || -> Result<StagedPackage, SourceError> {
            let options = UnpackOptions {
                limits: unpack_limits(&limits),
                cancel: Some(cancel.clone()),
                ..UnpackOptions::default()
            };
            let report = unpack_zip(Cursor::new(body), &root, &options)?;
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            StagedPackage::inspect(
                &root,
                ExecutableBits::Listed(&report.executables),
                resolved,
                integrity,
                &host,
                &rules,
            )
        }
    };
    let staged = run_blocking(root, work).await?;
    // Cancelled while the tree was being inspected: the caller cleans up.
    if ctx.cancel.is_cancelled() {
        return Err(SourceError::Cancelled);
    }

    // Approval and consent are bound to SRN's tree hash: the bytes must be
    // the ones it hashed, and the package the one the item is bound to.
    if staged.content_sha256 != extension.content_sha256 {
        return Err(SourceError::Integrity {
            expected: format!("contentSha256 {}", extension.content_sha256.as_str()),
            actual: staged.content_sha256.as_str().to_owned(),
        });
    }
    if staged.consent_sha256 != extension.consent_sha256 {
        return Err(SourceError::Integrity {
            expected: format!("consentSha256 {}", extension.consent_sha256.as_str()),
            actual: staged.consent_sha256.as_str().to_owned(),
        });
    }
    if staged.manifest.id != extension.id {
        return Err(SourceError::Integrity {
            expected: format!("manifest id {}", extension.id.as_str()),
            actual: staged.manifest.id.as_str().to_owned(),
        });
    }
    tracing::debug!(
        target: "codeg_lib::extensions::sources",
        item = %item_ref,
        revision,
        content_sha256 = %staged.content_sha256.as_str(),
        "staged an SRN extension package"
    );
    Ok(staged)
}

/// The network part of a fetch: the install info (it must still be the
/// resolved item and archive), the official limits from `/config`, and the
/// archive's bytes, checked.
async fn download(
    harness: &Harness,
    item_ref: &ItemRef,
    item_id: &str,
    revision: u64,
    archive_sha256: &str,
) -> Result<(SrnExtensionInfo, ExtensionLimits, Vec<u8>), SourceError> {
    let info = harness
        .install_info(item_ref, revision)
        .await
        .map_err(from_harness)?;
    if info.item.id != item_id {
        return Err(SourceError::Drift {
            message: format!("SRN item {item_ref} is no longer the item {item_id}"),
        });
    }
    let (extension, archive) = extension_parts(&info)?;
    if !archive.sha256.eq_ignore_ascii_case(archive_sha256) {
        return Err(SourceError::Integrity {
            expected: archive_sha256.to_owned(),
            actual: archive.sha256.clone(),
        });
    }
    let config = harness.config().await.map_err(from_harness)?;
    let limits = extensions_config(&config).limits;
    // The zip holds the package, so one larger than the package limit is
    // refused without downloading it.
    if archive.size > limits.package_bytes {
        return Err(SourceError::Unpack(UnpackError::LimitExceeded {
            limit: UnpackLimitKind::TotalBytes,
            actual: archive.size,
            max: limits.package_bytes,
        }));
    }
    let body = fetch_archive(harness, archive).await?;
    Ok((extension.clone(), limits, body))
}

/// GETs the hosted archive from SRN's own origin (never another host), at
/// most `archive.size` bytes, and checks its size and SHA-256.
async fn fetch_archive(harness: &Harness, archive: &Archive) -> Result<Vec<u8>, SourceError> {
    let url = harness
        .origin
        .join(&archive.url)
        .map_err(|_| SourceError::InvalidSpec {
            message: "SRN names a package address that is not on SRN".to_owned(),
        })?;
    let answer = client::send(
        &harness.origin,
        harness.backoff,
        ARCHIVE_TIMEOUT,
        Outgoing {
            url: &url,
            expect: Expect::File,
            cap: archive.size,
            if_none_match: None,
            json_body: None,
            idempotent: true,
        },
    )
    .await;
    let body = match answer {
        Ok(Incoming::Body { body, .. }) => body,
        Ok(Incoming::NotModified { .. }) => {
            return Err(SourceError::Network {
                message: "SRN answered 304 to a request that offered no ETag".to_owned(),
            })
        }
        Err(HarnessError::TooLarge) => {
            return Err(SourceError::Integrity {
                expected: format!("{} bytes", archive.size),
                actual: format!("more than {} bytes", archive.size),
            })
        }
        Err(error) => return Err(from_harness(error)),
    };
    if body.len() as u64 != archive.size {
        return Err(SourceError::Integrity {
            expected: format!("{} bytes", archive.size),
            actual: format!("{} bytes", body.len()),
        });
    }
    // Hashed off the async threads: an archive may be hundreds of
    // megabytes, long enough to stall every other task on the worker.
    let (body, actual) = tokio::task::spawn_blocking(move || {
        let actual = format!("{:x}", Sha256::digest(&body));
        (body, actual)
    })
    .await
    .map_err(|error| SourceError::Network {
        message: format!("checking the SRN package failed: {error}"),
    })?;
    if !actual.eq_ignore_ascii_case(&archive.sha256) {
        return Err(SourceError::Integrity {
            expected: archive.sha256.clone(),
            actual,
        });
    }
    Ok(body)
}

/// The unpacker's share of the official limits: the whole package and the
/// number of files. The runtime and panel spec limits are checked by
/// `StagedPackage::inspect` (`PackageRules::limits`).
fn unpack_limits(limits: &ExtensionLimits) -> UnpackLimits {
    UnpackLimits {
        max_total_bytes: Some(limits.package_bytes),
        max_files: Some(limits.files),
        max_file_bytes: None,
    }
}

// ─── Update check ───────────────────────────────────────────────────────

/// [`Source::check_update`] for an installed SRN revision.
async fn check_latest(
    harness: &Harness,
    item_id: &str,
    item_ref: &str,
    installed: u64,
    host: &HostCompat,
) -> Result<UpdateCheck, SourceError> {
    let now = resolve_one(harness, item_id, installed)
        .await
        .map_err(from_harness)?;
    let Some(latest) = now.latest.as_ref().map(|latest| latest.revision) else {
        return Ok(UpdateCheck::UpToDate);
    };
    if latest <= installed {
        return Ok(UpdateCheck::UpToDate);
    }
    // A rename keeps the id: ask by the address it has now.
    let current = ItemRef::parse(now.r#ref.as_deref().unwrap_or(item_ref)).map_err(from_harness)?;
    match resolve_revision(harness, &current, latest).await {
        Ok(found) => {
            let same_item = matches!(
                &found.source,
                ResolvedSource::Srn { item_id: found_id, .. } if found_id == item_id
            );
            if !same_item {
                tracing::warn!(
                    target: "codeg_lib::extensions::sources",
                    item = %current,
                    item_id,
                    "the SRN address of an installed extension now names another item; no update offered"
                );
                return Ok(UpdateCheck::UpToDate);
            }
            // One this Codeg would refuse to install is not offered either.
            let suits_host = found.extension.api == HOST_API_MAJOR
                && VersionRange::parse(&found.extension.codeg)
                    .is_ok_and(|range| range.matches(&host.version));
            if !suits_host {
                tracing::debug!(
                    target: "codeg_lib::extensions::sources",
                    item = %current,
                    latest,
                    codeg = %found.extension.codeg,
                    api = found.extension.api,
                    "the latest SRN revision needs another Codeg; no update offered"
                );
                return Ok(UpdateCheck::UpToDate);
            }
            Ok(UpdateCheck::Available {
                version: PackageVersion::parse(&found.extension.version).ok(),
                resolved: Box::new(found.source),
            })
        }
        // The newer revision exists but cannot be installed (yet): blocked,
        // yanked, awaiting approval, disabled. Nothing to offer.
        Err(SourceError::NotFound { message } | SourceError::Unsupported { message }) => {
            tracing::debug!(
                target: "codeg_lib::extensions::sources",
                item = %current,
                latest,
                %message,
                "the latest SRN revision cannot be installed; no update offered"
            );
            Ok(UpdateCheck::UpToDate)
        }
        Err(error) => Err(error),
    }
}

// ─── Errors and helpers ─────────────────────────────────────────────────

/// Runs `work` until it finishes or `cancel` fires. Only for network work:
/// blocking file work is stopped by the unpacker's own token instead, so
/// that nothing writes into the staging directory after it is cleaned.
async fn until_cancelled<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = Result<T, SourceError>>,
) -> Result<T, SourceError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(SourceError::Cancelled),
        outcome = work => outcome,
    }
}

/// A catalog failure as a source error. The messages name SRN only.
fn from_harness(error: HarnessError) -> SourceError {
    let message = match &error {
        HarnessError::Network(detail) | HarnessError::InvalidResponse(detail)
            if !detail.is_empty() =>
        {
            format!("{error}: {detail}")
        }
        _ => error.to_string(),
    };
    match error {
        HarnessError::Disabled => SourceError::Unsupported { message },
        HarnessError::RateLimited { seconds } => SourceError::RateLimited {
            retry_after_secs: Some(seconds),
            message,
        },
        HarnessError::NotFound => SourceError::NotFound { message },
        HarnessError::InvalidRef => SourceError::InvalidSpec { message },
        HarnessError::Network(_)
        | HarnessError::Server { .. }
        | HarnessError::TooLarge
        | HarnessError::InvalidResponse(_)
        | HarnessError::ResolveUnavailable => SourceError::Network { message },
    }
}

fn not_srn(kind: SourceKind) -> SourceError {
    SourceError::InvalidSpec {
        message: format!("the SRN source cannot handle a {kind:?} source"),
    }
}

fn not_an_extension(item: &str, kind: Kind) -> SourceError {
    SourceError::InvalidSpec {
        message: format!(
            "SRN item {item} is not an extension (its kind is {})",
            wire(&kind)
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use axum::http::Method;
    use codeg_extension::grants::consent_sha256;
    use codeg_extension::install::PackageSize;
    use codeg_extension::manifest::{parse_manifest, MANIFEST_FILE_NAME};
    use codeg_extension::testing::install::{code_manifest_json, minimal_manifest_json};
    use codeg_extension::tree_hash::{digest_entries, TreeEntry};
    use serde_json::{json, Value};

    use crate::harness::test_support::{
        file, harness_at, harness_factory, listing, sha, zip_of, File, Site, DEFAULT_ITEM_ID,
        DEFAULT_ITEM_REF,
    };

    use super::*;

    /// The data shared with SRN's tests (packages, version states, configs).
    const FIXTURES: &str = include_str!("../../../../../codeg-extension/schema/srn-fixtures.json");

    const ID: &str = "acme.pdf-tools";

    struct Fixture {
        site: Site,
        dir: tempfile::TempDir,
        source: SrnSource,
    }

    impl Fixture {
        async fn start() -> Self {
            let site = Site::start().await;
            let dir = tempfile::tempdir().expect("tempdir");
            let source = SrnSource::new(harness_factory(&site.origin, &dir.path().join("data")));
            Self { site, dir, source }
        }

        fn harness(&self) -> Harness {
            harness_at(&self.site.origin, &self.dir.path().join("data"))
        }

        /// A fresh, empty staging directory.
        fn staging(&self, name: &str) -> PathBuf {
            let staging = self.dir.path().join("staging").join(name);
            std::fs::create_dir_all(&staging).expect("staging");
            staging
        }

        fn config(&self, config: Value) {
            self.site.catalog.lock().unwrap().config = config;
        }

        /// Publishes `files` as `revision` of the site's item: install info
        /// (with `extension`) and `/resolve` (with `state` as
        /// `VersionState.extension`). Returns the archive's SHA-256.
        fn publish(
            &self,
            revision: u64,
            kind: &str,
            files: &[File],
            extension: Value,
            state: Value,
        ) -> String {
            let zip = zip_of(files);
            let zip_sha = sha(&zip);
            let url = archive_path(&zip_sha);
            let version = extension["version"].clone();
            let mut catalog = self.site.catalog.lock().unwrap();
            let latest = catalog.latest.max(revision);
            catalog.latest = latest;
            catalog.blobs.insert(url.clone(), zip.clone());
            catalog.versions.insert(
                revision,
                json!({
                    "item": { "id": DEFAULT_ITEM_ID, "ref": DEFAULT_ITEM_REF, "kind": kind,
                              "title": { "en": "PDF tools" } },
                    "version": { "revision": revision, "version": version,
                                 "publishedAt": "2026-12-01T00:00:00.000Z", "status": "ok" },
                    "archive": { "url": url, "sha256": zip_sha, "size": zip.len() },
                    "files": listing(files),
                    "source": null,
                    "extension": extension,
                    "permissions": {}, "risk": "low", "reviewed": true, "advisories": []
                }),
            );
            catalog.resolved.insert(
                revision,
                json!({
                    "status": "public", "ref": DEFAULT_ITEM_REF, "kind": kind,
                    "latest": { "revision": latest, "version": null,
                                "publishedAt": "2026-12-01T00:00:00.000Z" },
                    "advisories": [],
                    "installed": { "revision": revision, "status": "ok", "extension": state,
                                   "stateSha256": state_sha(revision) }
                }),
            );
            for answer in catalog.resolved.values_mut() {
                answer["latest"]["revision"] = json!(latest);
            }
            zip_sha
        }

        fn edit_version(&self, revision: u64, change: impl FnOnce(&mut Value)) {
            let mut catalog = self.site.catalog.lock().unwrap();
            change(catalog.versions.get_mut(&revision).expect("published"));
        }

        fn edit_resolved(&self, revision: u64, change: impl FnOnce(&mut Value)) {
            let mut catalog = self.site.catalog.lock().unwrap();
            change(catalog.resolved.get_mut(&revision).expect("published"));
        }

        /// What `/resolve` gives as the latest revision, for every revision.
        fn set_latest(&self, latest: u64) {
            let mut catalog = self.site.catalog.lock().unwrap();
            catalog.latest = latest;
            for answer in catalog.resolved.values_mut() {
                answer["latest"]["revision"] = json!(latest);
            }
        }

        fn requested(&self, method: Method, path: &str) -> bool {
            self.site
                .seen()
                .iter()
                .any(|(seen, seen_path)| *seen == method && seen_path == path)
        }
    }

    fn archive_path(zip_sha: &str) -> String {
        format!("/api/harness/v1/archives/{zip_sha}.zip")
    }

    fn state_sha(revision: u64) -> String {
        sha(format!("state of r{revision}").as_bytes())
    }

    /// This Codeg as 0.53.0 (the fixtures' manifests ask for it).
    fn ctx() -> SourceContext {
        SourceContext {
            host: HostCompat::new(semver::Version::new(0, 53, 0)),
            ..SourceContext::new(CancellationToken::new())
        }
    }

    fn spec(revision: Option<u64>) -> SourceSpec {
        SourceSpec::Srn {
            item_ref: DEFAULT_ITEM_REF.to_owned(),
            revision,
        }
    }

    fn manifest_file(manifest: &Value) -> File {
        file(
            MANIFEST_FILE_NAME,
            &serde_json::to_string_pretty(manifest).unwrap(),
            false,
        )
    }

    /// A declarative package: the manifest and a README.
    fn declarative(id: &str, readme: &str) -> Vec<File> {
        vec![
            manifest_file(&minimal_manifest_json(id)),
            file("README.md", readme, false),
        ]
    }

    /// A code package (a Node.js runtime).
    fn code(id: &str) -> Vec<File> {
        vec![
            manifest_file(&code_manifest_json(id)),
            file("dist/index.js", "process.stdin.resume();\n", false),
        ]
    }

    /// `InstallInfo.extension` as SRN computes it from `files`.
    fn extension_info(files: &[File]) -> Value {
        let entries = files
            .iter()
            .map(|file| {
                if file.executable {
                    TreeEntry::executable_file(file.path.clone(), &file.bytes)
                } else {
                    TreeEntry::file(file.path.clone(), &file.bytes)
                }
            })
            .collect();
        let digest = digest_entries(entries).expect("digest");
        let manifest = files
            .iter()
            .find(|file| file.path == MANIFEST_FILE_NAME)
            .expect("a manifest");
        let manifest = parse_manifest(&manifest.bytes).expect("manifest");
        let grants = manifest.grants();
        let consent = consent_sha256(&grants, &digest.content_sha256);
        let info = SrnExtensionInfo {
            id: manifest.id.clone(),
            version: manifest.version.to_string(),
            format: manifest.format,
            api: manifest.api,
            codeg: manifest.codeg.as_str().to_owned(),
            content_sha256: digest.content_sha256.clone(),
            grants,
            consent_sha256: consent,
            contributes: manifest.contributes.counts(),
            size: Some(PackageSize {
                bytes: digest.bytes,
                files: digest.files,
            }),
        };
        serde_json::to_value(&info).expect("serialize")
    }

    /// `VersionState.extension` for `extension`'s fingerprint.
    fn decision(extension: &Value, approved: bool) -> Value {
        json!({ "consentSha256": extension["consentSha256"], "approved": approved })
    }

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("read staging")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[tokio::test]
    async fn srn_resolve_latest_revision_and_fresh_state() {
        let fx = Fixture::start().await;
        let mut archives = Vec::new();
        let mut consents = Vec::new();
        for revision in 1..=3 {
            let files = declarative(ID, &format!("revision {revision}\n"));
            let extension = extension_info(&files);
            consents.push(extension["consentSha256"].as_str().unwrap().to_owned());
            let state = decision(&extension, true);
            archives.push(fx.publish(revision, "extension", &files, extension, state));
        }

        let latest = fx
            .source
            .resolve(&spec(None), &ctx())
            .await
            .expect("resolve");
        assert_eq!(
            latest,
            ResolvedSource::Srn {
                item_id: DEFAULT_ITEM_ID.to_owned(),
                item_ref: DEFAULT_ITEM_REF.to_owned(),
                revision: 3,
                version: Some("1.0.0".to_owned()),
                archive_sha256: archives[2].clone(),
                state_sha256: Some(state_sha(3)),
            }
        );
        // The decision fields come from a fresh `/resolve`.
        assert!(fx.requested(Method::POST, "/api/harness/v1/resolve"));

        let pinned = fx
            .source
            .resolve(&spec(Some(2)), &ctx())
            .await
            .expect("resolve r2");
        assert!(matches!(
            &pinned,
            ResolvedSource::Srn { revision: 2, archive_sha256, state_sha256: Some(state), .. }
                if *archive_sha256 == archives[1] && *state == state_sha(2)
        ));

        let state = fresh_state(&fx.harness(), DEFAULT_ITEM_ID, 3)
            .await
            .expect("fresh state")
            .expect("listed");
        assert!(state.approved);
        assert_eq!(
            state
                .consent_sha256
                .as_ref()
                .map(|consent| consent.as_str()),
            Some(consents[2].as_str())
        );
    }

    #[tokio::test]
    async fn srn_fetch_checks_archive_and_content_hash() {
        let fx = Fixture::start().await;

        // Revision 1 as published.
        let files = declarative(ID, "hello\n");
        let extension = extension_info(&files);
        let content = extension["contentSha256"].as_str().unwrap().to_owned();
        let state = decision(&extension, true);
        let archive = fx.publish(1, "extension", &files, extension, state);
        let resolved = fx
            .source
            .resolve(&spec(Some(1)), &ctx())
            .await
            .expect("resolve");
        let staging = fx.staging("good");
        let staged = fx
            .source
            .fetch(&spec(Some(1)), &resolved, &staging, &ctx())
            .await
            .expect("fetch");
        assert_eq!(staged.root, staging.join(PACKAGE_DIR));
        assert_eq!(staged.content_sha256.as_str(), content);
        assert_eq!(staged.integrity, Integrity::SrnArchive { sha256: archive });
        assert_eq!(staged.resolved, resolved);
        assert_eq!(staged.manifest.id.as_str(), ID);
        assert_eq!(staged.files, 2);
        assert!(staging.join(PACKAGE_DIR).join("README.md").is_file());

        // Revision 2: SRN serves other bytes than its install info names.
        let files = declarative(ID, "two\n");
        let extension = extension_info(&files);
        let state = decision(&extension, true);
        let archive = fx.publish(2, "extension", &files, extension, state);
        // Same length, one byte different: only the hash tells.
        let mut served = zip_of(&files);
        let last = served.len() - 1;
        served[last] ^= 1;
        fx.site
            .catalog
            .lock()
            .unwrap()
            .blobs
            .insert(archive_path(&archive), served);
        let resolved = fx
            .source
            .resolve(&spec(Some(2)), &ctx())
            .await
            .expect("resolve");
        let staging = fx.staging("bad-archive");
        let outcome = fx
            .source
            .fetch(&spec(Some(2)), &resolved, &staging, &ctx())
            .await;
        assert!(
            matches!(outcome, Err(SourceError::Integrity { .. })),
            "{outcome:?}"
        );
        assert!(names(&staging).is_empty(), "{:?}", names(&staging));

        // Revision 3: the archive is what SRN says, the tree is not what it
        // hashed (and approved).
        let files = declarative(ID, "three\n");
        let mut extension = extension_info(&files);
        extension["contentSha256"] = json!("0".repeat(64));
        let state = decision(&extension, true);
        fx.publish(3, "extension", &files, extension, state);
        let resolved = fx
            .source
            .resolve(&spec(Some(3)), &ctx())
            .await
            .expect("resolve");
        let staging = fx.staging("bad-tree");
        let outcome = fx
            .source
            .fetch(&spec(Some(3)), &resolved, &staging, &ctx())
            .await;
        assert!(
            matches!(&outcome, Err(SourceError::Integrity { expected, .. }) if expected.contains(&"0".repeat(64))),
            "{outcome:?}"
        );
        assert!(names(&staging).is_empty(), "{:?}", names(&staging));
    }

    #[tokio::test]
    async fn srn_fetch_applies_official_size_limits_from_config() {
        let files = [
            manifest_file(&minimal_manifest_json(ID)),
            file("README.md", "readme\n", false),
            file("LICENSE", "license\n", false),
        ];

        // `/config.extensions.limits.files = 2` and a 3-file package: the
        // unpacker stops at the third file (the same limit `inspect` would
        // report as too many files).
        let fx = Fixture::start().await;
        fx.config(json!({ "extensions": { "limits": { "files": 2 } } }));
        let extension = extension_info(&files);
        let state = decision(&extension, true);
        fx.publish(1, "extension", &files, extension, state);
        let resolved = fx
            .source
            .resolve(&spec(Some(1)), &ctx())
            .await
            .expect("resolve");
        let staging = fx.staging("limited");
        let outcome = fx
            .source
            .fetch(&spec(Some(1)), &resolved, &staging, &ctx())
            .await;
        assert!(
            matches!(
                outcome,
                Err(SourceError::Unpack(UnpackError::LimitExceeded {
                    limit: UnpackLimitKind::Files,
                    max: 2,
                    ..
                }))
            ),
            "{outcome:?}"
        );
        assert!(names(&staging).is_empty(), "{:?}", names(&staging));

        // An archive larger than the package limit is not even downloaded.
        let fx = Fixture::start().await;
        fx.config(json!({ "extensions": { "limits": { "packageBytes": 10 } } }));
        let extension = extension_info(&files);
        let state = decision(&extension, true);
        let archive = fx.publish(1, "extension", &files, extension, state);
        let resolved = fx
            .source
            .resolve(&spec(Some(1)), &ctx())
            .await
            .expect("resolve");
        let staging = fx.staging("too-large");
        let outcome = fx
            .source
            .fetch(&spec(Some(1)), &resolved, &staging, &ctx())
            .await;
        assert!(
            matches!(
                outcome,
                Err(SourceError::Unpack(UnpackError::LimitExceeded {
                    limit: UnpackLimitKind::TotalBytes,
                    max: 10,
                    ..
                }))
            ),
            "{outcome:?}"
        );
        assert!(!fx.requested(Method::GET, &archive_path(&archive)));
        assert!(names(&staging).is_empty(), "{:?}", names(&staging));

        // Without the section the defaults apply.
        let fx = Fixture::start().await;
        let extension = extension_info(&files);
        let state = decision(&extension, true);
        fx.publish(1, "extension", &files, extension, state);
        let resolved = fx
            .source
            .resolve(&spec(Some(1)), &ctx())
            .await
            .expect("resolve");
        let staging = fx.staging("defaults");
        let staged = fx
            .source
            .fetch(&spec(Some(1)), &resolved, &staging, &ctx())
            .await
            .expect("fetch within the default limits");
        assert_eq!(staged.files, 3);
    }

    #[tokio::test]
    async fn srn_refuses_items_of_another_kind() {
        let fx = Fixture::start().await;
        let files = declarative(ID, "a skill?\n");
        let extension = extension_info(&files);
        let state = decision(&extension, true);
        fx.publish(1, "skill", &files, extension.clone(), state.clone());
        let outcome = fx.source.resolve(&spec(Some(1)), &ctx()).await;
        assert!(
            matches!(&outcome, Err(SourceError::InvalidSpec { message }) if message.contains("not an extension")),
            "{outcome:?}"
        );

        // An extension item without its extension part is refused too.
        fx.publish(2, "extension", &files, extension.clone(), state.clone());
        fx.edit_version(2, |info| {
            info.as_object_mut().unwrap().remove("extension");
        });
        let outcome = fx.source.resolve(&spec(Some(2)), &ctx()).await;
        assert!(
            matches!(outcome, Err(SourceError::InvalidSpec { .. })),
            "{outcome:?}"
        );

        // A fresh `/resolve` that does not name the kind decides nothing.
        fx.publish(3, "extension", &files, extension, state);
        fx.edit_resolved(3, |answer| {
            answer.as_object_mut().unwrap().remove("kind");
        });
        let outcome = fx.source.resolve(&spec(Some(3)), &ctx()).await;
        assert!(
            matches!(outcome, Err(SourceError::InvalidSpec { .. })),
            "{outcome:?}"
        );
        let outcome = fresh_state(&fx.harness(), DEFAULT_ITEM_ID, 3).await;
        assert!(
            matches!(outcome, Err(SourceError::InvalidSpec { .. })),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn srn_refuses_unapproved_code_revisions() {
        let fx = Fixture::start().await;

        // r1: a code extension not approved.
        let files = code(ID);
        let extension = extension_info(&files);
        let state = decision(&extension, false);
        fx.publish(1, "extension", &files, extension.clone(), state);
        // r2: the same, approval missing (reads as not approved).
        fx.publish(
            2,
            "extension",
            &files,
            extension.clone(),
            json!({ "consentSha256": extension["consentSha256"] }),
        );
        // r3: no `VersionState.extension` at all.
        fx.publish(3, "extension", &files, extension.clone(), Value::Null);
        fx.edit_resolved(3, |answer| {
            answer["installed"]
                .as_object_mut()
                .unwrap()
                .remove("extension");
        });
        for revision in 1..=3 {
            let outcome = fx.source.resolve(&spec(Some(revision)), &ctx()).await;
            assert!(
                matches!(&outcome, Err(SourceError::Unsupported { message }) if message.contains("approved")),
                "r{revision}: {outcome:?}"
            );
        }

        // r4: the code extension approved; r5: a declarative one.
        let state = decision(&extension, true);
        fx.publish(4, "extension", &files, extension, state);
        let declarative_files = declarative(ID, "themes only\n");
        let declarative_extension = extension_info(&declarative_files);
        let state = decision(&declarative_extension, true);
        fx.publish(
            5,
            "extension",
            &declarative_files,
            declarative_extension,
            state,
        );
        for revision in 4..=5 {
            let resolved = fx
                .source
                .resolve(&spec(Some(revision)), &ctx())
                .await
                .unwrap_or_else(|error| panic!("r{revision}: {error}"));
            assert!(matches!(resolved, ResolvedSource::Srn { revision: r, .. } if r == revision));
        }
    }

    #[tokio::test]
    async fn srn_manifest_id_must_match_the_bound_id() {
        let fx = Fixture::start().await;
        let files = declarative(ID, "bound elsewhere\n");
        let mut extension = extension_info(&files);
        extension["id"] = json!("acme.other-tools");
        let state = decision(&extension, true);
        fx.publish(1, "extension", &files, extension, state);
        let resolved = fx
            .source
            .resolve(&spec(Some(1)), &ctx())
            .await
            .expect("resolve");
        let staging = fx.staging("other-id");
        let outcome = fx
            .source
            .fetch(&spec(Some(1)), &resolved, &staging, &ctx())
            .await;
        assert!(
            matches!(&outcome, Err(SourceError::Integrity { expected, actual })
                if expected.contains("acme.other-tools") && actual == ID),
            "{outcome:?}"
        );
        assert!(names(&staging).is_empty(), "{:?}", names(&staging));
    }

    #[tokio::test]
    async fn srn_check_update_compares_latest_revision() {
        let fx = Fixture::start().await;
        for revision in 3..=4 {
            let files = declarative(ID, &format!("revision {revision}\n"));
            let extension = extension_info(&files);
            let state = decision(&extension, true);
            fx.publish(revision, "extension", &files, extension, state);
        }
        fx.set_latest(3);
        let installed = fx.source.resolve(&spec(Some(3)), &ctx()).await.expect("r3");
        let provenance = SourceProvenance {
            spec: spec(None),
            input: DEFAULT_ITEM_REF.to_owned(),
            resolved: installed,
        };

        let check = fx
            .source
            .check_update(&provenance, &ctx())
            .await
            .expect("check");
        assert_eq!(check, UpdateCheck::UpToDate);

        fx.set_latest(4);
        let newer = fx.source.resolve(&spec(Some(4)), &ctx()).await.expect("r4");
        let check = fx
            .source
            .check_update(&provenance, &ctx())
            .await
            .expect("check");
        assert_eq!(
            check,
            UpdateCheck::Available {
                version: Some(PackageVersion::parse("1.0.0").expect("version")),
                resolved: Box::new(newer),
            }
        );

        // A newer revision that cannot be installed is not offered.
        fx.edit_resolved(4, |answer| {
            answer["installed"]["status"] = json!("blocked");
        });
        let check = fx
            .source
            .check_update(&provenance, &ctx())
            .await
            .expect("check");
        assert_eq!(check, UpdateCheck::UpToDate);

        // Nor is one that needs a newer Codeg than this one (0.53.0).
        let mut manifest = minimal_manifest_json(ID);
        manifest["codeg"] = json!(">=9.0.0");
        let files = [manifest_file(&manifest)];
        let extension = extension_info(&files);
        let state = decision(&extension, true);
        fx.publish(5, "extension", &files, extension, state);
        fx.set_latest(5);
        let check = fx
            .source
            .check_update(&provenance, &ctx())
            .await
            .expect("check");
        assert_eq!(check, UpdateCheck::UpToDate);
    }

    #[tokio::test]
    async fn srn_harness_off_refuses_every_call() {
        let fx = Fixture::start().await;
        let files = declarative(ID, "off\n");
        let extension = extension_info(&files);
        let state = decision(&extension, true);
        let archive = fx.publish(1, "extension", &files, extension, state);

        let origin = fx.site.origin.clone();
        let data = fx.dir.path().join("data");
        let off: HarnessFactory = Arc::new(move || {
            let mut harness = harness_at(&origin, &data);
            harness.enabled = false;
            harness
        });
        let source = SrnSource::new(off.clone());
        let is_off = |error: &SourceError| matches!(error, SourceError::Unsupported { message } if message.contains("CODEG_HARNESS=off"));

        let outcome = source.resolve(&spec(None), &ctx()).await;
        assert!(outcome.as_ref().is_err_and(is_off), "{outcome:?}");

        let resolved = ResolvedSource::Srn {
            item_id: DEFAULT_ITEM_ID.to_owned(),
            item_ref: DEFAULT_ITEM_REF.to_owned(),
            revision: 1,
            version: None,
            archive_sha256: archive,
            state_sha256: Some(state_sha(1)),
        };
        let staging = fx.staging("off");
        let outcome = source
            .fetch(&spec(Some(1)), &resolved, &staging, &ctx())
            .await;
        assert!(outcome.as_ref().is_err_and(is_off), "{outcome:?}");
        assert!(names(&staging).is_empty());

        let provenance = SourceProvenance {
            spec: spec(None),
            input: DEFAULT_ITEM_REF.to_owned(),
            resolved,
        };
        let outcome = source.check_update(&provenance, &ctx()).await;
        assert!(outcome.as_ref().is_err_and(is_off), "{outcome:?}");

        let outcome = fresh_state(&off(), DEFAULT_ITEM_ID, 1).await;
        assert!(outcome.as_ref().is_err_and(is_off), "{outcome:?}");

        assert!(fx.site.seen().is_empty(), "{:?}", fx.site.seen());
    }

    #[tokio::test]
    async fn srn_fixture_packages_install_with_the_fixture_hashes() {
        let fixtures: Value = serde_json::from_str(FIXTURES).expect("fixtures");
        let packages = fixtures["packages"].as_array().expect("packages");
        assert!(packages.len() >= 2);
        let fx = Fixture::start().await;
        for (index, package) in packages.iter().enumerate() {
            let revision = index as u64 + 1;
            let files: Vec<File> = package["files"]
                .as_array()
                .expect("files")
                .iter()
                .map(|entry| {
                    file(
                        entry["path"].as_str().expect("path"),
                        entry["content"].as_str().expect("content"),
                        false,
                    )
                })
                .collect();
            fx.publish(
                revision,
                "extension",
                &files,
                package["installInfoExtension"].clone(),
                package["versionStateExtension"].clone(),
            );
        }
        let mut kinds = Vec::new();
        for (index, package) in packages.iter().enumerate() {
            let revision = index as u64 + 1;
            let name = package["name"].as_str().expect("name");
            let wire = &package["installInfoExtension"];
            let resolved = fx
                .source
                .resolve(&spec(Some(revision)), &ctx())
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let staging = fx.staging(name);
            let staged = fx
                .source
                .fetch(&spec(Some(revision)), &resolved, &staging, &ctx())
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(
                Some(staged.content_sha256.as_str()),
                wire["contentSha256"].as_str(),
                "{name}"
            );
            assert_eq!(
                Some(staged.consent_sha256.as_str()),
                wire["consentSha256"].as_str(),
                "{name}"
            );
            assert_eq!(
                Some(staged.consent_sha256.as_str()),
                package["versionStateExtension"]["consentSha256"].as_str(),
                "{name}"
            );
            assert_eq!(
                Some(staged.manifest.id.as_str()),
                wire["id"].as_str(),
                "{name}"
            );
            assert_eq!(Some(staged.files), wire["size"]["files"].as_u64(), "{name}");
            assert_eq!(Some(staged.bytes), wire["size"]["bytes"].as_u64(), "{name}");
            let is_code = package["isCode"] == json!(true);
            assert_eq!(staged.grants.is_code(), is_code, "{name}");
            kinds.push(is_code);
        }
        // Both a code and a declarative package went through.
        assert!(kinds.contains(&true) && kinds.contains(&false), "{kinds:?}");
    }

    #[tokio::test]
    async fn srn_fresh_state_answers_none_for_an_unlisted_revision() {
        let fx = Fixture::start().await;
        let files = declarative(ID, "listed?\n");
        let extension = extension_info(&files);
        let state = decision(&extension, true);
        fx.publish(1, "extension", &files, extension, state);

        // The item is public but does not list the revision.
        fx.edit_resolved(1, |answer| {
            answer.as_object_mut().unwrap().remove("installed");
        });
        let state = fresh_state(&fx.harness(), DEFAULT_ITEM_ID, 1)
            .await
            .expect("fresh state");
        assert_eq!(state, None);

        // A status that forbids installing comes back in the message.
        fx.edit_resolved(1, |answer| {
            answer["installed"] = json!({ "revision": 1, "status": "blocked" });
        });
        let error = fresh_state(&fx.harness(), DEFAULT_ITEM_ID, 1)
            .await
            .expect_err("blocked");
        assert!(error.to_string().contains("blocked"), "{error}");

        fx.edit_resolved(1, |answer| {
            answer["status"] = json!("removed");
        });
        let error = fresh_state(&fx.harness(), DEFAULT_ITEM_ID, 1)
            .await
            .expect_err("removed");
        assert!(error.to_string().contains("removed"), "{error}");
    }
}
