//! Local development links (extensions plan §9.3, §3.2 "本地开发链接用单独的
//! 命名空间", §3.3 "本地开发"; §11.4.1 `DevLinkReload`). Stream I0.
//!
//! A linked folder runs as `dev:<id>` with its own data, settings and
//! secrets. Links live in memory only ([`DevLinks`]): they do not survive a
//! restart, are not checked for updates and are not backed up.
//!
//! - [`link`]: inspects the folder (a valid package); without consent, or
//!   when the consent sent is not the folder's grant fingerprint
//!   (`codeg_extension::grants::grants_sha256`: code changes need no new
//!   consent, grant changes do), answers `ConsentRequired`. With it: refuses
//!   an id pending cleanup; takes switch ownership of `dev:<id>`; pauses an
//!   enabled installed copy of the id (its `PauseForDevLink` stop intent is
//!   written first, then it is drained); bumps the link generation; runs
//!   the activation entry point. The coordinator starts R1's folder watcher
//!   when it starts a `Revision::Dev` activation.
//! - [`queue_reload`] / [`run_reload_worker`] / [`handle_reload`]: R1's
//!   watcher only sends requests. Each is handled under switch ownership of
//!   `dev:<id>`: a request for another link generation is dropped; changed
//!   grants drain the activation and wait for the user's confirmation
//!   (`consent_required` on the row); otherwise the old activation is
//!   drained and a new one started with a fresh token.
//! - [`unlink`]: takes ownership over, drains `dev:<id>`, forgets the link,
//!   resumes the paused installed copy (clears its intent, activates it).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use codeg_extension::api::logging::LogLevel;
use codeg_extension::cli_wire::{DevLinkResponse, DevUnlinkResponse, ExtensionPreview, SourceView};
use codeg_extension::grants::{diff_grants, grants_sha256, GrantDiff, GrantSet};
use codeg_extension::ids::{ActivationRef, ConsentSha256, ExtensionId, InstanceId, LinkGeneration};
use codeg_extension::install::{now_ms, DevLinkRecord, SettingsBinding, SourceError, StopIntent};
use codeg_extension::manifest::{load_linked_folder, HostCompat, Manifest, PackageRules};
use codeg_extension::runtime::{DevLinkReloadRequest, RevokeReason, SwitchEnd};
use tokio::sync::mpsc;

use super::eligibility;
use super::store;
use super::transition::{self, hold, ActivationCause, ActivationResult, SwitchOp};
use super::{ExtensionsCtx, InstallError};

/// One development link.
#[derive(Debug, Clone, PartialEq)]
pub struct DevLinkState {
    /// The link (generation, confirmed grants, paused copy, settings).
    pub record: DevLinkRecord,
    /// The grants changed in a reload; stopped until the user confirms.
    pub consent_required: bool,
    /// When it last reloaded (ms since the epoch).
    pub reloaded_at_ms: Option<u64>,
    /// The "answer permissions automatically" switch of `dev:<id>`.
    pub auto_answer_permissions: bool,
    /// The web sites `dev:<id>` may open without asking (`ui/openUrl`), as
    /// `InstallRecord::open_url_origins` for an installed extension; kept in
    /// memory with the link.
    pub open_url_origins: BTreeSet<String>,
    /// The user's choice whether the pages of `dev:<id>` stay mounted, as
    /// `InstallRecord::keep_pages_alive`; kept in memory with the link.
    pub keep_pages_alive: Option<bool>,
}

/// Every development link, by extension id.
#[derive(Debug, Default)]
pub struct DevLinks {
    /// The links.
    pub links: Mutex<BTreeMap<ExtensionId, DevLinkState>>,
    /// The last link generation handed out (generations never repeat in a
    /// process, across ids).
    pub last_generation: AtomicU64,
    /// One link or unlink of an id at a time, from placing (or removing)
    /// the link through pausing (or resuming) the installed copy.
    pub ops: Mutex<BTreeMap<ExtensionId, Arc<tokio::sync::Mutex<()>>>>,
}

/// The lock that orders the links and unlinks of `id`.
fn op_lock(ctx: &Arc<ExtensionsCtx>, id: &ExtensionId) -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(hold(&ctx.dev_links.ops).entry(id.clone()).or_default())
}

/// Reload requests from R1's watcher, waiting for the worker.
#[derive(Debug)]
pub struct ReloadQueue {
    /// Where [`queue_reload`] puts requests.
    pub sender: mpsc::UnboundedSender<DevLinkReloadRequest>,
    /// Taken by [`run_reload_worker`] when it starts.
    pub receiver: Mutex<Option<mpsc::UnboundedReceiver<DevLinkReloadRequest>>>,
}

impl Default for ReloadQueue {
    fn default() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self {
            sender,
            receiver: Mutex::new(Some(receiver)),
        }
    }
}

/// What a reload did.
#[derive(Debug, Clone, PartialEq)]
pub enum ReloadOutcome {
    /// Restarted with a new activation.
    Restarted {
        /// The new activation.
        activation: ActivationRef,
    },
    /// The request was for another link generation (re-linked or
    /// unlinked); dropped.
    Stale,
    /// The grants changed: drained, waiting for the user to confirm.
    ConsentRequired {
        /// What changed.
        changes: GrantDiff,
    },
    /// The folder is no longer a valid package, or the start failed:
    /// drained and stopped.
    Stopped {
        /// Why.
        message: String,
    },
}

