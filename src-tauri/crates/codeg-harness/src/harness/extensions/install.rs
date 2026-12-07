//! Installing (extensions plan §10.3 "安装流程", §3.3 "一致性校验"; v2.2
//! §6.4). Stream I0.
//!
//! Two steps, the same for every source:
//!
//! 1. [`preview`] (steps 1–3): resolve the spec, fetch into a fresh staging
//!    directory (the source unpacks and inspects it), refuse an id waiting
//!    for its cleanup, compare with what is installed under the id now
//!    (fresh, update, source replacement, reinstall) and remember the
//!    record generation and revision seen ([`ExpectedRecord`]). The staged
//!    package waits in the [`PreviewTable`] for at most
//!    `cli_wire::PREVIEW_TTL_MS`.
//! 2. [`confirm`] (steps 4–8): commits exactly the staged bytes, never a new
//!    download. Checks, in this order: the preview still exists; the
//!    consent sent equals the staged fingerprint (official channel: and
//!    SRN's fresh `consentSha256` and approval, three-way); a movable spec
//!    re-resolves to the same thing; switch ownership of the id
//!    (`transition::acquire`); under `extensions.lock` the record is still
//!    the expected generation and a pending cleanup is replayed first; the
//!    revision is placed (`store::place_revision`); then a fresh install
//!    writes its record and activates, an update or source replacement runs
//!    `transition::switch_revision`. The staging directory is removed on
//!    every outcome.
//!
//! No lock is held while downloading. `CODEG_HARNESS=off` refuses network
//! sources at preview ([`ensure_network_allowed`], D39).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use codeg_extension::cli_wire::{
    ExistingChange, ExtensionPreview, InstallConfirmResponse, InstallPreviewResponse, SourceView,
};
use codeg_extension::ids::{ConsentSha256, ContentSha256, RecordGeneration};
use codeg_extension::install::{
    InstallRecord, ResolvedSource, SourceContext, SourceProvenance, SourceSpec, StagedPackage,
};
use codeg_extension::ExtError;
use tokio_util::sync::CancellationToken;

use super::{ExtensionsCtx, InstallError};

/// What the record of the previewed id was when the preview was made; the
/// confirm requires it unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedRecord {
    /// Nothing was installed under the id.
    Absent,
    /// This record was installed.
    Present {
        /// Its generation.
        generation: RecordGeneration,
        /// Its revision.
        content_sha256: ContentSha256,
    },
}

/// A staged package waiting for its confirm.
#[derive(Debug, Clone)]
pub struct PendingPreview {
    /// The preview id handed out.
    pub id: String,
    /// The spec as resolved at preview.
    pub spec: SourceSpec,
    /// What the user typed.
    pub input: String,
    /// The operation's staging directory (`.staging/<op>/`); the package
    /// root is `staged.root`, inside it.
    pub staging: PathBuf,
    /// The checked package.
    pub staged: StagedPackage,
    /// The record seen at preview.
    pub expected: ExpectedRecord,
    /// What confirming does to the installed extension, if any.
    pub change: Option<ExistingChange>,
    /// What the user was shown.
    pub preview: ExtensionPreview,
    /// When it was made (ms since the epoch).
    pub created_at_ms: u64,
    /// Cancels a confirm in progress when the preview is discarded.
    pub cancel: CancellationToken,
}

impl PendingPreview {
    /// The record's `source` field for this package.
    pub fn provenance(&self) -> SourceProvenance {
        SourceProvenance {
            spec: self.spec.clone(),
            input: self.input.clone(),
            resolved: self.staged.resolved.clone(),
        }
    }
}

/// Staged previews by id.
#[derive(Debug, Default)]
pub struct PreviewTable {
    /// The previews.
    pub entries: Mutex<BTreeMap<String, PendingPreview>>,
}

/// Plan §10.3 steps 1–3. See `ExtensionInstaller::preview_install`.
pub async fn preview(
    ctx: &Arc<ExtensionsCtx>,
    spec: SourceSpec,
    input: Option<String>,
) -> Result<InstallPreviewResponse, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, spec, input);
    Err(ExtError::not_implemented("I0").into())
}

/// Plan §10.3 steps 4–8. See `ExtensionInstaller::confirm_install`.
pub async fn confirm(
    ctx: &Arc<ExtensionsCtx>,
    preview_id: &str,
    consent: &ConsentSha256,
) -> Result<InstallConfirmResponse, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, preview_id, consent);
    Err(ExtError::not_implemented("I0").into())
}

/// Drops a preview and its staging directory; unknown ids are fine.
pub async fn discard(ctx: &Arc<ExtensionsCtx>, preview_id: &str) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, preview_id);
    Err(ExtError::not_implemented("I0").into())
}

/// Drops previews older than `cli_wire::PREVIEW_TTL_MS` once a minute until
/// `ctx.shutdown` fires. Spawned by `transition::startup`.
pub async fn run_preview_sweeper(ctx: Arc<ExtensionsCtx>) {
    // NOT_IMPLEMENTED(I0)
    let _ = ctx;
}

/// `CODEG_HARNESS=off` refuses every network source (SRN, npm, GitHub,
/// archive URL, index); a directory is allowed (D39).
pub fn ensure_network_allowed(spec: &SourceSpec) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = spec;
    Err(ExtError::not_implemented("I0").into())
}

