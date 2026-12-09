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
//! No lock is held while downloading. `CODEG_HARNESS=off` refuses only the
//! official center (SRN) at preview ([`ensure_network_allowed`], D39 as the
//! user revised it); every self-installed source works as usual.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeg_extension::atomic;
use codeg_extension::cli_wire::{
    ExistingChange, ExistingInstall, ExtensionPreview, InstallConfirmResponse,
    InstallPreviewResponse, SourceView, PREVIEW_TTL_MS,
};
use codeg_extension::grants::{consent_sha256, diff_grants};
use codeg_extension::ids::{ConsentSha256, ContentSha256, InstanceId, RecordGeneration};
use codeg_extension::install::{
    now_ms, official_consent_agrees, InstallChannel, InstallRecord, ResolvedSource, SourceContext,
    SourceKind, SourceProvenance, SourceSpec, StagedPackage,
};
use codeg_extension::layout::{new_op_id, ExtensionsLayout};
use codeg_extension::manifest::{AgentDistribution, PackageRules};
use codeg_extension::runtime::{ActivationSpec, LaunchSettings, Revision, RevokeReason, RunMode};
use codeg_extension::tree_hash::{digest_tree, ExecutableBits};
use serde_json::Map;
use tokio_util::sync::CancellationToken;

use crate::harness::types::{Installed, ItemStatus, VersionStatus};

use super::eligibility::Ineligible;
use super::secrets_index::{self, SecretBackend};
use super::store::{self, StoreGuard};
use super::transition::{self, hold, ActivationCause, ActivationResult, SwitchOp};
use super::{sources, view, ExtensionsCtx, InstallError};

/// How often the sweeper looks for expired previews.
const SWEEP_EVERY: Duration = Duration::from_secs(60);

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
    /// An index entry that follows the entry (plan §3.3: a moving
    /// selector): any index spec except the one the installed record already
    /// holds, i.e. a pick in the discovery page or an update (both the
    /// entry's newest version), not a reinstall of the recorded version. A
    /// newer version the index lists at confirm moves it.
    pub follows_index_entry: bool,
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
    /// Held (read) by every confirm and every uninstall finish in progress;
    /// `transition::shutdown` takes it (write) after cancelling, so it
    /// returns only once each has finished or rolled back.
    pub in_flight: Arc<tokio::sync::RwLock<()>>,
}

/// Plan §10.3 steps 1–3. See `ExtensionInstaller::preview_install`.
pub async fn preview(
    ctx: &Arc<ExtensionsCtx>,
    spec: SourceSpec,
    input: Option<String>,
) -> Result<InstallPreviewResponse, InstallError> {
    ensure_network_allowed_when((ctx.harness)().enabled(), &spec)?;
    let input = input.unwrap_or_else(|| spec.to_string());
    let cancel = ctx.shutdown.child_token();
    let sources = source_context(ctx, cancel.clone());
    let resolved = ctx.sources.resolve(&spec, &sources).await?;
    // Owned before it exists: a request dropped while it is created or
    // filled still has it removed (and the source's work cancelled).
    let staging = StagingGuard::new(
        ctx,
        ctx.layout.staging_dir(&new_op_id()),
        Some(cancel.clone()),
    );
    let dir = staging.path().to_path_buf();
    store::off_thread(move || atomic::create_dir_all_durable(&dir).map_err(store::io_at(&dir)))
        .await?;
    let staged = stage(
        ctx,
        &spec,
        &resolved,
        staging.path(),
        &sources,
        input,
        cancel,
    )
    .await;
    match staged {
        Ok(response) => {
            // The preview entry owns the directory now.
            staging.release();
            Ok(response)
        }
        Err(error) => {
            staging.discard().await;
            Err(error)
        }
    }
}

/// Owns a staging directory while an operation works in it. Dropped without
/// [`StagingGuard::discard`] or [`StagingGuard::release`] (the request's
/// future was dropped mid-way), it cancels the operation's source work
/// (`cancel`, the token the source got) and still removes the directory: on
/// the blocking pool, after taking `extensions.lock`, so a locked step that
/// is still moving files out of it finishes first. A source's blocking
/// writer that has not yet seen the cancellation may leave files behind;
/// startup recovery empties `.staging/`, as it does when the lock cannot be
/// had.
pub(super) struct StagingGuard {
    layout: ExtensionsLayout,
    wait: Duration,
    path: Option<PathBuf>,
    cancel: Option<CancellationToken>,
}

impl StagingGuard {
    /// Owns `path`; `cancel` is cancelled when the guard is dropped unused.
    pub(super) fn new(
        ctx: &Arc<ExtensionsCtx>,
        path: PathBuf,
        cancel: Option<CancellationToken>,
    ) -> Self {
        Self {
            layout: ctx.layout.clone(),
            wait: ctx.lock_wait,
            path: Some(path),
            cancel,
        }
    }

    /// The directory.
    pub(super) fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or_else(|| Path::new(""))
    }

    /// Hands the directory over (to a preview entry): nothing is removed.
    pub(super) fn release(mut self) {
        self.path = None;
    }

    /// Removes the directory now and waits for it (the operation finished:
    /// nothing works in it any more).
    pub(super) async fn discard(mut self) {
        let Some(path) = self.path.take() else {
            return;
        };
        let layout = self.layout.clone();
        if let Err(error) = store::off_thread(move || store::trash(&layout, &path)).await {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::install",
                "[extensions] a staging directory stays until the next startup: {error}"
            );
        }
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        let Some(path) = self.path.take() else {
            return;
        };
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        let layout = self.layout.clone();
        let wait = self.wait;
        let work = move || {
            let removed =
                store::lock_blocking(&layout, wait).and_then(|_guard| store::trash(&layout, &path));
            if let Err(error) = removed {
                tracing::warn!(
                    target: "codeg_lib::harness::extensions::install",
                    "[extensions] a staging directory stays until the next startup: {error}"
                );
            }
        };
        // Without a runtime (dropped during teardown) startup recovery
        // empties `.staging/`.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(work);
        }
    }
}

/// Steps 1–3 after the staging directory exists: fetch, inspect, compare
/// with what is installed, remember the preview.
async fn stage(
    ctx: &Arc<ExtensionsCtx>,
    spec: &SourceSpec,
    resolved: &ResolvedSource,
    staging: &Path,
    sources: &SourceContext,
    input: String,
    cancel: CancellationToken,
) -> Result<InstallPreviewResponse, InstallError> {
    let staged = ctx.sources.fetch(spec, resolved, staging, sources).await?;
    let id = staged.manifest.id.clone();
    // A cleanup the id still waits for is replayed now; one that cannot
    // finish refuses the install (it would come back at confirm anyway).
    replay_cleanup_of(ctx, &InstanceId::installed(id.clone())).await?;
    let records = store::load_records(ctx).await?;
    if records.is_newer_format() {
        return Err(InstallError::NewerRecords);
    }
    let existing = records.get(&id).cloned();
    let expected = match &existing {
        Some(record) => ExpectedRecord::Present {
            generation: record.generation,
            content_sha256: record.content_sha256.clone(),
        },
        None => ExpectedRecord::Absent,
    };
    let change = existing
        .as_ref()
        .map(|record| existing_change(record, spec, &staged));
    // Decided by what was asked for, not by what the index says now: a
    // version published while this one staged still moves a pick (E2E-A S1).
    let follows_index_entry = matches!(spec, SourceSpec::Index { .. })
        && existing
            .as_ref()
            .is_none_or(|record| record.source.spec != *spec);
    let source = source_view(spec, Some(&staged.resolved), index_name(ctx, spec));
    let preview = build_preview(&staged, source, existing.as_ref(), change);
    let preview_id = uuid::Uuid::new_v4().simple().to_string();
    let pending = PendingPreview {
        id: preview_id.clone(),
        spec: spec.clone(),
        input,
        staging: staging.to_path_buf(),
        staged,
        expected,
        change,
        preview: preview.clone(),
        created_at_ms: now_ms(),
        cancel,
        follows_index_entry,
    };
    hold(&ctx.previews.entries).insert(preview_id.clone(), pending);
    Ok(InstallPreviewResponse {
        preview_id,
        expires_in_ms: PREVIEW_TTL_MS,
        preview,
    })
}

