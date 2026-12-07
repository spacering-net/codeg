//! State switches (extensions plan §10.3 "运行期状态切换", step 4 and 7,
//! "回滚"; §11.4.1 `ExtensionLifecycle`, `SwitchToken`). Stream I0.
//!
//! - **Switch ownership** ([`SwitchTable`], [`acquire`], [`take_over`]):
//!   one state switch per instance at a time. The owner holds a
//!   [`SwitchLease`] carrying the `SwitchToken` it passes to
//!   `ExtensionLifecycle::start` / `run_migration`; the coordinator publishes
//!   an activation only while the token is valid. A stop (disable,
//!   uninstall, unlink, suspension) takes ownership over: the running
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
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use codeg_extension::cli_wire::{InstallConfirmResponse, UninstallResponse};
use codeg_extension::gate::ExpectedActivation;
use codeg_extension::ids::{ExtensionId, InstanceId};
// CCR(K0b-rt-1): `ExtensionListItem` is in `codeg_extension::install::view`.
use codeg_extension::install::{CleanupReplay, ExtensionListItem, InstallRecord, StopIntent};
use codeg_extension::runtime::{RevokeOutcome, RevokeReason, StartOutcome, SwitchToken};
use codeg_extension::ExtError;

use super::eligibility::Ineligible;
use super::install::PendingPreview;
use super::store::RecoveryReport;
use super::{ExtensionsCtx, InstallError};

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
    /// SRN suspended it (a stop).
    Suspend,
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
            SwitchOp::Disable | SwitchOp::Uninstall | SwitchOp::DevUnlink | SwitchOp::Suspend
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
}

/// Switch ownership of every instance. In memory: a crash leaves each
/// record either old or new, and startup replays stop intents.
#[derive(Debug, Default)]
pub struct SwitchTable {
    /// Current owners.
    pub entries: Mutex<BTreeMap<InstanceId, SwitchEntry>>,
    /// The next lease serial.
    pub next_serial: AtomicU64,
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
}

impl Drop for SwitchLease {
    fn drop(&mut self) {
        // NOT_IMPLEMENTED(I0): remove the table entry when its serial is
        // still this lease's.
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
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance, op);
    Err(ExtError::not_implemented("I0").into())
}

/// Takes ownership of `instance` whoever holds it, revoking the previous
/// owner's token. For stops only.
pub fn take_over(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId, op: SwitchOp) -> SwitchLease {
    let serial = 0;
    // NOT_IMPLEMENTED(I0): register the entry, revoke the previous token,
    // take the next serial.
    SwitchLease {
        ctx: ctx.clone(),
        instance: instance.clone(),
        op,
        token: SwitchToken::new(instance.clone()),
        serial,
    }
}

/// Whether a switch currently owns `instance` (the list shows
/// "switching").
pub fn is_switching(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId) -> bool {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance);
    false
}

/// The activation entry point: eligibility check
/// ([`super::eligibility::check_installed`] / `check_dev`), launch settings,
/// then `ExtensionLifecycle::start(spec, lease.token.clone())`. Stores the
/// blocking reason for the list when refused.
pub async fn activate(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    cause: ActivationCause,
) -> Result<ActivationResult, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, lease, cause);
    Err(ExtError::not_implemented("I0").into())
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
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance, expected, reason);
    Err(ExtError::not_implemented("I0").into())
}

/// Writes `intent` into `id`'s record (atomic, under `extensions.lock`) and
/// returns the new record. The answer to the user waits for this write.
pub async fn write_stop_intent(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    intent: StopIntent,
) -> Result<InstallRecord, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, id, intent);
    Err(ExtError::not_implemented("I0").into())
}

/// See `ExtensionInstaller::set_enabled`.
pub async fn set_enabled(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    enabled: bool,
) -> Result<ExtensionListItem, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, id, enabled);
    Err(ExtError::not_implemented("I0").into())
}

/// See `ExtensionInstaller::uninstall`.
pub async fn uninstall(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
) -> Result<UninstallResponse, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, id);
    Err(ExtError::not_implemented("I0").into())
}

/// See `ExtensionInstaller::restart`.
pub async fn restart(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<ExtensionListItem, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance);
    Err(ExtError::not_implemented("I0").into())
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
pub async fn switch_revision(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    pending: PendingPreview,
) -> Result<InstallConfirmResponse, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, lease, pending);
    Err(ExtError::not_implemented("I0").into())
}