/// The current links.
pub fn records(ctx: &Arc<ExtensionsCtx>) -> Vec<DevLinkRecord> {
    hold(&ctx.dev_links.links)
        .values()
        .map(|state| state.record.clone())
        .collect()
}

/// The link of `id`, if there is one.
pub(super) fn link_record(ctx: &Arc<ExtensionsCtx>, id: &ExtensionId) -> Option<DevLinkRecord> {
    hold(&ctx.dev_links.links)
        .get(id)
        .map(|state| state.record.clone())
}

/// Every link with its in-memory state, by id.
pub(super) fn link_states(ctx: &Arc<ExtensionsCtx>) -> Vec<DevLinkState> {
    hold(&ctx.dev_links.links).values().cloned().collect()
}

/// The link of `id` with its in-memory state.
pub(super) fn link_state(ctx: &Arc<ExtensionsCtx>, id: &ExtensionId) -> Option<DevLinkState> {
    hold(&ctx.dev_links.links).get(id).cloned()
}

/// Whether the link of `id` exists and may be activated (its grants were
/// not changed since the user confirmed them).
pub(super) fn may_run(ctx: &Arc<ExtensionsCtx>, id: &ExtensionId) -> bool {
    hold(&ctx.dev_links.links)
        .get(id)
        .is_some_and(|state| !state.consent_required)
}

/// Sets the auto-answer switch of the link of `id`; `false` when there is
/// none.
pub(super) fn set_auto_answer(ctx: &Arc<ExtensionsCtx>, id: &ExtensionId, enabled: bool) -> bool {
    match hold(&ctx.dev_links.links).get_mut(id) {
        Some(state) => {
            state.auto_answer_permissions = enabled;
            true
        }
        None => false,
    }
}

/// Sets the user's choice whether the pages of the link of `id` stay
/// mounted; `false` when there is no link.
pub(super) fn set_keep_pages_alive(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    enabled: bool,
) -> bool {
    match hold(&ctx.dev_links.links).get_mut(id) {
        Some(state) => {
            state.keep_pages_alive = Some(enabled);
            true
        }
        None => false,
    }
}

/// The web sites the link of `id` may open without asking; `None` when there
/// is no link.
pub(super) fn open_url_origins(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
) -> Option<BTreeSet<String>> {
    hold(&ctx.dev_links.links)
        .get(id)
        .map(|state| state.open_url_origins.clone())
}

/// Adds (`allowed`) or removes `origin` among the web sites the link of `id`
/// may open without asking; the new set, or `None` when there is no link.
pub(super) fn set_open_url_origin(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    origin: String,
    allowed: bool,
) -> Option<BTreeSet<String>> {
    let mut links = hold(&ctx.dev_links.links);
    let state = links.get_mut(id)?;
    if allowed {
        state.open_url_origins.insert(origin);
    } else {
        state.open_url_origins.remove(&origin);
    }
    Some(state.open_url_origins.clone())
}

/// Puts `record` in place of any link of its id (keeping the auto-answer
/// switch, the allowed web sites and the choice whether pages stay mounted
/// of the one it replaces).
fn insert_link(ctx: &Arc<ExtensionsCtx>, record: DevLinkRecord) {
    let mut links = hold(&ctx.dev_links.links);
    let previous = links.get(&record.id);
    let auto_answer_permissions = previous.is_none_or(|previous| previous.auto_answer_permissions);
    let open_url_origins = previous
        .map(|previous| previous.open_url_origins.clone())
        .unwrap_or_default();
    let keep_pages_alive = previous.and_then(|previous| previous.keep_pages_alive);
    links.insert(
        record.id.clone(),
        DevLinkState {
            record,
            consent_required: false,
            reloaded_at_ms: None,
            auto_answer_permissions,
            open_url_origins,
            keep_pages_alive,
        },
    );
}

#[cfg(test)]
fn remove_link(ctx: &Arc<ExtensionsCtx>, id: &ExtensionId) -> Option<DevLinkState> {
    hold(&ctx.dev_links.links).remove(id)
}

/// Whether the link of `id` is still the one of `generation`.
fn is_generation(ctx: &Arc<ExtensionsCtx>, id: &ExtensionId, generation: LinkGeneration) -> bool {
    hold(&ctx.dev_links.links)
        .get(id)
        .is_some_and(|state| state.record.generation == generation)
}

/// Marks the link of `id` (still of `generation`) as waiting for the user
/// to confirm its changed grants.
fn require_consent(ctx: &Arc<ExtensionsCtx>, id: &ExtensionId, generation: LinkGeneration) {
    if let Some(state) = hold(&ctx.dev_links.links)
        .get_mut(id)
        .filter(|state| state.record.generation == generation)
    {
        state.consent_required = true;
    }
}

fn mark_reloaded(ctx: &Arc<ExtensionsCtx>, id: &ExtensionId) {
    if let Some(state) = hold(&ctx.dev_links.links).get_mut(id) {
        state.reloaded_at_ms = Some(now_ms());
    }
}

/// Reads and checks the folder as a package: its manifest, and every file
/// the manifest names (no size limits). The folder is neither walked nor
/// hashed (`load_linked_folder`): a link records no content hash, and its
/// folder holds `node_modules`, `.git` and links out of it (a workspace's
/// packages) that are read on every reload otherwise. Blocking.
pub fn inspect_folder(host: &HostCompat, path: &Path) -> Result<Manifest, InstallError> {
    load_linked_folder(path, host, &PackageRules::self_installed())
        .map(|loaded| loaded.manifest)
        .map_err(|error| InstallError::from(SourceError::Manifest(error)))
}