/// The index's own name, from its last successful fetch, for an index
/// entry: when the latest fetch failed, the one before it (I5's
/// `last_good`), as the index status shows it.
pub(super) fn index_name(ctx: &Arc<ExtensionsCtx>, spec: &SourceSpec) -> Option<String> {
    let SourceSpec::Index { index_url, .. } = spec else {
        return None;
    };
    ctx.indexes
        .with_good(index_url, |_, file| file.name.clone())
        .flatten()
}

/// Replays the pending cleanup of `instance`'s extension id (installed copy
/// and link), under the lock the caller holds. `PendingCleanup` when some
/// secret still cannot be deleted.
fn replay_pending(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    secrets: &dyn SecretBackend,
    instance: &InstanceId,
) -> Result<(), InstallError> {
    let index = secrets_index::read_index(layout)?;
    for pending in index.pending_cleanups() {
        if pending.extension_id() != instance.extension_id() {
            continue;
        }
        if !secrets_index::run_cleanup(layout, guard, secrets, &pending)? {
            return Err(InstallError::PendingCleanup {
                id: instance.extension_id().clone(),
            });
        }
    }
    Ok(())
}

/// [`replay_pending`], taking the lock only when something is pending.
async fn replay_cleanup_of(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<(), InstallError> {
    let layout = ctx.layout.clone();
    let probe = instance.clone();
    if !store::off_thread(move || secrets_index::is_pending_cleanup(&layout, &probe)).await? {
        return Ok(());
    }
    let guard = Arc::new(store::lock(&ctx.layout, ctx.lock_wait).await?);
    let held = Arc::clone(&guard);
    let layout = ctx.layout.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let probe = instance.clone();
    store::locked(&guard, move || {
        replay_pending(&layout, &held, secrets.as_ref(), &probe)
    })
    .await
}

/// What `confirm` found in the preview table.
enum Taken {
    Missing,
    Expired(PendingPreview),
    Mismatch,
    Ready(PendingPreview),
}

fn is_expired(preview: &PendingPreview, now: u64) -> bool {
    now.saturating_sub(preview.created_at_ms) >= PREVIEW_TTL_MS
}

/// Takes the preview out of the table for a confirm (a consent mismatch
/// leaves it there, usable until it expires).
fn take_preview(ctx: &Arc<ExtensionsCtx>, preview_id: &str, consent: &ConsentSha256) -> Taken {
    let mut entries = hold(&ctx.previews.entries);
    let state = entries.get(preview_id).map(|preview| {
        (
            is_expired(preview, now_ms()),
            preview.staged.consent_sha256 == *consent,
        )
    });
    match state {
        None => Taken::Missing,
        Some((true, _)) => entries
            .remove(preview_id)
            .map_or(Taken::Missing, Taken::Expired),
        Some((false, false)) => Taken::Mismatch,
        Some((false, true)) => entries
            .remove(preview_id)
            .map_or(Taken::Missing, Taken::Ready),
    }
}

/// Plan §10.3 steps 4–8. See `ExtensionInstaller::confirm_install`.
pub async fn confirm(
    ctx: &Arc<ExtensionsCtx>,
    preview_id: &str,
    consent: &ConsentSha256,
) -> Result<InstallConfirmResponse, InstallError> {
    let expired = || InstallError::PreviewExpired {
        preview_id: preview_id.to_owned(),
    };
    match take_preview(ctx, preview_id, consent) {
        Taken::Missing => Err(expired()),
        Taken::Mismatch => Err(InstallError::ConsentMismatch),
        Taken::Expired(pending) => {
            drop_preview(ctx, pending).await;
            Err(expired())
        }
        Taken::Ready(pending) => {
            // Admitted only before shutdown, and joined by it.
            let admitted = Arc::clone(&ctx.previews.in_flight).read_owned().await;
            if ctx.shutdown.is_cancelled() {
                drop(admitted);
                drop_preview(ctx, pending).await;
                return Err(expired());
            }
            // The commit runs as the installer's own task: once it has begun
            // (it may have drained the running revision), a dropped request
            // does not stop it half-way; it finishes or rolls back.
            let owner = Arc::clone(ctx);
            let consent = consent.clone();
            let task = tokio::spawn(async move {
                let _admitted = admitted;
                // Step 8: the staging directory goes on every outcome (after
                // a successful move it holds nothing any more).
                let staging = StagingGuard::new(&owner, pending.staging.clone(), None);
                let result = commit(&owner, pending, &consent).await;
                staging.discard().await;
                result
            });
            task.await.map_err(|error| InstallError::Storage {
                message: format!("the install did not finish: {error}"),
            })?
        }
    }
}

/// Steps 4–8 for a preview taken out of the table.
async fn commit(
    ctx: &Arc<ExtensionsCtx>,
    pending: PendingPreview,
    consent: &ConsentSha256,
) -> Result<InstallConfirmResponse, InstallError> {
    let id = pending.staged.manifest.id.clone();
    let instance = InstanceId::installed(id.clone());
    if pending.cancel.is_cancelled() {
        return Err(InstallError::PreviewExpired {
            preview_id: pending.id.clone(),
        });
    }
    // The drift check of a movable selector: resolve again, never download.
    if pending.staged.resolved.is_movable(&pending.spec) {
        let sources = source_context(ctx, pending.cancel.clone());
        let now = ctx.sources.resolve(&pending.spec, &sources).await?;
        if pending.staged.resolved.drifted(&now) {
            return Err(InstallError::SelectorMoved {
                message: format!(
                    "{} now resolves to {} (previewed: {})",
                    pending.spec,
                    now.label(),
                    pending.staged.resolved.label()
                ),
            });
        }
    }
    // An index entry that follows the entry: a newer version the index
    // lists now moved it (E2E-A S1). Index metadata only: the newer
    // version's own source is not asked.
    if pending.follows_index_entry {
        if let SourceSpec::Index {
            index_url,
            inner,
            expect,
        } = &pending.spec
        {
            // Also refuses an entry the index no longer lists as previewed.
            let newest =
                sources::index::newest_listed(index_url, inner, expect, &pending.cancel).await?;
            let moved = newest.filter(|newest| {
                newest.cmp_precedence(&expect.version) == std::cmp::Ordering::Greater
            });
            if let Some(newest) = moved {
                return Err(InstallError::SelectorMoved {
                    message: format!(
                        "{} now offers {} {newest} (previewed: {})",
                        pending.spec,
                        expect.id,
                        pending.staged.resolved.label()
                    ),
                });
            }
        }
    }
    if pending.spec.channel() == InstallChannel::Official {
        official_check(ctx, &pending, consent).await?;
    }
    let op = match pending.change {
        None | Some(ExistingChange::Reinstall) => SwitchOp::Install,
        Some(ExistingChange::Update) => SwitchOp::Update,
        Some(ExistingChange::ReplaceSource) => SwitchOp::ReplaceSource,
    };
    let lease = transition::acquire(ctx, &instance, op).await?;
    // Before anything is written or drained (E2Efix5): the hook chain waits
    // for the instance while nothing of it is current, for the hooks the
    // staged manifest declares and its grants allow. Only when it is meant
    // to run afterwards (a fresh install, or an enabled record without a
    // stop intent; the switch lifts a suspension): an update of a disabled
    // or stopping extension starts nothing, and its policy must not stop
    // anything meanwhile.
    let runs = match store::load_records(ctx).await {
        Ok(records) => match records.get(&pending.staged.manifest.id) {
            None => true,
            Some(record) => record.enabled && record.stop_intent.is_none(),
        },
        Err(_) => false,
    };
    let coming = ActivationSpec {
        instance: instance.clone(),
        revision: Revision::Installed {
            content_sha256: pending.staged.content_sha256.clone(),
        },
        package_dir: ctx
            .layout
            .revision_dir(&pending.staged.manifest.id, &pending.staged.content_sha256),
        data_dir: ctx.layout.data_dir(&instance),
        manifest: Arc::new(pending.staged.manifest.clone()),
        granted: pending.staged.grants.capabilities.clone(),
        settings: LaunchSettings::default(),
        mode: RunMode::Normal,
    };
    if runs {
        transition::note_switch(ctx, &lease, Some(&coming));
    }
    transition::set_switch_target(ctx, &lease, pending.staged.manifest.version.to_string());
    transition::announce(ctx, Some(&instance));
    // Reinstalling the same tree may replace a damaged directory: what runs
    // from it is drained first (step 5). Only once the reinstall is known to
    // go ahead: a stale preview never stops what runs now.
    let same_tree = matches!(
        &pending.expected,
        ExpectedRecord::Present { content_sha256, .. } if *content_sha256 == pending.staged.content_sha256
    );
    let drained = same_tree && reinstall_replaces(ctx, &pending).await?;
    if drained {
        // Still ours after the hashing await (a stop takes it over), and
        // the drain must have finished before a live directory is replaced.
        if !lease.token.is_valid() {
            return Err(InstallError::Busy {
                instance: instance.to_string(),
            });
        }
        transition::drain(ctx, &lease, RevokeReason::Updated).await?;
    }
    if let Err(error) = place(ctx, &lease, &pending).await {
        if drained {
            // What was drained runs again under the rollback conditions.
            transition::roll_back(ctx, &lease, &id, &pending.staged.content_sha256).await;
        }
        return Err(error);
    }
    if !matches!(pending.expected, ExpectedRecord::Absent) {
        // An update, a source replacement or a reinstall: step 7.
        return transition::switch_revision(ctx, &lease, pending).await;
    }
    let mut settings_need_repair = false;
    let mut not_running = None;
    match transition::activate(ctx, &lease, ActivationCause::Install).await {
        Ok(ActivationResult::Blocked(Ineligible::SettingsNeedRepair { .. })) => {
            settings_need_repair = true;
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::install",
                %instance,
                "[extensions] installed, but not running: {error}"
            );
            // The installer and the CLI say so (E2E-D), not just "installed";
            // the list shows it as the status.
            not_running = Some(error.to_string());
        }
    }
    Ok(InstallConfirmResponse {
        id,
        version: pending.staged.manifest.version.to_string(),
        enabled: true,
        settings_need_repair,
        not_running,
    })
}

