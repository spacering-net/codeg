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
//!   `extension`, public or listed, the revision `ok`;
//! - fetch: the hosted archive (`skills::package` style: size and SHA-256
//!   checked against the install info), unpacked through
//!   `codeg_extension::unpack`, inspected with the official size limits from
//!   `/config` (`extensions_config`, D24): the tree hash must equal
//!   `InstallInfo.extension.contentSha256` and the manifest id the item's
//!   bound id;
//! - check_update: `/resolve`'s `latest` against the installed revision.
//!
//! `CODEG_HARNESS=off` makes every call fail (`Harness` refuses); the SRN
//! origin override is `CODEG_SRN_ORIGIN` in debug builds. Tests point the
//! source at `harness::test_support::Site` through its `HarnessFactory`.

use std::path::Path;

use async_trait::async_trait;
use codeg_extension::install::{
    ResolvedSource, Source, SourceContext, SourceError, SourceKind, SourceProvenance, SourceSpec,
    SrnExtensionState, StagedPackage, UpdateCheck,
};
use codeg_extension::ExtError;

use crate::harness::Harness;

use super::super::HarnessFactory;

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
        // NOT_IMPLEMENTED(I1)
        let _ = (spec, ctx);
        Err(ExtError::not_implemented("I1").into())
    }

    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        // NOT_IMPLEMENTED(I1)
        let _ = (spec, resolved, staging, ctx);
        Err(ExtError::not_implemented("I1").into())
    }

    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        // NOT_IMPLEMENTED(I1)
        let _ = (provenance, ctx);
        Err(ExtError::not_implemented("I1").into())
    }
}

/// The fresh `/resolve` state of one item revision (confirm's three-way
/// consent check, the eligibility check): `Ok(None)` when SRN does not list
/// the revision; the item status and revision status come back in the
/// error's message when they forbid installing.
pub async fn fresh_state(
    harness: &Harness,
    item_id: &str,
    revision: u64,
) -> Result<Option<SrnExtensionState>, SourceError> {
    // NOT_IMPLEMENTED(I1)
    let _ = (harness, item_id, revision);
    Err(ExtError::not_implemented("I1").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I1: pending"]
    async fn srn_resolve_latest_revision_and_fresh_state() {
        // Site serving an `extension` item at revision 3: resolve without a
        // revision gives Srn { revision: 3, archive_sha256, state_sha256 }.
    }

    #[tokio::test]
    #[ignore = "I1: pending"]
    async fn srn_fetch_checks_archive_and_content_hash() {
        // The archive's SHA-256 and the tree hash must equal the install
        // info's; a mismatching zip is `Integrity` and staging stays empty.
    }

    #[tokio::test]
    #[ignore = "I1: pending"]
    async fn srn_fetch_applies_official_size_limits_from_config() {
        // `/config.extensions.limits.files = 2` and a 3-file package:
        // `Manifest` (too many files); without the section the defaults
        // apply.
    }

    #[tokio::test]
    #[ignore = "I1: pending"]
    async fn srn_refuses_items_of_another_kind() {
        // A `skill` item: `InvalidSpec` (not an extension).
    }

    #[tokio::test]
    #[ignore = "I1: pending"]
    async fn srn_refuses_unapproved_code_revisions() {
        // A code extension whose VersionState.extension.approved is false (or
        // missing): resolve refuses; a declarative one with approved: true
        // passes.
    }

    #[tokio::test]
    #[ignore = "I1: pending"]
    async fn srn_manifest_id_must_match_the_bound_id() {
        // InstallInfo.extension.id differs from the package manifest id:
        // fetch refuses.
    }

    #[tokio::test]
    #[ignore = "I1: pending"]
    async fn srn_check_update_compares_latest_revision() {
        // Installed r3, /resolve latest r4: Available; latest r3: UpToDate.
    }

    #[tokio::test]
    #[ignore = "I1: pending"]
    async fn srn_harness_off_refuses_every_call() {
        // A Harness with enabled = false: resolve fails without a request.
    }
}