/// What the user is asked to trust when linking `folder`.
fn dev_preview(
    manifest: &Manifest,
    folder: &Path,
    grants: &GrantSet,
    fingerprint: ConsentSha256,
    confirmed: Option<&GrantSet>,
    pauses_installed: bool,
) -> ExtensionPreview {
    let mut notes = vec![
        "A linked folder runs its code as it changes; only changed grants ask again.".to_owned(),
    ];
    if pauses_installed {
        notes.push(format!(
            "The installed copy of {} is paused while the link is in place.",
            manifest.id
        ));
    }
    ExtensionPreview {
        id: manifest.id.clone(),
        version: manifest.version.to_string(),
        title: manifest.title.clone(),
        description: manifest.description.clone(),
        source: SourceView {
            kind: "dev".to_owned(),
            spec: folder.display().to_string(),
            resolved: None,
            index: None,
            official: false,
        },
        runs_code: grants.is_code(),
        grants: grants.clone(),
        high_impact: grants.high_impact().into_iter().collect(),
        content_sha256: None,
        consent_sha256: fingerprint,
        existing: None,
        grant_changes: confirmed
            .map(|old| diff_grants(old, grants))
            .filter(|changes: &GrantDiff| !changes.is_empty()),
        notes,
    }
}

/// See `ExtensionInstaller::dev_link`.
pub async fn link(
    ctx: &Arc<ExtensionsCtx>,
    path: &Path,
    consent: Option<&ConsentSha256>,
) -> Result<DevLinkResponse, InstallError> {
    let folder = checked_folder(path)?;
    let host = ctx.host.clone();
    let inspected = folder.clone();
    let manifest = store::off_thread(move || inspect_folder(&host, &inspected)).await?;
    let id = manifest.id.clone();
    let grants = manifest.grants();
    let fingerprint = grants_sha256(&grants);
    let installed = store::load_records(ctx).await?.get(&id).cloned();
    let installed_runs = installed
        .as_ref()
        .is_some_and(|record| record.enabled && record.stop_intent.is_none());
    if consent != Some(&fingerprint) {
        let confirmed = link_record(ctx, &id).and_then(|link| link.confirmed_grants);
        return Ok(DevLinkResponse::ConsentRequired {
            preview: dev_preview(
                &manifest,
                &folder,
                &grants,
                fingerprint,
                confirmed.as_ref(),
                installed_runs,
            ),
        });
    }

    let instance = InstanceId::dev(id.clone());
    let lease = transition::acquire(ctx, &instance, SwitchOp::DevLink).await?;
    let op = op_lock(ctx, &id);
    let ordered = op.lock().await;
    if link_record(ctx, &id).is_some() {
        // Linked again: the earlier link's activation goes.
        transition::drain_logged(ctx, &lease, RevokeReason::Reloaded).await;
    }
    let generation = LinkGeneration::new(
        ctx.dev_links
            .last_generation
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1),
    );

    // A link keeps the settings of the links before it: the newest snapshot
    // of `dev:<id>`, read under the lock settings writes commit under.
    let settings = latest_dev_settings(ctx, &instance).await?;
    // The link is in place before the installed copy is looked at: from
    // here on every activation of the installed copy is refused
    // (eligibility), and taking its switch over below revokes one that is
    // in flight, so the two never run together.
    insert_link(
        ctx,
        DevLinkRecord {
            id: id.clone(),
            path: folder,
            generation,
            confirmed_grants: Some(grants),
            paused_installed: false,
            settings,
            linked_at_ms: now_ms(),
        },
    );
    let paused_installed = match pause_installed(ctx, &id, generation).await {
        Ok(paused) => paused,
        Err(error) => {
            remove_link_of(ctx, &id, generation);
            drop(ordered);
            transition::announce(ctx, Some(&instance));
            return Err(error);
        }
    };
    set_paused_installed(ctx, &id, generation, paused_installed);
    // An unlink waiting for this link sees it complete (link and pause),
    // and undoes both.
    drop(ordered);
    transition::set_blocked(ctx, &instance, None);
    transition::announce(ctx, Some(&instance));
    let activation = match transition::activate(ctx, &lease, ActivationCause::DevLink).await {
        Ok(ActivationResult::Activated(outcome)) => Some(outcome.activation.activation),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::dev_link",
                %instance,
                "[extensions] linked, but not running: {error}"
            );
            None
        }
    };
    drop(lease);
    Ok(DevLinkResponse::Linked {
        runtime: ctx.lifecycle.runtime_state(&instance),
        instance,
        generation,
        activation,
        paused_installed,
    })
}