/// Step 4 (under the lock: the expected record, the cleanup replay) and
/// step 5 (the revision placed); a fresh install's record is written in the
/// same lock (step 6).
async fn place(
    ctx: &Arc<ExtensionsCtx>,
    lease: &transition::SwitchLease,
    pending: &PendingPreview,
) -> Result<(), InstallError> {
    let staged = pending.staged.clone();
    let id = staged.manifest.id.clone();
    let instance = InstanceId::installed(id.clone());
    let expected = pending.expected.clone();
    let token = lease.token.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let fresh = matches!(expected, ExpectedRecord::Absent).then(|| {
        let now = now_ms();
        InstallRecord {
            id: id.clone(),
            // Set under the lock below (`store::fresh_generation`).
            generation: RecordGeneration::default(),
            version: staged.manifest.version.clone(),
            content_sha256: staged.content_sha256.clone(),
            consent_sha256: staged.consent_sha256.clone(),
            grants: staged.grants.clone(),
            executables: staged.executables.clone(),
            source: pending.provenance(),
            enabled: true,
            auto_answer_permissions: true,
            open_url_origins: Default::default(),
            stop_intent: None,
            suspension: None,
            settings: None,
            settings_repair: None,
            previous: None,
            installed_at_ms: now,
            updated_at_ms: now,
            extra: Map::new(),
        }
    });
    store::update_records(ctx, move |layout, guard, records| {
        if !token.is_valid() {
            return Err(InstallError::Busy {
                instance: instance.to_string(),
            });
        }
        if !expected_matches(&expected, records.get(&id)) {
            return Err(InstallError::RecordChanged { id });
        }
        replay_pending(layout, guard, secrets.as_ref(), &instance)?;
        // The bytes committed are the bytes agreed to: the staged tree is
        // hashed again, and the consent recomputed from it, right before it
        // moves (the preview's numbers are not trusted).
        verify_staged(&staged)?;
        if fresh.is_some() {
            // What an earlier uninstall of the id could not remove is not
            // inherited (E2E-E W-1).
            store::discard_leftovers(layout, guard, &id)?;
        }
        store::place_revision(
            layout,
            guard,
            &id,
            &staged.root,
            &staged.content_sha256,
            &staged.executables,
        )?;
        // Also when an intact revision was reused: one placed before this
        // step existed gets its execute bits now (E2E-E L-1).
        store::make_entry_points_executable(
            &layout.revision_dir(&id, &staged.content_sha256),
            &staged.manifest,
        );
        if let Some(mut record) = fresh {
            record.generation = store::fresh_generation(records);
            records.extensions.insert(id, record);
        }
        Ok(())
    })
    .await
}

/// Whether `record` (the record of the id now) is the one a preview saw.
fn expected_matches(expected: &ExpectedRecord, record: Option<&InstallRecord>) -> bool {
    match (expected, record) {
        (ExpectedRecord::Absent, None) => true,
        (
            ExpectedRecord::Present {
                generation,
                content_sha256,
            },
            Some(record),
        ) => record.generation == *generation && record.content_sha256 == *content_sha256,
        _ => false,
    }
}

/// The staged tree as it is on disk now: its tree hash (execute bits as
/// staged) must still be the previewed `contentSha256`, and the consent
/// fingerprint recomputed from its manifest the previewed one. Blocking.
fn verify_staged(staged: &StagedPackage) -> Result<(), InstallError> {
    let refuse = |message: String| InstallError::NotEligible {
        instance: staged.manifest.id.to_string(),
        message,
    };
    let digest = digest_tree(&staged.root, ExecutableBits::Listed(&staged.executables))
        .map_err(|error| refuse(format!("the staged files cannot be read: {error}")))?;
    if digest.content_sha256 != staged.content_sha256 {
        return Err(refuse(
            "the staged files changed since the preview; preview again".to_owned(),
        ));
    }
    let manifest = store::read_manifest(&staged.root)?;
    if consent_sha256(&manifest.grants(), &staged.content_sha256) != staged.consent_sha256 {
        return Err(refuse(
            "the staged manifest changed since the preview; preview again".to_owned(),
        ));
    }
    Ok(())
}

