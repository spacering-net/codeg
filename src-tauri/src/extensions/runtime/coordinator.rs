//! The lifecycle coordinator (extensions plan §5, §10.3 "运行期状态切换",
//! §11.4.1 "生命周期协调器"): the only implementation of
//! `ExtensionLifecycle`, and the source of the current activation set.
//!
//! Owner after wave 0: R1.
//!
//! It combines R1's processes ([`ProcessSupervisor`]), R2's transport (the
//! `TransportLifecycle` it hands every process to) and the revocation gate:
//!
//! - **start** (I0, with a switch token): mint an activation id; for a
//!   resident extension spawn the process, attach it, handshake; then publish
//!   the activation with `RevocationGate::publish(…, || token.check())` and
//!   put it on the [`ActivationBoard`]. Give up, ending what was started, as
//!   soon as the token is revoked.
//! - **ensure_running** (H, EV, P2, the panel and command paths, iframe
//!   calls): for a published on-demand activation that is not running, spawn
//!   through the gate (`InFlightKind::ProcessSpawn`), handshake outside it;
//!   concurrent callers share one start.
//! - **revoke_and_drain** (I0): revoke in the gate (`RevocationGate::revoke`,
//!   which cancels every in-flight item), withdraw from the board, drain the
//!   transport (`shutdown`, 2 s, `exit`), end the process group (kill after
//!   5 s), wait for the in-flight items (MCP servers, agent processes, tool
//!   calls) to end.
//! - **crashes**: restart up to three times (0.5 s, 2 s, 5 s) with the same
//!   activation, then the instance is `errored` until a manual restart.
//! - **idle reaping**: an on-demand process with nothing in flight for 5
//!   minutes is stopped (the activation stays published). Resident ones are
//!   never reaped.
//!
//! The board changes after the gate does: a new activation is published in
//! the gate first and appears on the board right after; a revoked one is
//! revoked in the gate first.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codeg_extension::gate::{ExpectedActivation, RevocationGate};
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::protocol::{Handlers, InitializeResult};
use codeg_extension::runtime::{
    ActivationSet, ActivationSource, ActivationSpec, ActiveExtension, ExtensionLifecycle,
    LifecycleError, MigrationRequest, RevokeOutcome, RevokeReason, RuntimeHandle, RuntimeState,
    StartOutcome, SwitchToken, TransportLifecycle,
};
use codeg_extension::ExtError;
use serde_json::{Map, Value};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::dev_watch::DevWatcher;
use super::process::{LogSink, ProcessSupervisor};
use crate::commands::experimental::ExtensionsSwitch;
use crate::web::event_bridge::EventEmitter;

// ---------------------------------------------------------------------------
// The activation board
// ---------------------------------------------------------------------------

/// The published activations, as `ActivationSource` hands them out. Owned by
/// the coordinator, which is the only writer; created before it so the
/// components the coordinator needs can already read it.
pub struct ActivationBoard {
    sender: watch::Sender<Arc<ActivationSet>>,
}

impl ActivationBoard {
    /// An empty board.
    pub fn new() -> Arc<Self> {
        let (sender, _receiver) = watch::channel(Arc::new(ActivationSet::default()));
        Arc::new(Self { sender })
    }

    /// Puts `active` on the board (replacing the instance's earlier entry)
    /// and bumps the version. Call right after the gate published it.
    pub fn publish(&self, active: Arc<ActiveExtension>) {
        self.sender.send_modify(|set| {
            let mut next = (**set).clone();
            next.version += 1;
            next.active.insert(active.instance().clone(), active);
            *set = Arc::new(next);
        });
    }

    /// Takes `instance` off the board; returns what was there. Call right
    /// after the gate revoked it. A no-op (no version bump) when it is not
    /// there.
    pub fn withdraw(&self, instance: &InstanceId) -> Option<Arc<ActiveExtension>> {
        let mut removed = None;
        self.sender.send_if_modified(|set| {
            if !set.active.contains_key(instance) {
                return false;
            }
            let mut next = (**set).clone();
            removed = next.active.remove(instance);
            next.version += 1;
            *set = Arc::new(next);
            true
        });
        removed
    }
}

impl ActivationSource for ActivationBoard {
    fn current(&self) -> Arc<ActivationSet> {
        Arc::clone(&self.sender.borrow())
    }

    fn subscribe(&self) -> watch::Receiver<Arc<ActivationSet>> {
        self.sender.subscribe()
    }
}

// ---------------------------------------------------------------------------
// The coordinator
// ---------------------------------------------------------------------------

/// What the coordinator tells the rest of the root crate about the processes
/// it runs. Implemented by the contributions store (U2), which seeds the
/// status bar items and navigation badges a handshake reports.
pub trait RuntimeObserver: Send + Sync {
    /// A process of `active` completed its handshake (also after a crash
    /// restart, with the same activation). Synchronous; must not block.
    fn attached(&self, active: &ActiveExtension, result: &InitializeResult);