/// The context every source call of this operation gets: this Codeg, this
/// platform, no size limits (the SRN source adds the official ones).
pub fn source_context(ctx: &Arc<ExtensionsCtx>, cancel: CancellationToken) -> SourceContext {
    // NOT_IMPLEMENTED(I0): use ctx.host.
    let _ = ctx;
    SourceContext::new(cancel)
}

/// What confirming `staged` from `spec` does to `existing`: same source
/// kind and location → `Update` (or `Reinstall` for the same tree),
/// anything else → `ReplaceSource`.
pub fn existing_change(
    existing: &InstallRecord,
    spec: &SourceSpec,
    staged: &StagedPackage,
) -> ExistingChange {
    // NOT_IMPLEMENTED(I0)
    let _ = (existing, spec, staged);
    ExistingChange::ReplaceSource
}

/// The consent prompt's contents: manifest, source, "runs code", grants,
/// high-impact abilities, tree hash and fingerprint, what is installed now
/// and the grant differences, notes (an npx agent pins only its top-level
/// package).
pub fn build_preview(
    staged: &StagedPackage,
    source: SourceView,
    existing: Option<&InstallRecord>,
    change: Option<ExistingChange>,
) -> ExtensionPreview {
    // NOT_IMPLEMENTED(I0): fill every field from `staged` and `existing`.
    let _ = (existing, change);
    ExtensionPreview {
        id: staged.manifest.id.clone(),
        version: staged.manifest.version.to_string(),
        title: staged.manifest.title.clone(),
        description: staged.manifest.description.clone(),
        source,
        runs_code: false,
        grants: staged.grants.clone(),
        high_impact: Vec::new(),
        content_sha256: Some(staged.content_sha256.clone()),
        consent_sha256: staged.consent_sha256.clone(),
        existing: None,
        grant_changes: None,
        notes: Vec::new(),
    }
}

/// How a source is labeled ("来自 npm · 未经官方审核"): kind, the spec as
/// written, the resolved label, the index name, official or not.
pub fn source_view(
    spec: &SourceSpec,
    resolved: Option<&ResolvedSource>,
    index_name: Option<String>,
) -> SourceView {
    // NOT_IMPLEMENTED(I0): kind names per `SourceView::kind`'s docs.
    let _ = resolved;
    SourceView {
        kind: String::new(),
        spec: spec.to_string(),
        resolved: None,
        index: index_name,
        official: false,
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_fresh_from_fake_source_writes_record_and_activates() {
        // FakeSourceRegistry serving a code package: preview shows runsCode
        // and the grants; confirm with its consent writes the record
        // (generation 1, enabled), places installs/<id>/<sha>/, and
        // FakeLifecycle.start is called once.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_rejects_when_record_changed_since_preview() {
        // Preview records the current record generation; a concurrent update
        // bumps it; confirm fails with `RecordChanged` and the staged dir is
        // removed.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_rejects_consent_mismatch() {
        // confirm with another fingerprint: `ConsentMismatch`; nothing
        // placed, preview still usable until it expires.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_rejects_when_source_moved_since_preview() {
        // §11.10 "预览后来源变了：拒绝安装": an npm dist-tag (movable) now
        // resolves to another version in FakeSourceRegistry: confirm is
        // `SelectorMoved`, nothing downloaded again, staging removed.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_commits_the_staged_bytes_without_downloading_again() {
        // FakeSourceRegistry records calls: after confirm there was exactly
        // one fetch (at preview) and at most one resolve per movable check.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_replace_source_keeps_data_and_settings() {
        // §11.10 "同一个 id 替换来源：数据和设置保留": installed from a
        // directory with data/<id>/x and settings; install the same id from
        // an archive: preview says ReplaceSource; after confirm data/<id>/x,
        // the settings values and the MemorySecrets values are unchanged.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_expired_preview_is_refused() {
        // With paused time past PREVIEW_TTL_MS (or after the sweeper):
        // confirm is `PreviewExpired`, the staging dir is gone.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_network_sources_refused_when_harness_is_off() {
        // CODEG_HARNESS=off: preview of npm/github/archive/index/srn is
        // `NetworkDisabled`; a directory still previews (D39).
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_pending_cleanup_is_replayed_before_reinstall() {
        // A pending cleanup for the id: confirm replays it first; when the
        // replay fails (MemorySecrets unreadable) the install is refused with
        // `PendingCleanup` and nothing is placed.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_discard_removes_the_staging_dir() {
        // discard after preview: the staging directory is gone, confirm is
        // `PreviewExpired`; discarding an unknown id is Ok.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_official_requires_three_way_consent() {
        // SRN preview through the Harness stand-in: confirm succeeds only
        // when SRN's fresh consentSha256, the computed one and the confirmed
        // one agree and the code revision is approved; otherwise
        // `NotEligible` and nothing written.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn install_fingerprint_changes_need_new_consent_for_code_extensions() {
        // §11.10 指纹: an update of a code extension that only changes
        // README.md has a different consent fingerprint (preview lists
        // "code updated"); a declarative extension changing only README.md
        // keeps the same fingerprint.
    }
}