/// Before a same-tree reinstall stops anything: the record is still the one
/// previewed (a read of the atomically replaced `records.json`; `place`
/// checks again under the lock), a pending cleanup of the id is replayed,
/// and the installed directory is hashed. `Ok(true)` when it no longer
/// matches and must be replaced (what runs from it is drained first);
/// `Ok(false)` when it is intact and will be reused (nothing stops for the
/// placement).
async fn reinstall_replaces(
    ctx: &Arc<ExtensionsCtx>,
    pending: &PendingPreview,
) -> Result<bool, InstallError> {
    let id = pending.staged.manifest.id.clone();
    replay_cleanup_of(ctx, &InstanceId::installed(id.clone())).await?;
    let layout = ctx.layout.clone();
    let content = pending.staged.content_sha256.clone();
    let executables = pending.staged.executables.clone();
    let probe = id.clone();
    let intact =
        store::off_thread(move || store::revision_intact(&layout, &probe, &content, &executables))
            .await?;
    // After the hashing: the record must still be the one previewed.
    let records = store::load_records(ctx).await?;
    if !expected_matches(&pending.expected, records.get(&id)) {
        return Err(InstallError::RecordChanged { id });
    }
    Ok(!intact)
}

/// The official channel's three-way check at confirm: a fresh `/resolve`
/// of the item and revision must vouch for it (listed, revision `ok`, no
/// disabling advisory), its `consentSha256` must equal the computed and
/// the confirmed one, and a code revision must be approved.
async fn official_check(
    ctx: &Arc<ExtensionsCtx>,
    pending: &PendingPreview,
    consent: &ConsentSha256,
) -> Result<(), InstallError> {
    let instance = pending.staged.manifest.id.to_string();
    let refuse = |message: String| InstallError::NotEligible {
        instance: instance.clone(),
        message,
    };
    let ResolvedSource::Srn {
        item_id, revision, ..
    } = &pending.staged.resolved
    else {
        return Err(refuse("the package is not an SRN revision".to_owned()));
    };
    let asked = Installed {
        id: item_id.clone(),
        revision: *revision,
    };
    let answers = (ctx.harness)()
        .resolve(std::slice::from_ref(&asked))
        .await
        .map_err(|error| refuse(error.to_string()))?;
    let Some(resolved) = answers.into_iter().next() else {
        return Err(refuse("SRN gave no answer".to_owned()));
    };
    let state = resolved
        .installed
        .as_ref()
        .filter(|state| state.revision == *revision);
    let listed = matches!(resolved.status, ItemStatus::Public | ItemStatus::Listed)
        && state.is_some_and(|state| state.status == VersionStatus::Ok)
        && !resolved
            .advisories
            .iter()
            .any(|advisory| advisory.disables(*revision));
    if !listed {
        return Err(refuse("SRN does not offer this revision now".to_owned()));
    }
    let extension = state.and_then(|state| state.extension.as_ref());
    let agreed = extension.is_some_and(|extension| {
        official_consent_agrees(extension, &pending.staged.consent_sha256, consent)
    });
    if !agreed {
        return Err(refuse(
            "SRN's consent fingerprint is not the one computed and confirmed".to_owned(),
        ));
    }
    let approved =
        !pending.staged.grants.is_code() || extension.is_some_and(|extension| extension.approved);
    if !approved {
        return Err(refuse(
            "a maintainer has not approved this revision".to_owned(),
        ));
    }
    Ok(())
}

/// Removes a staging directory (best effort: startup recovery empties
/// `.staging/` anyway).
async fn discard_staging(ctx: &Arc<ExtensionsCtx>, staging: &Path) {
    let layout = ctx.layout.clone();
    let path = staging.to_path_buf();
    if let Err(error) = store::off_thread(move || store::trash(&layout, &path)).await {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::install",
            "[extensions] a staging directory stays until the next startup: {error}"
        );
    }
}

/// Cancels a preview's work and removes its staging directory.
pub(super) async fn drop_preview(ctx: &Arc<ExtensionsCtx>, preview: PendingPreview) {
    preview.cancel.cancel();
    discard_staging(ctx, &preview.staging).await;
}

/// Drops a preview and its staging directory; unknown ids are fine.
pub async fn discard(ctx: &Arc<ExtensionsCtx>, preview_id: &str) -> Result<(), InstallError> {
    let removed = hold(&ctx.previews.entries).remove(preview_id);
    if let Some(preview) = removed {
        drop_preview(ctx, preview).await;
    }
    Ok(())
}

/// The previews past their time, taken out of the table.
fn take_expired(ctx: &Arc<ExtensionsCtx>) -> Vec<PendingPreview> {
    let now = now_ms();
    let mut entries = hold(&ctx.previews.entries);
    let expired: Vec<String> = entries
        .iter()
        .filter(|(_, preview)| is_expired(preview, now))
        .map(|(id, _)| id.clone())
        .collect();
    expired
        .into_iter()
        .filter_map(|id| entries.remove(&id))
        .collect()
}

/// Drops previews older than `cli_wire::PREVIEW_TTL_MS` once a minute until
/// `ctx.shutdown` fires. Spawned by `transition::startup`.
pub async fn run_preview_sweeper(ctx: Arc<ExtensionsCtx>) {
    loop {
        tokio::select! {
            _ = ctx.shutdown.cancelled() => return,
            _ = tokio::time::sleep(SWEEP_EVERY) => {}
        }
        for preview in take_expired(&ctx) {
            drop_preview(&ctx, preview).await;
        }
    }
}

/// The name of a source kind, as `SourceView::kind` writes it.
pub(super) fn kind_name(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Srn => "srn",
        SourceKind::Npm => "npm",
        SourceKind::Github => "github",
        SourceKind::Dir => "directory",
        SourceKind::Archive => "archive",
        SourceKind::Index => "index",
    }
}

/// `CODEG_HARNESS=off` refuses the official extension center (SRN) only
/// (D39 as the user revised it on 12-08): npm, GitHub, archive URLs, indexes,
/// directories and development links work as usual.
pub fn ensure_network_allowed(spec: &SourceSpec) -> Result<(), InstallError> {
    ensure_network_allowed_when(crate::harness::enabled(), spec)
}

/// [`ensure_network_allowed`] with the switch as `harness_enabled` (the
/// installer asks its own `Harness`, which reads the same switch).
pub(super) fn ensure_network_allowed_when(
    harness_enabled: bool,
    spec: &SourceSpec,
) -> Result<(), InstallError> {
    if !harness_enabled && from_official_center(spec) {
        return Err(InstallError::NetworkDisabled {
            kind: kind_name(SourceKind::Srn).to_owned(),
        });
    }
    Ok(())
}

/// Whether `spec` fetches from SRN: an SRN item, or an index entry whose
/// package is one (indexes never list SRN items, but a spec sent over the
/// wire is not an index file).
fn from_official_center(spec: &SourceSpec) -> bool {
    match spec {
        SourceSpec::Srn { .. } => true,
        SourceSpec::Index { inner, .. } => from_official_center(inner),
        SourceSpec::Npm { .. }
        | SourceSpec::Github { .. }
        | SourceSpec::Dir { .. }
        | SourceSpec::Archive { .. } => false,
    }
}

/// The context every source call of this operation gets: this Codeg, this
/// platform, no size limits (the SRN source adds the official ones).
pub fn source_context(ctx: &Arc<ExtensionsCtx>, cancel: CancellationToken) -> SourceContext {
    SourceContext {
        cancel,
        host: ctx.host.clone(),
        rules: PackageRules::self_installed(),
    }
}