    /// The process of `activation` is gone (stopped, crashed, reaped). The
    /// activation itself may still be published.
    fn detached(&self, activation: &ActivationRef);
}

/// What [`Coordinator`] needs.
pub struct CoordinatorDeps {
    /// The host's revocation gate.
    pub gate: Arc<RevocationGate>,
    /// Where published activations go.
    pub board: Arc<ActivationBoard>,
    /// R2's transport.
    pub transport: Arc<dyn TransportLifecycle>,
    /// R1's processes.
    pub processes: Arc<ProcessSupervisor>,
    /// R1's development folder watcher.
    pub dev_watch: Arc<DevWatcher>,
    /// Told about handshakes and exits (the contributions store).
    pub observer: Arc<dyn RuntimeObserver>,
    /// Where the host's lines about a process go (start, crash, restart).
    pub logs: Arc<dyn LogSink>,
    /// For telling clients that an extension's runtime state changed.
    pub emitter: EventEmitter,
    /// The experimental switch: nothing starts while it is off.
    pub switch: ExtensionsSwitch,
}

/// What stopping everything did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    /// Activations revoked.
    pub revoked: usize,
    /// Processes (groups or Jobs) that had to be killed after the budget.
    pub forced: usize,
    /// Whether the budget ran out before every in-flight item ended.
    pub timed_out: bool,
}

/// The lifecycle coordinator. One per host.
pub struct Coordinator {
    deps: CoordinatorDeps,
}

impl Coordinator {
    /// A coordinator with nothing running.
    pub fn new(deps: CoordinatorDeps) -> Arc<Self> {
        Arc::new(Self { deps })
    }

    /// The board the coordinator publishes to.
    pub fn board(&self) -> &Arc<ActivationBoard> {
        &self.deps.board
    }

    /// Starts the coordinator's background work: the idle reaper of
    /// on-demand processes (5 minutes without anything in flight, plan §5).
    /// Every task ends when `shutdown` is cancelled; the host awaits the
    /// handles.
    pub fn spawn_background(self: &Arc<Self>, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
        // NOT_IMPLEMENTED(R1)
        let _ = shutdown;
        Vec::new()
    }

    /// The handlers `activation`'s process registered in its last handshake
    /// (`None` before the first handshake, and for an on-demand extension
    /// that has not run yet).
    pub fn handlers(&self, activation: &ActivationRef) -> Option<Handlers> {
        // NOT_IMPLEMENTED(R1)
        let _ = activation;
        None
    }

    /// From now on nothing starts: `start` and `ensure_running` fail with
    /// `unavailable` ("Codeg is shutting down"). Synchronous; for the first
    /// step of every exit path. Idempotent.
    pub fn begin_shutdown(&self) {
        // NOT_IMPLEMENTED(R1)
    }

    /// Revokes and drains every published activation with `reason`, all at
    /// once, within `budget`; kills what is still running when it runs out.
    /// Used when the experimental switch turns off (the records are kept) and
    /// by [`Coordinator::shutdown`].
    pub async fn stop_all(&self, reason: RevokeReason, budget: Duration) -> ShutdownReport {
        // NOT_IMPLEMENTED(R1)
        let _ = (reason, budget);
        ShutdownReport::default()
    }

    /// The coordinator's part of every exit path (plan §5 "停止流程"):
    /// [`Coordinator::begin_shutdown`], then [`Coordinator::stop_all`] with
    /// `RevokeReason::Shutdown` and `budget` (5 s), then
    /// `ProcessSupervisor::kill_all`. Idempotent.
    pub async fn shutdown(&self, budget: Duration) -> ShutdownReport {
        // NOT_IMPLEMENTED(R1)
        let _ = budget;
        ShutdownReport::default()
    }
}

impl ActivationSource for Coordinator {
    fn current(&self) -> Arc<ActivationSet> {
        self.deps.board.current()
    }

    fn subscribe(&self) -> watch::Receiver<Arc<ActivationSet>> {
        self.deps.board.subscribe()
    }
}

#[async_trait]
impl ExtensionLifecycle for Coordinator {
    async fn start(
        &self,
        spec: ActivationSpec,
        token: SwitchToken,
    ) -> Result<StartOutcome, LifecycleError> {
        // NOT_IMPLEMENTED(R1)
        let _ = (spec, token);
        Err(ExtError::not_implemented("R1").into())
    }

    async fn revoke_and_drain(
        &self,
        instance: &InstanceId,
        expected: ExpectedActivation,
        reason: RevokeReason,
    ) -> Result<RevokeOutcome, LifecycleError> {
        // NOT_IMPLEMENTED(R1)
        let _ = (instance, expected, reason);
        Err(ExtError::not_implemented("R1").into())
    }

    async fn run_migration(
        &self,
        spec: ActivationSpec,
        request: MigrationRequest,
        token: SwitchToken,
    ) -> Result<Map<String, Value>, LifecycleError> {
        // NOT_IMPLEMENTED(R1)
        let _ = (spec, request, token);
        Err(ExtError::not_implemented("R1").into())
    }

