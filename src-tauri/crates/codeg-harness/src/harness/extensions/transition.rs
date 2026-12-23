//! State switches (extensions plan §10.3 "运行期状态切换", step 4 and 7,
//! "回滚"; §11.4.1 `ExtensionLifecycle`, `SwitchToken`). Stream I0.
//!
//! - **Switch ownership** ([`SwitchTable`], [`acquire`], [`take_over`]):
//!   one state switch per instance at a time. The owner holds a
//!   [`SwitchLease`] carrying the `SwitchToken` it passes to
//!   `ExtensionLifecycle::start` / `run_migration`; the coordinator publishes
//!   an activation only while the token is valid. A stop (disable,
//!   uninstall, unlink) takes ownership over: the running
//!   owner's token is revoked, and that switch gives up at its next check
//!   (it never publishes, and rolls back only while it still owns the id).
//! - **The activation entry point** ([`activate`]): every activation goes
//!   through it (enable, startup, fresh install, update, restore, rollback,
//!   development link and reload, restart, repaired settings): the
//!   eligibility check, then the launch settings, then
//!   `ExtensionLifecycle::start` with the lease's token.
//! - **Stopping** ([`deactivate`], [`write_stop_intent`]): the stop intent is
//!   written (atomic record write under `extensions.lock`) before anything
//!   is drained; the in-memory invalidation (`revoke_and_drain` marks the
//!   activation invalid first) does not wait for the write.
//! - **The revision switch** ([`switch_revision`], step 7): drain the old
//!   activation, plan the settings (carry over, migrate, or "needs repair"),
//!   then one atomic record write switches revision and settings snapshot
//!   together, then the new revision is activated; on failure before the
//!   write, roll back to the old revision under the rollback conditions.
//! - Startup ([`startup`]) and shutdown ([`shutdown`]).
//!
//! Lock order inside a switch: ownership first, then `extensions.lock` for
//! each record write, released before any await on the coordinator.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

use codeg_extension::api::logging::LogLevel;
use codeg_extension::cli_wire::{InstallConfirmResponse, UninstallResponse};
use codeg_extension::contrib::{InstallsChanged, INSTALLS_CHANGED_EVENT};
use codeg_extension::gate::ExpectedActivation;
use codeg_extension::ids::{ActivationRef, ContentSha256, ExtensionId, InstanceId};
use codeg_extension::mounts::{TimelineChanged, TIMELINE_CHANGED_EVENT};
// CCR(K0b-rt-1): `ExtensionListItem` is in `codeg_extension::install::view`.
use codeg_extension::install::{
    now_ms, web_origin, CleanupReplay, ExtensionListItem, InstallRecord, InstallRecords,
    PreviousRevision, StopIntent,
};
use codeg_extension::runtime::{
    ActivationSpec, LaunchSettings, LifecycleError, Revision, RevokeOutcome, RevokeReason, RunMode,
    StartOutcome, SwitchEnd, SwitchToken,
};
use codeg_extension::settings::SettingsSnapshot;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryTrait};

use crate::db::entities::{extension_storage, extension_timeline_items};
use crate::web::event_bridge::emit_event;

use super::eligibility::{self, Eligibility, Ineligible};
use super::install::{self, ExpectedRecord, PendingPreview};
use super::store::{self, RecoveryReport};
use super::{dev_link, secrets_index, settings, view, ExtensionsCtx, InstallError};

/// What a switch is doing (logs, and whether it may be taken over).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwitchOp {
    /// A fresh install or a reinstall.
    Install,
    /// An update from the same source.
    Update,
    /// An install from another source over the same id.
    ReplaceSource,
    /// Enabling.
    Enable,
    /// Disabling (a stop).
    Disable,
    /// Uninstalling (a stop).
    Uninstall,
    /// Restarting.
    Restart,
    /// Linking a development folder (and pausing the installed copy).
    DevLink,
    /// Removing a development link (a stop of `dev:<id>`).
    DevUnlink,
    /// A development reload.
    DevReload,
    /// A settings form write (it may activate a repaired instance).
    Settings,
    /// The startup activation.
    Startup,
}

impl SwitchOp {
    /// Whether this operation takes ownership over a running switch instead
    /// of waiting for it (plan §10.3 step 7: "用户这期间停用或卸载 … 夺走").
    pub fn is_stop(self) -> bool {
        matches!(
            self,
            SwitchOp::Disable | SwitchOp::Uninstall | SwitchOp::DevUnlink
        )
    }

    /// Whether the list shows the instance as "switching" while this runs
    /// (`ExtensionStatus::Switching`: an install, update or source switch).
    pub fn shows_switching(self) -> bool {
        matches!(
            self,
            SwitchOp::Install | SwitchOp::Update | SwitchOp::ReplaceSource
        )
    }
}

/// The current owner of one instance.
#[derive(Debug, Clone)]
pub struct SwitchEntry {
    /// What it is doing.
    pub op: SwitchOp,
    /// Its token (a clone; revoking it here revokes the owner's).
    pub token: SwitchToken,
    /// Distinguishes this lease from a later one of the same instance, so a
    /// lease taken over does not release its successor.
    pub serial: u64,
    /// The version the switch moves to, when it knows (the row's
    /// `switchingTo`).
    pub target: Option<String>,
}

/// Switch ownership of every instance, and what the installer remembers
/// of each instance in this process. In memory: a crash leaves each
/// record either old or new, and startup replays stop intents.
#[derive(Debug, Default)]
pub struct SwitchTable {
    /// Current owners.
    pub entries: Mutex<BTreeMap<InstanceId, SwitchEntry>>,
    /// The next lease serial.
    pub next_serial: AtomicU64,
    /// The activation each instance was last published with (from
    /// `ExtensionLifecycle::start`); what a drain expects.
    pub activations: Mutex<BTreeMap<InstanceId, ActivationRef>>,
    /// Why the eligibility check last refused each instance (the list
    /// shows it until the next activation).
    pub blocked: Mutex<BTreeMap<InstanceId, Ineligible>>,
    /// Why the last activation of each instance failed before its process
    /// could be started (its settings could not be read: the system keychain
    /// is not available); the list shows it as the status until the next
    /// activation (E2E-D). A failure of the start itself is the runtime's
    /// state instead.
    pub start_failures: Mutex<BTreeMap<InstanceId, String>>,
    /// The "answer permissions automatically" switch of every installed
    /// extension, as the records say (refreshed on every record write and
    /// at startup): read on the hook hot path without touching the disk.
    pub auto_answer: RwLock<BTreeMap<ExtensionId, bool>>,
    /// The user's choice of every installed extension that has one whether
    /// its pages stay mounted (`InstallRecord::keep_pages_alive`), kept as
    /// `auto_answer` is: read when contributions are loaded.
    pub keep_pages: RwLock<BTreeMap<ExtensionId, bool>>,
    /// One drain at a time per instance: a stop that overlaps a drain in
    /// progress waits for it to finish (the process gone) before it goes on.
    pub drains: Mutex<BTreeMap<InstanceId, Arc<tokio::sync::Mutex<()>>>>,
    /// The settings delivery serial of each instance (D91): every delivery
    /// takes the next one under this mutex and queues its `settings/changed`
    /// under it; a retry of a refused notification goes on only while its
    /// serial is still the latest, so the process gets them in write order.
    pub settings_sent: Mutex<BTreeMap<InstanceId, u64>>,
}

/// Owning the switch of one instance. Dropping it releases ownership unless
/// it was taken over meanwhile.
pub struct SwitchLease {
    /// The installer state (to release on drop).
    pub ctx: Arc<ExtensionsCtx>,
    /// The instance owned.
    pub instance: InstanceId,
    /// What the owner does.
    pub op: SwitchOp,
    /// The token to hand to the coordinator.
    pub token: SwitchToken,
    /// This lease's serial (see [`SwitchEntry::serial`]).
    pub serial: u64,
    /// How the switch ends for the hook chain when the lease is released
    /// (E2Efix5, [`settle_switch`]): `Done` until a non-stop drain took the
    /// extension down (`Failed`), then whatever the last activation
    /// attempt came to. A lease taken over ends `Done` whatever this says.
    pub switch_end: Mutex<SwitchEnd>,
}

impl Drop for SwitchLease {
    fn drop(&mut self) {
        let mut entries = hold(&self.ctx.switches.entries);
        let owns = entries
            .get(&self.instance)
            .is_some_and(|entry| entry.serial == self.serial);
        if owns {
            entries.remove(&self.instance);
        }
        // What this switch noted for the hook chain ends here, once, with
        // its outcome (E2Efix5). Under the table's mutex, like the notes and
        // a take-over's end, so the lifecycle gets them in order; a lease
        // taken over was already ended `Done` by the take-over (this end
        // then changes nothing), and one that noted nothing has nothing to
        // end.
        let end = if owns && self.token.is_valid() {
            *hold(&self.switch_end)
        } else {
            SwitchEnd::Done
        };
        self.ctx
            .lifecycle
            .switch_ended(&self.instance, self.serial, end);
    }
}

/// Why an activation was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivationCause {
    /// The user enabled it.
    Enable,
    /// Startup.
    Startup,
    /// A fresh install.
    Install,
    /// An update or a source replacement.
    Update,
    /// After a backup restore.
    Restore,
    /// Back to the old revision after a failed switch.
    Rollback,
    /// A development link.
    DevLink,
    /// A development reload.
    DevReload,
    /// A restart.
    Restart,
    /// The settings were repaired.
    SettingsRepaired,
}

/// What [`activate`] did.
#[derive(Debug, Clone, PartialEq)]
pub enum ActivationResult {
    /// Published (the process runs, or starts on demand).
    Activated(StartOutcome),
    /// The eligibility check refused; nothing runs.
    Blocked(Ineligible),
    /// The lease was taken over before publishing; nothing runs.
    Superseded,
}

/// What [`startup`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StartupReport {
    /// The store recovery.
    pub recovery: RecoveryReport,
    /// Extensions whose unfinished stop intent was replayed.
    pub replayed_stops: Vec<ExtensionId>,
    /// The uninstall cleanup replay.
    pub cleanup: CleanupReplay,
    /// Instances activated.
    pub activated: Vec<InstanceId>,
    /// Instances left stopped, and why.
    pub blocked: Vec<(InstanceId, Ineligible)>,
}

/// Locks a std mutex of the installer's memory (never held across an
/// await; a poisoned one is still usable: every write leaves it whole).
pub(super) fn hold<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn next_serial(ctx: &Arc<ExtensionsCtx>) -> u64 {
    ctx.switches.next_serial.fetch_add(1, Ordering::SeqCst) + 1
}

fn new_lease(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    op: SwitchOp,
    token: SwitchToken,
    serial: u64,
) -> SwitchLease {
    SwitchLease {
        ctx: Arc::clone(ctx),
        instance: instance.clone(),
        op,
        token,
        serial,
        switch_end: Mutex::new(SwitchEnd::Done),
    }
}

/// Takes switch ownership of `instance` for `op`. A stop takes it over
/// ([`take_over`]); anything else fails while another switch owns it.
///
/// Errors: [`InstallError::Busy`], [`InstallError::PendingCleanup`] (an
/// install, enable or link of an id waiting for its cleanup).
pub async fn acquire(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    op: SwitchOp,
) -> Result<SwitchLease, InstallError> {
    if op.is_stop() {
        return Ok(take_over(ctx, instance, op));
    }
    // An install replays the cleanup itself (§10.3 step 4); enabling and
    // linking are refused while it is pending.
    if matches!(op, SwitchOp::Enable | SwitchOp::DevLink) {
        let layout = ctx.layout.clone();
        let probe = instance.clone();
        let pending =
            store::off_thread(move || secrets_index::is_pending_cleanup(&layout, &probe)).await?;
        if pending {
            return Err(InstallError::PendingCleanup {
                id: instance.extension_id().clone(),
            });
        }
    }
    let token = SwitchToken::new(instance.clone());
    let serial = next_serial(ctx);
    {
        let mut entries = hold(&ctx.switches.entries);
        if entries.contains_key(instance) {
            return Err(InstallError::Busy {
                instance: instance.to_string(),
            });
        }
        entries.insert(
            instance.clone(),
            SwitchEntry {
                op,
                token: token.clone(),
                serial,
                target: None,
            },
        );
    }
    Ok(new_lease(ctx, instance, op, token, serial))
}

/// Takes ownership of `instance` whoever holds it, revoking the previous
/// owner's token. For stops only.
///
/// The previous token is revoked in the same critical section that replaces
/// its entry: once the table names the new owner, no earlier lease still
/// finds its token valid (an unlink waiting for the id's order checks it).
pub fn take_over(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId, op: SwitchOp) -> SwitchLease {
    let token = SwitchToken::new(instance.clone());
    let serial = next_serial(ctx);
    {
        let mut entries = hold(&ctx.switches.entries);
        let previous = entries.insert(
            instance.clone(),
            SwitchEntry {
                op,
                token: token.clone(),
                serial,
                target: None,
            },
        );
        // Synchronous (it only cancels the token and wakes its waiters):
        // safe under the table's mutex.
        if let Some(previous) = previous {
            previous.token.revoke();
            // The switch taken over will not start anything (E2Efix5): a
            // hook chain waiting for it stops waiting now, not when that
            // switch notices. In the same critical section as the
            // revocation, so no note of that switch can follow it.
            ctx.lifecycle
                .switch_ended(instance, previous.serial, SwitchEnd::Done);
        }
    }
    new_lease(ctx, instance, op, token, serial)
}