/// Whether two specs name the same place (selectors aside): the same
/// package, repository and subdirectory, folder, URL, index entry or SRN
/// item.
fn same_location(a: &SourceSpec, b: &SourceSpec) -> bool {
    match (a, b) {
        (SourceSpec::Srn { item_ref: a, .. }, SourceSpec::Srn { item_ref: b, .. }) => a == b,
        (SourceSpec::Npm { package: a, .. }, SourceSpec::Npm { package: b, .. }) => a == b,
        (
            SourceSpec::Github {
                host: host_a,
                owner: owner_a,
                repo: repo_a,
                subdir: subdir_a,
                ..
            },
            SourceSpec::Github {
                host: host_b,
                owner: owner_b,
                repo: repo_b,
                subdir: subdir_b,
                ..
            },
        ) => {
            host_a.eq_ignore_ascii_case(host_b)
                && owner_a.eq_ignore_ascii_case(owner_b)
                && repo_a.eq_ignore_ascii_case(repo_b)
                && subdir_a == subdir_b
        }
        (SourceSpec::Dir { path: a }, SourceSpec::Dir { path: b }) => a == b,
        (SourceSpec::Archive { url: a, .. }, SourceSpec::Archive { url: b, .. }) => a == b,
        (
            SourceSpec::Index {
                index_url: url_a,
                expect: expect_a,
                ..
            },
            SourceSpec::Index {
                index_url: url_b,
                expect: expect_b,
                ..
            },
        ) => url_a == url_b && expect_a.id == expect_b.id,
        _ => false,
    }
}

/// Whether an SRN package is the item the record came from (renames keep
/// the item id).
fn same_srn_item(existing: &InstallRecord, staged: &StagedPackage) -> bool {
    matches!(
        (&existing.source.resolved, &staged.resolved),
        (
            ResolvedSource::Srn { item_id: a, .. },
            ResolvedSource::Srn { item_id: b, .. },
        ) if a == b
    )
}

/// What confirming `staged` from `spec` does to `existing`: same source
/// kind and location → `Update` (or `Reinstall` for the same tree),
/// anything else → `ReplaceSource`.
pub fn existing_change(
    existing: &InstallRecord,
    spec: &SourceSpec,
    staged: &StagedPackage,
) -> ExistingChange {
    let same_source = same_location(&existing.source.spec, spec) || same_srn_item(existing, staged);
    if !same_source {
        ExistingChange::ReplaceSource
    } else if existing.content_sha256 == staged.content_sha256 {
        ExistingChange::Reinstall
    } else {
        ExistingChange::Update
    }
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
    let runs_code = staged.grants.is_code();
    let grant_changes = existing
        .map(|record| diff_grants(&record.grants, &staged.grants))
        .filter(|changes| !changes.is_empty());
    let mut notes = Vec::new();
    if let Some(record) = existing {
        if runs_code && grant_changes.is_none() && record.consent_sha256 != staged.consent_sha256 {
            notes.push(
                "The code changed since the version you agreed to; agree again to run it."
                    .to_owned(),
            );
        }
    }
    let pins_top_level_only = staged.manifest.contributes.agents.iter().any(|agent| {
        matches!(
            agent.distribution,
            AgentDistribution::Npx(_) | AgentDistribution::Uvx(_)
        )
    });
    if pins_top_level_only {
        notes.push(
            "An npx or uvx agent pins only its top-level package; its dependencies are resolved when it is prepared."
                .to_owned(),
        );
    }
    ExtensionPreview {
        id: staged.manifest.id.clone(),
        version: staged.manifest.version.to_string(),
        title: staged.manifest.title.clone(),
        description: staged.manifest.description.clone(),
        source,
        runs_code,
        grants: staged.grants.clone(),
        high_impact: staged.grants.high_impact().into_iter().collect(),
        content_sha256: Some(staged.content_sha256.clone()),
        consent_sha256: staged.consent_sha256.clone(),
        existing: existing.map(|record| ExistingInstall {
            version: record.version.to_string(),
            source: view::source_view_of(&record.source),
            change: change.unwrap_or(ExistingChange::ReplaceSource),
        }),
        grant_changes,
        notes,
    }
}