/// The newest settings snapshot of a link instance, under
/// `extensions.lock`.
async fn latest_dev_settings(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<Option<SettingsBinding>, InstallError> {
    let guard = Arc::new(store::lock(&ctx.layout, ctx.lock_wait).await?);
    let layout = ctx.layout.clone();
    let probe = instance.clone();
    store::locked(&guard, move || {
        let Some(generation) = store::latest_settings_generation(&layout, &probe)? else {
            return Ok(None);
        };
        Ok(
            store::load_settings_snapshot(&layout, &probe, generation)?.map(|snapshot| {
                SettingsBinding {
                    generation,
                    schema_version: snapshot.schema_version,
                }
            }),
        )
    })
    .await
}

/// Pauses the installed copy of `id` for the link of `generation` (already
/// in place): takes the installed copy's switch over (an install, enable or
/// update in flight gives up without publishing), writes the
/// `PauseForDevLink` intent when it is enabled and has no stop pending (the
/// intent first), then drains what runs. `Ok(true)` when it was paused.
/// Done whenever the link was placed, even when an unlink took the link's
/// switch over meanwhile: it runs under the id's link/unlink order, so that
/// unlink (if it goes on) sees the pause and undoes it, and the link never
/// stays without its pause.
async fn pause_installed(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    generation: LinkGeneration,
) -> Result<bool, InstallError> {
    let installed = InstanceId::installed(id.clone());
    let pause = transition::take_over(ctx, &installed, SwitchOp::DevLink);
    let record = store::load_records(ctx).await?.get(id).cloned();
    let paused = match &record {
        Some(record) if record.enabled && record.stop_intent.is_none() => {
            transition::write_stop_intent(
                ctx,
                id,
                StopIntent::PauseForDevLink {
                    link: generation,
                    requested_at_ms: now_ms(),
                },
            )
            .await?;
            true
        }
        Some(record) => matches!(record.stop_intent, Some(StopIntent::PauseForDevLink { .. })),
        None => false,
    };
    if paused || transition::current_activation(ctx, &installed).is_some() {
        transition::drain_logged(ctx, &pause, RevokeReason::Paused).await;
    }
    drop(pause);
    Ok(paused)
}

/// Notes on the link of `id` (still of `generation`) whether it paused the
/// installed copy.
fn set_paused_installed(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    generation: LinkGeneration,
    paused: bool,
) {
    if let Some(state) = hold(&ctx.dev_links.links)
        .get_mut(id)
        .filter(|state| state.record.generation == generation)
    {
        state.record.paused_installed = paused;
    }
}

/// Removes the link of `id` only while it is still the one of `generation`.
fn remove_link_of(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    generation: LinkGeneration,
) -> Option<DevLinkState> {
    let mut links = hold(&ctx.dev_links.links);
    if links
        .get(id)
        .is_some_and(|state| state.record.generation == generation)
    {
        links.remove(id)
    } else {
        None
    }
}

/// See `ExtensionInstaller::dev_unlink`.
pub async fn unlink(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
) -> Result<DevUnlinkResponse, InstallError> {
    let instance = InstanceId::dev(id.clone());
    if link_record(ctx, id).is_none() {
        return Ok(DevUnlinkResponse { unlinked: false });
    }
    let lease = transition::take_over(ctx, &instance, SwitchOp::DevUnlink);
    // After a link in progress has placed its link and paused the
    // installed copy (its activation gives up: the switch was taken over).
    let ordered = op_lock(ctx, id).lock_owned().await;
    // Another unlink took the switch over meanwhile: it removes the link
    // (this one must not remove a link placed after that). Checked against
    // the switch table under the id's order, not only the token: the table
    // names the newer owner from the moment it took over.
    if !transition::still_owns(ctx, &lease) {
        return Ok(DevUnlinkResponse { unlinked: true });
    }
    let Some(link) = link_record(ctx, id) else {
        return Ok(DevUnlinkResponse { unlinked: false });
    };
    transition::drain_logged(ctx, &lease, RevokeReason::Unlinked).await;
    // From here on in a task of its own, which owns the id's operation lock
    // and the lease: a dropped request neither stops the link's removal, its
    // timeline cleanup and the installed copy's resumption half-way nor
    // releases the lock before they are done (as an uninstall's finish).
    let owner = Arc::clone(ctx);
    let id = id.clone();
    let generation = link.generation;
    let task = tokio::spawn(async move {
        let ctx = &owner;
        // Only the link this unlink found.
        let removed = remove_link_of(ctx, &id, generation).map(|state| state.record.generation);
        // The link's conversation timeline items go with it (plan §8.5),
        // while the id's operation lock keeps a new link from writing any
        // meanwhile.
        let timeline = if removed.is_some() {
            transition::remove_timeline_items(ctx, &instance).await
        } else {
            Vec::new()
        };
        drop(lease);
        transition::announce_timeline_items(ctx, &timeline);
        transition::set_blocked(ctx, &instance, None);
        transition::announce(ctx, Some(&instance));
        // The installed copy runs again if it should: paused by this link,
        // or installed or enabled while the link was in place.
        resume_installed(ctx, &id, removed).await;
        drop(ordered);
    });
    task.await.map_err(|error| InstallError::Storage {
        message: format!("the unlink did not finish: {error}"),
    })?;
    Ok(DevUnlinkResponse { unlinked: true })
}

/// The installed copy once the link of generation `unlinked` is gone: the
/// pause that link (or an earlier link it replaced) wrote is cleared (a
/// pause of a newer link is left to that link), and the copy is activated again through the
/// eligibility check when it should run (that check also refuses while any
/// link of the id is in place).
async fn resume_installed(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    unlinked: Option<LinkGeneration>,
) {
    let installed = InstanceId::installed(id.clone());
    let cleared = store::modify_record(ctx, id, move |record| {
        // Generations only grow: a pause of this link, or of an earlier
        // link of the id it replaced, is cleared; one a newer link wrote
        // (made while this unlink ran) stays.
        let ours = matches!(
            (record.stop_intent.as_ref(), unlinked),
            (Some(StopIntent::PauseForDevLink { link, .. }), Some(unlinked)) if *link <= unlinked
        );
        if ours {
            record.stop_intent = None;
        }
        Ok(())
    })
    .await;
    let record = match cleared {
        Ok(record) => record,
        Err(InstallError::NotFound { .. }) => return,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::dev_link",
                %id,
                "[extensions] the installed copy stays paused: {error}"
            );
            return;
        }
    };
    transition::announce(ctx, Some(&installed));
    if !record.enabled
        || record.stop_intent.is_some()
        || transition::current_activation(ctx, &installed).is_some()
    {
        return;
    }
    let started = match transition::acquire(ctx, &installed, SwitchOp::Enable).await {
        Ok(lease) => transition::activate(ctx, &lease, ActivationCause::Enable)
            .await
            .map(|_| ()),
        Err(error) => Err(error),
    };
    if let Err(error) = started {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::dev_link",
            %id,
            "[extensions] the installed copy did not start again: {error}"
        );
    }
}