/// Notes `lease`'s switch as on its way to a new activation
/// (`ExtensionLifecycle::switch_began`, E2Efix5): until the lease is
/// released, the hook chain waits for the instance (at most 5 s, plan §7.1)
/// whenever no activation of it is current and no start of it is in
/// progress, instead of skipping it. `coming` is what the switch is about to
/// start, when known ([`coming_spec`]). Called by [`set_enabled`] before the
/// record says enabled, by [`drain`] before a non-stop revocation and by
/// [`activate`]. Under the switch table's mutex and only while the lease
/// owns the instance ([`while_owning`]): a take-over ends the switch in its
/// own critical section, so no note can follow that end.
pub(super) fn note_switch(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    coming: Option<&ActivationSpec>,
) {
    while_owning(ctx, lease, || {
        ctx.lifecycle
            .switch_began(&lease.instance, lease.serial, coming)
    });
}

/// Sets how `lease`'s switch ends when the lease is released (see
/// [`SwitchLease::switch_end`]).
pub(super) fn settle_switch(lease: &SwitchLease, end: SwitchEnd) {
    *hold(&lease.switch_end) = end;
}

/// What `instance` would start with, as far as its record (or link) and its
/// manifest on disk say, before any check: the hook chain's stand-in for an
/// instance that has no current activation while its switch runs
/// (E2Efix5). `None` when it cannot be read; nothing here is trusted for
/// anything but which hooks to wait for and their `onError`.
pub(super) async fn coming_spec(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Option<ActivationSpec> {
    let (package_dir, revision, granted) = match instance {
        InstanceId::Installed(id) => {
            let record = store::load_records(ctx).await.ok()?.get(id).cloned()?;
            (
                ctx.layout.revision_dir(&record.id, &record.content_sha256),
                Revision::Installed {
                    content_sha256: record.content_sha256.clone(),
                },
                record.grants.capabilities.clone(),
            )
        }
        InstanceId::Dev(id) => {
            let link = dev_link::link_record(ctx, id)?;
            let granted = link
                .confirmed_grants
                .as_ref()
                .map(|grants| grants.capabilities.clone())
                .unwrap_or_default();
            (
                link.path.clone(),
                Revision::Dev {
                    link_generation: link.generation,
                },
                granted,
            )
        }
    };
    let dir = package_dir.clone();
    let manifest = store::off_thread(move || store::read_manifest(&dir))
        .await
        .ok()?;
    Some(ActivationSpec {
        instance: instance.clone(),
        revision,
        package_dir,
        data_dir: ctx.layout.data_dir(instance),
        manifest: Arc::new(manifest),
        granted,
        settings: LaunchSettings::default(),
        mode: RunMode::Normal,
    })
}

/// Whether `lease` still owns its instance: the table still names it (by
/// serial) and its token is valid. A lease taken over is no longer named,
/// even before anything else looked at its token.
pub(super) fn still_owns(ctx: &Arc<ExtensionsCtx>, lease: &SwitchLease) -> bool {
    lease.token.is_valid()
        && hold(&ctx.switches.entries)
            .get(&lease.instance)
            .is_some_and(|entry| entry.serial == lease.serial)
}

/// Runs `work` while `lease` owns its instance, holding the switch table's
/// mutex so no take-over lands in between (a take-over replaces the entry
/// under it); `None`, without running it, when the lease was taken over.
/// `work` must be synchronous and must not touch the switch table.
pub(super) fn while_owning<T>(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    work: impl FnOnce() -> T,
) -> Option<T> {
    let entries = hold(&ctx.switches.entries);
    let owns = lease.token.is_valid()
        && entries
            .get(&lease.instance)
            .is_some_and(|entry| entry.serial == lease.serial);
    if !owns {
        return None;
    }
    let done = work();
    drop(entries);
    Some(done)
}

/// Whether a switch currently owns `instance` (the list shows
/// "switching").
pub fn is_switching(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId) -> bool {
    hold(&ctx.switches.entries)
        .get(instance)
        .is_some_and(|entry| entry.op.shows_switching())
}

/// The version the switch owning `instance` moves to, when it said.
pub(super) fn switch_target(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId) -> Option<String> {
    hold(&ctx.switches.entries)
        .get(instance)
        .filter(|entry| entry.op.shows_switching())
        .and_then(|entry| entry.target.clone())
}

/// Notes the version `lease`'s switch moves to (while it still owns it).
pub(super) fn set_switch_target(ctx: &Arc<ExtensionsCtx>, lease: &SwitchLease, version: String) {
    if let Some(entry) = hold(&ctx.switches.entries)
        .get_mut(&lease.instance)
        .filter(|entry| entry.serial == lease.serial)
    {
        entry.target = Some(version);
    }
}

// ── What the installer remembers ───────────────────────────────────────

/// The activation `instance` was last published with, if any.
pub(super) fn current_activation(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Option<ActivationRef> {
    hold(&ctx.switches.activations).get(instance).cloned()
}

fn remember_activation(ctx: &Arc<ExtensionsCtx>, activation: &ActivationRef) {
    hold(&ctx.switches.activations).insert(activation.instance.clone(), activation.clone());
}

fn forget_activation(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId) {
    hold(&ctx.switches.activations).remove(instance);
}

/// Why the eligibility check last refused `instance`, if it did.
pub(super) fn blocked_reason(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Option<Ineligible> {
    hold(&ctx.switches.blocked).get(instance).cloned()
}

/// Why the last activation of `instance` failed before its process could
/// be started, if it did ([`SwitchTable::start_failures`]).
pub(super) fn start_failure(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId) -> Option<String> {
    hold(&ctx.switches.start_failures).get(instance).cloned()
}

fn set_start_failure(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId, failure: Option<String>) {
    let mut failures = hold(&ctx.switches.start_failures);
    match failure {
        Some(failure) => {
            failures.insert(instance.clone(), failure);
        }
        None => {
            failures.remove(instance);
        }
    }
}

pub(super) fn set_blocked(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    reason: Option<Ineligible>,
) {
    let mut blocked = hold(&ctx.switches.blocked);
    match reason {
        Some(reason) => {
            blocked.insert(instance.clone(), reason);
        }
        None => {
            blocked.remove(instance);
        }
    }
}

/// Where the auto-answer switch of an installed extension lives.
// CCR(K0b-hc-1): landed as `InstallRecord::auto_answer_permissions` (the
// card's `extra` fallback is not needed; these two keep the one place).
fn record_auto_answer(record: &InstallRecord) -> bool {
    record.auto_answer_permissions
}

fn set_record_auto_answer(record: &mut InstallRecord, enabled: bool) {
    record.auto_answer_permissions = enabled;
}

/// Refreshes what the installer keeps in memory from the records: the
/// auto-answer switches, the choices whether pages stay mounted, and the
/// update checks still about what is
/// installed (`update::forget_stale`: an update, a change of source or an
/// uninstall drops the id's check). Called after every committed write
/// (`store::update_records`) and at startup.
pub(super) fn remember_records(ctx: &Arc<ExtensionsCtx>, records: &InstallRecords) {
    let switches: BTreeMap<ExtensionId, bool> = records
        .extensions
        .iter()
        .map(|(id, record)| (id.clone(), record_auto_answer(record)))
        .collect();
    *ctx.switches
        .auto_answer
        .write()
        .unwrap_or_else(PoisonError::into_inner) = switches;
    let keep_pages: BTreeMap<ExtensionId, bool> = records
        .extensions
        .iter()
        .filter_map(|(id, record)| Some((id.clone(), record.keep_pages_alive?)))
        .collect();
    *ctx.switches
        .keep_pages
        .write()
        .unwrap_or_else(PoisonError::into_inner) = keep_pages;
    super::update::forget_stale(ctx, records);
}

/// Tells the interface the records (or one instance's state) changed, and
/// the Harness update check to look again (it asks SRN about official
/// installs). Never call it while holding `extensions.lock`.
pub(super) fn announce(ctx: &Arc<ExtensionsCtx>, instance: Option<&InstanceId>) {
    emit_event(
        &ctx.emitter,
        INSTALLS_CHANGED_EVENT,
        InstallsChanged {
            instance: instance.cloned(),
        },
    );
    crate::harness::updates::records_changed();
}

// ── Activating and stopping ────────────────────────────────────────────

/// The activation entry point: eligibility check
/// ([`super::eligibility::check_installed`] / `check_dev`, which also reads
/// the launch settings), then
/// `ExtensionLifecycle::start(spec, lease.token.clone())`. Stores the
/// blocking reason for the list when refused.
///
/// A start the coordinator refuses (no Node.js, the process failed) is an
/// error ([`InstallError::Lifecycle`]); the runtime state shows it.
///
/// The switch is noted for the hook chain before the check
/// ([`note_switch`], with what is coming); its outcome is settled by the
/// result ([`settle_switch`]: an error `Failed`, anything else `Done`) and
/// given when the lease is released, so a rollback that follows a failed
/// attempt stays covered (E2Efix5).
pub async fn activate(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    cause: ActivationCause,
) -> Result<ActivationResult, InstallError> {
    if !lease.token.is_valid() {
        return Ok(ActivationResult::Superseded);
    }
    // Noted before the first await, then again with what is coming once
    // it was read (a fresh install's record already says enabled).
    note_switch(ctx, lease, None);
    let coming = coming_spec(ctx, &lease.instance).await;
    if coming.is_some() {
        note_switch(ctx, lease, coming.as_ref());
    }
    let result = activate_noted(ctx, lease, cause).await;
    settle_switch(
        lease,
        if result.is_err() {
            SwitchEnd::Failed
        } else {
            SwitchEnd::Done
        },
    );
    result
}

/// [`activate`]'s work, while its switch is noted.
async fn activate_noted(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    cause: ActivationCause,
) -> Result<ActivationResult, InstallError> {
    let instance = lease.instance.clone();
    // This attempt decides (E2E-D): a failure before the start is noted
    // again below.
    set_start_failure(ctx, &instance, None);
    let (verdict, stale_repair) = match &instance {
        InstanceId::Installed(id) => {
            let records = store::load_records(ctx).await?;
            let record = records
                .get(id)
                .cloned()
                .ok_or_else(|| InstallError::NotFound {
                    instance: instance.to_string(),
                })?;
            let verdict = eligibility::check_installed(ctx, &record)
                .await
                .map_err(|error| start_failed(ctx, lease, cause, error))?;
            (verdict, record.settings_repair.is_some())
        }
        InstanceId::Dev(id) => {
            let link = dev_link::link_record(ctx, id).ok_or_else(|| InstallError::NotFound {
                instance: instance.to_string(),
            })?;
            (
                eligibility::check_dev(ctx, &link)
                    .await
                    .map_err(|error| start_failed(ctx, lease, cause, error))?,
                false,
            )
        }
    };
    // The settings it starts with came with the verdict, from the check's
    // own read of the secrets (each read may ask the system keychain).
    let spec = match verdict {
        Eligibility::Ineligible(reason) => {
            tracing::info!(
                target: "codeg_lib::harness::extensions::transition",
                %instance,
                ?cause,
                "[extensions] not activated: {reason:?}"
            );
            set_blocked(ctx, &instance, Some(reason.clone()));
            announce(ctx, Some(&instance));
            return Ok(ActivationResult::Blocked(reason));
        }
        Eligibility::Eligible(spec) => *spec,
    };
    set_blocked(ctx, &instance, None);
    if stale_repair {
        // The settings fit now (the check passed): the marker goes.
        if let InstanceId::Installed(id) = &instance {
            store::modify_record(ctx, id, |record| {
                record.settings_repair = None;
                Ok(())
            })
            .await?;
        }
    }
    if !lease.token.is_valid() {
        return Ok(ActivationResult::Superseded);
    }
    let started = ctx.lifecycle.start(spec, lease.token.clone()).await;
    let result = match started {
        Ok(outcome) => {
            remember_activation(ctx, &outcome.activation);
            tracing::info!(
                target: "codeg_lib::harness::extensions::transition",
                activation = %outcome.activation,
                ?cause,
                "[extensions] activated"
            );
            Ok(ActivationResult::Activated(outcome))
        }
        Err(LifecycleError::SwitchRevoked { .. }) => Ok(ActivationResult::Superseded),
        Err(LifecycleError::AlreadyActive {
            instance: active,
            current,
        }) => {
            let activation = ActivationRef::new(active, current);
            remember_activation(ctx, &activation);
            Ok(ActivationResult::Activated(StartOutcome {
                activation,
                process_started: false,
            }))
        }
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::transition",
                %instance,
                ?cause,
                "[extensions] the activation failed to start: {error}"
            );
            Err(InstallError::from(error))
        }
    };
    announce(ctx, Some(&instance));
    result
}

/// An activation of `instance` that failed before its process could be
/// started (the eligibility check or the launch settings could not be read,
/// e.g. the system keychain its secret settings live in is not available):
/// not the runtime's to report, so the list ([`start_failure`]), the
/// extension's log and the installer's answer say it here (E2E-D:
/// "installed, but not running"). Noted only while `lease` still owns the
/// instance: a superseded attempt does not overwrite what a newer one
/// decided. Returns `error`.
fn start_failed(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    cause: ActivationCause,
    error: InstallError,
) -> InstallError {
    let instance = &lease.instance;
    let message = format!("not running: {error}");
    tracing::warn!(
        target: "codeg_lib::harness::extensions::transition",
        %instance,
        ?cause,
        "[extensions] {message}"
    );
    let noted = while_owning(ctx, lease, || {
        set_start_failure(ctx, instance, Some(message.clone()));
    });
    if noted.is_some() {
        ctx.lifecycle.host_log(instance, LogLevel::Warn, &message);
        announce(ctx, Some(instance));
    }
    error
}

/// Stops `instance`'s activation if it is `expected`
/// (`ExtensionLifecycle::revoke_and_drain`): returns once its process,
/// MCP servers and agent processes are gone.
pub async fn deactivate(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    expected: ExpectedActivation,
    reason: RevokeReason,
) -> Result<RevokeOutcome, InstallError> {
    let outcome = ctx
        .lifecycle
        .revoke_and_drain(instance, expected, reason)
        .await?;
    forget_activation(ctx, instance);
    Ok(outcome)
}

/// Drains whatever runs for `lease`'s instance: the activation it was last
/// published with when known, else the current one. Waits for a drain of
/// the instance already in progress first (an overlapping stop does not go
/// on while the process of the first is still ending). A switch that is
/// not a stop and was taken over while it waited drains nothing (the new
/// owner decides; what runs now may be a newer activation): that is
/// [`InstallError::Busy`]. A stop drains even when another stop took over
/// (both want it gone, and only stops take over; a stop's intent keeps any
/// later activation from passing the eligibility check).
///
/// When the remembered activation is no longer the current one, only a stop
/// (`reason` disable, uninstall, unlink, pause) drains the
/// current one instead; anything else (a reload, restart or update) leaves
/// it alone: it belongs to a newer owner.
pub(super) async fn drain(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    reason: RevokeReason,
) -> Result<RevokeOutcome, InstallError> {
    let instance = &lease.instance;
    let serial = Arc::clone(
        hold(&ctx.switches.drains)
            .entry(instance.clone())
            .or_default(),
    );
    let _draining = serial.lock().await;
    if !lease.token.is_valid() && !is_stop_reason(reason) {
        return Err(InstallError::Busy {
            instance: instance.to_string(),
        });
    }
    if !is_stop_reason(reason) && current_activation(ctx, instance).is_some() {
        // A reload, restart, update or settings drain of what runs is
        // followed by a new start (or ends the switch): noted before the
        // revocation, so the hook chain never finds the instance missing in
        // between, and a failure until something runs again (E2Efix5).
        // Nothing running: nothing to take down, nothing to note.
        note_switch(ctx, lease, None);
        settle_switch(lease, SwitchEnd::Failed);
    }
    let expected = match current_activation(ctx, instance) {
        Some(activation) => ExpectedActivation::Exactly(activation.activation),
        None => ExpectedActivation::Current,
    };
    let fallback = is_stop_reason(reason) && matches!(expected, ExpectedActivation::Exactly(_));
    match deactivate(ctx, instance, expected, reason).await {
        Err(InstallError::Lifecycle(error))
            if fallback && matches!(error.as_ref(), LifecycleError::Revoke(_)) =>
        {
            deactivate(ctx, instance, ExpectedActivation::Current, reason).await
        }
        other => other,
    }
}

/// Whether `reason` ends the instance whatever runs (a stop), rather than
/// replacing one activation.
fn is_stop_reason(reason: RevokeReason) -> bool {
    matches!(
        reason,
        RevokeReason::Disabled
            | RevokeReason::Uninstalled
            | RevokeReason::Unlinked
            | RevokeReason::Paused
            | RevokeReason::Suspended
            | RevokeReason::ApprovalWithdrawn
    )
}

/// [`drain`], logging a failure (a stop goes on either way: the activation
/// is already invalid in the gate). A lease taken over meanwhile is not a
/// failure.
pub(super) async fn drain_logged(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    reason: RevokeReason,
) {
    match drain(ctx, lease, reason).await {
        Ok(_) | Err(InstallError::Busy { .. }) => {}
        Err(error) => tracing::warn!(
            target: "codeg_lib::harness::extensions::transition",
            instance = %lease.instance,
            ?reason,
            "[extensions] draining the activation failed: {error}"
        ),
    }
}

/// Writes `intent` into `id`'s record (atomic, under `extensions.lock`) and
/// returns the new record. The answer to the user waits for this write.
///
/// An intent already written that is as strong or stronger is kept
/// ([`intent_rank`]: uninstall, then disable, then a development link's
/// pause), so the stop it stands for still finishes, by
/// whichever request gets there first (a second uninstall or disable
/// finishes the first one's intent). The record returned says which intent
/// is in effect.
pub async fn write_stop_intent(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    intent: StopIntent,
) -> Result<InstallRecord, InstallError> {
    let record = store::modify_record(ctx, id, move |record| {
        if intent_rank(&intent) > record.stop_intent.as_ref().map_or(0, intent_rank) {
            record.stop_intent = Some(intent);
        }
        Ok(())
    })
    .await?;
    announce(ctx, Some(&InstanceId::installed(id.clone())));
    Ok(record)
}

/// Which stop intent wins when one is already written: an uninstall over
/// everything, then a disable, then an older Codeg's suspension (nothing
/// writes one any more), then a pause for a development link (the record
/// keeps the stronger one; the weaker stop still drains).
pub(super) fn intent_rank(intent: &StopIntent) -> u8 {
    match intent {
        StopIntent::Uninstall { .. } => 4,
        StopIntent::Disable { .. } => 3,
        StopIntent::Suspend { .. } => 2,
        StopIntent::PauseForDevLink { .. } => 1,
    }
}

fn is_disable_intent(intent: &Option<StopIntent>) -> bool {
    matches!(intent, Some(StopIntent::Disable { .. }))
}

/// See `ExtensionInstaller::set_enabled`.
pub async fn set_enabled(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    enabled: bool,
) -> Result<ExtensionListItem, InstallError> {
    let instance = InstanceId::installed(id.clone());
    if store::load_records(ctx).await?.get(id).is_none() {
        return Err(InstallError::NotFound {
            instance: instance.to_string(),
        });
    }
    if enabled {
        let lease = acquire(ctx, &instance, SwitchOp::Enable).await?;
        // Before the record says enabled (E2Efix5): from here on the hook
        // chain waits for it.
        let coming = coming_spec(ctx, &instance).await;
        note_switch(ctx, &lease, coming.as_ref());
        store::modify_record(ctx, id, |record| {
            record.enabled = true;
            if is_disable_intent(&record.stop_intent) {
                record.stop_intent = None;
            }
            Ok(())
        })
        .await?;
        announce(ctx, Some(&instance));
        if let Err(error) = activate(ctx, &lease, ActivationCause::Enable).await {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::transition",
                %instance,
                "[extensions] enabled, but not running: {error}"
            );
        }
        drop(lease);
    } else {
        let lease = take_over(ctx, &instance, SwitchOp::Disable);
        // The intent first, durably; the drain happens even when the write
        // failed (the activation stays invalid in memory), and the failure
        // is reported.
        let written = write_stop_intent(
            ctx,
            id,
            StopIntent::Disable {
                requested_at_ms: now_ms(),
            },
        )
        .await;
        drain_logged(ctx, &lease, RevokeReason::Disabled).await;
        let written = written?;
        // The intent in effect: this one, or a disable already pending
        // (finished by whichever request gets there first). A stronger one
        // kept by the write (an uninstall) finishes by itself.
        let Some(intent) = written
            .stop_intent
            .clone()
            .filter(|intent| matches!(intent, StopIntent::Disable { .. }))
        else {
            announce(ctx, Some(&instance));
            drop(lease);
            return view::list_item(ctx, &instance).await;
        };
        // Finished only while the record still carries that intent: an
        // enable or an uninstall meanwhile (here or in another Codeg on the
        // data directory) changed it, and that operation decides.
        let finished = store::update_records(ctx, move |_layout, _guard, records| {
            let Some(record) = records
                .extensions
                .get_mut(&written.id)
                .filter(|record| record.stop_intent.as_ref() == Some(&intent))
            else {
                return Ok(false);
            };
            record.enabled = false;
            record.stop_intent = None;
            store::commit_change(record);
            Ok(true)
        })
        .await?;
        if !finished {
            tracing::info!(
                target: "codeg_lib::harness::extensions::transition",
                %instance,
                "[extensions] another operation changed the record during the disable; it decides"
            );
        }
        announce(ctx, Some(&instance));
        drop(lease);
    }
    view::list_item(ctx, &instance).await
}