/// How a source is labeled ("来自 npm · 未经官方审核"): kind, the spec as
/// written, the resolved label, the index name, official or not.
pub fn source_view(
    spec: &SourceSpec,
    resolved: Option<&ResolvedSource>,
    index_name: Option<String>,
) -> SourceView {
    SourceView {
        kind: kind_name(spec.kind()).to_owned(),
        spec: spec.to_string(),
        resolved: resolved.map(ResolvedSource::label),
        index: index_name,
        official: spec.channel() == InstallChannel::Official,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use codeg_extension::grants::HighImpact;
    use codeg_extension::install::{ExtensionStatus, IndexExpectation, NpmSelector};
    use codeg_extension::manifest::PackageVersion;
    use codeg_extension::settings::{SecretStore, SecretValue, SettingKey};
    use codeg_extension::testing::install::{
        code_manifest_json, minimal_manifest_json, write_package, FakePackage, SourceCall,
    };
    use serde_json::{json, Value};

    use super::super::transition::test_kit::{
        field, id, instance, vouching, with_settings, Kit, Options,
    };
    use super::*;
    use crate::harness::test_support::{Site, DEFAULT_ITEM_ID};

    fn code(kit: &Kit, name: &str, raw: &str) -> PathBuf {
        kit.package(
            name,
            &code_manifest_json(raw),
            &[("dist/index.js", b"process.stdin.resume();\n".as_slice())],
        )
    }

    fn staging_left(kit: &Kit) -> usize {
        fs::read_dir(kit.layout().staging_root())
            .map(|listing| listing.count())
            .unwrap_or(0)
    }

    fn npm_spec() -> SourceSpec {
        SourceSpec::Npm {
            package: "@acme/board".to_owned(),
            selector: NpmSelector::default(),
        }
    }

    fn npm_resolved(version: &str) -> ResolvedSource {
        ResolvedSource::Npm {
            registry: "https://registry.npmjs.org".to_owned(),
            package: "@acme/board".to_owned(),
            version: PackageVersion::parse(version).expect("version"),
            tarball: format!("https://registry.npmjs.org/@acme/board/-/board-{version}.tgz"),
            integrity: "sha512-x".to_owned(),
        }
    }

    fn fetches(kit: &Kit) -> usize {
        kit.sources
            .calls()
            .iter()
            .filter(|call| matches!(call, SourceCall::Fetch { .. }))
            .count()
    }

    fn resolves(kit: &Kit) -> usize {
        kit.sources
            .calls()
            .iter()
            .filter(|call| matches!(call, SourceCall::Resolve(_)))
            .count()
    }

    #[tokio::test]
    async fn install_fresh_from_fake_source_writes_record_and_activates() {
        let kit = Kit::new().await;
        let dir = code(&kit, "board", "acme.board");
        let spec = kit.serve(&dir);
        let preview = kit.preview(spec).await;
        assert!(preview.preview.runs_code);
        assert!(preview.preview.high_impact.contains(&HighImpact::RunsCode));
        assert!(!preview.preview.grants.execution.is_empty());
        assert!(preview.preview.existing.is_none());
        let done = kit
            .installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await
            .expect("confirm");
        assert!(done.enabled && !done.settings_need_repair);
        let record = kit.record("acme.board");
        // A fresh record's generation is unique across reinstalls (clock
        // based), never the counter's first value.
        assert!(record.generation > RecordGeneration::new(1));
        assert!(record.enabled);
        assert!(kit
            .revision_dir("acme.board")
            .join("dist/index.js")
            .is_file());
        assert_eq!(kit.starts("acme.board"), 1);
        assert_eq!(staging_left(&kit), 0);
    }

    // E2Efix6 (E2E-E L-1): a package whose runtime binaries lost their
    // execute bits (zipped on Windows) runs after the install; its hash is
    // the package's, so the eligibility check still finds it intact.
    #[cfg(unix)]
    #[tokio::test]
    async fn install_makes_declared_runtime_binaries_executable_without_changing_the_hash() {
        use std::os::unix::fs::PermissionsExt;
        let kit = Kit::new().await;
        let mut manifest = minimal_manifest_json("acme.bin");
        let mut binary = serde_json::Map::new();
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for platform in codeg_extension::platform_key::PlatformKey::ALL {
            let path = format!("bin/{}/ext", platform.as_str());
            binary.insert(platform.as_str().to_owned(), json!(path));
            files.push((path, b"#!/bin/sh\nexit 0\n".to_vec()));
        }
        manifest["runtime"] = json!({ "binary": binary });
        let files: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
            .collect();
        let dir = kit.package("bin", &manifest, &files);
        for (path, _) in &files {
            let file = dir.join(path);
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("chmod");
        }
        let spec = kit.serve(&dir);
        kit.install(spec).await;

        let record = kit.record("acme.bin");
        let revision = kit.revision_dir("acme.bin");
        for (path, _) in &files {
            let mode = fs::metadata(revision.join(path))
                .expect("installed binary")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755, "{path}");
            assert!(!record.executables.contains(*path), "{path}");
        }
        assert_eq!(
            super::super::eligibility::verify_files(kit.layout(), &record).expect("verify"),
            None,
            "the files are still the ones installed"
        );
    }

    // E2Efix6 (E2E-D): with the system keychain unavailable, an extension
    // with a secret setting is installed but does not run; the answer, the
    // list and the extension's log say so and why, until a start works.
    #[tokio::test]
    async fn install_with_the_secret_store_unavailable_says_installed_but_not_running() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            minimal_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [{ "key": "token", "type": "string", "secret": true, "title": { "en": "Token" } }] }),
        );
        let dir = kit.package("board", &manifest, &[]);
        let spec = kit.serve(&dir);
        let preview = kit.preview(spec).await;
        kit.secrets.unreadable.store(true, Ordering::SeqCst);
        let done = kit
            .installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await
            .expect("installed");
        let reason = done.not_running.expect("not running, and why");
        assert!(
            reason.contains("the test secret store is locked"),
            "{reason}"
        );
        assert_eq!(kit.starts("acme.board"), 0);

        let board = instance("acme.board");
        let listed = kit.installer.list().await.expect("list");
        let row = listed
            .iter()
            .find(|item| item.instance == board)
            .expect("listed");
        match &row.status {
            ExtensionStatus::Errored { message } => {
                assert!(message.contains("not running"), "{message}");
                assert!(message.contains("secret store"), "{message}");
            }
            other => panic!("expected errored, got {other:?}"),
        }
        let logged = kit.fake().host_logs();
        assert!(
            logged
                .iter()
                .any(|(logged, _, message)| *logged == board && message.contains("not running")),
            "{logged:?}"
        );

        kit.secrets.unreadable.store(false, Ordering::SeqCst);
        let row = kit.installer.restart(&board).await.expect("restart");
        assert!(
            matches!(row.status, ExtensionStatus::Active),
            "{:?}",
            row.status
        );
        assert_eq!(kit.starts("acme.board"), 1);
    }

    #[tokio::test]
    async fn install_rejects_when_record_changed_since_preview() {
        let kit = Kit::new().await;
        let dir = code(&kit, "board", "acme.board");
        let spec = kit.serve(&dir);
        kit.install(spec.clone()).await;
        let mut next = code_manifest_json("acme.board");
        next["version"] = json!("1.1.0");
        write_package(&dir, &next, &[]).expect("v2");
        let preview = kit.preview(spec).await;
        kit.installer
            .set_auto_answer_permissions(&instance("acme.board"), false)
            .await
            .expect("a change in between");
        let refused = kit
            .installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await;
        assert!(matches!(refused, Err(InstallError::RecordChanged { .. })));
        assert_eq!(staging_left(&kit), 0, "the staged copy is removed");
        assert_eq!(kit.record("acme.board").version.to_string(), "1.0.0");
    }

    #[tokio::test]
    async fn install_rejects_consent_mismatch() {
        let kit = Kit::new().await;
        let dir = code(&kit, "board", "acme.board");
        let spec = kit.serve(&dir);
        let preview = kit.preview(spec).await;
        let other = ConsentSha256::new("0".repeat(64)).expect("hex");
        let refused = kit
            .installer
            .confirm_install(&preview.preview_id, &other)
            .await;
        assert!(matches!(refused, Err(InstallError::ConsentMismatch)));
        assert!(kit.records().get(&id("acme.board")).is_none());
        assert!(!kit.layout().install_dir(&id("acme.board")).exists());
        kit.installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await
            .expect("the preview is still usable");
    }

    #[tokio::test]
    async fn install_rejects_when_source_moved_since_preview() {
        let kit = Kit::new().await;
        let dir = kit.package("board", &minimal_manifest_json("acme.board"), &[]);
        let spec = npm_spec();
        kit.sources
            .serve(FakePackage::new(spec.clone(), npm_resolved("1.0.0"), &dir));
        kit.sources.drift(&spec, npm_resolved("1.0.1"));
        let preview = kit.preview(spec).await;
        let refused = kit
            .installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await;
        assert!(matches!(refused, Err(InstallError::SelectorMoved { .. })));
        assert_eq!(fetches(&kit), 1, "nothing downloaded again");
        assert_eq!(staging_left(&kit), 0);
        assert!(kit.records().get(&id("acme.board")).is_none());
    }

    /// An index entry `acme.board` 1.0.0 of the index at `index_url`, its
    /// package served from `dir` (it comes from npm, as [`board_index`]
    /// lists it: `@acme/board@1.0.0`).
    fn serve_index_entry(kit: &Kit, dir: &std::path::Path, index_url: &str) -> SourceSpec {
        let spec = SourceSpec::Index {
            index_url: index_url.to_owned(),
            inner: Box::new(SourceSpec::Npm {
                package: "@acme/board".to_owned(),
                selector: NpmSelector::Exact {
                    version: PackageVersion::new(1, 0, 0),
                },
            }),
            expect: IndexExpectation {
                id: id("acme.board"),
                version: PackageVersion::new(1, 0, 0),
            },
        };
        let resolved = ResolvedSource::Index {
            index_url: index_url.to_owned(),
            id: id("acme.board"),
            version: PackageVersion::new(1, 0, 0),
            inner: Box::new(npm_resolved("1.0.0")),
        };
        kit.sources
            .serve(FakePackage::new(spec.clone(), resolved, dir));
        spec
    }

    /// An index listing `acme.board` at `versions` (newest first).
    fn board_index(versions: &[&str]) -> Value {
        json!({
            "format": 1,
            "extensions": [{
                "id": "acme.board",
                "title": { "en": "Board" },
                "versions": versions
                    .iter()
                    .map(|at| json!({ "version": at, "source": { "npm": format!("@acme/board@{at}") } }))
                    .collect::<Vec<_>>(),
            }]
        })
    }

    /// A local server answering every request with the current `index`.
    async fn index_server(
        index: Arc<Mutex<Value>>,
    ) -> super::super::sources::fetch::test_server::TestServer {
        use super::super::sources::fetch::test_server::{bytes_reply, TestServer};
        TestServer::start(move |_| {
            let value = index.lock().unwrap_or_else(|e| e.into_inner()).clone();
            bytes_reply(value.to_string().into_bytes())
        })
        .await
    }

    #[tokio::test]
    async fn install_index_entry_refused_when_a_newer_version_is_published() {
        // E2E-A S1 (plan §3.3): an index entry picked at its newest version
        // is a moving selector; the index publishing a newer one (and
        // keeping this one) before the confirm moves it.
        super::super::sources::fetch::test_server::on_loopback(async {
            let index = Arc::new(Mutex::new(board_index(&["1.0.0"])));
            let server = index_server(index.clone()).await;
            let kit = Kit::new().await;
            let dir = kit.package("board", &minimal_manifest_json("acme.board"), &[]);
            let spec = serve_index_entry(&kit, &dir, &server.url("/index.json"));
            let preview = kit.preview(spec.clone()).await;
            *index.lock().expect("index") = board_index(&["1.1.0", "1.0.0"]);
            let refused = kit
                .installer
                .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
                .await;
            match &refused {
                Err(InstallError::SelectorMoved { message }) => {
                    assert!(message.contains("1.1.0"), "{message}")
                }
                other => panic!("{other:?}"),
            }
            assert!(kit.records().get(&id("acme.board")).is_none());

            // The index dropped the extension after the preview: moved too.
            let preview = kit.preview(spec.clone()).await;
            *index.lock().expect("index") = json!({ "format": 1, "extensions": [] });
            let refused = kit
                .installer
                .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
                .await
                .expect_err("dropped");
            assert_eq!(refused.code(), "selectorMoved", "{refused}");

            // The index unchanged since the preview: the entry installs.
            *index.lock().expect("index") = board_index(&["1.0.0"]);
            kit.install(spec).await;
            assert_eq!(kit.record("acme.board").version.to_string(), "1.0.0");
        })
        .await;
    }

    #[tokio::test]
    async fn install_index_reinstall_of_the_recorded_version_is_not_moved() {
        // Installing again exactly what the record holds (the repair of a
        // changed install) asks for that version by name: a newer one in
        // the index is no drift, and the index is not asked about it.
        super::super::sources::fetch::test_server::on_loopback(async {
            let index = Arc::new(Mutex::new(board_index(&["1.0.0"])));
            let server = index_server(index.clone()).await;
            let kit = Kit::new().await;
            let dir = kit.package("board", &minimal_manifest_json("acme.board"), &[]);
            let spec = serve_index_entry(&kit, &dir, &server.url("/index.json"));
            kit.install(spec.clone()).await;
            *index.lock().expect("index") = board_index(&["1.1.0", "1.0.0"]);
            let asked = server.seen().len();
            kit.install(spec).await;
            assert_eq!(server.seen().len(), asked);
            assert_eq!(kit.record("acme.board").version.to_string(), "1.0.0");
        })
        .await;
    }

    #[tokio::test]
    async fn install_commits_the_staged_bytes_without_downloading_again() {
        let kit = Kit::new().await;
        let dir = kit.package("board", &minimal_manifest_json("acme.board"), &[]);
        let spec = npm_spec();
        kit.sources
            .serve(FakePackage::new(spec.clone(), npm_resolved("1.0.0"), &dir));
        kit.install(spec).await;
        assert_eq!(fetches(&kit), 1);
        assert_eq!(resolves(&kit), 2, "one at preview, one drift check");
        assert!(kit.revision_dir("acme.board").is_dir());
    }

    #[tokio::test]
    async fn install_replace_source_keeps_data_and_settings() {
        let kit = Kit::new().await;
        let settings = json!({ "version": 1, "fields": [
            field("team", "string"),
            { "key": "token", "type": "string", "secret": true, "title": { "en": "Token" } }
        ] });
        let manifest = with_settings(minimal_manifest_json("acme.board"), settings.clone());
        kit.install_manifest("board", &manifest, &[]).await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        let view = access
            .write_values(
                &board,
                &view.target,
                json!({ "team": "b" }).as_object().cloned().expect("object"),
            )
            .await
            .expect("values");
        access
            .write_secret(
                &board,
                &view.target,
                &SettingKey::new("token").expect("key"),
                Some(SecretValue::new("s3cret")),
            )
            .await
            .expect("secret");
        let data = kit.layout().data_dir(&board);
        fs::create_dir_all(&data).expect("data");
        fs::write(data.join("x"), b"kept").expect("data file");

        let mut other = with_settings(minimal_manifest_json("acme.board"), settings);
        other["version"] = json!("1.1.0");
        let archive_dir = kit.package("board-archive", &other, &[]);
        let archive = SourceSpec::Archive {
            url: "https://example.com/board.zip".to_owned(),
            sha256: None,
        };
        kit.sources.serve(FakePackage::new(
            archive.clone(),
            ResolvedSource::Archive {
                url: "https://example.com/board.zip".to_owned(),
                sha256: Some("a".repeat(64)),
            },
            &archive_dir,
        ));
        let preview = kit.preview(archive.clone()).await;
        assert_eq!(
            preview
                .preview
                .existing
                .as_ref()
                .map(|existing| existing.change),
            Some(ExistingChange::ReplaceSource)
        );
        kit.installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await
            .expect("confirm");
        assert_eq!(kit.record("acme.board").source.spec, archive);
        assert_eq!(fs::read(data.join("x")).expect("data"), b"kept");
        let view = access.view(&board).await.expect("view");
        assert_eq!(view.values.get("team"), Some(&json!("b")));
        assert!(view.set_secret_keys.contains("token"));
        assert_eq!(kit.secrets.len(), 1);
    }

    #[tokio::test]
    async fn install_expired_preview_is_refused() {
        let kit = Kit::new().await;
        let dir = code(&kit, "board", "acme.board");
        let spec = kit.serve(&dir);
        let preview = kit.preview(spec).await;
        if let Some(pending) = hold(&kit.ctx.previews.entries).get_mut(&preview.preview_id) {
            pending.created_at_ms = 0;
        }
        let refused = kit
            .installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await;
        assert!(matches!(refused, Err(InstallError::PreviewExpired { .. })));
        assert_eq!(staging_left(&kit), 0);
        assert!(take_expired(&kit.ctx).is_empty());
    }

    #[tokio::test]
    async fn install_network_sources_refused_when_harness_is_off() {
        // D39 as revised: the switch refuses the official center only (an
        // SRN item, or an index entry whose package would be one).
        let kit = Kit::with(Options {
            harness_off: true,
            ..Options::default()
        })
        .await;
        let srn = SourceSpec::Srn {
            item_ref: "acme/board".to_owned(),
            revision: None,
        };
        let index_of_srn = SourceSpec::Index {
            index_url: "https://ext.acme.dev/index.json".to_owned(),
            inner: Box::new(srn.clone()),
            expect: IndexExpectation {
                id: id("acme.board"),
                version: PackageVersion::new(1, 0, 0),
            },
        };
        for spec in [srn, index_of_srn] {
            let refused = kit.installer.preview_install(spec, None).await;
            match refused {
                Err(InstallError::NetworkDisabled { kind }) => assert_eq!(kind, "srn"),
                other => panic!("{other:?}"),
            }
        }
        assert!(kit.sources.calls().is_empty(), "no source was asked");
        let dir = code(&kit, "board", "acme.board");
        let spec = kit.serve(&dir);
        kit.preview(spec).await;
    }

    #[tokio::test]
    async fn install_self_installed_sources_reach_their_source_when_harness_is_off() {
        let kit = Kit::with(Options {
            harness_off: true,
            ..Options::default()
        })
        .await;
        let index = SourceSpec::Index {
            index_url: "https://ext.acme.dev/index.json".to_owned(),
            inner: Box::new(npm_spec()),
            expect: IndexExpectation {
                id: id("acme.board"),
                version: PackageVersion::new(1, 0, 0),
            },
        };
        let self_installed = [
            npm_spec(),
            SourceSpec::Github {
                host: "github.com".to_owned(),
                owner: "acme".to_owned(),
                repo: "board".to_owned(),
                subdir: None,
                git_ref: None,
            },
            SourceSpec::Archive {
                url: "https://example.com/board.zip".to_owned(),
                sha256: None,
            },
            index,
        ];
        for spec in self_installed.clone() {
            // The fake registry serves none of them: the source's own
            // failure, not the switch.
            let failed = kit.installer.preview_install(spec, None).await;
            assert!(matches!(failed, Err(InstallError::Source(_))), "{failed:?}");
        }
        let asked: Vec<SourceSpec> = kit
            .sources
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                SourceCall::Resolve(spec) => Some(spec),
                _ => None,
            })
            .collect();
        assert_eq!(asked, self_installed);

        // Served, an npm package installs as usual.
        let dir = kit.package("board", &minimal_manifest_json("acme.board"), &[]);
        kit.sources
            .serve(FakePackage::new(npm_spec(), npm_resolved("1.0.0"), &dir));
        kit.install(npm_spec()).await;
        assert_eq!(kit.record("acme.board").source.spec, npm_spec());
    }

    #[tokio::test]
    async fn install_pending_cleanup_is_replayed_before_reinstall() {
        let kit = Kit::new().await;
        let dir = code(&kit, "board", "acme.board");
        let spec = kit.serve(&dir);
        let board = instance("acme.board");
        let token = SettingKey::new("token").expect("key");
        let left_behind = |kit: &Kit| {
            let guard = store::lock_blocking(kit.layout(), Duration::from_secs(5)).expect("lock");
            secrets_index::record_key(kit.layout(), &guard, &board, SecretStore::Settings, &token)
                .expect("key");
            kit.secrets
                .set(
                    &board,
                    SecretStore::Settings,
                    &token,
                    &SecretValue::new("old"),
                )
                .expect("value");
            secrets_index::begin_cleanup(kit.layout(), &guard, &board).expect("pending");
        };

        let preview = kit.preview(spec.clone()).await;
        left_behind(&kit);
        kit.secrets.unreadable.store(true, Ordering::SeqCst);
        let refused = kit
            .installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await;
        assert!(matches!(refused, Err(InstallError::PendingCleanup { .. })));
        assert!(!kit.layout().install_dir(&id("acme.board")).exists());
        kit.secrets.unreadable.store(false, Ordering::SeqCst);

        let preview = kit.preview(spec).await;
        left_behind(&kit);
        kit.installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await
            .expect("the cleanup is replayed, then the install goes on");
        assert!(kit.secrets.is_empty());
        assert!(!secrets_index::is_pending_cleanup(kit.layout(), &board).expect("index"));
        assert!(kit.records().get(&id("acme.board")).is_some());
    }

    #[tokio::test]
    async fn install_discard_removes_the_staging_dir() {
        let kit = Kit::new().await;
        let dir = code(&kit, "board", "acme.board");
        let spec = kit.serve(&dir);
        let preview = kit.preview(spec).await;
        let staging = hold(&kit.ctx.previews.entries)
            .get(&preview.preview_id)
            .map(|pending| pending.staging.clone())
            .expect("staged");
        assert!(staging.is_dir());
        kit.installer
            .discard_preview(&preview.preview_id)
            .await
            .expect("discard");
        assert!(!staging.exists());
        let refused = kit
            .installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await;
        assert!(matches!(refused, Err(InstallError::PreviewExpired { .. })));
        kit.installer
            .discard_preview("no-such-preview")
            .await
            .expect("unknown ids are fine");
    }

    #[tokio::test]
    async fn install_official_requires_three_way_consent() {
        let site = Site::start().await;
        let kit = Kit::with(Options {
            harness_origin: Some(site.origin.clone()),
            ..Options::default()
        })
        .await;
        let dir = code(&kit, "board", "acme.board");
        let spec = SourceSpec::Srn {
            item_ref: "acme/board".to_owned(),
            revision: Some(3),
        };
        let resolved = ResolvedSource::Srn {
            item_id: DEFAULT_ITEM_ID.to_owned(),
            item_ref: "acme/board".to_owned(),
            revision: 3,
            version: Some("1.0.0".to_owned()),
            archive_sha256: "0".repeat(64),
            state_sha256: None,
        };
        kit.sources
            .serve(FakePackage::new(spec.clone(), resolved, &dir));
        let says = |value: Value| {
            site.catalog
                .lock()
                .expect("catalog")
                .resolved
                .insert(3, value);
        };

        let preview = kit.preview(spec.clone()).await;
        let consent = preview.preview.consent_sha256.clone();
        assert!(preview.preview.source.official);
        for refusal in [
            vouching(3, &consent, false),
            vouching(3, &ConsentSha256::new("f".repeat(64)).expect("hex"), true),
        ] {
            says(refusal);
            let preview = kit.preview(spec.clone()).await;
            let refused = kit
                .installer
                .confirm_install(&preview.preview_id, &consent)
                .await;
            assert!(
                matches!(refused, Err(InstallError::NotEligible { .. })),
                "{refused:?}"
            );
            assert!(kit.records().get(&id("acme.board")).is_none());
        }
        says(vouching(3, &consent, true));
        kit.installer
            .confirm_install(&preview.preview_id, &consent)
            .await
            .expect("three-way agreement");
        assert_eq!(kit.record("acme.board").channel(), InstallChannel::Official);
    }

    #[tokio::test]
    async fn install_fingerprint_changes_need_new_consent_for_code_extensions() {
        let kit = Kit::new().await;
        let code_dir = kit.package(
            "board",
            &code_manifest_json("acme.board"),
            &[
                ("dist/index.js", b"x".as_slice()),
                ("README.md", b"one".as_slice()),
            ],
        );
        let code_spec = kit.serve(&code_dir);
        kit.install(code_spec.clone()).await;
        fs::write(code_dir.join("README.md"), b"two").expect("readme");
        let preview = kit.preview(code_spec).await;
        assert_ne!(
            preview.preview.consent_sha256,
            kit.record("acme.board").consent_sha256
        );
        assert!(preview.preview.grant_changes.is_none());
        assert!(preview
            .preview
            .notes
            .iter()
            .any(|note| note.contains("code changed")));

        let plain_dir = kit.package(
            "notes",
            &minimal_manifest_json("acme.notes"),
            &[("README.md", b"one".as_slice())],
        );
        let plain_spec = kit.serve(&plain_dir);
        kit.install(plain_spec.clone()).await;
        fs::write(plain_dir.join("README.md"), b"two").expect("readme");
        let preview = kit.preview(plain_spec).await;
        assert_eq!(
            preview.preview.consent_sha256,
            kit.record("acme.notes").consent_sha256
        );
    }

    #[tokio::test]
    async fn install_list_item_shows_the_switch_target() {
        let kit = Kit::new().await;
        let dir = code(&kit, "board", "acme.board");
        let spec = kit.serve(&dir);
        kit.install(spec).await;
        let board = instance("acme.board");
        let lease = transition::acquire(&kit.ctx, &board, SwitchOp::Update)
            .await
            .expect("an update in progress");
        transition::set_switch_target(&kit.ctx, &lease, "1.1.0".to_owned());
        let row = view::list_item(&kit.ctx, &board).await.expect("row");
        assert_eq!(row.status, ExtensionStatus::Switching);
        assert_eq!(row.switching_to.as_deref(), Some("1.1.0"));
        drop(lease);
        let row = view::list_item(&kit.ctx, &board).await.expect("row");
        assert_eq!(row.switching_to, None);
    }
}