/// Queues a reload request (the `DevLinkReload` implementation).
/// Synchronous, never blocks; bursts may be coalesced by the worker.
pub fn queue_reload(ctx: &Arc<ExtensionsCtx>, request: DevLinkReloadRequest) {
    // A closed queue means the worker is gone (shutdown): nothing to do.
    let _ = ctx.reloads.sender.send(request);
}

/// Handles queued reloads one at a time until `ctx.shutdown` fires.
/// Spawned by `transition::startup`.
///
/// A burst is coalesced: of the requests waiting together, the last one of
/// each extension is handled.
pub async fn run_reload_worker(ctx: Arc<ExtensionsCtx>) {
    let receiver = hold(&ctx.reloads.receiver).take();
    let Some(mut receiver) = receiver else {
        return;
    };
    loop {
        let first = tokio::select! {
            _ = ctx.shutdown.cancelled() => return,
            request = receiver.recv() => match request {
                Some(request) => request,
                None => return,
            },
        };
        let mut batch: BTreeMap<ExtensionId, DevLinkReloadRequest> = BTreeMap::new();
        batch.insert(first.extension.clone(), first);
        while let Ok(more) = receiver.try_recv() {
            batch.insert(more.extension.clone(), more);
        }
        for request in batch.into_values() {
            if ctx.shutdown.is_cancelled() {
                return;
            }
            let extension = request.extension.clone();
            match handle_reload(&ctx, request).await {
                Ok(outcome) => tracing::debug!(
                    target: "codeg_lib::harness::extensions::dev_link",
                    %extension,
                    "[extensions] reload: {outcome:?}"
                ),
                Err(error) => tracing::warn!(
                    target: "codeg_lib::harness::extensions::dev_link",
                    %extension,
                    "[extensions] reload failed: {error}"
                ),
            }
        }
    }
}

/// One reload, under switch ownership of `dev:<extension>`.
pub async fn handle_reload(
    ctx: &Arc<ExtensionsCtx>,
    request: DevLinkReloadRequest,
) -> Result<ReloadOutcome, InstallError> {
    let id = request.extension.clone();
    let instance = InstanceId::dev(id.clone());
    if !is_generation(ctx, &id, request.generation) {
        return Ok(ReloadOutcome::Stale);
    }
    let lease = transition::acquire(ctx, &instance, SwitchOp::DevReload).await?;
    // Checked again under ownership: an unlink or a new link in between
    // makes this request stale.
    let Some(link) = link_record(ctx, &id).filter(|link| link.generation == request.generation)
    else {
        return Ok(ReloadOutcome::Stale);
    };
    let host = ctx.host.clone();
    let folder = link.path.clone();
    let inspected = store::off_thread(move || inspect_folder(&host, &folder)).await;
    // The folder was read off the async threads: an unlink (or an unlink
    // and a new link) may have happened meanwhile. Nothing of a link that is
    // no longer this request's is touched.
    if !lease.token.is_valid() || !is_generation(ctx, &id, request.generation) {
        return Ok(ReloadOutcome::Stale);
    }
    let stopped = |message: String| ReloadOutcome::Stopped { message };
    // Why the link stays stopped goes into its log too (E2E-A L1): `dev`
    // follows that log, and the runtime only saw a reload's stop.
    let tell = |message: &str| ctx.lifecycle.host_log(&instance, LogLevel::Warn, message);
    let manifest = match inspected {
        Ok(manifest) if manifest.id == id => manifest,
        Ok(manifest) => {
            // The reload failed: the drain settled the switch as failed, so
            // a hook chain that waited for the new start applies the
            // extension's `onError` (E2Efix5).
            transition::drain_logged(ctx, &lease, RevokeReason::Reloaded).await;
            let message = format!("the linked folder now holds {}, not {id}", manifest.id);
            tell(&format!("stopped: {message}"));
            transition::announce(ctx, Some(&instance));
            return Ok(stopped(message));
        }
        Err(error) => {
            transition::drain_logged(ctx, &lease, RevokeReason::Reloaded).await;
            let message = error.to_string();
            tell(&format!(
                "stopped: the linked folder cannot be loaded: {message}"
            ));
            transition::announce(ctx, Some(&instance));
            return Ok(stopped(message));
        }
    };
    let grants = manifest.grants();
    if let Some(changes) = eligibility::dev_grant_change(link.confirmed_grants.as_ref(), &grants) {
        transition::drain_logged(ctx, &lease, RevokeReason::Reloaded).await;
        // Waiting for the user's confirmation, like a refused eligibility
        // check: not a failure (E2Efix5).
        transition::settle_switch(&lease, SwitchEnd::Done);
        require_consent(ctx, &id, request.generation);
        tell(&format!(
            "stopped: the grants in the manifest changed; run `codeg-cli extension dev {}` again to confirm them",
            link.path.display()
        ));
        transition::announce(ctx, Some(&instance));
        return Ok(ReloadOutcome::ConsentRequired { changes });
    }
    transition::drain_logged(ctx, &lease, RevokeReason::Reloaded).await;
    if !lease.token.is_valid() {
        return Ok(ReloadOutcome::Stale);
    }
    let outcome = match transition::activate(ctx, &lease, ActivationCause::DevReload).await {
        Ok(ActivationResult::Activated(outcome)) => {
            mark_reloaded(ctx, &id);
            ReloadOutcome::Restarted {
                activation: outcome.activation,
            }
        }
        Ok(ActivationResult::Blocked(reason)) => stopped(format!("{reason:?}")),
        Ok(ActivationResult::Superseded) => ReloadOutcome::Stale,
        Err(error) => stopped(error.to_string()),
    };
    drop(lease);
    Ok(outcome)
}