/// See `ExtensionInstaller::uninstall`.
pub async fn uninstall(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
) -> Result<UninstallResponse, InstallError> {
    let instance = InstanceId::installed(id.clone());
    if store::load_records(ctx).await?.get(id).is_none() {
        return Ok(UninstallResponse { removed: false });
    }
    let lease = take_over(ctx, &instance, SwitchOp::Uninstall);
    let written = write_stop_intent(
        ctx,
        id,
        StopIntent::Uninstall {
            requested_at_ms: now_ms(),
        },
    )
    .await;
    drain_logged(ctx, &lease, RevokeReason::Uninstalled).await;
    let written = written?;
    // The intent in effect (an uninstall already pending keeps its own).
    if let Some(intent) = written.stop_intent {
        finish_uninstall(ctx, id, intent).await?;
    }
    drop(lease);
    Ok(UninstallResponse { removed: true })
}

/// Deletes every conversation timeline item `instance` keeps (one
/// `DELETE … RETURNING conversation_id`; SeaORM's `exec_with_returning`
/// needs a feature this build leaves off) and returns the conversations
/// that had any, each once. A failure is logged and leaves nothing to
/// announce: it never undoes the uninstall or unlink calling it. The caller
/// holds what keeps the instance from being installed or linked again
/// meanwhile (`extensions.lock`, the id's operation lock).
pub(super) async fn remove_timeline_items(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Vec<i32> {
    let mut query = extension_timeline_items::Entity::delete_many()
        .filter(extension_timeline_items::Column::InstanceId.eq(instance.to_string()))
        .into_query();
    query.returning_col(extension_timeline_items::Column::ConversationId);
    let statement = ctx.db.get_database_backend().build(&query);
    let rows = match ctx.db.query_all_raw(statement).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::transition",
                %instance,
                "[extensions] the timeline items of a removed extension were not deleted: {error}"
            );
            return Vec::new();
        }
    };
    let mut conversations: Vec<i32> = rows
        .iter()
        .filter_map(|row| row.try_get::<i32>("", "conversation_id").ok())
        .collect();
    conversations.sort_unstable();
    conversations.dedup();
    conversations
}

/// Tells the clients that these conversations' timeline items changed.
pub(super) fn announce_timeline_items(ctx: &Arc<ExtensionsCtx>, conversations: &[i32]) {
    for conversation_id in conversations {
        emit_event(
            &ctx.emitter,
            TIMELINE_CHANGED_EVENT,
            TimelineChanged {
                conversation_id: conversation_id.to_string(),
            },
        );
    }
}

/// The part of an uninstall after the drain (also the replay of an
/// `Uninstall` stop intent), under one `extensions.lock` acquisition and
/// only while the record still carries `intent` (an overlapping uninstall
/// that finished first, or a reinstall after it, leaves nothing for this one
/// to do): the cleanup log entry, the secrets, the files (moved into the
/// trash) and the record are committed first; then the instance's storage
/// rows are deleted with the lock still held (it keeps a reinstall of the id
/// by any Codeg on this data directory out until they are gone). Only the
/// trashed files are deleted after the lock is released. Runs as its own
/// task, which owns the lock: a dropped request neither stops it half-way
/// nor releases the lock while the delete is still queued in the database.
async fn finish_uninstall(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    intent: StopIntent,
) -> Result<(), InstallError> {
    if !matches!(intent, StopIntent::Uninstall { .. }) {
        return Ok(());
    }
    // Admitted only before shutdown, and joined by it (the shutdown waits
    // for the storage rows too); after it the intent stays and the next
    // startup's replay finishes the uninstall.
    let admitted = Arc::clone(&ctx.previews.in_flight).read_owned().await;
    if ctx.shutdown.is_cancelled() {
        return Err(InstallError::Busy {
            instance: InstanceId::installed(id.clone()).to_string(),
        });
    }
    let owner = Arc::clone(ctx);
    let id = id.clone();
    let task = tokio::spawn(async move {
        let _admitted = admitted;
        finish_uninstall_owned(&owner, &id, intent).await
    });
    task.await.map_err(|error| InstallError::Storage {
        message: format!("the uninstall did not finish: {error}"),
    })?
}

/// [`finish_uninstall`]'s work, in its own task.
async fn finish_uninstall_owned(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    intent: StopIntent,
) -> Result<(), InstallError> {
    let instance = InstanceId::installed(id.clone());
    let guard = Arc::new(store::lock(&ctx.layout, ctx.lock_wait).await?);
    let secrets = Arc::clone(&ctx.secrets);
    let probe = instance.clone();
    let target = id.clone();
    let removed = store::update_records_locked(ctx, &guard, move |layout, guard, records| {
        let ours = records
            .get(&target)
            .is_some_and(|record| record.stop_intent.as_ref() == Some(&intent));
        if !ours {
            return Ok(None);
        }
        secrets_index::begin_cleanup(layout, guard, &probe)?;
        let finished = secrets_index::run_cleanup(layout, guard, secrets.as_ref(), &probe)?;
        // A directory another program holds open (Windows) does not fail
        // it (E2E-E W-1): it stays, listed for the next startup's recovery,
        // as an old revision an update could not remove. Only a list that
        // cannot be written fails it: the intent then stays. What moved
        // into the trash is deleted once the lock is released.
        let trashed = store::remove_extension_files(layout, guard, &target)?;
        records.extensions.remove(&target);
        Ok(Some((finished, trashed)))
    })
    .await?;
    let Some((finished, trashed)) = removed else {
        drop(guard);
        tracing::info!(
            target: "codeg_lib::harness::extensions::transition",
            %instance,
            "[extensions] the uninstall was finished by another operation"
        );
        return Ok(());
    };
    // The storage rows have no owner any more; a failure here does not undo
    // the uninstall.
    let deleted = extension_storage::Entity::delete_many()
        .filter(extension_storage::Column::InstanceId.eq(instance.to_string()))
        .exec(&ctx.db)
        .await;
    // Its conversation timeline items likewise (plan §8.5), still under the
    // lock: a reinstall of the id cannot have written any yet.
    let timeline = remove_timeline_items(ctx, &instance).await;
    drop(guard);
    // With the lock released: the directories moved into the trash (a large
    // tree takes a while). A crash before this leaves them to the next
    // startup's recovery.
    let _ = store::off_thread(move || {
        store::delete_trashed(&trashed);
        Ok(())
    })
    .await;
    announce_timeline_items(ctx, &timeline);
    if let Err(error) = deleted {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::transition",
            %instance,
            "[extensions] the storage rows of an uninstalled extension were not deleted: {error}"
        );
    }
    if !finished {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::transition",
            %instance,
            "[extensions] uninstalled; some secrets wait for the next cleanup replay"
        );
    }
    forget_activation(ctx, &instance);
    set_blocked(ctx, &instance, None);
    set_start_failure(ctx, &instance, None);
    announce(ctx, Some(&instance));
    Ok(())
}