/// Replays every unfinished stop intent (startup, after a restore):
/// `Disable` ends disabled, `Uninstall` finishes the uninstall,
/// `Suspend` ends suspended, `PauseForDevLink` resumes (links do not
/// survive a restart). Returns the ids replayed.
pub async fn replay_stop_intents(
    ctx: &Arc<ExtensionsCtx>,
) -> Result<Vec<ExtensionId>, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = ctx;
    Err(ExtError::not_implemented("I0").into())
}

/// See `ExtensionInstaller::startup`. Also spawns the reload worker
/// (`dev_link::run_reload_worker`) and the preview sweeper
/// (`install::run_preview_sweeper`) into `ctx.tasks`.
pub async fn startup(ctx: &Arc<ExtensionsCtx>) -> Result<StartupReport, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = ctx;
    Err(ExtError::not_implemented("I0").into())
}

/// See `ExtensionInstaller::shutdown`: cancels `ctx.shutdown`, joins
/// `ctx.tasks`, discards every staged preview.
pub async fn shutdown(ctx: &Arc<ExtensionsCtx>) {
    // NOT_IMPLEMENTED(I0)
    let _ = ctx;
}

/// See `ExtensionInstaller::set_auto_answer_permissions`.
pub async fn set_auto_answer_permissions(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    enabled: bool,
) -> Result<(), InstallError> {
    // NOT_IMPLEMENTED(I0)
    // CCR(K0b-hc-1): persisted in `InstallRecord` / `DevLinkRecord`.
    let _ = (ctx, instance, enabled);
    Err(ExtError::not_implemented("I0").into())
}

/// See `ExtensionInstaller::auto_answer_permissions`. Skeleton: `false`
/// (nothing answers on its own until I0 lands; the switch defaults to on).
pub fn auto_answer_permissions(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId) -> bool {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance);
    false
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_only_one_switch_owns_an_instance() {
        // acquire(Install) holds acme.board; a second acquire(Update) is
        // `Busy`; once the first lease drops, acquire succeeds.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_stop_takes_over_and_revokes_the_running_switch() {
        // An Update lease is held; take_over(Disable) revokes its token
        // (`is_valid` false), the FakeLifecycle start in progress gives up
        // with `SwitchRevoked`, and the old lease's drop does not release the
        // Disable lease.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_disable_writes_the_stop_intent_before_draining() {
        // FakeLifecycle records the revoke; at the moment of revoke the
        // record on disk already carries `StopIntent::Disable`; afterwards
        // `enabled: false` and no intent.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_disable_reports_a_failed_intent_write_but_stays_invalid() {
        // Make `records.json` unwritable: set_enabled(false) errors, yet the
        // FakeLifecycle saw the revoke (memory invalid), and nothing restarts.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_startup_replays_stop_intents_before_running_code() {
        // Records with Disable, Uninstall, Suspend and PauseForDevLink
        // intents: startup ends with disabled, removed (cleanup done),
        // suspended and resumed respectively, and FakeLifecycle.start is only
        // called for the resumed one, after every replay.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_every_activation_goes_through_the_eligibility_check() {
        // enable, startup, install, update, restore, rollback, dev link and
        // restart all call `activate`; a record whose tree hash no longer
        // matches is `Blocked(Tampered)` on every one of them.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_update_switches_revision_and_settings_in_one_write() {
        // Update with migrated settings: a crash injected before the record
        // write leaves the old revision and settings with the new snapshot
        // unreferenced (removed by recover); after the write both are new.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_failed_update_restarts_the_old_revision_only_when_still_owned() {
        // New revision fails to start: the old one restarts. Same failure
        // after a Disable took over: nothing restarts, the record is
        // disabled.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_suspended_while_working_drains_and_stays_stopped() {
        // A guard suspension arrives while an update holds the lease: the
        // update gives up, the activation is drained (FakeLifecycle
        // revoke_and_drain with reason Suspended), the record keeps
        // `suspension` and the new revision never starts.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_uninstall_removes_files_record_and_secrets() {
        // After uninstall: no record, no installs/<id>, no data/<id>, no
        // settings/<id>, the MemorySecrets keys of the id are gone and the
        // index has no entry.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn transition_restart_mints_a_new_activation() {
        // restart drains the current activation (Exactly(old id)) and the
        // FakeLifecycle publishes a different activation id.
    }
}