/// The folder of a link, absolute and canonical; refuses a relative path
/// or one that is not a directory ([`InstallError::InvalidRequest`]).
pub fn checked_folder(path: &Path) -> Result<PathBuf, InstallError> {
    if !path.is_absolute() {
        return Err(InstallError::InvalidRequest {
            message: format!("{} is not an absolute path", path.display()),
        });
    }
    let folder = std::fs::canonicalize(path).map_err(|error| InstallError::InvalidRequest {
        message: format!("{} cannot be used: {error}", path.display()),
    })?;
    if !folder.is_dir() {
        return Err(InstallError::InvalidRequest {
            message: format!("{} is not a directory", path.display()),
        });
    }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use codeg_extension::runtime::RevokeReason;
    use codeg_extension::settings::{SecretValue, SettingKey};
    use codeg_extension::testing::install::{code_manifest_json, write_package};
    use serde_json::json;

    use super::super::transition::test_kit::{id, instance, with_settings, Kit};
    use super::super::transition::{self, SwitchOp};
    use super::*;

    fn folder(kit: &Kit, manifest: &serde_json::Value) -> PathBuf {
        kit.package(
            "board",
            manifest,
            &[("dist/index.js", b"process.stdin.resume();\n".as_slice())],
        )
    }

    async fn consent_for(kit: &Kit, dir: &Path) -> ConsentSha256 {
        match link(&kit.ctx, dir, None).await.expect("preview") {
            DevLinkResponse::ConsentRequired { preview } => preview.consent_sha256,
            other => panic!("consent first: {other:?}"),
        }
    }

    /// Links `dir` with the consent it asks for; the link generation.
    async fn linked(kit: &Kit, dir: &Path) -> LinkGeneration {
        let consent = consent_for(kit, dir).await;
        match link(&kit.ctx, dir, Some(&consent)).await.expect("link") {
            DevLinkResponse::Linked { generation, .. } => generation,
            other => panic!("linked: {other:?}"),
        }
    }

    fn reload(generation: LinkGeneration) -> DevLinkReloadRequest {
        DevLinkReloadRequest {
            extension: id("acme.board"),
            generation,
            changed: Vec::new(),
        }
    }

    #[tokio::test]
    async fn dev_link_first_link_needs_consent() {
        let kit = Kit::new().await;
        let dir = folder(&kit, &code_manifest_json("acme.board"));
        let manifest = store::read_manifest(&dir).expect("manifest");
        let preview = match link(&kit.ctx, &dir, None).await.expect("preview") {
            DevLinkResponse::ConsentRequired { preview } => preview,
            other => panic!("consent first: {other:?}"),
        };
        assert_eq!(preview.consent_sha256, grants_sha256(&manifest.grants()));
        assert!(preview.content_sha256.is_none());
        assert!(records(&kit.ctx).is_empty(), "nothing linked yet");
        match link(&kit.ctx, &dir, Some(&preview.consent_sha256))
            .await
            .expect("link")
        {
            DevLinkResponse::Linked {
                instance: linked_instance,
                generation,
                ..
            } => {
                assert_eq!(linked_instance, instance("dev:acme.board"));
                assert_eq!(generation, LinkGeneration::new(1));
            }
            other => panic!("linked: {other:?}"),
        }
        assert_eq!(kit.starts("dev:acme.board"), 1);
    }

    #[tokio::test]
    async fn dev_link_hot_reload_restarts_without_new_consent() {
        let kit = Kit::new().await;
        let dir = folder(&kit, &code_manifest_json("acme.board"));
        let generation = linked(&kit, &dir).await;
        let dev = instance("dev:acme.board");
        assert_eq!(kit.installer.keep_pages_alive(&dev), None);
        kit.installer
            .set_keep_pages_alive(&dev, true)
            .await
            .expect("keep pages");
        fs::write(dir.join("dist/index.js"), b"console.log('changed');\n").expect("code");
        let outcome = handle_reload(&kit.ctx, reload(generation))
            .await
            .expect("reload");
        assert!(
            matches!(outcome, ReloadOutcome::Restarted { .. }),
            "{outcome:?}"
        );
        assert_eq!(kit.starts("dev:acme.board"), 2);
        // The user's choice stays through a reload and a new link of the id.
        assert_eq!(kit.installer.keep_pages_alive(&dev), Some(true));
        linked(&kit, &dir).await;
        assert_eq!(kit.installer.keep_pages_alive(&dev), Some(true));
        assert!(kit
            .revokes("dev:acme.board")
            .iter()
            .any(|(_, reason)| *reason == RevokeReason::Reloaded));
    }

    #[tokio::test]
    async fn dev_link_grant_change_on_reload_needs_confirmation() {
        let kit = Kit::new().await;
        let dir = folder(&kit, &code_manifest_json("acme.board"));
        let generation = linked(&kit, &dir).await;
        let mut changed = code_manifest_json("acme.board");
        changed["capabilities"] = json!(["notify"]);
        write_package(&dir, &changed, &[]).expect("grant change");
        let outcome = handle_reload(&kit.ctx, reload(generation))
            .await
            .expect("reload");
        assert!(
            matches!(outcome, ReloadOutcome::ConsentRequired { .. }),
            "{outcome:?}"
        );
        assert_eq!(kit.starts("dev:acme.board"), 1, "drained, not restarted");
        let row = kit
            .installer
            .list()
            .await
            .expect("list")
            .into_iter()
            .find(|row| row.instance == instance("dev:acme.board"))
            .expect("row");
        assert!(row.dev.expect("dev").consent_required);
        linked(&kit, &dir).await;
        assert_eq!(kit.starts("dev:acme.board"), 2, "confirmed and started");
    }

    #[tokio::test]
    async fn dev_link_stop_reasons_reach_the_instance_log() {
        // E2E-A L1: `extension dev` follows the instance's log; a reload
        // that leaves the link stopped says why there, not only in the
        // list's status.
        let kit = Kit::new().await;
        let dir = folder(&kit, &code_manifest_json("acme.board"));
        let generation = linked(&kit, &dir).await;
        let mut changed = code_manifest_json("acme.board");
        changed["capabilities"] = json!(["notify"]);
        write_package(&dir, &changed, &[]).expect("grant change");
        handle_reload(&kit.ctx, reload(generation))
            .await
            .expect("reload");
        let logged = kit.fake().host_logs();
        assert_eq!(logged.len(), 1, "{logged:?}");
        let (logged_instance, level, message) = &logged[0];
        assert_eq!(*logged_instance, instance("dev:acme.board"));
        assert_eq!(*level, LogLevel::Warn);
        assert!(message.contains("grants"), "{message}");
        assert!(message.contains("codeg-cli extension dev"), "{message}");

        // Confirmed again, then the folder stops being a package.
        let generation = linked(&kit, &dir).await;
        fs::write(dir.join("codeg-extension.json"), b"{ not json").expect("break");
        let outcome = handle_reload(&kit.ctx, reload(generation))
            .await
            .expect("reload");
        assert!(
            matches!(outcome, ReloadOutcome::Stopped { .. }),
            "{outcome:?}"
        );
        let logged = kit.fake().host_logs();
        assert_eq!(logged.len(), 2, "{logged:?}");
        assert!(logged[1].2.starts_with("stopped: "), "{:?}", logged[1]);
    }

    #[tokio::test]
    async fn dev_link_stale_generation_reload_is_dropped() {
        let kit = Kit::new().await;
        let dir = folder(&kit, &code_manifest_json("acme.board"));
        let first = linked(&kit, &dir).await;
        let second = linked(&kit, &dir).await;
        assert!(second > first);
        let starts = kit.starts("dev:acme.board");
        let outcome = handle_reload(&kit.ctx, reload(first))
            .await
            .expect("reload");
        assert_eq!(outcome, ReloadOutcome::Stale);
        assert_eq!(kit.starts("dev:acme.board"), starts);
    }

    #[tokio::test]
    async fn dev_link_pauses_and_resumes_the_installed_copy() {
        let kit = Kit::new().await;
        kit.install_manifest(
            "installed",
            &code_manifest_json("acme.board"),
            &[("dist/index.js", b"x".as_slice())],
        )
        .await;
        let installed_starts = kit.starts("acme.board");
        let dir = folder(&kit, &code_manifest_json("acme.board"));
        linked(&kit, &dir).await;
        assert!(matches!(
            kit.record("acme.board").stop_intent,
            Some(StopIntent::PauseForDevLink { .. })
        ));
        assert!(kit
            .revokes("acme.board")
            .iter()
            .any(|(_, reason)| *reason == RevokeReason::Paused));
        assert!(matches!(
            kit.lifecycle.intents().last(),
            Some(Some(StopIntent::PauseForDevLink { .. }))
        ));
        let unlinked = unlink(&kit.ctx, &id("acme.board")).await.expect("unlink");
        assert!(unlinked.unlinked);
        assert_eq!(kit.record("acme.board").stop_intent, None);
        assert_eq!(
            kit.starts("acme.board"),
            installed_starts + 1,
            "running again"
        );
    }

    #[tokio::test]
    async fn dev_link_unlink_deletes_the_link_timeline_items() {
        let kit = Kit::new().await;
        let dir = folder(&kit, &code_manifest_json("acme.board"));
        linked(&kit, &dir).await;
        let conversation = super::super::transition::test_kit::seed_timeline_items(
            &kit.ctx.db,
            &["dev:acme.board", "acme.board"],
        )
        .await;
        let mut events = kit.events.subscribe();
        assert!(
            unlink(&kit.ctx, &id("acme.board"))
                .await
                .expect("unlink")
                .unlinked
        );
        assert_eq!(
            super::super::transition::test_kit::timeline_instances(&kit.ctx.db).await,
            ["acme.board"]
        );
        let seen = crate::harness::test_support::drain(&mut events);
        assert!(seen.iter().any(|(channel, payload)| {
            channel == codeg_extension::mounts::TIMELINE_CHANGED_EVENT
                && payload == &json!({ "conversationId": conversation.to_string() })
        }));
    }

    #[tokio::test]
    async fn dev_link_uses_its_own_namespace() {
        let kit = Kit::new().await;
        let settings = json!({ "version": 1, "fields": [
            { "key": "token", "type": "string", "secret": true, "title": { "en": "Token" } }
        ] });
        let dir = folder(
            &kit,
            &with_settings(code_manifest_json("acme.board"), settings),
        );
        linked(&kit, &dir).await;
        let dev = instance("dev:acme.board");
        let installed = instance("acme.board");
        assert_ne!(
            kit.layout().data_dir(&dev),
            kit.layout().data_dir(&installed)
        );
        assert!(kit.layout().data_dir(&dev).ends_with("data/dev/acme.board"));
        assert!(kit
            .layout()
            .settings_dir(&dev)
            .ends_with("settings/dev/acme.board"));
        let access = kit.installer.settings_access();
        let view = access.view(&dev).await.expect("view");
        access
            .write_secret(
                &dev,
                &view.target,
                &SettingKey::new("token").expect("key"),
                Some(SecretValue::new("v")),
            )
            .await
            .expect("secret");
        let slots: Vec<String> = kit
            .secrets
            .values
            .lock()
            .expect("values")
            .keys()
            .cloned()
            .collect();
        assert_eq!(slots, ["codeg-ext-settings/dev:acme.board:token"]);
    }

    #[tokio::test]
    async fn dev_link_unlink_during_reload_never_restarts() {
        let kit = Kit::new().await;
        let dir = folder(&kit, &code_manifest_json("acme.board"));
        let generation = linked(&kit, &dir).await;
        let starts = kit.starts("dev:acme.board");
        // The unlink takes the switch over while the reload drains.
        kit.lifecycle
            .at_next_revoke(Box::new(|ctx: &Arc<ExtensionsCtx>| {
                let dev = InstanceId::dev(ctx_id());
                let lease = transition::take_over(ctx, &dev, SwitchOp::DevUnlink);
                remove_link(ctx, &ctx_id());
                drop(lease);
            }));
        let outcome = handle_reload(&kit.ctx, reload(generation))
            .await
            .expect("reload");
        assert_eq!(outcome, ReloadOutcome::Stale);
        assert_eq!(
            kit.starts("dev:acme.board"),
            starts,
            "nothing runs any more"
        );
        assert!(records(&kit.ctx).is_empty());
    }

    #[tokio::test]
    async fn dev_link_unlink_taken_over_while_waiting_removes_nothing() {
        let kit = Kit::new().await;
        let dir = folder(&kit, &code_manifest_json("acme.board"));
        let generation = linked(&kit, &dir).await;
        let ext = ctx_id();
        let dev = instance("dev:acme.board");
        let revokes = kit.revokes("dev:acme.board").len();
        // The id's link/unlink order is busy, so the unlink takes the switch
        // over and then waits for it.
        let op = op_lock(&kit.ctx, &ext);
        let held = op.lock().await;
        let ctx = Arc::clone(&kit.ctx);
        let interloper = {
            let dev = dev.clone();
            async move {
                while !hold(&ctx.switches.entries)
                    .get(&dev)
                    .is_some_and(|entry| entry.op == SwitchOp::DevUnlink)
                {
                    tokio::task::yield_now().await;
                }
                // A later unlink takes the switch over; the waiting one's
                // token has not been revoked yet (the window before the
                // revocation moved into the take-over's critical section).
                hold(&ctx.switches.entries).insert(
                    dev.clone(),
                    transition::SwitchEntry {
                        op: SwitchOp::DevUnlink,
                        token: codeg_extension::runtime::SwitchToken::new(dev),
                        serial: u64::MAX,
                        target: None,
                    },
                );
                drop(held);
            }
        };
        let (outcome, ()) = tokio::join!(unlink(&kit.ctx, &ext), interloper);
        assert!(outcome.expect("unlink").unlinked);
        assert_eq!(
            link_record(&kit.ctx, &ext).map(|link| link.generation),
            Some(generation),
            "the link is left to the unlink that took over"
        );
        assert_eq!(
            kit.revokes("dev:acme.board").len(),
            revokes,
            "nothing drained"
        );

        // The newer owner goes on as usual.
        hold(&kit.ctx.switches.entries).remove(&dev);
        assert!(unlink(&kit.ctx, &ext).await.expect("unlink").unlinked);
        assert!(link_record(&kit.ctx, &ext).is_none());
    }

    fn ctx_id() -> ExtensionId {
        id("acme.board")
    }

    #[tokio::test]
    async fn dev_link_relative_or_missing_folder_is_refused() {
        let kit = Kit::new().await;
        let relative = link(&kit.ctx, Path::new("relative/board"), None).await;
        assert!(matches!(relative, Err(InstallError::InvalidRequest { .. })));
        let missing = link(&kit.ctx, &kit.root.join("no-such-folder"), None).await;
        assert!(matches!(missing, Err(InstallError::InvalidRequest { .. })));
        let file = kit.root.join("file");
        fs::write(&file, b"x").expect("file");
        assert!(matches!(
            checked_folder(&file),
            Err(InstallError::InvalidRequest { .. })
        ));
    }
}