/// See `ExtensionInstaller::restart`.
pub async fn restart(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<ExtensionListItem, InstallError> {
    let exists = match instance {
        InstanceId::Installed(id) => store::load_records(ctx).await?.get(id).is_some(),
        InstanceId::Dev(id) => dev_link::link_record(ctx, id).is_some(),
    };
    if !exists {
        return Err(InstallError::NotFound {
            instance: instance.to_string(),
        });
    }
    let lease = acquire(ctx, instance, SwitchOp::Restart).await?;
    drain_logged(ctx, &lease, RevokeReason::Reloaded).await;
    if let Err(error) = activate(ctx, &lease, ActivationCause::Restart).await {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::transition",
            %instance,
            "[extensions] restarted, but not running: {error}"
        );
    }
    drop(lease);
    view::list_item(ctx, instance).await
}

/// Plan §10.3 step 7 for an update or a source replacement, run by
/// `install::confirm` while holding `lease` (taken with
/// [`SwitchOp::Update`] or [`SwitchOp::ReplaceSource`]) after the staged tree
/// was placed: drain the old activation; plan the settings
/// ([`super::settings::plan_switch`]); check ownership and the expected
/// record generation under `extensions.lock` and write the new record
/// (revision, consent, grants, source, settings binding or repair marker,
/// `previous`) in one atomic write; activate the new revision. Before the
/// write, any failure restarts the old revision only when the lease still
/// owns the id, the record still selects the old revision, is enabled and
/// has no stop intent.
///
/// When the new revision then fails to start, the record goes back to the
/// old revision (one more atomic write, under the same conditions) and the
/// old revision is started again; the start failure is returned.
pub async fn switch_revision(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    pending: PendingPreview,
) -> Result<InstallConfirmResponse, InstallError> {
    let id = pending.staged.manifest.id.clone();
    let instance = lease.instance.clone();
    let ExpectedRecord::Present {
        generation,
        content_sha256: old_content,
    } = pending.expected.clone()
    else {
        return Err(InstallError::RecordChanged { id });
    };
    let old = store::load_records(ctx)
        .await?
        .get(&id)
        .cloned()
        .filter(|record| record.generation == generation && record.content_sha256 == old_content)
        .ok_or_else(|| InstallError::RecordChanged { id: id.clone() })?;

    // Steps 1–3 of the runtime state switch: the old activation is gone
    // before anything of the new revision runs.
    drain_logged(ctx, lease, RevokeReason::Updated).await;

    let committed = match commit_switch(ctx, lease, &pending, &old).await {
        Ok(committed) => committed,
        Err(error) => {
            roll_back(ctx, lease, &id, &old_content).await;
            return Err(error);
        }
    };
    let record = committed.record.clone();
    announce(ctx, Some(&instance));
    if let Some(previous) = &old.previous {
        drop_unreferenced_revision(ctx, &id, &previous.content_sha256).await;
    }

    let mut settings_need_repair = record.settings_repair.is_some();
    if record.enabled && record.stop_intent.is_none() && !settings_need_repair {
        match activate(ctx, lease, ActivationCause::Update).await {
            Ok(ActivationResult::Blocked(Ineligible::SettingsNeedRepair { .. })) => {
                settings_need_repair = true;
            }
            Ok(_) => {}
            Err(error) => {
                revert_switch(ctx, lease, &old, committed).await;
                return Err(error);
            }
        }
    } else {
        // Deliberately not started (disabled, stopping, or its settings
        // need repair): the update succeeded, nothing failed (E2Efix5).
        settle_switch(lease, SwitchEnd::Done);
    }
    Ok(InstallConfirmResponse {
        id,
        version: record.version.to_string(),
        enabled: record.enabled,
        settings_need_repair,
        // A new revision that does not start is rolled back, with the error.
        not_running: None,
    })
}

/// What [`commit_switch`] wrote, and what a revert needs.
struct CommittedSwitch {
    /// The new record.
    record: InstallRecord,
    /// The old record's settings snapshot as it was read under the commit's
    /// lock (startup recovery of another Codeg on the data directory may
    /// remove it once nothing names it; a revert writes it back).
    old_snapshot: Option<SettingsSnapshot>,
}

/// The record write of step 7: the settings planned (a migration may run),
/// then under one `extensions.lock` acquisition: ownership and the expected
/// record (generation and revision) checked, the placed revision directory
/// hashed again (it must still be the staged tree: another Codeg's startup
/// recovery removes directories no record names), the planned settings
/// snapshot written, and the record pointed at the new revision and the
/// snapshot in one atomic write. Nothing is written for a switch that does
/// not commit, so nothing needs removing after a failure.
async fn commit_switch(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    pending: &PendingPreview,
    old: &InstallRecord,
) -> Result<CommittedSwitch, InstallError> {
    let id = pending.staged.manifest.id.clone();
    if !lease.token.is_valid() {
        return Err(InstallError::Busy {
            instance: lease.instance.to_string(),
        });
    }
    let manifest = Arc::new(pending.staged.manifest.clone());
    let package_dir = ctx.layout.revision_dir(&id, &pending.staged.content_sha256);
    let plan = settings::plan_switch(
        ctx,
        &lease.instance,
        old.settings,
        manifest,
        &package_dir,
        &lease.token,
    )
    .await?;
    let token = lease.token.clone();
    let staged = pending.staged.clone();
    let provenance = pending.provenance();
    let instance = lease.instance.clone();
    let target = id.clone();
    let expected_generation = old.generation;
    let expected_content = old.content_sha256.clone();
    store::update_records(ctx, move |layout, guard, records| {
        let record = records
            .extensions
            .get_mut(&target)
            .ok_or_else(|| InstallError::RecordChanged { id: target.clone() })?;
        if !token.is_valid() {
            return Err(InstallError::Busy {
                instance: token.instance().to_string(),
            });
        }
        if record.generation != expected_generation || record.content_sha256 != expected_content {
            return Err(InstallError::RecordChanged { id: target.clone() });
        }
        if !store::revision_intact(layout, &target, &staged.content_sha256, &staged.executables)? {
            return Err(InstallError::NotEligible {
                instance: instance.to_string(),
                message: "the new revision's files are gone or changed before the switch"
                    .to_owned(),
            });
        }
        let old_snapshot = match record.settings {
            Some(binding) => store::load_settings_snapshot(layout, &instance, binding.generation)?,
            None => None,
        };
        let binding = settings::commit_plan(
            layout,
            guard,
            &instance,
            record.settings.map(|binding| binding.generation),
            plan.write,
            plan.keep,
        )?;
        if record.content_sha256 != staged.content_sha256 {
            record.previous = Some(PreviousRevision {
                content_sha256: record.content_sha256.clone(),
                version: record.version.clone(),
            });
        }
        record.version = staged.manifest.version.clone();
        record.content_sha256 = staged.content_sha256.clone();
        record.consent_sha256 = staged.consent_sha256.clone();
        record.grants = staged.grants.clone();
        record.executables = staged.executables.clone();
        record.source = provenance;
        record.settings = binding;
        record.settings_repair = plan.repair;
        store::commit_change(record);
        Ok(CommittedSwitch {
            record: record.clone(),
            old_snapshot,
        })
    })
    .await
}

/// Trashes `installs/<id>/<content>/` when no record names it any more (the
/// revision before the previous one, after a switch committed).
async fn drop_unreferenced_revision(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    content: &ContentSha256,
) {
    let id = id.clone();
    let content = content.clone();
    let result = store::update_records(ctx, move |layout, _guard, records| {
        let named = records.get(&id).is_some_and(|record| {
            record.content_sha256 == content
                || record
                    .previous
                    .as_ref()
                    .is_some_and(|previous| previous.content_sha256 == content)
        });
        if named {
            return Ok(None);
        }
        // Only moved into the trash under the lock; deleted below, once the
        // lock is released.
        let dir = layout.revision_dir(&id, &content);
        store::put_away(layout, &dir).map_err(|error| InstallError::Io { path: dir, error })
    })
    .await;
    match result {
        Ok(Some(trashed)) => {
            let _ = store::off_thread(move || {
                store::delete_trashed(&[trashed]);
                Ok(())
            })
            .await;
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(
            target: "codeg_lib::harness::extensions::transition",
            "[extensions] an old revision stays until the next startup: {error}"
        ),
    }
}

/// After a switch failed before its record write (or a reinstall's
/// placement failed after the drain): restarts the old revision only when
/// this switch still owns the id and the record still selects
/// `old_content`, is enabled and has no stop intent. Otherwise it stays
/// stopped.
pub(super) async fn roll_back(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    id: &ExtensionId,
    old_content: &ContentSha256,
) {
    if !lease.token.is_valid() {
        return;
    }
    let record = match store::load_records(ctx).await {
        Ok(records) => records.get(id).cloned(),
        Err(_) => None,
    };
    let Some(record) = record else {
        return;
    };
    if &record.content_sha256 != old_content || !record.enabled || record.stop_intent.is_some() {
        return;
    }
    if let Err(error) = activate(ctx, lease, ActivationCause::Rollback).await {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::transition",
            %id,
            "[extensions] the old revision did not start again: {error}"
        );
    }
}

/// After the new revision failed to start: the record goes back to `old`
/// (a new generation) when this switch still owns the id and the record is
/// still the one it wrote (under the lock; the old revision directory is
/// the record's `previous`, which recovery keeps, and the old settings
/// snapshot is written back if it was removed meanwhile), then the old
/// revision starts again under the rollback conditions (enabled, no stop
/// intent).
async fn revert_switch(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    old: &InstallRecord,
    committed: CommittedSwitch,
) {
    if !lease.token.is_valid() {
        return;
    }
    let token = lease.token.clone();
    let old = old.clone();
    let expected = committed.record.generation;
    let id = committed.record.id.clone();
    let instance = lease.instance.clone();
    let old_snapshot = committed.old_snapshot;
    let reverted = store::update_records(ctx, move |layout, guard, records| {
        let Some(record) = records.extensions.get_mut(&id) else {
            return Ok(false);
        };
        if !token.is_valid() || record.generation != expected {
            return Ok(false);
        }
        if let (Some(binding), Some(snapshot)) = (old.settings, &old_snapshot) {
            let gone =
                store::load_settings_snapshot(layout, &instance, binding.generation)?.is_none();
            if gone {
                store::save_settings_snapshot(
                    layout,
                    guard,
                    &instance,
                    binding.generation,
                    snapshot,
                )?;
            }
        }
        let generation = record.generation;
        *record = old;
        record.generation = generation;
        store::commit_change(record);
        Ok(record.enabled && record.stop_intent.is_none())
    })
    .await;
    match reverted {
        Ok(true) => {
            announce(ctx, Some(&lease.instance));
            if let Err(error) = activate(ctx, lease, ActivationCause::Rollback).await {
                tracing::warn!(
                    target: "codeg_lib::harness::extensions::transition",
                    instance = %lease.instance,
                    "[extensions] the old revision did not start again: {error}"
                );
            }
        }
        Ok(false) => announce(ctx, Some(&lease.instance)),
        Err(error) => tracing::warn!(
            target: "codeg_lib::harness::extensions::transition",
            instance = %lease.instance,
            "[extensions] could not go back to the old revision: {error}"
        ),
    }
}

/// Replays every unfinished stop intent (startup, after a restore):
/// `Disable` ends disabled, `Uninstall` finishes the uninstall,
/// `PauseForDevLink` resumes (links do not survive a restart), and an older
/// Codeg's `Suspend` is dropped (SRN stops nothing). Returns the ids
/// replayed.
pub async fn replay_stop_intents(
    ctx: &Arc<ExtensionsCtx>,
) -> Result<Vec<ExtensionId>, InstallError> {
    let records = store::load_records(ctx).await?;
    if records.is_newer_format() {
        return Err(InstallError::NewerRecords);
    }
    let mut replayed = Vec::new();
    for (id, record) in &records.extensions {
        let Some(intent) = record.stop_intent.clone() else {
            continue;
        };
        let result = replay_intent(ctx, id, intent).await;
        match result {
            Ok(()) => replayed.push(id.clone()),
            Err(error) => tracing::warn!(
                target: "codeg_lib::harness::extensions::transition",
                %id,
                "[extensions] a stop intent could not be replayed yet: {error}"
            ),
        }
    }
    Ok(replayed)
}

/// Replays one stop intent read without the lock: carried out under the
/// lock only while the record still carries exactly that intent (another
/// Codeg on the data directory may have replaced or finished it since).
async fn replay_intent(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    intent: StopIntent,
) -> Result<(), InstallError> {
    if matches!(intent, StopIntent::Uninstall { .. }) {
        return finish_uninstall(ctx, id, intent).await;
    }
    let target = id.clone();
    store::update_records(ctx, move |_layout, _guard, records| {
        let Some(record) = records
            .extensions
            .get_mut(&target)
            .filter(|record| record.stop_intent.as_ref() == Some(&intent))
        else {
            return Ok(());
        };
        if matches!(intent, StopIntent::Disable { .. }) {
            record.enabled = false;
        }
        // Links do not survive a restart: the copy resumes; an older
        // Codeg's suspension is only dropped.
        record.stop_intent = None;
        store::commit_change(record);
        Ok(())
    })
    .await
}