    async fn ensure_running(
        &self,
        activation: &ActivationRef,
    ) -> Result<Arc<dyn RuntimeHandle>, LifecycleError> {
        // NOT_IMPLEMENTED(R1)
        let _ = activation;
        Err(ExtError::not_implemented("R1").into())
    }

    fn runtime_state(&self, instance: &InstanceId) -> RuntimeState {
        // NOT_IMPLEMENTED(R1)
        let _ = instance;
        RuntimeState::NotRunning
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_extension::testing::{activation, active_extension, minimal_manifest};

    #[tokio::test]
    async fn runtime_activation_board_publish_withdraw_and_subscribe() {
        let board = ActivationBoard::new();
        let mut changes = board.subscribe();
        assert!(board.current().is_empty());

        let a1 = activation("acme.board", "a1");
        board.publish(Arc::new(active_extension(
            a1.clone(),
            minimal_manifest("acme.board"),
        )));
        assert!(changes.has_changed().unwrap_or(false));
        let set = changes.borrow_and_update().clone();
        assert_eq!(set.version, 1);
        assert!(set.is_current(&a1));

        assert!(board.withdraw(&a1.instance).is_some());
        assert!(board.current().is_empty());
        assert_eq!(board.current().version, 2);
        // Withdrawing what is not there changes nothing.
        assert!(board.withdraw(&a1.instance).is_none());
        assert_eq!(board.current().version, 2);
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_start_resident_publishes_after_handshake() {
        // A resident manifest (declares an event) and a FakeTransport whose
        // attach answers a handshake: start returns process_started = true;
        // the gate and the board both show the new activation, published only
        // after attach returned.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_start_on_demand_publishes_without_a_process() {
        // A manifest with only a command: start publishes, process_started =
        // false, no spawn and no attach.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_start_with_revoked_token_publishes_nothing() {
        // The token is revoked while attach is held: start returns
        // SwitchRevoked, the spawned process is ended, nothing is published.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_start_when_already_active_is_already_active() {
        // A second start for the same instance: AlreadyActive with the current
        // activation id.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_start_refused_while_switch_off_or_shutting_down() {
        // switch off, or after begin_shutdown: start fails unavailable and
        // spawns nothing.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_revoke_with_wrong_expectation_revokes_nothing() {
        // revoke_and_drain(Exactly(other id)) fails with Revoke(NotCurrent);
        // the activation stays current and its process keeps running.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_revoke_drains_transport_then_ends_process() {
        // revoke_and_drain: the gate revokes first, the board withdraws, the
        // transport's drain runs (shutdown, then exit) and the process group
        // ends; RevokeOutcome.forced is false for a cooperative process.
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_revoke_kills_after_the_stop_budget() {
        // A process ignoring shutdown: after 5 s of paused time the group is
        // killed and forced = true.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_revoke_waits_for_in_flight_items() {
        // An in-flight McpServer item registered under the activation: revoke
        // returns only after its guard is dropped (by the task watching its
        // cancellation).
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_crash_restarts_three_times_then_errored() {
        // A process that exits at once: restarts after 0.5 s, 2 s and 5 s with
        // the same activation id; after the fourth crash runtime_state is
        // Errored and nothing restarts.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_ensure_running_shares_one_start() {
        // Two concurrent ensure_running calls on an idle on-demand activation:
        // one spawn, one handshake, both get the same handle.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_ensure_running_errors() {
        // Not published: NotActive. No runtime: NoRuntime. Node too old:
        // NodeUnavailable (runtime_state NeedsNode).
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_ensure_running_spawn_is_revocable() {
        // Revoking the activation while the on-demand spawn is in flight ends
        // the process; ensure_running fails unavailable.
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_reaps_idle_on_demand_processes_only() {
        // An on-demand process idle for 5 minutes with nothing in flight is
        // stopped (activation still published, runtime_state NotRunning); a
        // resident one never is; one with a call in flight is not.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_run_migration_returns_the_object_and_publishes_nothing() {
        // run_migration with mode Migrate: settings/migrate is sent with the
        // request; the returned object is passed back; the process ends; the
        // gate and the board are unchanged.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_run_migration_failures() {
        // A non-object result, an error, a timeout (30 s) and a revoked token
        // all fail with MigrationFailed or SwitchRevoked and leave no process.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_handshake_is_reported_to_the_observer() {
        // After attach the observer's attached() gets the InitializeResult
        // (status bar and badges to seed); after the process exits, detached().
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_dev_activation_watches_its_folder() {
        // start with Revision::Dev: the DevWatcher watches the package dir for
        // that link generation; revoke with reason Unlinked unwatches it.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_stop_all_revokes_everything_and_keeps_nothing_running() {
        // Three activations: stop_all(Disabled, 5 s) revokes all three, the
        // board is empty, no process is left; revoked = 3.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_coordinator_shutdown_is_idempotent_and_refuses_new_starts() {
        // shutdown twice: the second call returns at once; start afterwards is
        // unavailable.
    }
}