/// See `ExtensionInstaller::startup`. Also spawns the reload worker
/// (`dev_link::run_reload_worker`) and the preview sweeper
/// (`install::run_preview_sweeper`) into `ctx.tasks`.
pub async fn startup(ctx: &Arc<ExtensionsCtx>) -> Result<StartupReport, InstallError> {
    // A run before this one (the switch turned off and on again) was
    // stopped by the coordinator: nothing published is known any more.
    hold(&ctx.switches.activations).clear();
    hold(&ctx.switches.blocked).clear();
    spawn_background(ctx);

    let mut report = StartupReport {
        recovery: {
            let guard = Arc::new(store::lock(&ctx.layout, store::STARTUP_LOCK_WAIT).await?);
            let held = Arc::clone(&guard);
            let layout = ctx.layout.clone();
            store::locked(&guard, move || store::recover(&layout, &held)).await?
        },
        ..StartupReport::default()
    };
    if let Some(reason) = &report.recovery.skipped {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::transition",
            "[extensions] startup recovery skipped: {reason}"
        );
    }
    report.replayed_stops = replay_stop_intents(ctx).await?;
    report.cleanup = {
        let guard = Arc::new(store::lock(&ctx.layout, store::STARTUP_LOCK_WAIT).await?);
        let held = Arc::clone(&guard);
        let layout = ctx.layout.clone();
        let secrets = Arc::clone(&ctx.secrets);
        store::locked(&guard, move || {
            secrets_index::replay_all(&layout, &held, secrets.as_ref())
        })
        .await?
    };

    // Read and published to memory under the lock, so a commit made
    // meanwhile is never overwritten in memory by this older read.
    let records = store::refresh_memory(ctx).await?;
    // Every enabled extension starts at once, not one after another: a hook
    // chain that begins meanwhile waits for the resident ones still starting
    // (extensions plan §7.1), which it can only do for starts already under
    // way — one slow handshake must not keep the others out of the chain.
    // `join_all` keeps the order of the records in the report.
    let starts = records
        .extensions
        .iter()
        .filter(|(_, record)| record.enabled)
        .map(|(id, _)| {
            let instance = InstanceId::installed(id.clone());
            async move {
                let outcome = match acquire(ctx, &instance, SwitchOp::Startup).await {
                    Ok(lease) => activate(ctx, &lease, ActivationCause::Startup).await,
                    Err(error) => Err(error),
                };
                (instance, outcome)
            }
        });
    for (instance, outcome) in futures::future::join_all(starts).await {
        match outcome {
            Ok(ActivationResult::Activated(_)) => report.activated.push(instance),
            Ok(ActivationResult::Blocked(reason)) => report.blocked.push((instance, reason)),
            Ok(ActivationResult::Superseded) => {}
            Err(error) => tracing::warn!(
                target: "codeg_lib::harness::extensions::transition",
                %instance,
                "[extensions] not activated at startup: {error}"
            ),
        }
    }
    announce(ctx, None);
    Ok(report)
}

/// Starts the reload worker and the preview sweeper once per installer
/// (a second startup, after the switch was turned off and on, finds them
/// running).
fn spawn_background(ctx: &Arc<ExtensionsCtx>) {
    let mut tasks = hold(&ctx.tasks);
    if tasks.is_empty() && !ctx.shutdown.is_cancelled() {
        tasks.push(tokio::spawn(dev_link::run_reload_worker(Arc::clone(ctx))));
        tasks.push(tokio::spawn(install::run_preview_sweeper(Arc::clone(ctx))));
    }
}

/// See `ExtensionInstaller::shutdown`: cancels `ctx.shutdown`, joins
/// `ctx.tasks` and every confirm and uninstall in progress, discards every
/// staged preview.
pub async fn shutdown(ctx: &Arc<ExtensionsCtx>) {
    ctx.shutdown.cancel();
    let tasks = std::mem::take(&mut *hold(&ctx.tasks));
    for task in tasks {
        let _ = task.await;
    }
    // Every confirm and uninstall admitted before the cancel has finished
    // (or rolled back); none is admitted after it.
    drop(ctx.previews.in_flight.write().await);
    let previews = std::mem::take(&mut *hold(&ctx.previews.entries));
    for preview in previews.into_values() {
        install::drop_preview(ctx, preview).await;
    }
}

/// See `ExtensionInstaller::set_auto_answer_permissions`.
pub async fn set_auto_answer_permissions(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    enabled: bool,
) -> Result<(), InstallError> {
    match instance {
        InstanceId::Installed(id) => {
            store::modify_record(ctx, id, move |record| {
                set_record_auto_answer(record, enabled);
                Ok(())
            })
            .await?;
        }
        InstanceId::Dev(id) => {
            if !dev_link::set_auto_answer(ctx, id, enabled) {
                return Err(InstallError::NotFound {
                    instance: instance.to_string(),
                });
            }
        }
    }
    announce(ctx, Some(instance));
    Ok(())
}

/// See `ExtensionInstaller::auto_answer_permissions`: memory only (the
/// records' switches as last written or read at startup; a link's switch).
/// Unknown instances answer `false`.
pub fn auto_answer_permissions(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId) -> bool {
    match instance {
        InstanceId::Installed(id) => ctx
            .switches
            .auto_answer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .copied()
            .unwrap_or(false),
        InstanceId::Dev(id) => hold(&ctx.dev_links.links)
            .get(id)
            .is_some_and(|link| link.auto_answer_permissions),
    }
}

/// See `ExtensionInstaller::set_keep_pages_alive`.
pub async fn set_keep_pages_alive(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    enabled: bool,
) -> Result<(), InstallError> {
    match instance {
        InstanceId::Installed(id) => {
            store::modify_record(ctx, id, move |record| {
                record.keep_pages_alive = Some(enabled);
                Ok(())
            })
            .await?;
        }
        InstanceId::Dev(id) => {
            if !dev_link::set_keep_pages_alive(ctx, id, enabled) {
                return Err(InstallError::NotFound {
                    instance: instance.to_string(),
                });
            }
        }
    }
    announce(ctx, Some(instance));
    Ok(())
}

/// See `ExtensionInstaller::keep_pages_alive`: memory only.
pub fn keep_pages_alive(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId) -> Option<bool> {
    match instance {
        InstanceId::Installed(id) => ctx
            .switches
            .keep_pages
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .copied(),
        InstanceId::Dev(id) => hold(&ctx.dev_links.links)
            .get(id)
            .and_then(|link| link.keep_pages_alive),
    }
}

/// See `ExtensionInstaller::open_url_origins`.
pub async fn open_url_origins(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<Vec<String>, InstallError> {
    let origins = match instance {
        InstanceId::Installed(id) => store::load_records(ctx)
            .await?
            .get(id)
            .map(|record| record.open_url_origins.clone()),
        InstanceId::Dev(id) => dev_link::open_url_origins(ctx, id),
    };
    origins
        .map(|origins| origins.into_iter().collect())
        .ok_or_else(|| InstallError::NotFound {
            instance: instance.to_string(),
        })
}

/// See `ExtensionInstaller::set_open_url_origin`.
pub async fn set_open_url_origin(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    origin: &str,
    allowed: bool,
) -> Result<Vec<String>, InstallError> {
    let Some(normalized) = web_origin(origin) else {
        return Err(InstallError::InvalidRequest {
            message: format!("{origin:?} is not a web site (http(s)://host[:port])"),
        });
    };
    let origins = match instance {
        InstanceId::Installed(id) => {
            store::modify_record(ctx, id, move |record| {
                if allowed {
                    record.open_url_origins.insert(normalized);
                } else {
                    record.open_url_origins.remove(&normalized);
                }
                Ok(())
            })
            .await?
            .open_url_origins
        }
        InstanceId::Dev(id) => dev_link::set_open_url_origin(ctx, id, normalized, allowed)
            .ok_or_else(|| InstallError::NotFound {
                instance: instance.to_string(),
            })?,
    };
    Ok(origins.into_iter().collect())
}

/// Shared scaffolding of the installer's unit tests: an installer over a
/// temporary root with the contract's doubles (sources, lifecycle) and an
/// in-memory secret store; never the real home, keychain or SRN.
#[cfg(test)]
pub(super) mod test_kit {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, MutexGuard, Weak};
    use std::time::Duration;

    use async_trait::async_trait;
    use codeg_extension::api::logging::LogLevel;
    use codeg_extension::cli_wire::{InstallConfirmResponse, InstallPreviewResponse};
    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::grants::consent_sha256;
    use codeg_extension::ids::{
        ActivationRef, ConsentSha256, ContentSha256, ExtensionId, InstanceId, RecordGeneration,
    };
    use codeg_extension::install::{
        InstallRecord, InstallRecords, ResolvedSource, SourceOverrides, SourceProvenance,
        SourceRegistry, SourceSpec, StopIntent,
    };
    use codeg_extension::layout::ExtensionsLayout;
    use codeg_extension::manifest::{HostCompat, PackageVersion};
    use codeg_extension::runtime::{
        ActivationSpec, ExtensionLifecycle, LaunchSettings, LifecycleError, MigrationRequest,
        RevokeOutcome, RevokeReason, RuntimeHandle, RuntimeState, SettingsDelivery, StartOutcome,
        SwitchEnd, SwitchToken,
    };
    use codeg_extension::testing::install::{
        dir_source, write_package, FakeGitCredentials, FakeSourceRegistry,
    };
    use codeg_extension::testing::runtime::{FakeLifecycle, LifecycleCall};
    use codeg_extension::tree_hash::{digest_tree, ExecutableBits};
    use futures::future::BoxFuture;
    use serde_json::{json, Map, Value};

    use crate::harness::extensions::secrets_index::MemorySecrets;
    use crate::harness::extensions::{
        store, ExtensionInstaller, ExtensionsCtx, HarnessFactory, InstallerDeps,
    };
    use crate::harness::test_support::harness_factory;
    use crate::harness::types::Resolved;
    use crate::web::event_bridge::{EventEmitter, WebEventBroadcaster};

    /// An extension id.
    pub fn id(raw: &str) -> ExtensionId {
        raw.parse().expect("extension id")
    }

    /// An instance id (`dev:` for a link).
    pub fn instance(raw: &str) -> InstanceId {
        raw.parse().expect("instance id")
    }

    /// A conversation in `db` with one timeline item of each of
    /// `instances`; the conversation's id.
    pub async fn seed_timeline_items(db: &sea_orm::DatabaseConnection, instances: &[&str]) -> i32 {
        use sea_orm::{ActiveModelTrait, Set};

        use crate::db::entities::extension_timeline_items;
        use crate::db::test_helpers::{seed_conversation, seed_folder};
        use crate::db::AppDatabase;
        use crate::models::AgentType;

        let app = AppDatabase { conn: db.clone() };
        let folder = seed_folder(&app, "/tmp/ext-b2-harness").await;
        let conversation = seed_conversation(&app, folder, AgentType::ClaudeCode).await;
        for instance in instances {
            extension_timeline_items::ActiveModel {
                conversation_id: Set(conversation),
                instance_id: Set((*instance).to_owned()),
                kind: Set("report".to_owned()),
                item_id: Set("a".to_owned()),
                data: Set("{}".to_owned()),
                created_at: Set(chrono::Utc::now()),
                updated_at: Set(chrono::Utc::now()),
                ..Default::default()
            }
            .insert(db)
            .await
            .expect("a timeline item");
        }
        conversation
    }

    /// The instances that keep timeline items in `db`, sorted.
    pub async fn timeline_instances(db: &sea_orm::DatabaseConnection) -> Vec<String> {
        use sea_orm::EntityTrait;

        use crate::db::entities::extension_timeline_items;

        let mut left: Vec<String> = extension_timeline_items::Entity::find()
            .all(db)
            .await
            .expect("rows")
            .into_iter()
            .map(|row| row.instance_id)
            .collect();
        left.sort();
        left
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Run once, inside the next revoke, with the installer state.
    pub type RevokeHook = Box<dyn FnOnce(&Arc<ExtensionsCtx>) + Send>;
    /// Run once, before the next start, with the installer state.
    pub type StartHook = Box<dyn FnOnce(Arc<ExtensionsCtx>) -> BoxFuture<'static, ()> + Send>;

    /// The contract's `FakeLifecycle`, plus what the tests watch for: the
    /// stop intent on disk at each revoke, and hooks into a start or a
    /// revoke in progress.
    pub struct TestLifecycle {
        pub fake: Arc<FakeLifecycle>,
        ctx: Mutex<Option<Weak<ExtensionsCtx>>>,
        /// At each revoke: the stop intent of the record of its extension id.
        pub intents_at_revoke: Mutex<Vec<Option<StopIntent>>>,
        pub on_revoke: Mutex<Option<RevokeHook>>,
        pub on_start: Mutex<Option<StartHook>>,
    }

    impl TestLifecycle {
        fn new(fake: Arc<FakeLifecycle>) -> Self {
            Self {
                fake,
                ctx: Mutex::new(None),
                intents_at_revoke: Mutex::new(Vec::new()),
                on_revoke: Mutex::new(None),
                on_start: Mutex::new(None),
            }
        }

        fn bind(&self, ctx: &Arc<ExtensionsCtx>) {
            *lock(&self.ctx) = Some(Arc::downgrade(ctx));
        }

        fn ctx(&self) -> Option<Arc<ExtensionsCtx>> {
            lock(&self.ctx).as_ref().and_then(Weak::upgrade)
        }

        /// The stop intents seen at the revokes so far.
        pub fn intents(&self) -> Vec<Option<StopIntent>> {
            lock(&self.intents_at_revoke).clone()
        }

        /// Runs `hook` inside the next revoke.
        pub fn at_next_revoke(&self, hook: RevokeHook) {
            *lock(&self.on_revoke) = Some(hook);
        }

        /// Runs `hook` before the next start.
        pub fn at_next_start(&self, hook: StartHook) {
            *lock(&self.on_start) = Some(hook);
        }
    }

    #[async_trait]
    impl ExtensionLifecycle for TestLifecycle {
        async fn start(
            &self,
            spec: ActivationSpec,
            token: SwitchToken,
        ) -> Result<StartOutcome, LifecycleError> {
            let hook = lock(&self.on_start).take();
            if let (Some(hook), Some(ctx)) = (hook, self.ctx()) {
                hook(ctx).await;
            }
            self.fake.start(spec, token).await
        }

        async fn revoke_and_drain(
            &self,
            instance: &InstanceId,
            expected: ExpectedActivation,
            reason: RevokeReason,
        ) -> Result<RevokeOutcome, LifecycleError> {
            if let Some(ctx) = self.ctx() {
                let intent = store::load_records_blocking(&ctx.layout)
                    .ok()
                    .and_then(|records| {
                        records
                            .get(instance.extension_id())
                            .and_then(|record| record.stop_intent.clone())
                    });
                lock(&self.intents_at_revoke).push(intent);
                let hook = lock(&self.on_revoke).take();
                if let Some(hook) = hook {
                    hook(&ctx);
                }
            }
            self.fake.revoke_and_drain(instance, expected, reason).await
        }

        async fn run_migration(
            &self,
            spec: ActivationSpec,
            request: MigrationRequest,
            token: SwitchToken,
        ) -> Result<Map<String, Value>, LifecycleError> {
            self.fake.run_migration(spec, request, token).await
        }

        async fn ensure_running(
            &self,
            activation: &ActivationRef,
        ) -> Result<Arc<dyn RuntimeHandle>, LifecycleError> {
            self.fake.ensure_running(activation).await
        }

        fn replace_settings(
            &self,
            activation: &ActivationRef,
            settings: LaunchSettings,
        ) -> Result<SettingsDelivery, LifecycleError> {
            self.fake.replace_settings(activation, settings)
        }

        fn runtime_state(&self, instance: &InstanceId) -> RuntimeState {
            self.fake.runtime_state(instance)
        }

        fn host_log(&self, instance: &InstanceId, level: LogLevel, message: &str) {
            self.fake.host_log(instance, level, message);
        }

        fn switch_began(
            &self,
            instance: &InstanceId,
            switch: u64,
            coming: Option<&ActivationSpec>,
        ) {
            self.fake.switch_began(instance, switch, coming);
        }

        fn switch_ended(&self, instance: &InstanceId, switch: u64, end: SwitchEnd) {
            self.fake.switch_ended(instance, switch, end);
        }
    }

    /// How a [`Kit`] is built.
    #[derive(Default)]
    pub struct Options {
        /// Where SRN is (a `test_support::Site`); default: a closed port.
        pub harness_origin: Option<String>,
        /// `CODEG_HARNESS=off` as the installer's `Harness` reads it.
        pub harness_off: bool,
        /// Other sources than the fake registry.
        pub sources: Option<Arc<dyn SourceRegistry>>,
    }

    /// An installer over a temporary root.
    pub struct Kit {
        pub _dir: tempfile::TempDir,
        pub root: PathBuf,
        pub installer: Arc<ExtensionInstaller>,
        pub ctx: Arc<ExtensionsCtx>,
        pub lifecycle: Arc<TestLifecycle>,
        pub sources: Arc<FakeSourceRegistry>,
        pub secrets: Arc<MemorySecrets>,
        pub events: Arc<WebEventBroadcaster>,
    }

    fn off_factory(origin: &str, data_dir: &Path) -> HarnessFactory {
        let on = harness_factory(origin, data_dir);
        Arc::new(move || {
            let mut harness = on();
            harness.enabled = false;
            harness
        })
    }

    impl Kit {
        /// The default kit.
        pub async fn new() -> Self {
            Self::with(Options::default()).await
        }

        /// A kit built with `options`.
        pub async fn with(options: Options) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let root = fs::canonicalize(dir.path()).expect("canonical tempdir");
            let data_dir = root.join("data");
            fs::create_dir_all(&data_dir).expect("data dir");
            let layout = ExtensionsLayout::new(data_dir.join("extensions"));
            let lifecycle = Arc::new(TestLifecycle::new(FakeLifecycle::new()));
            let registry = Arc::new(FakeSourceRegistry::new());
            let sources: Arc<dyn SourceRegistry> = match options.sources {
                Some(sources) => sources,
                None => registry.clone(),
            };
            let secrets = Arc::new(MemorySecrets::default());
            let events = Arc::new(WebEventBroadcaster::new());
            let origin = options
                .harness_origin
                .unwrap_or_else(|| "http://127.0.0.1:9".to_owned());
            let harness = if options.harness_off {
                off_factory(&origin, &data_dir)
            } else {
                harness_factory(&origin, &data_dir)
            };
            let db = crate::db::test_helpers::fresh_in_memory_db().await;
            let installer = ExtensionInstaller::new(InstallerDeps {
                layout,
                data_dir,
                db: db.conn,
                emitter: EventEmitter::test_web_only(events.clone()),
                harness,
                lifecycle: lifecycle.clone(),
                sources,
                git_credentials: Arc::new(FakeGitCredentials::new()),
                secrets: secrets.clone(),
                overrides: SourceOverrides::default(),
                host: HostCompat::current(),
            });
            let ctx = Arc::clone(installer.ctx());
            lifecycle.bind(&ctx);
            Self {
                _dir: dir,
                root,
                installer,
                ctx,
                lifecycle,
                sources: registry,
                secrets,
                events,
            }
        }

        pub fn layout(&self) -> &ExtensionsLayout {
            &self.ctx.layout
        }

        pub fn fake(&self) -> &Arc<FakeLifecycle> {
            &self.lifecycle.fake
        }

        /// Writes a package directory `packages/<name>` under the root.
        pub fn package(&self, name: &str, manifest: &Value, files: &[(&str, &[u8])]) -> PathBuf {
            let dir = self.root.join("packages").join(name);
            write_package(&dir, manifest, files).expect("package");
            dir
        }

        /// Serves `dir` as a directory source; its spec.
        pub fn serve(&self, dir: &Path) -> SourceSpec {
            let (spec, resolved) = dir_source(dir);
            self.sources.serve_dir(spec.clone(), resolved, dir);
            spec
        }

        pub async fn preview(&self, spec: SourceSpec) -> InstallPreviewResponse {
            self.installer
                .preview_install(spec, None)
                .await
                .expect("preview")
        }

        /// Preview and confirm with the shown consent.
        pub async fn install(&self, spec: SourceSpec) -> InstallConfirmResponse {
            let preview = self.preview(spec).await;
            self.installer
                .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
                .await
                .expect("confirm")
        }

        /// Writes, serves and installs a package; its spec and directory.
        pub async fn install_manifest(
            &self,
            name: &str,
            manifest: &Value,
            files: &[(&str, &[u8])],
        ) -> (SourceSpec, PathBuf) {
            let dir = self.package(name, manifest, files);
            let spec = self.serve(&dir);
            self.install(spec.clone()).await;
            (spec, dir)
        }

        pub fn records(&self) -> InstallRecords {
            store::load_records_blocking(self.layout()).expect("records")
        }

        pub fn record(&self, raw: &str) -> InstallRecord {
            self.records().get(&id(raw)).cloned().expect("record")
        }

        pub fn revision_dir(&self, raw: &str) -> PathBuf {
            let record = self.record(raw);
            self.layout()
                .revision_dir(&record.id, &record.content_sha256)
        }

        pub fn calls(&self) -> Vec<LifecycleCall> {
            self.fake().calls()
        }

        /// How many starts `raw` (an instance) saw.
        pub fn starts(&self, raw: &str) -> usize {
            let wanted = instance(raw);
            self.calls()
                .iter()
                .filter(|call| matches!(call, LifecycleCall::Start { instance, .. } if *instance == wanted))
                .count()
        }

        /// The revokes of `raw` (an instance).
        pub fn revokes(&self, raw: &str) -> Vec<(ExpectedActivation, RevokeReason)> {
            let wanted = instance(raw);
            self.calls()
                .into_iter()
                .filter_map(|call| match call {
                    LifecycleCall::RevokeAndDrain {
                        instance,
                        expected,
                        reason,
                    } if instance == wanted => Some((expected, reason)),
                    _ => None,
                })
                .collect()
        }

        /// Writes `records` as they are (a test's own state).
        pub fn put_records(&self, records: &InstallRecords) {
            let guard = store::lock_blocking(self.layout(), Duration::from_secs(5)).expect("lock");
            store::save_records(self.layout(), &guard, records).expect("save records");
        }

        /// Puts `dir` in place as an official install of SRN item `item_id`
        /// at `revision`, its record written directly.
        pub fn install_official(&self, dir: &Path, item_id: &str, revision: u64) -> InstallRecord {
            let manifest = store::read_manifest(dir).expect("manifest");
            let digest = digest_tree(dir, ExecutableBits::FromDisk).expect("digest");
            let content = digest.content_sha256.clone();
            copy_tree(dir, &self.layout().revision_dir(&manifest.id, &content));
            let grants = manifest.grants();
            let record = InstallRecord {
                id: manifest.id.clone(),
                generation: RecordGeneration::new(1),
                version: manifest.version.clone(),
                consent_sha256: consent_sha256(&grants, &content),
                content_sha256: content,
                grants,
                executables: digest.executables(),
                source: srn_provenance(item_id, revision),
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
                extra: Map::new(),
            };
            let mut records = self.records();
            records.extensions.insert(record.id.clone(), record.clone());
            self.put_records(&records);
            record
        }

        /// A second installer over the same root and database file layout
        /// (a restart of the process; the in-memory database is new).
        pub async fn reopen(&self) -> Arc<ExtensionInstaller> {
            let db = crate::db::test_helpers::fresh_in_memory_db().await;
            let lifecycle = Arc::new(TestLifecycle::new(FakeLifecycle::new()));
            let installer = ExtensionInstaller::new(InstallerDeps {
                layout: self.layout().clone(),
                data_dir: self.ctx.data_dir.clone(),
                db: db.conn,
                emitter: EventEmitter::test_web_only(Arc::new(WebEventBroadcaster::new())),
                harness: harness_factory("http://127.0.0.1:9", &self.ctx.data_dir),
                lifecycle: lifecycle.clone(),
                sources: self.sources.clone(),
                git_credentials: Arc::new(FakeGitCredentials::new()),
                secrets: self.secrets.clone(),
                overrides: SourceOverrides::default(),
                host: HostCompat::current(),
            });
            lifecycle.bind(installer.ctx());
            installer
        }
    }

    /// Copies a directory tree (test packages: files and directories only).
    pub fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("mkdir");
        for entry in fs::read_dir(from).expect("list") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("type").is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), &target).expect("copy");
            }
        }
    }

    /// The provenance of SRN item `item_id` at `revision` (`acme/board`).
    pub fn srn_provenance(item_id: &str, revision: u64) -> SourceProvenance {
        SourceProvenance {
            spec: SourceSpec::Srn {
                item_ref: "acme/board".to_owned(),
                revision: Some(revision),
            },
            input: "acme/board".to_owned(),
            resolved: ResolvedSource::Srn {
                item_id: item_id.to_owned(),
                item_ref: "acme/board".to_owned(),
                revision,
                version: Some("1.0.0".to_owned()),
                archive_sha256: "0".repeat(64),
                state_sha256: None,
            },
        }
    }

    /// A self-installed record of `raw` at the revision named `content`
    /// (64 hex digits), installed from a directory; no files behind it.
    pub fn sample_record(raw: &str, content: &str) -> InstallRecord {
        let grants = codeg_extension::grants::GrantSet {
            format: 1,
            capabilities: Default::default(),
            hooks: Default::default(),
            events: Default::default(),
            execution: Default::default(),
            mcp: Vec::new(),
            agents: Vec::new(),
            tools: Vec::new(),
        };
        let content = ContentSha256::new(content).expect("content hash");
        InstallRecord {
            id: id(raw),
            generation: RecordGeneration::new(1),
            version: PackageVersion::new(1, 0, 0),
            consent_sha256: consent_sha256(&grants, &content),
            content_sha256: content,
            grants,
            executables: Default::default(),
            source: SourceProvenance {
                spec: SourceSpec::Dir {
                    path: "/packages/x".to_owned(),
                },
                input: "/packages/x".to_owned(),
                resolved: ResolvedSource::Dir {
                    path: "/packages/x".to_owned(),
                },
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
            extra: Map::new(),
        }
    }

    /// `/resolve`'s answer (without `id`, as `test_support::Site` stores
    /// it) vouching for `revision` with `consent` and `approved`.
    pub fn vouching(revision: u64, consent: &ConsentSha256, approved: bool) -> Value {
        json!({
            "status": "public",
            "installed": {
                "revision": revision,
                "status": "ok",
                "extension": { "consentSha256": consent.as_str(), "approved": approved }
            }
        })
    }

    /// A `/resolve` answer from JSON (with or without `id`).
    pub fn resolved(mut value: Value) -> Resolved {
        if value.get("id").is_none() {
            value["id"] = json!(crate::harness::test_support::DEFAULT_ITEM_ID);
        }
        serde_json::from_value(value).expect("a resolve answer")
    }

    /// `manifest` with `settings` as its settings schema.
    pub fn with_settings(mut manifest: Value, settings: Value) -> Value {
        manifest["contributes"]["settings"] = settings;
        manifest
    }

    /// The JSON of a manifest's setting field.
    pub fn field(key: &str, kind: &str) -> Value {
        json!({ "key": key, "type": kind, "title": { "en": key } })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::ids::ActivationId;
    use codeg_extension::install::StopIntent;
    use codeg_extension::runtime::ExtensionLifecycle;
    use codeg_extension::runtime::{LifecycleError, RevokeReason};
    use codeg_extension::testing::install::{code_manifest_json, minimal_manifest_json};
    use codeg_extension::testing::runtime::{LifecycleCall, SwitchNote};
    use futures::future::BoxFuture;
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};
    use serde_json::{json, Map};

    use super::super::eligibility::{self, Eligibility, Ineligible};
    use super::super::settings;
    use super::test_kit::*;
    use super::*;

    fn package_with_readme(kit: &Kit, name: &str, raw: &str, readme: &str) -> std::path::PathBuf {
        kit.package(
            name,
            &code_manifest_json(raw),
            &[
                ("dist/index.js", b"process.stdin.resume();\n".as_slice()),
                ("README.md", readme.as_bytes()),
            ],
        )
    }

    #[tokio::test]
    async fn transition_only_one_switch_owns_an_instance() {
        let kit = Kit::new().await;
        let board = instance("acme.board");
        let first = acquire(&kit.ctx, &board, SwitchOp::Install)
            .await
            .expect("first owner");
        assert!(is_switching(&kit.ctx, &board));
        let busy = acquire(&kit.ctx, &board, SwitchOp::Update).await;
        assert!(matches!(busy, Err(InstallError::Busy { .. })));
        drop(first);
        assert!(!is_switching(&kit.ctx, &board));
        acquire(&kit.ctx, &board, SwitchOp::Update)
            .await
            .expect("free again");
    }

    #[tokio::test]
    async fn transition_stop_takes_over_and_revokes_the_running_switch() {
        let kit = Kit::new().await;
        kit.install_manifest(
            "board",
            &code_manifest_json("acme.board"),
            &[("dist/index.js", b"x".as_slice())],
        )
        .await;
        let board = instance("acme.board");
        let update = acquire(&kit.ctx, &board, SwitchOp::Update)
            .await
            .expect("update owns it");
        let disable = take_over(&kit.ctx, &board, SwitchOp::Disable);
        assert!(!update.token.is_valid());
        assert!(disable.token.is_valid());
        // A start in progress with the old token gives up.
        let record = kit.record("acme.board");
        let Eligibility::Eligible(spec) = eligibility::check_installed(&kit.ctx, &record)
            .await
            .expect("check")
        else {
            panic!("eligible");
        };
        let started = kit.fake().start(*spec, update.token.clone()).await;
        assert!(matches!(started, Err(LifecycleError::SwitchRevoked { .. })));
        // The old lease's drop does not release the new owner.
        drop(update);
        let serial = hold(&kit.ctx.switches.entries)
            .get(&board)
            .map(|entry| entry.serial);
        assert_eq!(serial, Some(disable.serial));
    }

    #[tokio::test]
    async fn transition_disable_writes_the_stop_intent_before_draining() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        set_enabled(&kit.ctx, &id("acme.board"), false)
            .await
            .expect("disable");
        let intents = kit.lifecycle.intents();
        assert!(matches!(
            intents.last(),
            Some(Some(StopIntent::Disable { .. }))
        ));
        let record = kit.record("acme.board");
        assert!(!record.enabled);
        assert_eq!(record.stop_intent, None);
        let revokes = kit.revokes("acme.board");
        assert_eq!(
            revokes.last().map(|(_, reason)| *reason),
            Some(RevokeReason::Disabled)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn transition_disable_reports_a_failed_intent_write_but_stays_invalid() {
        use std::os::unix::fs::PermissionsExt;
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let starts = kit.starts("acme.board");
        let root = kit.layout().root().to_path_buf();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        let result = set_enabled(&kit.ctx, &id("acme.board"), false).await;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert!(result.is_err(), "the intent write failed");
        assert!(!kit.revokes("acme.board").is_empty(), "invalid in memory");
        assert_eq!(kit.starts("acme.board"), starts, "nothing restarts");
    }

    #[tokio::test]
    async fn transition_startup_replays_stop_intents_before_running_code() {
        let kit = Kit::new().await;
        for name in ["one", "two", "three", "four"] {
            let raw = format!("acme.{name}");
            kit.install_manifest(name, &minimal_manifest_json(&raw), &[])
                .await;
        }
        let mut records = kit.records();
        let intents = [
            ("acme.one", StopIntent::Disable { requested_at_ms: 1 }),
            ("acme.two", StopIntent::Uninstall { requested_at_ms: 1 }),
            ("acme.three", StopIntent::Suspend { requested_at_ms: 1 }),
            (
                "acme.four",
                StopIntent::PauseForDevLink {
                    link: codeg_extension::ids::LinkGeneration::new(1),
                    requested_at_ms: 1,
                },
            ),
        ];
        for (raw, intent) in intents {
            records
                .extensions
                .get_mut(&id(raw))
                .expect("record")
                .stop_intent = Some(intent);
        }
        kit.put_records(&records);
        let before: Vec<usize> = ["acme.one", "acme.two", "acme.three", "acme.four"]
            .iter()
            .map(|raw| kit.starts(raw))
            .collect();

        let report = kit.installer.startup().await.expect("startup");
        assert_eq!(report.replayed_stops.len(), 4);
        let one = kit.record("acme.one");
        assert!(!one.enabled && one.stop_intent.is_none());
        assert!(kit.records().get(&id("acme.two")).is_none());
        assert!(!kit.layout().install_dir(&id("acme.two")).exists());
        // An older Codeg's suspension: dropped, and it runs again.
        assert_eq!(kit.record("acme.three").stop_intent, None);
        assert_eq!(kit.record("acme.four").stop_intent, None);
        assert_eq!(kit.starts("acme.one"), before[0]);
        assert_eq!(kit.starts("acme.two"), before[1]);
        assert_eq!(kit.starts("acme.three"), before[2] + 1);
        assert_eq!(kit.starts("acme.four"), before[3] + 1);
        kit.installer.shutdown().await;
    }

    #[tokio::test]
    async fn transition_every_activation_goes_through_the_eligibility_check() {
        let kit = Kit::new().await;
        let dir = package_with_readme(&kit, "board", "acme.board", "# Board\n");
        let spec = kit.serve(&dir);
        kit.install(spec).await;
        let starts = kit.starts("acme.board");
        std::fs::remove_dir_all(kit.revision_dir("acme.board")).expect("delete");
        let board = instance("acme.board");

        set_enabled(&kit.ctx, &id("acme.board"), true)
            .await
            .expect("enable");
        restart(&kit.ctx, &board).await.expect("restart");
        for cause in [
            ActivationCause::Update,
            ActivationCause::Restore,
            ActivationCause::Rollback,
            ActivationCause::SettingsRepaired,
        ] {
            let lease = acquire(&kit.ctx, &board, SwitchOp::Restart)
                .await
                .expect("lease");
            let result = activate(&kit.ctx, &lease, cause).await.expect("activate");
            assert!(
                matches!(
                    result,
                    ActivationResult::Blocked(Ineligible::BrokenPackage { .. })
                ),
                "{cause:?}: {result:?}"
            );
        }
        let report = startup(&kit.ctx).await.expect("startup");
        assert!(report
            .blocked
            .iter()
            .any(|(instance, reason)| *instance == board
                && matches!(reason, Ineligible::BrokenPackage { .. })));
        assert_eq!(
            kit.starts("acme.board"),
            starts,
            "nothing unreadable ever starts"
        );
        shutdown(&kit.ctx).await;
    }

    #[tokio::test]
    async fn transition_update_switches_revision_and_settings_in_one_write() {
        let kit = Kit::new().await;
        let v1 = with_settings(
            code_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [field("limit", "integer")] }),
        );
        let (spec, dir) = kit
            .install_manifest("board", &v1, &[("dist/index.js", b"one".as_slice())])
            .await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        let mut values = Map::new();
        values.insert("limit".to_owned(), json!(5));
        access
            .write_values(&board, &view.target, values)
            .await
            .expect("write");
        let before = kit.record("acme.board");

        // Planning writes nothing: the new snapshot is written under the
        // same lock acquisition as the record write that names it, so a
        // crash (or another Codeg's startup recovery) in between finds no
        // unreferenced snapshot of this switch.
        let mut v2 = with_settings(
            code_manifest_json("acme.board"),
            json!({ "version": 2, "fields": [field("limit", "integer")] }),
        );
        v2["version"] = json!("1.1.0");
        codeg_extension::testing::install::write_package(
            &dir,
            &v2,
            &[("dist/index.js", b"two".as_slice())],
        )
        .expect("v2");
        let manifest = Arc::new(store::read_manifest(&dir).expect("manifest"));
        let lease = acquire(&kit.ctx, &board, SwitchOp::Update)
            .await
            .expect("lease");
        let snapshots_before =
            store::latest_settings_generation(kit.layout(), &board).expect("snapshots");
        let plan = settings::plan_switch(
            &kit.ctx,
            &board,
            before.settings,
            manifest,
            &dir,
            &lease.token,
        )
        .await
        .expect("plan");
        drop(lease);
        let planned = plan.write.expect("the values carry over");
        assert_eq!(planned.schema_version, 2);
        assert_eq!(planned.values.get("limit"), Some(&json!(5)));
        assert!(plan.repair.is_none());
        assert_eq!(
            store::latest_settings_generation(kit.layout(), &board).expect("snapshots"),
            snapshots_before,
            "nothing is written before the record write"
        );
        assert_eq!(kit.record("acme.board"), before);

        // The real update: revision and settings together.
        kit.install(spec).await;
        let after = kit.record("acme.board");
        assert_ne!(after.content_sha256, before.content_sha256);
        let binding = after.settings.expect("settings");
        assert_eq!(binding.schema_version, 2);
        assert_ne!(Some(binding), before.settings);
        assert_eq!(
            after.previous.map(|previous| previous.content_sha256),
            Some(before.content_sha256)
        );
    }

    #[tokio::test]
    async fn transition_failed_update_restarts_the_old_revision_only_when_still_owned() {
        let kit = Kit::new().await;
        let (spec, dir) = kit
            .install_manifest(
                "board",
                &code_manifest_json("acme.board"),
                &[("dist/index.js", b"one".as_slice())],
            )
            .await;
        let board = instance("acme.board");
        let old = kit.record("acme.board");

        // The new revision fails to start: back to the old one, started.
        let mut v2 = code_manifest_json("acme.board");
        v2["version"] = json!("1.1.0");
        codeg_extension::testing::install::write_package(
            &dir,
            &v2,
            &[("dist/index.js", b"two".as_slice())],
        )
        .expect("v2");
        kit.fake().fail_next_start(
            board.clone(),
            LifecycleError::StartFailed {
                instance: board.clone(),
                message: "boom".to_owned(),
            },
        );
        let starts = kit.starts("acme.board");
        let preview = kit.preview(spec.clone()).await;
        let failed = kit
            .installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await;
        assert!(failed.is_err());
        assert_eq!(kit.record("acme.board").content_sha256, old.content_sha256);
        assert_eq!(
            kit.starts("acme.board"),
            starts + 2,
            "the new one failed, the old one started"
        );

        // The same, but a Disable took the switch over meanwhile: nothing
        // starts again and the record is disabled.
        let ctx_id = id("acme.board");
        kit.lifecycle.at_next_start(Box::new(
            move |ctx: Arc<ExtensionsCtx>| -> BoxFuture<'static, ()> {
                Box::pin(async move {
                    let _ = set_enabled(&ctx, &ctx_id, false).await;
                })
            },
        ));
        let starts = kit.starts("acme.board");
        let preview = kit.preview(spec).await;
        let _ = kit
            .installer
            .confirm_install(&preview.preview_id, &preview.preview.consent_sha256)
            .await;
        assert!(!kit.record("acme.board").enabled);
        assert_eq!(
            kit.starts("acme.board"),
            starts + 1,
            "only the attempt that was taken over"
        );
    }

    #[tokio::test]
    async fn transition_uninstall_removes_files_record_and_secrets() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            minimal_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [{ "key": "token", "type": "string", "secret": true, "title": { "en": "Token" } }] }),
        );
        kit.install_manifest("board", &manifest, &[]).await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_secret(
                &board,
                &view.target,
                &codeg_extension::settings::SettingKey::new("token").expect("key"),
                Some(codeg_extension::settings::SecretValue::new("s3cret")),
            )
            .await
            .expect("secret");
        let data = kit.layout().data_dir(&board);
        std::fs::create_dir_all(&data).expect("data");
        std::fs::write(data.join("x"), b"x").expect("data file");
        assert!(!kit.secrets.is_empty());

        let removed = uninstall(&kit.ctx, &id("acme.board"))
            .await
            .expect("uninstall");
        assert!(removed.removed);
        assert!(kit.records().get(&id("acme.board")).is_none());
        assert!(!kit.layout().install_dir(&id("acme.board")).exists());
        assert!(!data.exists());
        assert!(!kit.layout().settings_dir(&board).exists());
        assert!(kit.secrets.is_empty());
        let index = super::super::secrets_index::read_index(kit.layout()).expect("index");
        assert!(index.instances.is_empty());
        assert!(
            !uninstall(&kit.ctx, &id("acme.board"))
                .await
                .expect("again")
                .removed
        );
    }

    // E2Efix6 (E2E-E W-1): a directory that cannot be moved away (a file
    // held open on Windows; here a read-only parent) does not stop the
    // uninstall: the record and the secrets go, the extension is not left
    // "stopping"; the directory stays until the next startup's recovery, and
    // a fresh install of the id before that does not inherit it.
    #[cfg(unix)]
    #[tokio::test]
    async fn transition_uninstall_leaves_files_in_use_for_the_next_startup() {
        use std::os::unix::fs::PermissionsExt;
        let kit = Kit::new().await;
        let manifest = with_settings(
            minimal_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [{ "key": "token", "type": "string", "secret": true, "title": { "en": "Token" } }] }),
        );
        let board = instance("acme.board");
        let data = kit.layout().data_dir(&board);
        let data_root = data.parent().expect("data root").to_path_buf();
        let uninstall_holding_data = |kit: &Kit| {
            std::fs::create_dir_all(&data).expect("data");
            std::fs::write(data.join("x"), b"x").expect("data file");
            std::fs::set_permissions(&data_root, std::fs::Permissions::from_mode(0o555))
                .expect("chmod");
            let ctx = Arc::clone(&kit.ctx);
            async move { uninstall(&ctx, &id("acme.board")).await }
        };

        kit.install_manifest("board", &manifest, &[]).await;
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_secret(
                &board,
                &view.target,
                &codeg_extension::settings::SettingKey::new("token").expect("key"),
                Some(codeg_extension::settings::SecretValue::new("s3cret")),
            )
            .await
            .expect("secret");
        let removed = uninstall_holding_data(&kit).await;
        std::fs::set_permissions(&data_root, std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        assert!(removed.expect("the uninstall goes through").removed);
        assert!(kit.records().get(&id("acme.board")).is_none());
        assert!(!kit.layout().install_dir(&id("acme.board")).exists());
        assert!(kit.secrets.is_empty());
        assert!(data.join("x").is_file(), "left for the next startup");

        // The next startup removes what no record names.
        let restarted = kit.reopen().await;
        restarted.startup().await.expect("startup");
        assert!(!data.exists(), "removed at startup");
        restarted.shutdown().await;

        // Left again, then a fresh install of the id before any startup.
        kit.install_manifest("board", &manifest, &[]).await;
        let removed = uninstall_holding_data(&kit).await;
        std::fs::set_permissions(&data_root, std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        assert!(removed.expect("uninstalled").removed);
        assert!(data.join("x").is_file());
        kit.install_manifest("board", &manifest, &[]).await;
        assert!(
            !data.join("x").exists(),
            "the new install does not inherit it"
        );
        assert_eq!(kit.record("acme.board").stop_intent, None);
    }

    #[tokio::test]
    async fn transition_restart_mints_a_new_activation() {
        let kit = Kit::new().await;
        kit.fake()
            .queue_activation_id(ActivationId::new("a1").expect("id"));
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        kit.fake()
            .queue_activation_id(ActivationId::new("a2").expect("id"));
        let board = instance("acme.board");
        restart(&kit.ctx, &board).await.expect("restart");
        let revokes = kit.revokes("acme.board");
        assert_eq!(
            revokes.last().map(|(expected, _)| expected.clone()),
            Some(ExpectedActivation::Exactly(
                ActivationId::new("a1").expect("id")
            ))
        );
        assert_eq!(
            current_activation(&kit.ctx, &board).map(|activation| activation.activation),
            Some(ActivationId::new("a2").expect("id"))
        );
    }

    #[tokio::test]
    async fn transition_reload_window_is_noted_from_before_the_revoke_until_the_start() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let board = instance("acme.board");
        let fake = Arc::clone(kit.fake());
        let before = fake.switch_notes().len();
        let at_revoke: Arc<std::sync::Mutex<Option<Vec<SwitchNote>>>> = Arc::default();
        {
            let at_revoke = Arc::clone(&at_revoke);
            let fake = Arc::clone(&fake);
            kit.lifecycle
                .at_next_revoke(Box::new(move |_ctx: &Arc<ExtensionsCtx>| {
                    *hold(&at_revoke) = Some(fake.switch_notes());
                }));
        }

        restart(&kit.ctx, &board).await.expect("restart");

        // Noted before the old activation was revoked, so the hook chain
        // never finds the instance missing in between.
        let seen = hold(&at_revoke).clone().expect("revoked");
        let Some(SwitchNote::Began {
            instance: noted,
            switch,
            ..
        }) = seen[before..].first().cloned()
        else {
            panic!("not noted before the revoke: {seen:?}");
        };
        assert_eq!(noted, board);
        // One switch from start to end; it started, so it ended `Done`.
        let notes = fake.switch_notes()[before..].to_vec();
        assert!(
            notes.iter().all(|note| match note {
                SwitchNote::Began {
                    instance,
                    switch: at,
                    ..
                }
                | SwitchNote::Ended {
                    instance,
                    switch: at,
                    ..
                } => *instance == board && *at == switch,
            }),
            "{notes:?}"
        );
        assert!(matches!(
            notes.last(),
            Some(SwitchNote::Ended {
                end: SwitchEnd::Done,
                ..
            })
        ));
        assert!(!notes.iter().any(|note| matches!(
            note,
            SwitchNote::Ended {
                end: SwitchEnd::Failed,
                ..
            }
        )));
    }

    #[tokio::test]
    async fn transition_failed_reload_start_ends_its_switch_as_failed() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let board = instance("acme.board");
        let before = kit.fake().switch_notes().len();
        kit.fake().fail_next_start(
            board.clone(),
            LifecycleError::StartFailed {
                instance: board.clone(),
                message: "boom".to_owned(),
            },
        );

        restart(&kit.ctx, &board).await.expect("restart");

        let notes = kit.fake().switch_notes()[before..].to_vec();
        let failed = notes.iter().position(|note| {
            matches!(
                note,
                SwitchNote::Ended {
                    end: SwitchEnd::Failed,
                    ..
                }
            )
        });
        assert!(failed.is_some(), "{notes:?}");
        // Only the lease's own `Done` (which the lifecycle ignores) follows.
        assert!(notes[failed.unwrap_or_default() + 1..]
            .iter()
            .all(|note| matches!(
                note,
                SwitchNote::Ended {
                    end: SwitchEnd::Done,
                    ..
                }
            )));
    }

    #[tokio::test]
    async fn transition_stop_taking_over_ends_the_switch_it_took() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let board = instance("acme.board");
        let update = acquire(&kit.ctx, &board, SwitchOp::Update)
            .await
            .expect("update owns it");
        note_switch(&kit.ctx, &update, None);
        let disable = take_over(&kit.ctx, &board, SwitchOp::Disable);

        // Ended at the take-over, before the update notices: a hook chain
        // waiting for it leaves it out at once.
        assert_eq!(
            kit.fake().switch_notes().last(),
            Some(&SwitchNote::Ended {
                instance: board.clone(),
                switch: update.serial,
                end: SwitchEnd::Done,
            })
        );
        // Taken over, the update notes nothing any more.
        let count = kit.fake().switch_notes().len();
        note_switch(&kit.ctx, &update, None);
        assert_eq!(kit.fake().switch_notes().len(), count);
        drop(update);
        drop(disable);
    }

    #[tokio::test]
    async fn transition_auto_answer_switch_survives_a_restart() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let board = instance("acme.board");
        assert!(
            kit.installer.auto_answer_permissions(&board),
            "on by default"
        );
        kit.installer
            .set_auto_answer_permissions(&board, false)
            .await
            .expect("switch off");
        assert!(!kit.installer.auto_answer_permissions(&board));
        assert!(!kit.record("acme.board").auto_answer_permissions);
        let raw = std::fs::read_to_string(kit.layout().records_file()).expect("records");
        assert!(raw.contains("\"autoAnswerPermissions\": false"));

        let restarted = kit.reopen().await;
        assert!(
            !restarted.auto_answer_permissions(&board),
            "nothing read yet answers off"
        );
        restarted.startup().await.expect("startup");
        assert!(!restarted.auto_answer_permissions(&board));
        restarted.shutdown().await;
    }

    /// `minimal_manifest_json` with a page panel and `keepPagesAlive`.
    fn page_manifest(id: &str, keep: bool) -> serde_json::Value {
        let mut manifest = minimal_manifest_json(id);
        manifest["keepPagesAlive"] = keep.into();
        manifest["contributes"]["panels"] = serde_json::json!([{
            "id": "page", "title": { "en": "Page" }, "placements": ["page"],
            "ui": "declarative", "entry": "panels/page.json"
        }]);
        manifest
    }

    #[tokio::test]
    async fn transition_keep_pages_choice_is_kept_and_overrides_the_manifest() {
        let kit = Kit::new().await;
        let files: &[(&str, &[u8])] = &[("panels/page.json", br#"{"root":"a","elements":{}}"#)];
        kit.install_manifest("board", &page_manifest("acme.board", true), files)
            .await;
        kit.install_manifest("theme", &minimal_manifest_json("acme.theme"), &[])
            .await;
        let board = instance("acme.board");
        let shown = |rows: Vec<ExtensionListItem>, of: &InstanceId| {
            rows.into_iter()
                .find(|row| row.instance == *of)
                .expect("row")
                .keep_pages_alive
        };

        // Never chosen: the manifest's default; nothing without a page.
        assert_eq!(kit.installer.keep_pages_alive(&board), None);
        assert_eq!(kit.record("acme.board").keep_pages_alive, None);
        let rows = kit.installer.list().await.expect("list");
        assert_eq!(shown(rows.clone(), &board), Some(true));
        assert_eq!(shown(rows, &instance("acme.theme")), None);

        kit.installer
            .set_keep_pages_alive(&board, false)
            .await
            .expect("switch off");
        assert_eq!(kit.installer.keep_pages_alive(&board), Some(false));
        let rows = kit.installer.list().await.expect("list");
        assert_eq!(shown(rows, &board), Some(false));

        let restarted = kit.reopen().await;
        restarted.startup().await.expect("startup");
        assert_eq!(restarted.keep_pages_alive(&board), Some(false));
        assert!(matches!(
            restarted
                .set_keep_pages_alive(&instance("acme.nope"), true)
                .await,
            Err(InstallError::NotFound { .. })
        ));
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn transition_open_url_origins_are_kept_with_the_record() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let board = instance("acme.board");
        assert!(kit
            .installer
            .open_url_origins(&board)
            .await
            .expect("origins")
            .is_empty());
        let allowed = kit
            .installer
            .set_open_url_origin(&board, "https://Acme.atlassian.net", true)
            .await
            .expect("allow");
        assert_eq!(allowed, ["https://acme.atlassian.net"]);
        let raw = std::fs::read_to_string(kit.layout().records_file()).expect("records");
        assert!(raw.contains("https://acme.atlassian.net"));
        // Only web origins.
        for refused in ["https://acme.net/path", "mailto:me@acme.net", "null"] {
            assert!(matches!(
                kit.installer
                    .set_open_url_origin(&board, refused, true)
                    .await,
                Err(InstallError::InvalidRequest { .. })
            ));
        }
        let restarted = kit.reopen().await;
        restarted.startup().await.expect("startup");
        assert_eq!(
            restarted.open_url_origins(&board).await.expect("origins"),
            ["https://acme.atlassian.net"]
        );
        let removed = restarted
            .set_open_url_origin(&board, "https://acme.atlassian.net", false)
            .await
            .expect("remove");
        assert!(removed.is_empty());
        assert!(matches!(
            restarted.open_url_origins(&instance("acme.nope")).await,
            Err(InstallError::NotFound { .. })
        ));
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn transition_uninstall_deletes_the_instance_storage_rows() {
        use crate::db::entities::extension_storage;
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        for instance in ["acme.board", "dev:acme.board", "acme.other"] {
            extension_storage::ActiveModel {
                instance_id: Set(instance.to_owned()),
                key: Set("k".to_owned()),
                value: Set("1".to_owned()),
                updated_at: Set(chrono::Utc::now()),
                ..Default::default()
            }
            .insert(&kit.ctx.db)
            .await
            .expect("row");
        }
        uninstall(&kit.ctx, &id("acme.board"))
            .await
            .expect("uninstall");
        let mut left: Vec<String> = extension_storage::Entity::find()
            .all(&kit.ctx.db)
            .await
            .expect("rows")
            .into_iter()
            .map(|row| row.instance_id)
            .collect();
        left.sort();
        assert_eq!(left, ["acme.other", "dev:acme.board"]);
    }

    #[tokio::test]
    async fn transition_uninstall_deletes_the_instance_timeline_items() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let conversation = super::test_kit::seed_timeline_items(
            &kit.ctx.db,
            &["acme.board", "dev:acme.board", "acme.other"],
        )
        .await;
        let mut events = kit.events.subscribe();
        uninstall(&kit.ctx, &id("acme.board"))
            .await
            .expect("uninstall");
        assert_eq!(
            super::test_kit::timeline_instances(&kit.ctx.db).await,
            ["acme.other", "dev:acme.board"]
        );
        let seen = crate::harness::test_support::drain(&mut events);
        assert!(seen.iter().any(|(channel, payload)| {
            channel == codeg_extension::mounts::TIMELINE_CHANGED_EVENT
                && payload == &json!({ "conversationId": conversation.to_string() })
        }));
    }

    #[tokio::test]
    async fn transition_record_changes_emit_installs_changed() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let mut events = kit.events.subscribe();
        set_enabled(&kit.ctx, &id("acme.board"), false)
            .await
            .expect("disable");
        let seen = crate::harness::test_support::drain(&mut events);
        assert!(seen.iter().any(|(channel, payload)| {
            channel == codeg_extension::contrib::INSTALLS_CHANGED_EVENT
                && payload == &json!({ "instance": "acme.board" })
        }));
        assert!(kit
            .calls()
            .iter()
            .any(|call| matches!(call, LifecycleCall::RevokeAndDrain { .. })));
    }

    #[tokio::test]
    async fn transition_activation_reads_each_secret_once() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            code_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [
                { "key": "token", "type": "string", "secret": true, "required": true, "title": { "en": "Token" } },
                { "key": "other", "type": "string", "secret": true, "title": { "en": "Other" } }
            ] }),
        );
        kit.install_manifest("board", &manifest, &[("dist/index.js", b"x".as_slice())])
            .await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_secret(
                &board,
                &view.target,
                &codeg_extension::settings::SettingKey::new("token").expect("key"),
                Some(codeg_extension::settings::SecretValue::new("s3cret")),
            )
            .await
            .expect("secret");
        let lease = take_over(&kit.ctx, &board, SwitchOp::Restart);
        drain_logged(&kit.ctx, &lease, RevokeReason::Reloaded).await;
        kit.secrets
            .reads
            .store(0, std::sync::atomic::Ordering::SeqCst);
        let ActivationResult::Activated(outcome) =
            activate(&kit.ctx, &lease, ActivationCause::Restart)
                .await
                .expect("activate")
        else {
            panic!("activated");
        };
        // The check and the start values from one read of each secret field.
        assert_eq!(
            kit.secrets.reads.load(std::sync::atomic::Ordering::SeqCst),
            2
        );
        let launch = kit
            .fake()
            .launch_settings(&outcome.activation)
            .expect("launch settings");
        assert_eq!(launch.values.get("token"), Some(&json!("s3cret")));
        assert!(launch.set_secret_keys.contains("token"));
        assert!(!launch.set_secret_keys.contains("other"));
    }
}
