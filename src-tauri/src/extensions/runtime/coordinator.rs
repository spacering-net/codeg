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
//!   resident extension spawn the process and attach it; once the extension
//!   answered `initialize`, and before the transport sends `initialized`
//!   (plan deltas D82), publish the activation with
//!   `RevocationGate::publish(…, || token.check())` and put it on the
//!   [`ActivationBoard`], so whatever the extension sends after
//!   `initialized` meets a current activation. Give up, ending what was
//!   started, as soon as the token is revoked before that.
//! - **ensure_running** (H, EV, P2, the panel and command paths, iframe
//!   calls): for a published on-demand activation that is not running, spawn
//!   through the gate (`InFlightKind::ProcessSpawn`), handshake outside it;
//!   concurrent callers share one start.
//! - **revoke_and_drain** (I0): revoke in the gate (`RevocationGate::revoke`,
//!   which cancels every in-flight item), withdraw from the board, drain the
//!   transport (`shutdown`, 2 s, `exit`), end the process group (kill after
//!   5 s), wait for the in-flight items (MCP servers, agent processes, tool
//!   calls) to end.
//!   Whatever was bound with [`Coordinator::set_revoked_hook`] (the MCP
//!   relay forgetting the activation's launch credentials) is told right
//!   after the activation left the gate, the board and the table.
//! - **replace_settings** (I0, after a settings write; plan deltas D91):
//!   swap the published activation's spec for one with the new settings,
//!   under the state lock every start reads the spec under; hand back the
//!   running process for the caller's `settings/changed`. A process that was
//!   starting with the old settings is sent `settings/changed` once it is
//!   recorded as running. Never starts anything.
//! - **crashes**: restart up to three times (0.5 s, 2 s, 5 s) with the same
//!   activation, then the instance is `errored` until a manual restart. A
//!   process that ran for [`STABLE_RUN`] before it ended starts the count
//!   over: only crashes in a row add up.
//! - **idle reaping**: an on-demand process with nothing in flight for 5
//!   minutes is stopped (the activation stays published). Resident ones are
//!   never reaped.
//!
//! The board changes after the gate does: a new activation is published in
//! the gate first and appears on the board right after; a revoked one is
//! revoked in the gate first.
//!
//! # Locks
//!
//! - `state` (a `std` mutex) is never held across an await nor while calling
//!   the gate, the transport, the observer or the event emitter.
//! - Each instance has a `tokio` mutex (its "turn") held across the whole of
//!   an on-demand start, a crash restart and an idle reap, so those three
//!   never interleave for one instance; that is how concurrent
//!   `ensure_running` callers share one start. Revocation never takes it: a
//!   start it overlaps fails at the gate instead.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use codeg_extension::api::logging::LogLevel;
use codeg_extension::api::storage::SettingsValues;
use codeg_extension::cli_wire::LogSource;
use codeg_extension::contrib::{InstallsChanged, INSTALLS_CHANGED_EVENT};
use codeg_extension::gate::{
    ExpectedActivation, InFlightKind, PublishError, Revocation, RevocationGate,
};
use codeg_extension::ids::{ActivationId, ActivationRef, InstanceId};
use codeg_extension::manifest::{RuntimeMode, RuntimeSpec};
use codeg_extension::protocol::{
    Handlers, InitializeResult, SettingsMigrateParams, SettingsMigrateResult, IDLE_RECYCLE_AFTER,
    SETTINGS_CHANGED, SETTINGS_MIGRATE, SETTINGS_MIGRATE_TIMEOUT, SHUTDOWN_GRACE, STOP_BUDGET,
};
// CCR(R1-1): `BeforeInitialized` and the third parameter of
// `TransportLifecycle::attach`.
use codeg_extension::runtime::{
    ActivationSet, ActivationSource, ActivationSpec, ActiveExtension, AttachedRuntime,
    BeforeInitialized, ExtensionLifecycle, LaunchSettings, LifecycleError, MigrationRequest,
    ProcessExit, RequestOptions, Revision, RevokeOutcome, RevokeReason, RunMode, RuntimeHandle,
    RuntimeState, SettingsDelivery, StartOutcome, SwitchEnd, SwitchToken, TransportLifecycle,
};
use codeg_extension::ExtError;
use serde_json::{Map, Value};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::dev_watch::{DevWatcher, WatchProblems};
use super::process::{
    find_node, launch_command, restart_delay, ExitNotice, LaunchCommand, LogSink, ProcessError,
    ProcessSupervisor, SpawnMode, SpawnedProcess,
};
use crate::commands::experimental::ExtensionsSwitch;
use crate::web::event_bridge::{emit_event, EventEmitter};

/// How often the idle reaper looks at the on-demand processes.
const REAP_TICK: Duration = Duration::from_secs(30);

/// In-flight items that do not keep an on-demand process from its idle
/// reap: an MCP server or an agent of the extension runs in a process tree
/// of its own (and needs nothing of the extension's process), held for a
/// whole conversation. A reap leaves the activation published, so they go
/// on running.
const REAP_IGNORES: [InFlightKind; 2] = [InFlightKind::McpServer, InFlightKind::AgentProcess];

/// How long a process must have run for its end to count as the first crash
/// again rather than one more in a row: a resident extension that crashes
/// now and then must not become `errored` on its fourth crash ever.
const STABLE_RUN: Duration = Duration::from_secs(10 * 60);

/// After a revocation killed what was left, how long it still waits for the
/// killed processes' in-flight items to end.
const KILL_SETTLE: Duration = Duration::from_secs(1);

/// How long a process whose connection closed may take to exit on its own
/// before `ensure_running` kills it.
const STALE_EXIT_WAIT: Duration = Duration::from_secs(1);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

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

    /// Takes `activation` off the board when it is what the board shows for
    /// its instance; a later activation of the instance stays. Returns
    /// whether it was there. Call right after the gate revoked it.
    pub fn withdraw_activation(&self, activation: &ActivationRef) -> bool {
        self.sender.send_if_modified(|set| {
            if !set.is_current(activation) {
                return false;
            }
            let mut next = (**set).clone();
            next.active.remove(&activation.instance);
            next.version += 1;
            *set = Arc::new(next);
            true
        })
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

/// Told about every activation the coordinator revoked, right after it left
/// the gate, the board and the coordinator's table: the MCP relay forgets
/// the activation's launch credentials. Called synchronously, with no lock
/// of the coordinator's held and outside any gate effect (also from a drop,
/// with no runtime around); it must not block nor call back into the
/// coordinator.
pub type RevokedHook = Arc<dyn Fn(&ActivationRef) + Send + Sync>;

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

/// One instance, as the coordinator knows it.
struct Instance {
    /// Serializes on-demand starts, crash restarts and idle reaps (see the
    /// module documentation).
    turn: Arc<tokio::sync::Mutex<()>>,
    /// What `runtime_state` answers.
    runtime: RuntimeState,
    /// The published activation, once published.
    current: Option<Current>,
    /// A resident start in progress (spawned or handshaking, not yet
    /// published), as it will be published: the hook chain takes it in and
    /// waits for it (plan §7.1). Set and cleared by that start while it
    /// holds the instance's turn ([`StartingMark`]).
    starting: Option<Arc<ActiveExtension>>,
    /// The latest resident starts of this instance that ended without
    /// publishing their activation (handshake failed, given up, revoked
    /// token), at most [`FAILED_STARTS_KEPT`]: a hook chain that saw one
    /// starting applies its `onError` ([`Coordinator::start_failed`]).
    failed_starts: Vec<ActivationRef>,
    /// The latest activations of this instance a stop ended (revoked for a
    /// disable, uninstall, unlink, pause, suspension or withdrawn approval,
    /// or a resident start given up before it published because a stop
    /// took its switch over), at most [`FAILED_STARTS_KEPT`]: a hook chain
    /// that took one in leaves it out ([`Coordinator::stopped`], E2Efix5).
    stopped: Vec<ActivationRef>,
    /// The switch token of the start in `starting` (set and cleared with
    /// it): once revoked, a stop took that start's switch over.
    starting_token: Option<SwitchToken>,
    /// The activation last published for this instance (set in the same
    /// step as `current`, kept after a revocation): a start whose activation
    /// is this one published, whatever became of its launch afterwards.
    last_published: Option<ActivationRef>,
    /// The state switch the installer noted as on its way to a new
    /// activation (`ExtensionLifecycle::switch_began`) and has not ended:
    /// the hook chain waits for the instance meanwhile (E2Efix5).
    switching: Option<NotedSwitch>,
    /// The latest noted switches of this instance that ended, with how, at
    /// most [`FAILED_STARTS_KEPT`]: a hook chain that waited for one that
    /// failed, or that came back only after the chain's wait, applies its
    /// `onError` ([`Coordinator::switch_failed`],
    /// [`Coordinator::switch_came_back`]).
    ended_switches: Vec<(NotedSwitch, SwitchEnd)>,
}

/// A state switch the installer noted (`ExtensionLifecycle::switch_began`).
#[derive(Debug, Clone)]
struct NotedSwitch {
    /// The installer's lease serial.
    serial: u64,
    /// The activation published while it was noted (its start), if any,
    /// with the board's version once it was on the board.
    published: Option<(ActivationRef, u64)>,
    /// The activation current when it was noted, as published: it stands in
    /// for the coming one (which hooks it declares, its `onError`) until a
    /// start of the instance is in progress.
    stand_in: Option<Arc<ActiveExtension>>,
}

/// A state switch of one instance on its way to a new activation, as the
/// hook chain sees it ([`Coordinator::switching`], E2Efix5).
#[derive(Debug, Clone)]
pub struct SwitchInProgress {
    /// The instance.
    pub instance: InstanceId,
    /// The installer's lease serial ([`Coordinator::switch_failed`] takes
    /// it).
    pub serial: u64,
    /// The activation that was current when the switch was noted (already
    /// revoked, or about to be): which hooks the instance takes part in and
    /// its `onError` until the new start is listed. `None` when nothing was
    /// current (an enable, a fresh install or link).
    pub stand_in: Option<Arc<ActiveExtension>>,
}

/// How many failed starts each instance remembers (a chain only asks about
/// starts it saw during its own wait, a few seconds at most).
const FAILED_STARTS_KEPT: usize = 8;

impl Default for Instance {
    fn default() -> Self {
        Self {
            turn: Arc::new(tokio::sync::Mutex::new(())),
            runtime: RuntimeState::NotRunning,
            current: None,
            starting: None,
            failed_starts: Vec::new(),
            stopped: Vec::new(),
            starting_token: None,
            last_published: None,
            switching: None,
            ended_switches: Vec::new(),
        }
    }
}

/// Lists a resident start as in progress ([`Coordinator::starting`]) until
/// it is dropped, i.e. until that start returned (or was dropped). Made
/// after the start took the instance's turn and dropped before it gives the
/// turn back, so whoever saw the mark and then waits for the turn waits for
/// that start's outcome. Clears only its own activation.
struct StartingMark<'a> {
    coordinator: &'a Coordinator,
    activation: ActivationRef,
    /// The start published its activation (set once its handshake hook
    /// did); otherwise the drop records it as failed.
    published: bool,
    /// Published, but the start failed after that (its process never took
    /// its settings): recorded as failed all the same.
    failed: bool,
    /// The start's switch token: a start given up because a stop took its
    /// switch over (the token is revoked) is not recorded as failed: the
    /// extension is going away, and a hook chain that saw it starting
    /// leaves it out (E2Efix5).
    token: SwitchToken,
}

impl Drop for StartingMark<'_> {
    fn drop(&mut self) {
        let mut state = self.coordinator.state();
        if let Some(entry) = state.instances.get_mut(&self.activation.instance) {
            if entry
                .starting
                .as_ref()
                .is_some_and(|active| active.activation == self.activation)
            {
                entry.starting = None;
                entry.starting_token = None;
                let published =
                    self.published || entry.last_published.as_ref() == Some(&self.activation);
                // A stop that took the switch over wins over a failure (the
                // transport's cleanup may have revoked an early publication
                // before the stop's drain got to it).
                let withdrawn = !self.token.is_valid();
                if withdrawn {
                    remember_stopped(entry, &self.activation);
                } else if self.failed || !published {
                    if entry.failed_starts.len() >= FAILED_STARTS_KEPT {
                        entry.failed_starts.remove(0);
                    }
                    entry.failed_starts.push(self.activation.clone());
                }
            }
        }
    }
}

/// A published activation.
struct Current {
    activation: ActivationRef,
    /// What every start of a process of it reads (under the state lock);
    /// `replace_settings` swaps in a copy with new settings (D91).
    spec: Arc<ActivationSpec>,
    mode: Option<RuntimeMode>,
    /// From the last handshake.
    handlers: Option<Handlers>,
    running: Option<Running>,
    /// Crashes of this activation in a row (restarts so far): at most three
    /// restarts (plan §5), then `errored`. Starts over when a process ran
    /// for [`STABLE_RUN`] before it ended.
    crashes: u32,
    /// Set once it crashed too often: no restart, no `ensure_running`.
    gave_up: Option<String>,
    /// A crash restart is scheduled and has not run yet: `ensure_running`
    /// does not start another process meanwhile (the backoff holds).
    retry_pending: bool,
    /// The last `ensure_running` (or the start): the idle reaper's clock.
    last_used: Instant,
    /// A process of this activation that was ended before it was recorded
    /// (its settings catch-up was not taken) and may not have exited yet:
    /// no other process starts until it has (never two at once, and never
    /// two on its data directory). Kept here, not by the start that ended
    /// it, so a later start waits for it too when that one was dropped.
    retiring: Option<(u64, watch::Receiver<Option<ProcessExit>>)>,
    /// The current crash restart already launched once more because its
    /// process did not take settings replaced while it started. Kept while
    /// that same retry is put back ([`Coordinator::keep_retry_pending`]);
    /// cleared only when the next crash restart is scheduled
    /// ([`exit_outcome`]): one such relaunch per crash attempt.
    retry_relaunched: bool,
}

/// The running process of a published activation.
struct Running {
    serial: u64,
    /// When it was recorded as running.
    since: Instant,
    handle: Arc<dyn RuntimeHandle>,
    /// Its exit, as the supervisor records it.
    exit: watch::Receiver<Option<ProcessExit>>,
}

#[derive(Default)]
struct State {
    instances: HashMap<InstanceId, Instance>,
    /// The settings migration runs in progress and the switch token each
    /// was given (CCR G0-1: `migration_is_live`).
    migrations: HashMap<ActivationRef, SwitchToken>,
    /// What the stops since `begin_shutdown` did.
    totals: ShutdownReport,
}

/// What the handshake hook did (it runs inside the transport's `attach`).
#[derive(Default)]
struct HookOutcome {
    /// `Some` once it tried to publish.
    published: Option<Result<(), LifecycleError>>,
    /// The observer was told about the handshake.
    observed: bool,
}

impl HookOutcome {
    fn published(&self) -> bool {
        matches!(self.published, Some(Ok(())))
    }
}

/// One process start: what it is for and how far it goes.
struct Launch<'a> {
    spec: &'a Arc<ActivationSpec>,
    activation: &'a ActivationRef,
    mode: SpawnMode,
    /// Gives the start up when revoked (until the hook published).
    token: Option<&'a SwitchToken>,
    /// Publish the activation in the handshake hook (a resident start).
    publish: bool,
    /// Record the handlers and tell the observer in the handshake hook (not
    /// for a migration).
    observe: bool,
}

/// A process that completed its handshake.
struct Launched {
    /// The spec it was started with (its `initialize.settings`).
    spec: Arc<ActivationSpec>,
    serial: u64,
    pid: Option<u32>,
    exit: watch::Receiver<Option<ProcessExit>>,
    attached: AttachedRuntime,
}

/// What `ensure_running` does next (see [`Coordinator::start_decision`]).
enum StartDecision {
    /// The process runs: use it.
    Running(Arc<dyn RuntimeHandle>),
    /// Its connection closed: retire it first.
    Stale {
        serial: u64,
        exit: watch::Receiver<Option<ProcessExit>>,
    },
    /// A process it ended (a start whose settings catch-up was not taken)
    /// may not have exited yet: wait for it first.
    Retiring {
        serial: u64,
        exit: watch::Receiver<Option<ProcessExit>>,
    },
    /// Nothing runs: start a process for this spec.
    Start(Arc<ActivationSpec>),
}

/// Why [`Coordinator::install_running`] did not record a process.
enum NotInstalled {
    /// The start failed (or the activation is no longer current); the
    /// process was ended.
    Failed(LifecycleError),
    /// Its settings were replaced while it started and its open connection
    /// refused the catch-up (a full queue): it was ended (and noted as
    /// retiring), and a process launched from the current spec is to take
    /// its place (once), after it exited.
    Relaunch,
}

/// Why a start stopped waiting for its handshake.
enum Abort {
    /// The switch token was revoked.
    Token,
    /// The spawn's gate item was cancelled: the activation was revoked.
    Revoked,
    /// Codeg is shutting down.
    Closing,
}

/// Cleans up after a process start (or a migration run) that was dropped
/// before it was decided: kills the process, tells the observer it is gone
/// when it was told about the handshake, and revokes a publication the
/// handshake hook made. The revocation itself (gate, board, table) happens
/// right here, synchronously and for exactly that activation, so a later
/// start that publishes a new activation is never touched by it; only the
/// drain that follows runs in a task (a drop cannot await).
struct Abandoned<'a> {
    coordinator: &'a Coordinator,
    serial: u64,
    activation: &'a ActivationRef,
    outcome: Arc<Mutex<HookOutcome>>,
    armed: bool,
}

impl Abandoned<'_> {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for Abandoned<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let coordinator = self.coordinator;
        coordinator.deps.processes.kill_serial(self.serial);
        let (published, observed) = {
            let outcome = lock(&*self.outcome);
            (outcome.published(), outcome.observed)
        };
        if observed {
            coordinator.deps.observer.detached(self.activation);
        }
        if !published {
            return;
        }
        let expected = ExpectedActivation::Exactly(self.activation.activation.clone());
        let revoking = match coordinator.revoke_now(
            &self.activation.instance,
            &expected,
            RevokeReason::Failed,
        ) {
            Ok(Some(revoking)) => revoking,
            // Revoked already (by whoever stopped it): nothing left here.
            Ok(None) | Err(_) => return,
        };
        let Some(this) = coordinator.me.upgrade() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            let _ = this.finish_revoke(revoking).await;
        });
    }
}

/// A revocation whose synchronous half ([`Coordinator::revoke_now`]) is done:
/// what [`Coordinator::finish_revoke`] drains.
struct Revoking {
    instance: InstanceId,
    activation: ActivationRef,
    revocation: Revocation,
    had_process: bool,
}

/// Keeps a settings migration run in [`State::migrations`] while
/// `run_migration` runs; removes it on every way out, a dropped future
/// included (CCR G0-1).
struct MigrationRegistration<'a> {
    coordinator: &'a Coordinator,
    activation: &'a ActivationRef,
}

impl Drop for MigrationRegistration<'_> {
    fn drop(&mut self) {
        self.coordinator
            .state()
            .migrations
            .remove(self.activation);
    }
}

/// The lifecycle coordinator. One per host.
pub struct Coordinator {
    deps: CoordinatorDeps,
    /// Itself, for the tasks it starts (crash restarts, handshake hooks).
    me: Weak<Coordinator>,
    state: Mutex<State>,
    /// Every process exit, from the supervisor; read by the task
    /// [`Coordinator::spawn_background`] starts.
    exits: tokio::sync::Mutex<mpsc::UnboundedReceiver<ExitNotice>>,
    /// Cancelled by [`Coordinator::begin_shutdown`].
    closing: CancellationToken,
    /// [`Coordinator::shutdown`] ran.
    shutdown_ran: AtomicBool,
    /// Bound once, after construction ([`Coordinator::set_revoked_hook`]):
    /// what it tells reaches components built after the coordinator.
    revoked_hook: OnceLock<RevokedHook>,
}

impl Coordinator {
    /// A coordinator with nothing running.
    pub fn new(deps: CoordinatorDeps) -> Arc<Self> {
        let (exit_tx, exit_rx) = mpsc::unbounded_channel();
        deps.processes.set_exit_sink(exit_tx);
        Arc::new_cyclic(|me| Self {
            deps,
            me: me.clone(),
            state: Mutex::new(State::default()),
            exits: tokio::sync::Mutex::new(exit_rx),
            closing: CancellationToken::new(),
            shutdown_ran: AtomicBool::new(false),
            revoked_hook: OnceLock::new(),
        })
    }

    /// Binds what is told about every activation this coordinator revokes
    /// (see [`RevokedHook`]), for components built after the coordinator
    /// (the MCP relay). The first call wins; later ones are ignored. A hook
    /// that reaches back to something holding the coordinator must hold it
    /// weakly.
    pub fn set_revoked_hook(&self, hook: RevokedHook) {
        let _ = self.revoked_hook.set(hook);
    }

    /// The board the coordinator publishes to.
    pub fn board(&self) -> &Arc<ActivationBoard> {
        &self.deps.board
    }

    /// Starts the coordinator's background work: the idle reaper of
    /// on-demand processes (5 minutes without anything in flight, plan §5)
    /// and the crash handling (every process exit comes through here; a
    /// process that should still run is restarted). Every task ends when
    /// `shutdown` is cancelled; the host awaits the handles.
    pub fn spawn_background(self: &Arc<Self>, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
        let exits = {
            let this = Arc::clone(self);
            let stop = shutdown.clone();
            tokio::spawn(async move { this.run_exits(stop).await })
        };
        let reaper = {
            let this = Arc::clone(self);
            tokio::spawn(async move { this.run_reaper(shutdown).await })
        };
        vec![exits, reaper]
    }

    /// The handlers `activation`'s process registered in its last handshake
    /// (`None` before the first handshake, and for an on-demand extension
    /// that has not run yet).
    pub fn handlers(&self, activation: &ActivationRef) -> Option<Handlers> {
        let state = self.state();
        let current = state
            .instances
            .get(&activation.instance)?
            .current
            .as_ref()?;
        if current.activation != *activation {
            return None;
        }
        current.handlers.clone()
    }

    /// The resident activations whose start is in progress: their process
    /// is being spawned or is handshaking, and they are not published yet
    /// (they appear on the board once the extension answered `initialize`).
    /// The hook chain takes them in as participants and waits for them
    /// through `ensure_running` (plan §7.1: a resident extension still
    /// starting is waited for). One short lock; never waits.
    ///
    /// A start lists its activation until after it published it (or gave
    /// up), so reading this first and the board second never misses one
    /// that finished in between.
    pub fn starting(&self) -> Vec<Arc<ActiveExtension>> {
        self.state()
            .instances
            .values()
            .filter_map(|entry| entry.starting.clone())
            .collect()
    }

    /// Whether `activation` was a resident start that ended without
    /// publishing (see [`Coordinator::starting`]): a hook chain that saw it
    /// in progress applies its `onError` to it. One short lock.
    pub fn start_failed(&self, activation: &ActivationRef) -> bool {
        self.state()
            .instances
            .get(&activation.instance)
            .is_some_and(|entry| entry.failed_starts.contains(activation))
    }

    /// The state switches the installer noted as on their way to a new
    /// activation (`ExtensionLifecycle::switch_began`) and has not ended,
    /// whatever they are at: the old activation may still be current, the
    /// new start may be in progress ([`Coordinator::starting`]) or
    /// published. The hook chain waits for those with neither a current
    /// activation nor a start in progress (E2Efix5). One short lock; never
    /// waits.
    pub fn switching(&self) -> Vec<SwitchInProgress> {
        self.state()
            .instances
            .iter()
            .filter_map(|(instance, entry)| {
                let noted = entry.switching.as_ref()?;
                Some(SwitchInProgress {
                    instance: instance.clone(),
                    serial: noted.serial,
                    stand_in: noted.stand_in.clone(),
                })
            })
            .collect()
    }

    /// Whether the noted switch `serial` of `instance` ended
    /// `SwitchEnd::Failed` (see [`Coordinator::switching`]). One short
    /// lock.
    pub fn switch_failed(&self, instance: &InstanceId, serial: u64) -> bool {
        self.state().instances.get(instance).is_some_and(|entry| {
            entry
                .ended_switches
                .iter()
                .any(|(noted, end)| noted.serial == serial && *end == SwitchEnd::Failed)
        })
    }

    /// Whether the noted switch `serial` of `instance` (still noted, or
    /// ended) published an activation after the board's version `after`
    /// (a chain's snapshot) that no stop has ended since: it came back, but
    /// later than that chain could wait. One that published before is the
    /// snapshot's business (it had it, or something revoked it before).
    /// One short lock.
    pub fn switch_came_back(&self, instance: &InstanceId, serial: u64, after: u64) -> bool {
        let state = self.state();
        let Some(entry) = state.instances.get(instance) else {
            return false;
        };
        let published = entry
            .switching
            .iter()
            .chain(entry.ended_switches.iter().map(|(noted, _)| noted))
            .filter(|noted| noted.serial == serial)
            .find_map(|noted| noted.published.as_ref());
        published.is_some_and(|(activation, version)| {
            *version > after && !entry.stopped.contains(activation)
        })
    }

    /// Whether a stop ended `activation` (revoked for a stop reason), or is
    /// ending it (a resident start whose switch a stop took over, given up
    /// or about to give up): a hook chain that took it in leaves it out
    /// instead of applying its `onError` (E2Efix5). One short lock.
    pub fn stopped(&self, activation: &ActivationRef) -> bool {
        self.state()
            .instances
            .get(&activation.instance)
            .is_some_and(|entry| {
                entry.stopped.contains(activation)
                    || (entry
                        .starting
                        .as_ref()
                        .is_some_and(|active| active.activation == *activation)
                        && entry
                            .starting_token
                            .as_ref()
                            .is_some_and(|token| !token.is_valid()))
            })
    }

    /// Whether `activation` is a resident start in progress (see
    /// [`Coordinator::starting`]).
    fn is_starting(&self, activation: &ActivationRef) -> bool {
        self.state()
            .instances
            .get(&activation.instance)
            .and_then(|entry| entry.starting.as_ref())
            .is_some_and(|active| active.activation == *activation)
    }

    /// Lists `activation` as a resident start in progress until the returned
    /// mark is dropped. The caller holds the instance's turn and keeps it
    /// until after the mark is gone.
    fn mark_starting(
        &self,
        spec: &ActivationSpec,
        activation: &ActivationRef,
        token: &SwitchToken,
    ) -> StartingMark<'_> {
        {
            let mut state = self.state();
            let entry = state
                .instances
                .entry(activation.instance.clone())
                .or_default();
            entry.starting = Some(Arc::new(active_from(spec, activation)));
            entry.starting_token = Some(token.clone());
        }
        StartingMark {
            coordinator: self,
            activation: activation.clone(),
            published: false,
            failed: false,
            token: token.clone(),
        }
    }

    /// From now on nothing starts: `start` and `ensure_running` fail with
    /// `unavailable` ("Codeg is shutting down"). Synchronous; for the first
    /// step of every exit path. Idempotent.
    pub fn begin_shutdown(&self) {
        self.closing.cancel();
    }

    /// Revokes and drains every published activation with `reason`, all at
    /// once, within `budget`; kills what is still running when it runs out.
    /// Used when the experimental switch turns off (the records are kept) and
    /// by [`Coordinator::shutdown`].
    ///
    /// Call it after the switch was turned off (or after
    /// [`Coordinator::begin_shutdown`]): from then on no publication passes
    /// its check, so what is current in the gate now is everything there is
    /// to stop. It takes that from the gate (for every instance the
    /// coordinator has seen; every start registers its instance before it
    /// publishes), not from the board or the table: a resident start whose
    /// handshake hook has published in the gate but not yet reached the
    /// board would otherwise be missed.
    pub async fn stop_all(&self, reason: RevokeReason, budget: Duration) -> ShutdownReport {
        let instances: Vec<InstanceId> = {
            let mut all: Vec<InstanceId> =
                self.deps.board.current().active.keys().cloned().collect();
            let state = self.state();
            for instance in state.instances.keys() {
                if !all.contains(instance) {
                    all.push(instance.clone());
                }
            }
            all
        };
        let instances: Vec<InstanceId> = instances
            .into_iter()
            .filter(|instance| self.deps.gate.current(instance).is_some())
            .collect();
        let mut report = ShutdownReport::default();
        if !instances.is_empty() {
            let revokes = instances
                .iter()
                .map(|instance| self.revoke_inner(instance, ExpectedActivation::Current, reason));
            match tokio::time::timeout(budget, futures::future::join_all(revokes)).await {
                Ok(outcomes) => {
                    for outcome in outcomes.into_iter().flatten() {
                        if outcome.revoked.is_some() {
                            report.revoked += 1;
                        }
                        if outcome.forced {
                            report.forced += 1;
                        }
                    }
                }
                Err(_elapsed) => {
                    report.timed_out = true;
                    report.revoked = instances
                        .iter()
                        .filter(|instance| self.deps.gate.current(instance).is_none())
                        .count();
                    report.forced = self.deps.processes.kill_all();
                    tracing::warn!(
                        target: "codeg_lib::extensions::runtime",
                        "[extensions] stopping every extension took longer than {} s; killed {} process(es)",
                        budget.as_secs(),
                        report.forced
                    );
                }
            }
        }
        if self.closing.is_cancelled() {
            let mut state = self.state();
            state.totals.revoked += report.revoked;
            state.totals.forced += report.forced;
            state.totals.timed_out |= report.timed_out;
        }
        report
    }

    /// The coordinator's part of every exit path (plan §5 "停止流程"):
    /// [`Coordinator::begin_shutdown`], then [`Coordinator::stop_all`] with
    /// `RevokeReason::Shutdown` and `budget` (5 s), then
    /// `ProcessSupervisor::kill_all`. Idempotent: a second call returns at
    /// once, with what the first did.
    pub async fn shutdown(&self, budget: Duration) -> ShutdownReport {
        if self.shutdown_ran.swap(true, Ordering::SeqCst) {
            return self.shutdown_report();
        }
        self.begin_shutdown();
        self.stop_all(RevokeReason::Shutdown, budget).await;
        // Whatever is left: a migration, a start that lost the race.
        let killed = self.deps.processes.kill_all();
        if killed > 0 {
            self.state().totals.forced += killed;
        }
        self.shutdown_report()
    }

    /// The last resort of an exit path whose orderly shutdown ran out of
    /// time: nothing starts any more, and every extension process (its whole
    /// process group or Job) is killed now, without waiting for anything.
    pub fn kill_now(&self) -> usize {
        self.begin_shutdown();
        // Closed first: a start past its checks cannot slip a process in
        // after the kill pass.
        self.deps.processes.close_and_kill_all()
    }

    /// What every stop since [`Coordinator::begin_shutdown`] did together
    /// (all zero before). The server's shutdown path reports it, since
    /// `ExtensionHost::shutdown` returns nothing.
    pub fn shutdown_report(&self) -> ShutdownReport {
        self.state().totals.clone()
    }

    // -- internals --------------------------------------------------------------

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn is_closing(&self) -> bool {
        self.closing.is_cancelled()
    }

    /// `unavailable` while Codeg shuts down or the experimental switch is
    /// off. Synchronous and lock-free: also the check inside a publication.
    fn refuse_if_closed(&self) -> Result<(), LifecycleError> {
        if self.is_closing() {
            return Err(ExtError::unavailable("Codeg is shutting down").into());
        }
        if !self.deps.switch.is_on() {
            return Err(ExtError::unavailable("Experimental: Extensions is off").into());
        }
        Ok(())
    }

    /// The check a publication runs under the gate's write lock: the switch
    /// token, then [`Self::refuse_if_closed`].
    fn publish_check(&self, token: Option<&SwitchToken>) -> Result<(), LifecycleError> {
        if let Some(token) = token {
            token.check()?;
        }
        self.refuse_if_closed()
    }

    fn turn(&self, instance: &InstanceId) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            &self
                .state()
                .instances
                .entry(instance.clone())
                .or_default()
                .turn,
        )
    }

    /// Tells every client that `instance`'s row changed (its runtime state).
    fn emit_changed(&self, instance: &InstanceId) {
        emit_event(
            &self.deps.emitter,
            INSTALLS_CHANGED_EVENT,
            InstallsChanged {
                instance: Some(instance.clone()),
            },
        );
    }

    /// Sets `instance`'s runtime state, telling the clients when it changed.
    fn set_runtime(&self, instance: &InstanceId, runtime: RuntimeState) {
        let changed = {
            let mut state = self.state();
            let entry = state.instances.entry(instance.clone()).or_default();
            if entry.runtime == runtime {
                false
            } else {
                entry.runtime = runtime;
                true
            }
        };
        if changed {
            self.emit_changed(instance);
        }
    }

    /// A line of the instance's log about its process.
    fn host_line(&self, instance: &InstanceId, level: LogLevel, message: &str) {
        self.deps
            .logs
            .append(instance, level, LogSource::Host, message);
    }

    /// The command for `spec`: finds Node first when it needs it.
    async fn prepare_command(
        &self,
        spec: &ActivationSpec,
    ) -> Result<LaunchCommand, LifecycleError> {
        let node = match spec.manifest.runtime.as_ref() {
            None => {
                return Err(LifecycleError::NoRuntime {
                    instance: spec.instance.clone(),
                })
            }
            Some(RuntimeSpec::Node { node, .. }) => Some(
                find_node(node)
                    .await
                    .map_err(|error| process_error(&spec.instance, error))?,
            ),
            Some(RuntimeSpec::Binary { .. }) => None,
        };
        launch_command(spec, node.as_ref()).map_err(|error| process_error(&spec.instance, error))
    }

    /// Spawns a process for `launch` and runs its handshake. On any failure
    /// the process is ended (and a publication the hook made is revoked);
    /// nothing is left behind.
    async fn launch(&self, launch: Launch<'_>) -> Result<Launched, LifecycleError> {
        let Launch {
            spec,
            activation,
            mode,
            token,
            publish,
            observe,
        } = launch;
        let instance = &spec.instance;
        let command = self.prepare_command(spec).await?;
        // The Node probe awaited: check again right before spawning, so a
        // start whose token was revoked, or a shutdown (or switch-off) begun
        // meanwhile, launches nothing. Nothing awaits between this check and
        // the spawn; anything later is caught by the select below.
        self.publish_check(token)?;
        let SpawnedProcess {
            serial,
            pid,
            attachment,
            exit,
            cancelled,
        } = self
            .deps
            .processes
            .spawn_process(activation, &command, mode)
            .map_err(|error| process_error(instance, error))?;

        let outcome = Arc::new(Mutex::new(HookOutcome::default()));
        // Until this start is decided, dropping it (a caller that timed out)
        // must not strand the process or a publication the hook made.
        let mut abandoned = Abandoned {
            coordinator: self,
            serial,
            activation,
            outcome: Arc::clone(&outcome),
            armed: true,
        };
        let hook = (publish || observe).then(|| {
            self.handshake_hook(activation, spec, token.cloned(), serial, publish, &outcome)
        });
        // CCR(R1-1): the hook runs after the answer to `initialize`, before
        // `initialized` is sent.
        let mut attach = self
            .deps
            .transport
            .attach(attachment, Arc::clone(spec), hook);
        let mut watch_token = token.is_some();
        let mut watch_closing = true;
        let result = loop {
            tokio::select! {
                result = &mut attach => break Ok(result),
                () = token_revoked(token), if watch_token => {
                    // Once published, the stop that revoked the token revokes
                    // the activation too; the handshake is all but done.
                    if lock(&*outcome).published() {
                        watch_token = false;
                    } else {
                        break Err(Abort::Token);
                    }
                }
                () = cancelled.cancelled() => break Err(Abort::Revoked),
                () = self.closing.cancelled(), if watch_closing => {
                    if lock(&*outcome).published() {
                        watch_closing = false;
                    } else {
                        break Err(Abort::Closing);
                    }
                }
            }
        };
        drop(attach);
        // A handshake that failed says how its process ended, if it did right
        // away (E2E-E L-1); waited for while `abandoned` still cleans up.
        let result = match result {
            Ok(Err(mut error)) => {
                error.message = with_exit(error.message, exit.clone()).await;
                Ok(Err(error))
            }
            other => other,
        };
        // Decided: from here on this function cleans up itself.
        abandoned.disarm();

        let (published, observed) = {
            let outcome = lock(&*outcome);
            (outcome.published.clone(), outcome.observed)
        };
        let failure = match result {
            Ok(Ok(attached)) => {
                return Ok(Launched {
                    spec: Arc::clone(spec),
                    serial,
                    pid,
                    exit,
                    attached,
                })
            }
            Ok(Err(error)) => match &published {
                // The hook refused (token revoked, already active, closing).
                Some(Err(refused)) => refused.clone(),
                _ => LifecycleError::StartFailed {
                    instance: instance.clone(),
                    message: error.message,
                },
            },
            Err(Abort::Token) => LifecycleError::SwitchRevoked {
                instance: instance.clone(),
            },
            Err(Abort::Revoked) => LifecycleError::NotActive {
                activation: activation.clone(),
            },
            Err(Abort::Closing) => ExtError::unavailable("Codeg is shutting down").into(),
        };
        // Not handed out: end it.
        self.deps.processes.kill_serial(serial);
        if observed {
            self.deps.observer.detached(activation);
        }
        if matches!(published, Some(Ok(()))) {
            let _ = self
                .revoke_inner(
                    instance,
                    ExpectedActivation::Exactly(activation.activation.clone()),
                    RevokeReason::Failed,
                )
                .await;
        }
        Err(failure)
    }

    /// The hook the transport calls once the extension answered
    /// `initialize`, before it sends `initialized` (plan deltas D82).
    #[allow(clippy::too_many_arguments)]
    fn handshake_hook(
        &self,
        activation: &ActivationRef,
        spec: &Arc<ActivationSpec>,
        token: Option<SwitchToken>,
        serial: u64,
        publish: bool,
        outcome: &Arc<Mutex<HookOutcome>>,
    ) -> BeforeInitialized {
        let me = self.me.clone();
        let activation = activation.clone();
        let spec = Arc::clone(spec);
        let outcome = Arc::clone(outcome);
        Box::new(move |result: &InitializeResult| -> Result<(), ExtError> {
            let Some(this) = me.upgrade() else {
                return Err(ExtError::unavailable("the extension runtime is gone"));
            };
            this.on_handshake(
                &activation,
                &spec,
                token.as_ref(),
                serial,
                publish,
                result,
                &outcome,
            )
        })
    }

    /// What the handshake hook does: for a resident start, publish the
    /// activation (with the switch token's check), hand the process its
    /// in-flight item and put the activation on the board; then record the
    /// handlers and tell the observer, so the status bar and badge seeds land
    /// before anything the extension sends after `initialized`.
    #[allow(clippy::too_many_arguments)]
    fn on_handshake(
        &self,
        activation: &ActivationRef,
        spec: &Arc<ActivationSpec>,
        token: Option<&SwitchToken>,
        serial: u64,
        publish: bool,
        result: &InitializeResult,
        outcome: &Mutex<HookOutcome>,
    ) -> Result<(), ExtError> {
        let active = Arc::new(active_from(spec, activation));
        if publish {
            let published = self
                .deps
                .gate
                .publish(activation.clone(), || self.publish_check(token));
            if let Err(error) = published {
                let error = publish_error(error);
                let reply = ExtError::from(error.clone());
                lock(outcome).published = Some(Err(error));
                return Err(reply);
            }
            lock(outcome).published = Some(Ok(()));
            // The process's own in-flight item, now that its activation is
            // current. A revocation in between already stops it by
            // activation (`ProcessSupervisor::stop`).
            if let Ok(committed) = self.deps.gate.commit(
                std::slice::from_ref(activation),
                InFlightKind::ProcessSpawn,
                |_| Ok::<(), ExtError>(()),
            ) {
                // `false`: it exited already; its exit is handled once the
                // start records it.
                let _ = self.deps.processes.adopt(serial, committed.guard);
            }
            self.deps.board.publish(Arc::clone(&active));
            self.record_published(spec, activation);
            if !self.deps.gate.is_valid(activation) {
                // Revoked right after publishing: that revocation may have
                // withdrawn before the board saw it.
                self.withdraw_if_current(activation);
            }
        }
        self.record_handlers(activation, &result.handlers);
        lock(outcome).observed = true;
        self.deps.observer.attached(&active, result);
        Ok(())
    }

    /// Makes `activation` the instance's current one in the coordinator's
    /// table (right after the gate published it).
    fn record_published(&self, spec: &Arc<ActivationSpec>, activation: &ActivationRef) {
        let mut state = self.state();
        let entry = state
            .instances
            .entry(activation.instance.clone())
            .or_default();
        entry.last_published = Some(activation.clone());
        // The switch on its way to a new activation (E2Efix5) got there. The
        // board already has it (it is published first): its version now is
        // at least the one that added it.
        if let Some(noted) = entry.switching.as_mut() {
            noted.published = Some((activation.clone(), self.deps.board.current().version));
        }
        entry.current = Some(Current {
            activation: activation.clone(),
            spec: Arc::clone(spec),
            mode: spec.manifest.runtime_mode(),
            handlers: None,
            running: None,
            crashes: 0,
            gave_up: None,
            retry_pending: false,
            last_used: Instant::now(),
            retiring: None,
            retry_relaunched: false,
        });
    }

    fn record_handlers(&self, activation: &ActivationRef, handlers: &Handlers) {
        let mut state = self.state();
        let current = state
            .instances
            .get_mut(&activation.instance)
            .and_then(|entry| entry.current.as_mut())
            .filter(|current| current.activation == *activation);
        if let Some(current) = current {
            current.handlers = Some(handlers.clone());
        }
    }

    /// Takes `activation` off the board and out of the table, if it is
    /// still what they show.
    fn withdraw_if_current(&self, activation: &ActivationRef) {
        self.deps.board.withdraw_activation(activation);
        let mut state = self.state();
        if let Some(entry) = state.instances.get_mut(&activation.instance) {
            if entry
                .current
                .as_ref()
                .is_some_and(|current| current.activation == *activation)
            {
                entry.current = None;
            }
        }
    }

    /// Records the handshaken process as `activation`'s running one. Fails
    /// (ending it) when the activation is no longer current.
    ///
    /// When its settings were replaced while it started (it was given the
    /// old ones), it is sent `settings/changed` with the current ones before
    /// it is recorded (D91), and recorded only once no replacement came
    /// after the last values it was sent (checked under the lock
    /// `replace_settings` takes). So either a replacement returned this
    /// process's handle (its caller tells it, after every catch-up queued
    /// here) or this tells it, never neither and never out of order.
    /// Synchronous: nothing can drop it halfway.
    ///
    /// A catch-up the connection does not take ends the process: a closed
    /// connection fails the start ([`LifecycleError::StartFailed`], like a
    /// process that exited during its handshake); an open one that refused
    /// it (a full queue) or any other refusal asks the caller to launch
    /// again from the current spec ([`NotInstalled::Relaunch`]), which needs
    /// no catch-up.
    fn install_running(
        &self,
        activation: &ActivationRef,
        launched: Launched,
    ) -> Result<Arc<dyn RuntimeHandle>, NotInstalled> {
        let Launched {
            spec,
            serial,
            pid,
            exit,
            attached,
        } = launched;
        let handle = Arc::clone(&attached.handle);
        // The spec whose settings the process has (its start, then each
        // catch-up queued below).
        let mut told = spec;
        let installed = loop {
            let newer = {
                let mut state = self.state();
                let Some(entry) = state.instances.get_mut(&activation.instance) else {
                    break false;
                };
                let Some(current) = entry
                    .current
                    .as_mut()
                    .filter(|current| current.activation == *activation)
                else {
                    break false;
                };
                if Arc::ptr_eq(&current.spec, &told) {
                    current.running = Some(Running {
                        serial,
                        since: Instant::now(),
                        handle: Arc::clone(&handle),
                        exit: exit.clone(),
                    });
                    current.last_used = Instant::now();
                    entry.runtime = RuntimeState::Running { pid };
                    break true;
                }
                Arc::clone(&current.spec)
            };
            // Outside the state lock (the transport is never called under
            // it); the loop records the process only if nothing newer came
            // meanwhile.
            if let Err(error) =
                self.send_settings_changed(activation, &*handle, newer.settings.values.clone())
            {
                // Read before it is ended: ending it closes the connection,
                // and a refusal on an open one is a relaunch, not a crash.
                let open = handle.is_open();
                self.deps.processes.kill_serial(serial);
                self.note_retiring(activation, serial, &exit);
                // Its handshake was reported; it never ran.
                self.deps.observer.detached(activation);
                if !self.deps.gate.is_valid(activation) {
                    return Err(NotInstalled::Failed(LifecycleError::NotActive {
                        activation: activation.clone(),
                    }));
                }
                if !open {
                    return Err(NotInstalled::Failed(LifecycleError::StartFailed {
                        instance: activation.instance.clone(),
                        message: format!(
                            "the process closed its connection while starting ({error})"
                        ),
                    }));
                }
                return Err(NotInstalled::Relaunch);
            }
            told = newer;
        };
        if !installed || !self.deps.gate.is_valid(activation) {
            self.deps.processes.kill_serial(serial);
            return Err(NotInstalled::Failed(LifecycleError::NotActive {
                activation: activation.clone(),
            }));
        }
        self.emit_changed(&activation.instance);
        let started_line = match pid {
            Some(pid) => format!("running (pid {pid})"),
            None => "running".to_owned(),
        };
        self.host_line(&activation.instance, LogLevel::Info, &started_line);
        // It may have exited during the handshake already: that exit was not
        // matched to it yet.
        let exited: Option<ProcessExit> = (*exit.borrow()).clone();
        if let Some(exit) = exited {
            self.handle_exit(activation, serial, exit);
        }
        Ok(handle)
    }

    /// Sends `settings/changed` (every value, secrets included, as
    /// `initialize.settings` carries them) to a process that started with
    /// settings replaced meanwhile.
    fn send_settings_changed(
        &self,
        activation: &ActivationRef,
        handle: &dyn RuntimeHandle,
        values: Map<String, Value>,
    ) -> Result<(), ExtError> {
        let sent = serde_json::to_value(SettingsValues { values })
            .map_err(|error| ExtError::internal(error.to_string()))
            .and_then(|params| handle.notify(SETTINGS_CHANGED, params));
        if let Err(error) = &sent {
            tracing::debug!(
                target: "codeg_lib::extensions::runtime",
                "[extensions] {activation}: settings/changed not sent after the start: {error}"
            );
        }
        sent
    }

    /// [`ExtensionLifecycle::replace_settings`] (D91): swaps the spec of the
    /// published activation for a copy with `settings`, under the state lock
    /// that every start reads the spec under ([`Self::start_decision`],
    /// [`Self::restart`]) and that [`Self::install_running`] compares it
    /// under. Hands back the open running process, if any. Never starts
    /// anything; a migration run is never in the table.
    fn replace_settings_now(
        &self,
        activation: &ActivationRef,
        settings: LaunchSettings,
    ) -> Result<SettingsDelivery, LifecycleError> {
        let not_active = || LifecycleError::NotActive {
            activation: activation.clone(),
        };
        // Outside the state lock (the gate is never called under it). A
        // revocation that lands right after only makes the swap moot: it
        // takes the activation out of the table.
        if !self.deps.gate.is_valid(activation) {
            return Err(not_active());
        }
        let mut state = self.state();
        let current = state
            .instances
            .get_mut(&activation.instance)
            .and_then(|entry| entry.current.as_mut())
            .filter(|current| current.activation == *activation)
            .ok_or_else(not_active)?;
        let mut spec: ActivationSpec = (*current.spec).clone();
        spec.settings = settings;
        current.spec = Arc::new(spec);
        let delivery = match &current.running {
            Some(running) if running.handle.is_open() => {
                SettingsDelivery::Running(Arc::clone(&running.handle))
            }
            _ => SettingsDelivery::NotRunning,
        };
        Ok(delivery)
    }

    /// The running handle of `activation`, if its process runs; marks it
    /// used. Errors when there is nothing to run.
    fn running_handle(
        &self,
        activation: &ActivationRef,
    ) -> Result<Option<Arc<dyn RuntimeHandle>>, LifecycleError> {
        let mut state = self.state();
        let current = state
            .instances
            .get_mut(&activation.instance)
            .and_then(|entry| entry.current.as_mut())
            .filter(|current| current.activation == *activation);
        let Some(current) = current else {
            return Err(LifecycleError::NotActive {
                activation: activation.clone(),
            });
        };
        if current.spec.manifest.runtime.is_none() {
            return Err(LifecycleError::NoRuntime {
                instance: activation.instance.clone(),
            });
        }
        if let Some(message) = &current.gave_up {
            return Err(LifecycleError::StartFailed {
                instance: activation.instance.clone(),
                message: message.clone(),
            });
        }
        current.last_used = Instant::now();
        Ok(current
            .running
            .as_ref()
            .filter(|running| running.handle.is_open())
            .map(|running| Arc::clone(&running.handle)))
    }

    /// A process of `activation` exited. When it was the running one and
    /// nobody stopped it, that is a crash. Clearing it and deciding what
    /// follows (`retry_pending`, `gave_up`) happen under one lock, so no
    /// `ensure_running` sees the slot empty without the outcome.
    fn handle_exit(&self, activation: &ActivationRef, serial: u64, exit: ProcessExit) {
        self.retire_running(activation, Some(serial), &exit);
    }

    /// Decides what follows an unplanned end of `activation`'s process when
    /// none is running any more (a restart or a demand start that failed):
    /// nothing for an on-demand process that left normally, else a restart
    /// after the next delay, or `errored` after the third.
    fn after_exit(&self, activation: &ActivationRef, exit: &ProcessExit) {
        self.retire_running(activation, None, exit);
    }

    /// Under one state lock: when `serial` is given, takes that process out
    /// of `activation`'s running slot (a no-op returning `false` when it is
    /// not the one there: stopped on purpose, an older process, or counted
    /// already); then records what follows `exit` ([`exit_outcome`]). Then,
    /// outside the lock: tells the observer the process is gone (when it
    /// took one out; before any restart is scheduled, so a replacement's
    /// handshake is never followed by this process's detach), tells the
    /// clients, and logs or schedules the restart. Returns whether it took
    /// the process out (or, without a serial, whether the activation is
    /// current).
    fn retire_running(
        &self,
        activation: &ActivationRef,
        serial: Option<u64>,
        exit: &ProcessExit,
    ) -> bool {
        let closing = self.is_closing();
        let next = {
            let mut state = self.state();
            let Some(entry) = state.instances.get_mut(&activation.instance) else {
                return false;
            };
            let Some(current) = entry
                .current
                .as_mut()
                .filter(|current| current.activation == *activation)
            else {
                return false;
            };
            let mut ran_stably = false;
            if let Some(serial) = serial {
                if !current
                    .running
                    .as_ref()
                    .is_some_and(|running| running.serial == serial)
                {
                    return false;
                }
                ran_stably = current
                    .running
                    .take()
                    .is_some_and(|running| running.since.elapsed() >= STABLE_RUN);
            }
            exit_outcome(entry, closing, ran_stably, exit)
        };
        if serial.is_some() {
            self.deps.observer.detached(activation);
        }
        self.emit_changed(&activation.instance);
        match next {
            ExitNext::Idle => {}
            ExitNext::Restart { delay, attempt } => {
                self.host_line(
                    &activation.instance,
                    LogLevel::Warn,
                    &format!(
                        "process ended unexpectedly ({}); restart {attempt} of 3 in {} ms",
                        exit.description,
                        delay.as_millis()
                    ),
                );
                self.schedule_restart(activation.clone(), delay);
            }
            ExitNext::GaveUp { message } => {
                self.host_line(&activation.instance, LogLevel::Error, &message);
            }
        }
        true
    }

    /// Restarts `activation`'s process after `delay`, unless Codeg shuts
    /// down first.
    fn schedule_restart(&self, activation: ActivationRef, delay: Duration) {
        let me = self.me.clone();
        let closing = self.closing.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = closing.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
            if let Some(this) = me.upgrade() {
                this.restart(&activation).await;
            }
        });
    }

    /// A crash restart: the same activation, a new process, through the gate.
    async fn restart(&self, activation: &ActivationRef) {
        let turn = self.turn(&activation.instance);
        let _turn = turn.lock().await;
        let spec = {
            let mut state = self.state();
            state
                .instances
                .get_mut(&activation.instance)
                .and_then(|entry| entry.current.as_mut())
                .filter(|current| current.activation == *activation && current.retry_pending)
                .and_then(|current| {
                    // This is the scheduled retry: from here on it is the
                    // start (the turn keeps `ensure_running` out).
                    current.retry_pending = false;
                    (current.running.is_none() && current.gave_up.is_none())
                        .then(|| Arc::clone(&current.spec))
                })
        };
        if spec.is_none() {
            return;
        }
        if self.is_closing() || !self.deps.gate.is_valid(activation) {
            return;
        }
        self.host_line(&activation.instance, LogLevel::Info, "restarting");
        let installed = loop {
            // A process a previous round (or a dropped start) ended must be
            // gone before another starts. Not gone within the budget: this
            // scheduled retry stays pending (nothing charged) and runs again
            // once it may have.
            if self.wait_retired(activation).await.is_err() {
                self.keep_retry_pending(activation);
                return;
            }
            // Read after that wait, right before the launch: settings
            // replaced meanwhile are what this process starts with.
            let Some(spec) = self.current_spec(activation) else {
                break Err(LifecycleError::NotActive {
                    activation: activation.clone(),
                });
            };
            let launched = self
                .launch(Launch {
                    spec: &spec,
                    activation,
                    mode: SpawnMode::Gated,
                    token: None,
                    publish: false,
                    observe: true,
                })
                .await;
            let launched = match launched {
                Ok(launched) => launched,
                Err(error) => break Err(error),
            };
            match self.install_running(activation, launched) {
                Ok(_) => break Ok(()),
                Err(NotInstalled::Failed(error)) => break Err(error),
                // Its settings changed while it started and it did not take
                // them: once more, from the current spec, before anything
                // is charged (once per crash attempt, also across the
                // retry being put back).
                Err(NotInstalled::Relaunch) => {
                    if !self.take_relaunch(activation) {
                        break Err(not_taken(activation));
                    }
                }
            }
        };
        match installed {
            Ok(()) => {}
            // Revoked meanwhile: nothing to restart.
            Err(LifecycleError::NotActive { .. }) => {}
            Err(error) => {
                let exit = ProcessExit {
                    code: None,
                    description: error.to_string(),
                };
                self.after_exit(activation, &exit);
            }
        }
    }

    /// Takes the one settings relaunch of `activation`'s current crash
    /// attempt ([`Current::retry_relaunched`]): `true` when it was still
    /// there.
    fn take_relaunch(&self, activation: &ActivationRef) -> bool {
        let mut state = self.state();
        let current = state
            .instances
            .get_mut(&activation.instance)
            .and_then(|entry| entry.current.as_mut())
            .filter(|current| current.activation == *activation);
        match current {
            Some(current) if !current.retry_relaunched => {
                current.retry_relaunched = true;
                true
            }
            _ => false,
        }
    }

    /// Puts `activation`'s scheduled crash restart back (without charging
    /// another crash) when it could not run yet because a process ended
    /// before it has not exited: it runs again after [`STALE_EXIT_WAIT`].
    fn keep_retry_pending(&self, activation: &ActivationRef) {
        let pending = {
            let mut state = self.state();
            let current = state
                .instances
                .get_mut(&activation.instance)
                .and_then(|entry| entry.current.as_mut())
                .filter(|current| {
                    current.activation == *activation
                        && current.running.is_none()
                        && current.gave_up.is_none()
                });
            match current {
                Some(current) => {
                    current.retry_pending = true;
                    true
                }
                None => false,
            }
        };
        if pending {
            self.schedule_restart(activation.clone(), STALE_EXIT_WAIT);
        }
    }

    /// Notes the ended, unrecorded process `serial` of `activation` as
    /// retiring ([`Current::retiring`]).
    fn note_retiring(
        &self,
        activation: &ActivationRef,
        serial: u64,
        exit: &watch::Receiver<Option<ProcessExit>>,
    ) {
        let mut state = self.state();
        let current = state
            .instances
            .get_mut(&activation.instance)
            .and_then(|entry| entry.current.as_mut())
            .filter(|current| current.activation == *activation);
        if let Some(current) = current {
            current.retiring = Some((serial, exit.clone()));
        }
    }

    /// The retiring process of `activation` that has not exited yet, if any
    /// (one that has is forgotten here). Under the state lock.
    fn still_retiring(
        current: &mut Current,
    ) -> Option<(u64, watch::Receiver<Option<ProcessExit>>)> {
        let exited = current
            .retiring
            .as_ref()
            .is_some_and(|(_, exit)| exit.borrow().is_some());
        if exited {
            current.retiring = None;
        }
        current.retiring.clone()
    }

    /// Waits until the retiring process of `activation`, if any, has exited
    /// ([`Self::retire_stale`]: a short wait, then a kill, then the stop
    /// budget). Errors (retryable) when it still has not.
    async fn wait_retired(&self, activation: &ActivationRef) -> Result<(), LifecycleError> {
        loop {
            let retiring = {
                let mut state = self.state();
                state
                    .instances
                    .get_mut(&activation.instance)
                    .and_then(|entry| entry.current.as_mut())
                    .filter(|current| current.activation == *activation)
                    .and_then(Self::still_retiring)
            };
            let Some((serial, exit)) = retiring else {
                return Ok(());
            };
            self.retire_stale(serial, exit).await?;
            self.forget_retiring(activation, serial);
        }
    }

    /// Forgets the retiring process `serial` of `activation` once
    /// [`Self::retire_stale`] saw it end (also when its supervisor ended
    /// without recording a status).
    fn forget_retiring(&self, activation: &ActivationRef, serial: u64) {
        let mut state = self.state();
        let current = state
            .instances
            .get_mut(&activation.instance)
            .and_then(|entry| entry.current.as_mut())
            .filter(|current| current.activation == *activation);
        if let Some(current) = current {
            if current
                .retiring
                .as_ref()
                .is_some_and(|(retiring, _)| *retiring == serial)
            {
                current.retiring = None;
            }
        }
    }

    /// The spec of `activation` while it is the current one and nothing
    /// runs for it (a relaunch's input).
    fn current_spec(&self, activation: &ActivationRef) -> Option<Arc<ActivationSpec>> {
        let state = self.state();
        state
            .instances
            .get(&activation.instance)
            .and_then(|entry| entry.current.as_ref())
            .filter(|current| current.activation == *activation && current.running.is_none())
            .map(|current| Arc::clone(&current.spec))
    }

    /// Marks `activation` used now (the idle reaper's clock).
    fn touch(&self, activation: &ActivationRef) {
        let mut state = self.state();
        let current = state
            .instances
            .get_mut(&activation.instance)
            .and_then(|entry| entry.current.as_mut())
            .filter(|current| current.activation == *activation);
        if let Some(current) = current {
            current.last_used = Instant::now();
        }
    }

    async fn run_exits(&self, stop: CancellationToken) {
        // Held for the task's life on purpose: one reader at a time; a later
        // run's task takes over once this one ended.
        let mut exits = self.exits.lock().await;
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                notice = exits.recv() => match notice {
                    Some(notice) => self.handle_exit(&notice.activation, notice.serial, notice.exit),
                    None => break,
                },
            }
        }
    }

    async fn run_reaper(&self, stop: CancellationToken) {
        let mut tick = tokio::time::interval(REAP_TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                _ = tick.tick() => self.reap_idle().await,
            }
        }
    }

    /// Stops every on-demand process with nothing in flight (but its own
    /// item: `in_flight <= 1`, MCP servers and agents not counted,
    /// [`REAP_IGNORES`]) that was not used for 5 minutes.
    async fn reap_idle(&self) {
        let now = Instant::now();
        let candidates: Vec<(ActivationRef, u64, Instant)> = {
            let state = self.state();
            state
                .instances
                .values()
                .filter_map(|entry| {
                    let current = entry.current.as_ref()?;
                    if current.mode != Some(RuntimeMode::OnDemand) {
                        return None;
                    }
                    let running = current.running.as_ref()?;
                    Some((
                        current.activation.clone(),
                        running.serial,
                        current.last_used,
                    ))
                })
                .collect()
        };
        for (activation, serial, last_used) in candidates {
            if self.deps.gate.in_flight_except(&activation, &REAP_IGNORES) > 1 {
                self.touch(&activation);
                continue;
            }
            if now.saturating_duration_since(last_used) >= IDLE_RECYCLE_AFTER {
                self.reap(&activation, serial).await;
            }
        }
    }

    async fn reap(&self, activation: &ActivationRef, serial: u64) {
        let turn = self.turn(&activation.instance);
        let _turn = turn.lock().await;
        if self.deps.gate.in_flight_except(activation, &REAP_IGNORES) > 1 {
            return;
        }
        let taken = {
            let mut state = self.state();
            match state.instances.get_mut(&activation.instance) {
                Some(entry) => match entry.current.as_mut() {
                    Some(current)
                        if current.activation == *activation
                            && current
                                .running
                                .as_ref()
                                .is_some_and(|running| running.serial == serial)
                            && current.last_used.elapsed() >= IDLE_RECYCLE_AFTER =>
                    {
                        current.running = None;
                        // Idle long enough to be recycled: it was well, so
                        // its earlier crashes are no longer in a row.
                        current.crashes = 0;
                        entry.runtime = RuntimeState::NotRunning;
                        true
                    }
                    _ => false,
                },
                None => false,
            }
        };
        if !taken {
            return;
        }
        self.emit_changed(&activation.instance);
        self.host_line(
            &activation.instance,
            LogLevel::Info,
            "stopped after 5 idle minutes",
        );
        let _ = tokio::time::timeout(
            STOP_BUDGET,
            self.deps.transport.drain(activation, SHUTDOWN_GRACE),
        )
        .await;
        self.deps
            .processes
            .stop_serial(serial, SHUTDOWN_GRACE)
            .await;
        self.deps.observer.detached(activation);
    }

    /// `revoke_and_drain`, also for [`Coordinator::stop_all`] and a start
    /// that failed after publishing.
    async fn revoke_inner(
        &self,
        instance: &InstanceId,
        expected: ExpectedActivation,
        reason: RevokeReason,
    ) -> Result<RevokeOutcome, LifecycleError> {
        match self.revoke_now(instance, &expected, reason)? {
            None => Ok(RevokeOutcome {
                revoked: None,
                drained: 0,
                forced: false,
            }),
            Some(revoking) => Ok(self.finish_revoke(revoking).await),
        }
    }

    /// The synchronous half of a revocation: revoke in the gate (which
    /// cancels every in-flight item), then take exactly that activation off
    /// the board and out of the table (a later activation of the instance
    /// stays). `None` when nothing was current.
    fn revoke_now(
        &self,
        instance: &InstanceId,
        expected: &ExpectedActivation,
        reason: RevokeReason,
    ) -> Result<Option<Revoking>, LifecycleError> {
        // Not `RevocationGate::revoke_and_drain`: the process's own item is
        // only dropped once the process has been stopped (`finish_revoke`).
        let revocation = self.deps.gate.revoke(instance, expected)?;
        if reason == RevokeReason::Unlinked {
            // The link is gone, whether or not anything was active (a reload
            // that waits for consent leaves the link watched with nothing
            // active): no more reload requests for it. After the gate
            // revoked: a start registering its watcher checks the gate under
            // the watcher's lock (`DevWatcher::watch_while`).
            self.deps.dev_watch.unwatch(instance.extension_id());
        }
        let Some(activation) = revocation.activation().cloned() else {
            return Ok(None);
        };
        self.deps.board.withdraw_activation(&activation);
        let had_process = {
            let mut state = self.state();
            let entry = state.instances.entry(instance.clone()).or_default();
            let had_process = match entry.current.take() {
                Some(current) if current.activation == activation => current.running.is_some(),
                other => {
                    entry.current = other;
                    false
                }
            };
            // A later activation's state is its own.
            if entry.current.is_none() {
                entry.runtime = RuntimeState::Stopping;
            }
            if is_stop(reason) {
                remember_stopped(entry, &activation);
            }
            had_process
        };
        // Here, not after the drain: this half always runs (a drop runs only
        // this one, and a stop that runs out of time drops the drain).
        if let Some(hook) = self.revoked_hook.get() {
            hook(&activation);
        }
        self.emit_changed(instance);
        self.host_line(instance, LogLevel::Info, &format!("stopping ({reason:?})"));
        Ok(Some(Revoking {
            instance: instance.clone(),
            activation,
            revocation,
            had_process,
        }))
    }

    /// The asynchronous half of a revocation: drain the transport, end the
    /// process group (kill after the budget), wait for the in-flight items.
    async fn finish_revoke(&self, revoking: Revoking) -> RevokeOutcome {
        let Revoking {
            instance,
            activation,
            revocation,
            had_process,
        } = revoking;
        let instance = &instance;
        let cancelled = revocation.len();
        let budget_end = Instant::now() + STOP_BUDGET;
        let _ = tokio::time::timeout_at(
            budget_end,
            self.deps.transport.drain(&activation, SHUTDOWN_GRACE),
        )
        .await;
        let remaining = budget_end.saturating_duration_since(Instant::now());
        let mut forced = self.deps.processes.stop(&activation, remaining).await;
        let settle = budget_end
            .saturating_duration_since(Instant::now())
            .max(KILL_SETTLE);
        if tokio::time::timeout(settle, revocation.drain())
            .await
            .is_err()
        {
            if self.deps.processes.kill(&activation) > 0 {
                forced = true;
            }
            tracing::warn!(
                target: "codeg_lib::extensions::runtime",
                "[extensions] {activation}: in-flight work did not end within the stop budget"
            );
        }
        if forced {
            self.host_line(
                instance,
                LogLevel::Warn,
                "process killed: it did not stop within 5 s",
            );
        }
        {
            let mut state = self.state();
            if let Some(entry) = state.instances.get_mut(instance) {
                if entry.current.is_none() && entry.runtime == RuntimeState::Stopping {
                    entry.runtime = RuntimeState::NotRunning;
                }
            }
        }
        if had_process {
            self.deps.observer.detached(&activation);
        }
        self.emit_changed(instance);
        RevokeOutcome {
            revoked: Some(activation),
            drained: cancelled,
            forced,
        }
    }

    async fn start_inner(
        &self,
        spec: ActivationSpec,
        token: SwitchToken,
    ) -> Result<StartOutcome, LifecycleError> {
        self.refuse_if_closed()?;
        if spec.mode != RunMode::Normal {
            return Err(ExtError::invalid_params("start takes a spec in normal mode").into());
        }
        let instance = spec.instance.clone();
        if let Some(current) = self.deps.gate.current(&instance) {
            return Err(LifecycleError::AlreadyActive { instance, current });
        }
        token.check()?;
        let turn = self.turn(&instance);
        let _turn = tokio::select! {
            held = turn.lock() => held,
            () = token.revoked() => return Err(LifecycleError::SwitchRevoked { instance }),
        };

        let activation = ActivationRef::new(instance.clone(), ActivationId::generate());
        let spec = Arc::new(spec);
        let resident = spec.manifest.runtime_mode() == Some(RuntimeMode::Resident);
        if resident {
            // Until this start returns (published or not): the hook chain
            // takes it in and waits for it (plan §7.1). Dropped before
            // `_turn`, so a waiter that saw it gets the turn only after it.
            let mut starting_mark = self.mark_starting(&spec, &activation, &token);
            self.set_runtime(&instance, RuntimeState::Starting);
            let launched = self
                .launch(Launch {
                    spec: &spec,
                    activation: &activation,
                    mode: SpawnMode::Unpublished,
                    token: Some(&token),
                    publish: true,
                    observe: true,
                })
                .await;
            let launched = match launched {
                Ok(launched) => {
                    // Its handshake hook published the activation.
                    starting_mark.published = true;
                    launched
                }
                Err(error) => {
                    // Failed, even if it published before it did (its
                    // transport broke after the publish): recorded as a
                    // failed start (unless a stop took its switch over).
                    starting_mark.failed = true;
                    self.set_runtime(&instance, failure_state(&error));
                    self.host_line(&instance, LogLevel::Warn, &start_failure_line(&error));
                    return Err(error);
                }
            };
            let installed = self
                .install_running(&activation, launched)
                .map_err(|not_installed| match not_installed {
                    NotInstalled::Failed(error) => error,
                    // A resident start runs under its switch's ownership,
                    // which settings writes wait for: not expected, but
                    // never left half done.
                    NotInstalled::Relaunch => not_taken(&activation),
                });
            match installed {
                Ok(_) => {}
                // Published, but the process never took its settings (it was
                // ended): the activation goes too.
                Err(error @ LifecycleError::StartFailed { .. }) => {
                    starting_mark.failed = true;
                    let _ = self
                        .revoke_inner(
                            &instance,
                            ExpectedActivation::Exactly(activation.activation.clone()),
                            RevokeReason::Failed,
                        )
                        .await;
                    self.set_runtime(&instance, failure_state(&error));
                    self.host_line(&instance, LogLevel::Warn, &start_failure_line(&error));
                    return Err(error);
                }
                // Revoked right after it was published (a stop that took the
                // switch over); that revocation ended the process.
                Err(_) => {
                    return Err(if token.is_valid() {
                        LifecycleError::NotActive { activation }
                    } else {
                        LifecycleError::SwitchRevoked { instance }
                    });
                }
            }
        } else {
            self.deps
                .gate
                .publish(activation.clone(), || self.publish_check(Some(&token)))
                .map_err(publish_error)?;
            self.deps
                .board
                .publish(Arc::new(active_from(&spec, &activation)));
            self.record_published(&spec, &activation);
            if !self.deps.gate.is_valid(&activation) {
                self.withdraw_if_current(&activation);
                return Err(LifecycleError::SwitchRevoked { instance });
            }
            self.set_runtime(&instance, RuntimeState::NotRunning);
            self.emit_changed(&instance);
        }
        if let Revision::Dev { link_generation } = &spec.revision {
            // Only while the activation is current, checked under the
            // watcher's lock: an unlink that revoked it meanwhile has
            // unwatched already (or unwatches after this registers).
            // E2Efix6 (E2E-E L-4): what cannot be watched reaches the
            // extension's log too, the one `codeg-cli extension dev` follows,
            // not only Codeg's.
            let logs = Arc::clone(&self.deps.logs);
            let watched = instance.clone();
            let problems: WatchProblems = Arc::new(move |problem: &str| {
                logs.append(&watched, LogLevel::Warn, LogSource::Host, problem);
            });
            if let Err(error) = self.deps.dev_watch.watch_while(
                instance.extension_id(),
                *link_generation,
                &spec.package_dir,
                || self.deps.gate.is_valid(&activation),
                problems,
            ) {
                tracing::warn!(
                    target: "codeg_lib::extensions::runtime",
                    "[extensions] {instance}: the development folder is not watched: {error}"
                );
                self.host_line(
                    &instance,
                    LogLevel::Warn,
                    &format!(
                        "the development folder is not watched, so changes will not reload \
                         the extension: {error}"
                    ),
                );
            }
        }
        Ok(StartOutcome {
            activation,
            process_started: resident,
        })
    }

    async fn ensure_running_inner(
        &self,
        activation: &ActivationRef,
    ) -> Result<Arc<dyn RuntimeHandle>, LifecycleError> {
        self.refuse_if_closed()?;
        if !self.deps.gate.is_valid(activation) {
            if !self.is_starting(activation) {
                return Err(LifecycleError::NotActive {
                    activation: activation.clone(),
                });
            }
            // A resident start in progress (the hook chain took it in, plan
            // §7.1): it holds the instance's turn from before it was listed
            // until after it published or gave up, so taking the turn waits
            // for its outcome. The caller bounds the wait.
            let turn = self.turn(&activation.instance);
            drop(turn.lock().await);
            self.refuse_if_closed()?;
            if !self.deps.gate.is_valid(activation) {
                return Err(LifecycleError::NotActive {
                    activation: activation.clone(),
                });
            }
        }
        if let Some(handle) = self.running_handle(activation)? {
            return Ok(handle);
        }
        // One start at a time per instance: a caller that waited here finds
        // the process the previous one started.
        let turn = self.turn(&activation.instance);
        let _turn = turn.lock().await;
        let mut relaunched = false;
        let installed = loop {
            // Every decision about this start is taken under one lock
            // (running, stale, backoff, budget), and taken again after a
            // stale process was retired: the exit notice may have counted it
            // meanwhile.
            let spec = loop {
                match self.start_decision(activation)? {
                    StartDecision::Running(handle) => return Ok(handle),
                    StartDecision::Stale { serial, exit } => {
                        // Its connection closed, yet the process may live on:
                        // it must be gone before another starts (never two
                        // for one activation).
                        let exit = self.retire_stale(serial, exit).await?;
                        self.charge_stale_exit(activation, serial, &exit);
                    }
                    // Ended by a start (this one's last round, or one that
                    // was dropped) and not gone yet: never two at once.
                    // Not charged: it was ended on purpose.
                    StartDecision::Retiring { serial, exit } => {
                        self.retire_stale(serial, exit).await?;
                        self.forget_retiring(activation, serial);
                    }
                    StartDecision::Start(spec) => break spec,
                }
            };
            self.set_runtime(&activation.instance, RuntimeState::Starting);
            let launched = self
                .launch(Launch {
                    spec: &spec,
                    activation,
                    mode: SpawnMode::Gated,
                    token: None,
                    publish: false,
                    observe: true,
                })
                .await;
            let launched = match launched {
                Ok(launched) => launched,
                Err(error) => break Err(error),
            };
            match self.install_running(activation, launched) {
                Ok(handle) => break Ok(handle),
                Err(NotInstalled::Failed(error)) => break Err(error),
                // Its settings changed while it started and it did not take
                // them: once more, from the current spec (the decision above
                // reads it), before anything is charged.
                Err(NotInstalled::Relaunch) if !relaunched => relaunched = true,
                Err(NotInstalled::Relaunch) => break Err(not_taken(activation)),
            }
        };
        match installed {
            Ok(handle) => Ok(handle),
            Err(error) => {
                if self.deps.gate.is_valid(activation) {
                    match &error {
                        // The process did not come up (it exited during its
                        // handshake, or could not be spawned): that counts
                        // against the activation's three restarts, as a
                        // failed crash restart does, so callers cannot start
                        // it over and over.
                        LifecycleError::StartFailed { message, .. } => self.after_exit(
                            activation,
                            &ProcessExit {
                                code: None,
                                description: message.clone(),
                            },
                        ),
                        _ => self.set_runtime(&activation.instance, failure_state(&error)),
                    }
                }
                Err(error)
            }
        }
    }

    /// What `ensure_running` (holding the turn) does next for `activation`,
    /// decided under one lock: use the running process; retire a running
    /// one whose connection closed; refuse (not current, no runtime, gave up
    /// after three restarts, or `unavailable` while a crash restart waits
    /// out its backoff: that scheduled restart is the next start, not this
    /// caller's); or start one with the returned spec.
    fn start_decision(&self, activation: &ActivationRef) -> Result<StartDecision, LifecycleError> {
        let mut state = self.state();
        let current = state
            .instances
            .get_mut(&activation.instance)
            .and_then(|entry| entry.current.as_mut())
            .filter(|current| current.activation == *activation);
        let Some(current) = current else {
            return Err(LifecycleError::NotActive {
                activation: activation.clone(),
            });
        };
        if current.spec.manifest.runtime.is_none() {
            return Err(LifecycleError::NoRuntime {
                instance: activation.instance.clone(),
            });
        }
        if let Some(message) = &current.gave_up {
            return Err(LifecycleError::StartFailed {
                instance: activation.instance.clone(),
                message: message.clone(),
            });
        }
        if let Some((serial, exit)) = Self::still_retiring(current) {
            return Ok(StartDecision::Retiring { serial, exit });
        }
        if let Some(running) = &current.running {
            if running.handle.is_open() {
                let handle = Arc::clone(&running.handle);
                current.last_used = Instant::now();
                return Ok(StartDecision::Running(handle));
            }
            return Ok(StartDecision::Stale {
                serial: running.serial,
                exit: running.exit.clone(),
            });
        }
        if current.retry_pending {
            return Err(ExtError::unavailable(format!(
                "{} is restarting after a crash; try again in a moment",
                activation.instance
            ))
            .into());
        }
        Ok(StartDecision::Start(Arc::clone(&current.spec)))
    }

    /// Makes sure the process `serial`, whose connection closed, has exited
    /// (and its group was swept: the supervisor publishes the exit after
    /// that): gives it [`STALE_EXIT_WAIT`] to leave on its own, else kills
    /// its group and waits for the exit. Returns the exit status the
    /// supervisor recorded, whichever way it ended (a clean exit stays
    /// clean; a killed root reports a signal or a nonzero code, i.e. a
    /// crash), or a crash (`code: None`) when the supervisor ended without
    /// one. Errors (retryable) when even the killed process has not exited
    /// within [`STOP_BUDGET`]: no other is started then.
    async fn retire_stale(
        &self,
        serial: u64,
        mut exit: watch::Receiver<Option<ProcessExit>>,
    ) -> Result<ProcessExit, LifecycleError> {
        // `Ok(true)`: it has exited; `Ok(false)`: its supervisor ended
        // without a status; `Err`: still running. (The `Ref` the wait
        // returns is dropped right away.)
        let left = tokio::time::timeout(STALE_EXIT_WAIT, exit.wait_for(Option::is_some))
            .await
            .map(|waited| waited.is_ok());
        if left.is_err() {
            self.deps.processes.kill_serial(serial);
            let ended = tokio::time::timeout(STOP_BUDGET, exit.wait_for(Option::is_some))
                .await
                .map(|waited| waited.is_ok());
            if ended.is_err() {
                return Err(ExtError::unavailable(
                    "the extension's previous process has not exited yet; try again in a moment",
                )
                .into());
            }
        }
        let status = (*exit.borrow()).clone();
        Ok(status.unwrap_or_else(|| ProcessExit {
            code: None,
            description: "its connection to Codeg closed".to_owned(),
        }))
    }

    /// Takes the stale process `serial` out of the table and decides what
    /// follows its `exit` (a crash restart, `errored`, or nothing for a clean
    /// on-demand exit), in one locked step. A no-op when the exit was handled
    /// already (the exit notice got there first and counted it): every exit
    /// is counted once.
    fn charge_stale_exit(&self, activation: &ActivationRef, serial: u64, exit: &ProcessExit) {
        self.retire_running(activation, Some(serial), exit);
    }

    async fn run_migration_inner(
        &self,
        spec: ActivationSpec,
        request: MigrationRequest,
        token: SwitchToken,
    ) -> Result<Map<String, Value>, LifecycleError> {
        if spec.mode != RunMode::Migrate {
            return Err(
                ExtError::invalid_params("run_migration takes a spec in migrate mode").into(),
            );
        }
        self.refuse_if_closed()?;
        token.check()?;
        let instance = spec.instance.clone();
        // Never published: the migration's process serves no activation the
        // rest of Codeg could see.
        let activation = ActivationRef::new(instance.clone(), ActivationId::generate());
        // CCR(G0-1): registered before the launch (the process may log during
        // its handshake), removed on every way out.
        self.state()
            .migrations
            .insert(activation.clone(), token.clone());
        let _registered = MigrationRegistration {
            coordinator: self,
            activation: &activation,
        };
        let spec = Arc::new(spec);
        let launched = self
            .launch(Launch {
                spec: &spec,
                activation: &activation,
                mode: SpawnMode::Unpublished,
                token: Some(&token),
                publish: false,
                observe: false,
            })
            .await?;
        let serial = launched.serial;
        let handle = Arc::clone(&launched.attached.handle);
        // Dropped before it ends the process below: kill it.
        let mut abandoned = Abandoned {
            coordinator: self,
            serial,
            activation: &activation,
            outcome: Arc::new(Mutex::new(HookOutcome::default())),
            armed: true,
        };
        let params = SettingsMigrateParams {
            from_version: request.from_version,
            value: request.value,
            set_secret_keys: request.set_secret_keys.into_iter().collect(),
        };
        let outcome = match serde_json::to_value(&params) {
            Err(error) => Err(LifecycleError::MigrationFailed {
                instance: instance.clone(),
                message: format!("the settings could not be serialized: {error}"),
            }),
            Ok(params) => {
                let call = handle.request(
                    SETTINGS_MIGRATE,
                    params,
                    RequestOptions::with_timeout(SETTINGS_MIGRATE_TIMEOUT),
                );
                tokio::select! {
                    answer = call => migrated_value(&instance, answer),
                    () = token.revoked() => Err(LifecycleError::SwitchRevoked {
                        instance: instance.clone(),
                    }),
                    () = self.closing.cancelled() => {
                        Err(ExtError::unavailable("Codeg is shutting down").into())
                    }
                }
            }
        };
        // Done either way: `shutdown`, `exit`, then the process.
        let _ = tokio::time::timeout(
            STOP_BUDGET,
            self.deps.transport.drain(&activation, SHUTDOWN_GRACE),
        )
        .await;
        self.deps
            .processes
            .stop_serial(serial, SHUTDOWN_GRACE)
            .await;
        abandoned.disarm();
        outcome
    }

    /// [`ExtensionLifecycle::migration_is_live`] (CCR G0-1): one short lock,
    /// no await, no gate.
    fn migration_live(&self, activation: &ActivationRef) -> bool {
        !self.is_closing()
            && self
                .state()
                .migrations
                .get(activation)
                .is_some_and(SwitchToken::is_valid)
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
        self.start_inner(spec, token).await
    }

    async fn revoke_and_drain(
        &self,
        instance: &InstanceId,
        expected: ExpectedActivation,
        reason: RevokeReason,
    ) -> Result<RevokeOutcome, LifecycleError> {
        self.revoke_inner(instance, expected, reason).await
    }

    async fn run_migration(
        &self,
        spec: ActivationSpec,
        request: MigrationRequest,
        token: SwitchToken,
    ) -> Result<Map<String, Value>, LifecycleError> {
        self.run_migration_inner(spec, request, token).await
    }

    async fn ensure_running(
        &self,
        activation: &ActivationRef,
    ) -> Result<Arc<dyn RuntimeHandle>, LifecycleError> {
        self.ensure_running_inner(activation).await
    }

    fn replace_settings(
        &self,
        activation: &ActivationRef,
        settings: LaunchSettings,
    ) -> Result<SettingsDelivery, LifecycleError> {
        self.replace_settings_now(activation, settings)
    }

    fn runtime_state(&self, instance: &InstanceId) -> RuntimeState {
        self.state()
            .instances
            .get(instance)
            .map(|entry| entry.runtime.clone())
            .unwrap_or_default()
    }

    fn migration_is_live(&self, activation: &ActivationRef) -> bool {
        self.migration_live(activation)
    }

    // E2Efix2 (E2E-A L1): the installer's reasons reach the same log.
    fn switch_began(&self, instance: &InstanceId, switch: u64, coming: Option<&ActivationSpec>) {
        // What stands in for the coming activation: the one current now;
        // else what the installer says is coming (under an activation id of
        // its own that is never published); else, once the current one was
        // revoked, what an earlier note of the same switch had.
        let coming = coming.map(|spec| {
            Arc::new(active_from(
                spec,
                &ActivationRef::new(instance.clone(), ActivationId::generate()),
            ))
        });
        let mut state = self.state();
        let entry = state.instances.entry(instance.clone()).or_default();
        let stand_in = entry
            .current
            .as_ref()
            .map(|current| Arc::new(active_from(&current.spec, &current.activation)))
            .or(coming)
            .or_else(|| {
                entry
                    .switching
                    .as_ref()
                    .filter(|noted| noted.serial == switch)
                    .and_then(|noted| noted.stand_in.clone())
            });
        // A note of the same switch keeps what it published.
        let published = entry
            .switching
            .as_ref()
            .filter(|noted| noted.serial == switch)
            .and_then(|noted| noted.published.clone());
        entry.switching = Some(NotedSwitch {
            serial: switch,
            published,
            stand_in,
        });
    }

    fn switch_ended(&self, instance: &InstanceId, switch: u64, end: SwitchEnd) {
        let mut state = self.state();
        let Some(entry) = state.instances.get_mut(instance) else {
            return;
        };
        if !entry
            .switching
            .as_ref()
            .is_some_and(|noted| noted.serial == switch)
        {
            return;
        }
        let Some(noted) = entry.switching.take() else {
            return;
        };
        if entry.ended_switches.len() >= FAILED_STARTS_KEPT {
            entry.ended_switches.remove(0);
        }
        entry.ended_switches.push((noted, end));
    }

    fn host_log(&self, instance: &InstanceId, level: LogLevel, message: &str) {
        self.host_line(instance, level, message);
    }
}

/// What follows an unplanned end of a process (see [`exit_outcome`]).
enum ExitNext {
    Idle,
    Restart { delay: Duration, attempt: u32 },
    GaveUp { message: String },
}

/// Records, in `entry` (whose current activation the process served, its
/// running slot already empty), what follows `exit`: nothing for an
/// on-demand process that left normally (or while Codeg closes), else one
/// more crash and a restart after the next delay (`retry_pending`), or
/// `gave_up`/`errored` after the third in a row. `ran_stably`: the process
/// ran for [`STABLE_RUN`], so this crash is the first again. The caller
/// holds the state lock.
fn exit_outcome(
    entry: &mut Instance,
    closing: bool,
    ran_stably: bool,
    exit: &ProcessExit,
) -> ExitNext {
    let Some(current) = entry.current.as_mut() else {
        return ExitNext::Idle;
    };
    let left_normally = current.mode == Some(RuntimeMode::OnDemand) && exit.code == Some(0);
    if closing || left_normally {
        if left_normally {
            current.crashes = 0;
        }
        entry.runtime = RuntimeState::NotRunning;
        return ExitNext::Idle;
    }
    if ran_stably {
        current.crashes = 0;
    }
    current.crashes += 1;
    let attempt = current.crashes;
    match restart_delay(attempt) {
        Some(delay) => {
            current.retry_pending = true;
            // A new crash attempt: its own settings relaunch.
            current.retry_relaunched = false;
            entry.runtime = RuntimeState::Restarting { attempt };
            ExitNext::Restart { delay, attempt }
        }
        None => {
            let message = format!(
                "the extension process ended {} times in a row (last: {})",
                attempt, exit.description
            );
            current.gave_up = Some(message.clone());
            entry.runtime = RuntimeState::Errored {
                message: message.clone(),
            };
            ExitNext::GaveUp { message }
        }
    }
}

/// Whether `reason` ends the instance (a stop), rather than replacing its
/// activation.
fn is_stop(reason: RevokeReason) -> bool {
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

/// Remembers that a stop ended `activation` ([`Coordinator::stopped`]).
fn remember_stopped(entry: &mut Instance, activation: &ActivationRef) {
    if entry.stopped.contains(activation) {
        return;
    }
    if entry.stopped.len() >= FAILED_STARTS_KEPT {
        entry.stopped.remove(0);
    }
    entry.stopped.push(activation.clone());
}

/// The published form of `spec` as `activation`.
fn active_from(spec: &ActivationSpec, activation: &ActivationRef) -> ActiveExtension {
    ActiveExtension {
        activation: activation.clone(),
        revision: spec.revision.clone(),
        package_dir: spec.package_dir.clone(),
        data_dir: spec.data_dir.clone(),
        manifest: Arc::clone(&spec.manifest),
        granted: spec.granted.clone(),
    }
}

fn publish_error(error: PublishError<LifecycleError>) -> LifecycleError {
    match error {
        PublishError::AlreadyActive { instance, current } => {
            LifecycleError::AlreadyActive { instance, current }
        }
        PublishError::Rejected(error) => error,
    }
}

fn process_error(instance: &InstanceId, error: ProcessError) -> LifecycleError {
    match error {
        ProcessError::NodeUnavailable { required, found } => LifecycleError::NodeUnavailable {
            instance: instance.clone(),
            required,
            found,
        },
        ProcessError::NoRuntime { instance } => LifecycleError::NoRuntime { instance },
        ProcessError::Spawn(message) => LifecycleError::StartFailed {
            instance: instance.clone(),
            message,
        },
        ProcessError::Revoked(activation) => LifecycleError::NotActive { activation },
        ProcessError::Ext(error) => LifecycleError::Ext(error),
    }
}

/// How long a failed handshake waits to learn how its process ended.
const EXIT_REPORT_WAIT: Duration = Duration::from_millis(500);

/// `message` (why a handshake failed), with how the process ended when it
/// ended right away: a process that exits before it answers says more than
/// "the extension's stdout ended" (E2E-E L-1). On Unix, 126 and 127 are what
/// a program that could not be executed at all usually ends with.
async fn with_exit(message: String, mut exit: watch::Receiver<Option<ProcessExit>>) -> String {
    let ended: Option<ProcessExit> =
        match tokio::time::timeout(EXIT_REPORT_WAIT, exit.wait_for(Option::is_some)).await {
            Ok(Ok(ended)) => ended.clone(),
            _ => None,
        };
    let Some(ended) = ended else {
        return message;
    };
    let hint = if cfg!(unix) && matches!(ended.code, Some(126 | 127)) {
        "; it could not be executed: check its execute permission and interpreter"
    } else {
        ""
    };
    format!("{message} (the process ended: {}{hint})", ended.description)
}

/// A start whose process twice did not take the settings replaced while it
/// started.
fn not_taken(activation: &ActivationRef) -> LifecycleError {
    LifecycleError::StartFailed {
        instance: activation.instance.clone(),
        message: "the process did not take its new settings".to_owned(),
    }
}

/// The extension log's line for a start that failed: a node found that is
/// too old or cannot be used is named, with why (E2E-R-vm N-1), as the
/// extension's state names it.
fn start_failure_line(error: &LifecycleError) -> String {
    match error {
        LifecycleError::NodeUnavailable {
            found: Some(found), ..
        } => format!("could not start: {error} (found: {found})"),
        _ => format!("could not start: {error}"),
    }
}

/// The runtime state a failed start leaves.
fn failure_state(error: &LifecycleError) -> RuntimeState {
    match error {
        LifecycleError::NodeUnavailable {
            required, found, ..
        } => RuntimeState::NeedsNode {
            required: required.clone(),
            found: found.clone(),
        },
        LifecycleError::StartFailed { message, .. } => RuntimeState::Errored {
            message: message.clone(),
        },
        _ => RuntimeState::NotRunning,
    }
}

/// The value a `settings/migrate` answer carries: `{"value": {…}}`.
fn migrated_value(
    instance: &InstanceId,
    answer: Result<Value, ExtError>,
) -> Result<Map<String, Value>, LifecycleError> {
    let failed = |message: String| LifecycleError::MigrationFailed {
        instance: instance.clone(),
        message,
    };
    let answer = answer.map_err(|error| failed(error.to_string()))?;
    let result: SettingsMigrateResult = serde_json::from_value(answer).map_err(|error| {
        failed(format!(
            "the answer to settings/migrate is not an object with a \"value\" object: {error}"
        ))
    })?;
    Ok(result.value)
}

/// Completes when `token` is revoked; pending forever without one.
async fn token_revoked(token: Option<&SwitchToken>) {
    match token {
        Some(token) => token.revoked().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use codeg_extension::capability::EventName;
    use codeg_extension::gate::RevokeError;
    use codeg_extension::ids::LinkGeneration;
    use codeg_extension::manifest::Manifest;
    use codeg_extension::platform_key::PlatformKey;
    use codeg_extension::runtime::ProcessAttachment;
    use codeg_extension::testing::{
        activation, activation_spec, active_extension, minimal_manifest, FakeDevLinkReload,
        FakeRuntime, FakeTransport, Reply,
    };
    use codeg_extension::ExtErrorCode;
    use futures::FutureExt;
    use serde_json::json;

    use super::super::process::fakes::FakeProcesses;
    use super::super::process::{ExtensionLogs, ProcessDeps};
    use super::*;
    use crate::web::event_bridge::WebEventBroadcaster;

    // -- doubles ----------------------------------------------------------------

    /// Records what the coordinator tells the contributions store.
    #[derive(Default)]
    struct RecordingObserver {
        attached: Mutex<Vec<(ActivationRef, InitializeResult)>>,
        detached: Mutex<Vec<ActivationRef>>,
    }

    impl RuntimeObserver for RecordingObserver {
        fn attached(&self, active: &ActiveExtension, result: &InitializeResult) {
            lock(&self.attached).push((active.activation.clone(), result.clone()));
        }

        fn detached(&self, activation: &ActivationRef) {
            lock(&self.detached).push(activation.clone());
        }
    }

    /// What the transport saw when it was asked to drain.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct DrainSeen {
        activation: ActivationRef,
        /// The gate still had the activation current.
        gate_current: bool,
        /// The board still showed it.
        on_board: bool,
        /// Every scripted process had exited already.
        processes_exited: bool,
    }

    /// A transport that can hold the handshake until released, answers each
    /// request method as preset, runs the handshake hook (CCR R1-1) like the
    /// real one, and records what it was asked.
    #[derive(Default)]
    struct TestTransport {
        hold: AtomicBool,
        attach_seen: tokio::sync::Notify,
        release: tokio::sync::Notify,
        initialize: Mutex<InitializeResult>,
        replies: Mutex<Vec<(String, Reply)>>,
        attachments: Mutex<Vec<ProcessAttachment>>,
        modes: Mutex<Vec<RunMode>>,
        /// The `initialize.settings` values each attached process started
        /// with, in order.
        settings: Mutex<Vec<Map<String, Value>>>,
        /// Every notification to the next attached process fails with this.
        fail_next_notifications: Mutex<Option<ExtError>>,
        runtimes: Mutex<Vec<Arc<FakeRuntime>>>,
        /// Whether the activation was current in `gate` right after the hook
        /// ran, that is when `initialized` would be sent.
        published_before_initialized: Mutex<Vec<bool>>,
        drains: Mutex<Vec<DrainSeen>>,
        gate: Mutex<Option<Arc<RevocationGate>>>,
        board: Mutex<Option<Arc<ActivationBoard>>>,
        fakes: Mutex<Option<Arc<FakeProcesses>>>,
    }

    impl TestTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn hold_handshakes(&self) {
            self.hold.store(true, Ordering::SeqCst);
        }

        fn reply(&self, method: &str, reply: Reply) {
            lock(&self.replies).push((method.to_owned(), reply));
        }

        fn set_initialize(&self, result: InitializeResult) {
            *lock(&self.initialize) = result;
        }

        fn runtimes(&self) -> Vec<Arc<FakeRuntime>> {
            lock(&self.runtimes).clone()
        }

        fn started_with(&self) -> Vec<Map<String, Value>> {
            lock(&self.settings).clone()
        }

        fn attached_activations(&self) -> Vec<ActivationRef> {
            lock(&self.attachments)
                .iter()
                .map(|attachment| attachment.activation.clone())
                .collect()
        }
    }

    #[async_trait]
    impl TransportLifecycle for TestTransport {
        async fn attach(
            &self,
            attachment: ProcessAttachment,
            spec: Arc<ActivationSpec>,
            before_initialized: Option<BeforeInitialized>,
        ) -> Result<AttachedRuntime, ExtError> {
            let activation = attachment.activation.clone();
            lock(&self.attachments).push(attachment);
            lock(&self.modes).push(spec.mode);
            lock(&self.settings).push(spec.settings.values.clone());
            self.attach_seen.notify_one();
            if self.hold.load(Ordering::SeqCst) {
                self.release.notified().await;
            }
            let result = lock(&self.initialize).clone();
            if let Some(hook) = before_initialized {
                hook(&result)?;
            }
            let gate = lock(&self.gate).clone();
            if let Some(gate) = gate {
                lock(&self.published_before_initialized).push(gate.is_valid(&activation));
            }
            let runtime = FakeRuntime::new(activation);
            for (method, reply) in lock(&self.replies).iter() {
                runtime.set_reply(method, reply.clone());
            }
            let refusal = lock(&self.fail_next_notifications).take();
            if refusal.is_some() {
                runtime.fail_notifications(refusal);
            }
            lock(&self.runtimes).push(Arc::clone(&runtime));
            Ok(AttachedRuntime {
                handle: runtime,
                initialize_result: result,
            })
        }

        async fn drain(
            &self,
            activation: &ActivationRef,
            _grace: Duration,
        ) -> Result<(), ExtError> {
            let gate = lock(&self.gate).clone();
            let board = lock(&self.board).clone();
            let fakes = lock(&self.fakes).clone();
            lock(&self.drains).push(DrainSeen {
                activation: activation.clone(),
                gate_current: gate.is_some_and(|gate| gate.is_valid(activation)),
                on_board: board.is_some_and(|board| board.current().is_current(activation)),
                processes_exited: fakes.is_some_and(|fakes| {
                    fakes.spawned().iter().all(|control| control.has_exited())
                }),
            });
            for runtime in lock(&self.runtimes).iter() {
                if runtime.activation() == activation {
                    runtime.close();
                }
            }
            Ok(())
        }
    }

    // -- the harness --------------------------------------------------------------

    struct Harness {
        coordinator: Arc<Coordinator>,
        gate: Arc<RevocationGate>,
        board: Arc<ActivationBoard>,
        processes: Arc<ProcessSupervisor>,
        fakes: Arc<FakeProcesses>,
        observer: Arc<RecordingObserver>,
        dev_watch: Arc<DevWatcher>,
        switch: ExtensionsSwitch,
        logs: Arc<ExtensionLogs>,
    }

    fn harness_with(transport: Arc<dyn TransportLifecycle>, emitter: EventEmitter) -> Harness {
        let gate = Arc::new(RevocationGate::new());
        let logs = ExtensionLogs::new();
        let fakes = FakeProcesses::new();
        let processes = ProcessSupervisor::new_for_test(
            ProcessDeps {
                gate: Arc::clone(&gate),
                logs: logs.clone(),
            },
            Some(Arc::clone(&fakes)),
            STOP_BUDGET,
        );
        let board = ActivationBoard::new();
        let observer = Arc::new(RecordingObserver::default());
        let dev_watch = DevWatcher::new(FakeDevLinkReload::new());
        let switch = ExtensionsSwitch::new(true);
        let coordinator = Coordinator::new(CoordinatorDeps {
            gate: Arc::clone(&gate),
            board: Arc::clone(&board),
            transport,
            processes: Arc::clone(&processes),
            dev_watch: Arc::clone(&dev_watch),
            observer: observer.clone(),
            logs: logs.clone(),
            emitter,
            switch: switch.clone(),
        });
        Harness {
            coordinator,
            gate,
            board,
            processes,
            fakes,
            observer,
            dev_watch,
            switch,
            logs,
        }
    }

    fn harness(transport: Arc<dyn TransportLifecycle>) -> Harness {
        harness_with(transport, EventEmitter::Noop)
    }

    /// A test transport that sees the harness's gate, board and processes.
    fn probed(transport: &Arc<TestTransport>, harness: &Harness) {
        *lock(&transport.gate) = Some(Arc::clone(&harness.gate));
        *lock(&transport.board) = Some(Arc::clone(&harness.board));
        *lock(&transport.fakes) = Some(Arc::clone(&harness.fakes));
    }

    fn binary_runtime() -> Value {
        let platform = PlatformKey::current().expect("tests run on a supported platform");
        let mut binary = Map::new();
        binary.insert(platform.as_str().to_owned(), json!("bin/ext"));
        json!({ "binary": binary })
    }

    fn manifest(id: &str, runtime: Option<Value>, contributes: Value) -> Arc<Manifest> {
        let mut value = json!({
            "format": 1,
            "id": id,
            "version": "1.0.0",
            "codeg": ">=0.0.0",
            "api": 1,
            "title": { "en": id },
            "contributes": contributes,
        });
        if let Some(runtime) = runtime {
            value["runtime"] = runtime;
        }
        Arc::new(serde_json::from_value(value).expect("a valid manifest"))
    }

    /// Declares an event: resident.
    fn resident(id: &str) -> Arc<Manifest> {
        manifest(
            id,
            Some(binary_runtime()),
            json!({ "events": ["turn.completed"] }),
        )
    }

    /// Declares only a command: on demand.
    fn on_demand(id: &str) -> Arc<Manifest> {
        manifest(
            id,
            Some(binary_runtime()),
            json!({ "commands": [{ "id": "sync", "title": { "en": "Sync" } }] }),
        )
    }

    fn token_for(spec: &ActivationSpec) -> SwitchToken {
        SwitchToken::new(spec.instance.clone())
    }

    async fn start(harness: &Harness, spec: ActivationSpec) -> ActivationRef {
        let token = token_for(&spec);
        harness
            .coordinator
            .start(spec, token)
            .await
            .expect("start")
            .activation
    }

    /// Lets every ready task run (paused time does not move meanwhile).
    async fn settle() {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
    }

    fn is_unavailable(error: LifecycleError) -> bool {
        ExtError::from(error).is(ExtErrorCode::Unavailable)
    }

    // -- the board ----------------------------------------------------------------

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

    // -- start ----------------------------------------------------------------------

    #[tokio::test]
    async fn runtime_coordinator_start_resident_publishes_after_handshake() {
        let transport = TestTransport::new();
        transport.hold_handshakes();
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let h = harness_with(
            transport.clone(),
            EventEmitter::test_web_only(Arc::clone(&broadcaster)),
        );
        probed(&transport, &h);
        let spec = activation_spec("acme.board", resident("acme.board"));
        let instance = spec.instance.clone();
        let token = token_for(&spec);

        let starting = tokio::spawn({
            let coordinator = Arc::clone(&h.coordinator);
            async move { coordinator.start(spec, token).await }
        });
        transport.attach_seen.notified().await;
        // Spawned and handshaking: nothing is published yet.
        assert_eq!(h.gate.current(&instance), None);
        assert!(h.board.current().is_empty());
        assert_eq!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::Starting
        );
        assert_eq!(h.fakes.spawned().len(), 1);

        transport.release.notify_one();
        let outcome = starting.await.expect("the start task").expect("start");
        assert!(outcome.process_started);
        assert!(h.gate.is_valid(&outcome.activation));
        assert!(h.board.current().is_current(&outcome.activation));
        // Published before `initialized` went out (plan deltas D82).
        assert_eq!(*lock(&transport.published_before_initialized), [true]);
        // The process's own in-flight item, handed over after publishing.
        assert_eq!(h.gate.in_flight(&outcome.activation), 1);
        assert!(matches!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::Running { pid: Some(_) }
        ));
        assert_eq!(
            transport.attached_activations(),
            std::slice::from_ref(&outcome.activation)
        );
        assert_eq!(*lock(&transport.modes), [RunMode::Normal]);

        // The command: the platform's binary in the package, the whitelisted
        // environment with the extension's own variables.
        let commands = h.fakes.commands();
        assert_eq!(commands.len(), 1);
        assert!(commands[0].program.ends_with("bin/ext"));
        assert_eq!(
            commands[0]
                .env
                .get(super::super::process::EXTENSION_ID_ENV)
                .map(String::as_str),
            Some("acme.board")
        );

        // The clients heard about each state change of the row.
        let mut changed = 0;
        while let Ok(event) = events.try_recv() {
            if event.channel == INSTALLS_CHANGED_EVENT {
                assert_eq!(event.payload["instance"], "acme.board");
                changed += 1;
            }
        }
        assert!(changed >= 2, "starting and running: {changed}");
    }

    #[tokio::test]
    async fn runtime_coordinator_start_on_demand_publishes_without_a_process() {
        let transport = FakeTransport::new();
        let h = harness(transport.clone());
        let spec = activation_spec("acme.board", on_demand("acme.board"));
        let instance = spec.instance.clone();
        let token = token_for(&spec);

        let outcome = h.coordinator.start(spec, token).await.expect("start");
        assert!(!outcome.process_started);
        assert!(h.gate.is_valid(&outcome.activation));
        assert!(h.board.current().is_current(&outcome.activation));
        assert!(h.fakes.spawned().is_empty());
        assert!(transport.attached().is_empty());
        assert_eq!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::NotRunning
        );
        assert_eq!(h.coordinator.handlers(&outcome.activation), None);
    }

    #[tokio::test]
    async fn runtime_coordinator_start_with_revoked_token_publishes_nothing() {
        let transport = TestTransport::new();
        transport.hold_handshakes();
        let h = harness(transport.clone());
        let spec = activation_spec("acme.board", resident("acme.board"));
        let instance = spec.instance.clone();
        let token = token_for(&spec);

        let starting = tokio::spawn({
            let coordinator = Arc::clone(&h.coordinator);
            let token = token.clone();
            async move { coordinator.start(spec, token).await }
        });
        transport.attach_seen.notified().await;
        token.revoke();
        let error = starting
            .await
            .expect("the start task")
            .expect_err("the switch was taken over");
        assert!(
            matches!(&error, LifecycleError::SwitchRevoked { instance: refused } if refused == &instance),
            "{error:?}"
        );
        // The spawned process was ended, nothing was published.
        let spawned = h.fakes.spawned();
        assert_eq!(spawned.len(), 1);
        assert!(spawned[0].has_exited());
        assert_eq!(h.gate.current(&instance), None);
        assert!(h.board.current().is_empty());
        assert!(lock(&h.observer.attached).is_empty());
        settle().await;
        assert!(h.processes.running().is_empty());
    }

    #[tokio::test]
    async fn runtime_coordinator_lists_a_resident_start_and_ensure_running_waits_for_it() {
        let transport = TestTransport::new();
        transport.hold_handshakes();
        let h = harness(transport.clone());
        let spec = activation_spec("acme.board", resident("acme.board"));
        let token = token_for(&spec);
        assert!(h.coordinator.starting().is_empty());

        let starting = tokio::spawn({
            let coordinator = Arc::clone(&h.coordinator);
            async move { coordinator.start(spec, token).await }
        });
        transport.attach_seen.notified().await;
        // Handshaking: listed as starting, not published.
        let listed = h.coordinator.starting();
        assert_eq!(listed.len(), 1);
        let pending = listed[0].activation.clone();
        assert!(!h.gate.is_valid(&pending));
        assert!(h.board.current().is_empty());

        // A hook chain asks for its process meanwhile: it waits for the
        // start instead of failing with "not active".
        let waiting = tokio::spawn({
            let coordinator = Arc::clone(&h.coordinator);
            let pending = pending.clone();
            async move { coordinator.ensure_running(&pending).await.map(|_| ()) }
        });
        settle().await;
        assert!(!waiting.is_finished());

        transport.release.notify_one();
        let outcome = starting.await.expect("the start task").expect("start");
        assert_eq!(outcome.activation, pending);
        waiting
            .await
            .expect("the waiting task")
            .expect("the started process");
        assert!(h.coordinator.starting().is_empty());
        // It published: not a failed start.
        assert!(!h.coordinator.start_failed(&pending));
        // The waiter used the start's process.
        assert_eq!(h.fakes.spawned().len(), 1);

        // An activation that is neither current nor starting is refused at
        // once.
        let other = activation("acme.other", "a1");
        assert!(matches!(
            h.coordinator.ensure_running(&other).await.map(|_| ()),
            Err(LifecycleError::NotActive { .. })
        ));
    }

    #[tokio::test]
    async fn runtime_coordinator_waiter_on_a_resident_start_that_gave_up_is_not_active() {
        let transport = TestTransport::new();
        transport.hold_handshakes();
        let h = harness(transport.clone());
        let spec = activation_spec("acme.board", resident("acme.board"));
        let token = token_for(&spec);

        let starting = tokio::spawn({
            let coordinator = Arc::clone(&h.coordinator);
            let token = token.clone();
            async move { coordinator.start(spec, token).await }
        });
        transport.attach_seen.notified().await;
        let pending = h.coordinator.starting()[0].activation.clone();
        let waiting = tokio::spawn({
            let coordinator = Arc::clone(&h.coordinator);
            let pending = pending.clone();
            async move { coordinator.ensure_running(&pending).await.map(|_| ()) }
        });
        settle().await;
        assert!(!waiting.is_finished());

        token.revoke();
        assert!(starting.await.expect("the start task").is_err());
        let refused = waiting.await.expect("the waiting task");
        assert!(
            matches!(&refused, Err(LifecycleError::NotActive { activation }) if *activation == pending),
            "{refused:?}"
        );
        assert!(h.coordinator.starting().is_empty());
        // Given up because a stop took its switch over (the token was
        // revoked): not a failed start, so a chain that saw it starting
        // leaves it out instead of applying its `onError` (E2Efix5).
        assert!(!h.coordinator.start_failed(&pending));
        assert!(h.coordinator.stopped(&pending));
    }

    #[tokio::test]
    async fn runtime_coordinator_switch_notes_keep_their_stand_in_until_they_end() {
        let h = harness(FakeTransport::new());
        let spec = activation_spec("acme.board", on_demand("acme.board"));
        let instance = spec.instance.clone();
        let first = start(&h, spec.clone()).await;
        assert!(h.coordinator.switching().is_empty());

        // Noted while the old activation is current: it stands in.
        h.coordinator.switch_began(&instance, 7, None);
        let noted = h.coordinator.switching();
        assert_eq!(noted.len(), 1);
        assert_eq!(noted[0].instance, instance);
        assert_eq!(noted[0].serial, 7);
        assert_eq!(
            noted[0]
                .stand_in
                .as_ref()
                .map(|active| active.activation.clone()),
            Some(first.clone())
        );

        // Revoked (a reload, not a stop); noted again by the same switch:
        // the stand-in stays.
        h.coordinator
            .revoke_and_drain(
                &instance,
                ExpectedActivation::Current,
                RevokeReason::Reloaded,
            )
            .await
            .expect("revoke");
        assert!(!h.coordinator.stopped(&first));
        h.coordinator.switch_began(&instance, 7, None);
        assert_eq!(
            h.coordinator.switching()[0]
                .stand_in
                .as_ref()
                .map(|active| active.activation.clone()),
            Some(first.clone())
        );

        // Another switch's end changes nothing.
        h.coordinator.switch_ended(&instance, 8, SwitchEnd::Failed);
        assert_eq!(h.coordinator.switching().len(), 1);
        assert!(!h.coordinator.switch_failed(&instance, 8));

        // Failed: no longer in progress, remembered as failed; a second end
        // changes nothing.
        h.coordinator.switch_ended(&instance, 7, SwitchEnd::Failed);
        h.coordinator.switch_ended(&instance, 7, SwitchEnd::Done);
        assert!(h.coordinator.switching().is_empty());
        assert!(h.coordinator.switch_failed(&instance, 7));

        // Nothing current: what is coming stands in, under an activation id
        // that is never published; `Done` is not a failure.
        h.coordinator.switch_began(&instance, 9, Some(&spec));
        let noted = h.coordinator.switching();
        let stand_in = noted[0].stand_in.as_ref().expect("a stand-in");
        assert_eq!(*stand_in.instance(), instance);
        assert_ne!(stand_in.activation, first);
        assert!(!h.gate.is_valid(&stand_in.activation));
        h.coordinator.switch_ended(&instance, 9, SwitchEnd::Done);
        assert!(h.coordinator.switching().is_empty());
        assert!(!h.coordinator.switch_failed(&instance, 9));

        // Nothing current and nothing said: no stand-in.
        h.coordinator.switch_began(&instance, 10, None);
        assert!(h.coordinator.switching()[0].stand_in.is_none());
        h.coordinator.switch_ended(&instance, 10, SwitchEnd::Done);
        assert!(!h.coordinator.switch_came_back(&instance, 10, 0));

        // A switch whose start published after a snapshot came back for it
        // (not for a later one), until a stop ends that activation.
        h.coordinator.switch_began(&instance, 11, None);
        let before = h.board.current().version;
        let second = start(&h, spec.clone()).await;
        let after = h.board.current().version;
        assert!(h.coordinator.switch_came_back(&instance, 11, before));
        assert!(!h.coordinator.switch_came_back(&instance, 11, after));
        h.coordinator.switch_ended(&instance, 11, SwitchEnd::Done);
        assert!(h.coordinator.switch_came_back(&instance, 11, before));
        assert!(!h.coordinator.switch_failed(&instance, 11));
        h.coordinator
            .revoke_and_drain(
                &instance,
                ExpectedActivation::Exactly(second.activation.clone()),
                RevokeReason::Disabled,
            )
            .await
            .expect("revoke");
        assert!(!h.coordinator.switch_came_back(&instance, 11, before));
    }

    #[tokio::test]
    async fn runtime_coordinator_a_stop_marks_its_activation_stopped() {
        let h = harness(FakeTransport::new());
        let spec = activation_spec("acme.board", on_demand("acme.board"));
        let instance = spec.instance.clone();
        let first = start(&h, spec).await;
        h.coordinator
            .revoke_and_drain(
                &instance,
                ExpectedActivation::Current,
                RevokeReason::Disabled,
            )
            .await
            .expect("revoke");
        assert!(h.coordinator.stopped(&first));
    }

    #[tokio::test]
    async fn runtime_coordinator_start_when_already_active_is_already_active() {
        let h = harness(FakeTransport::new());
        let spec = activation_spec("acme.board", on_demand("acme.board"));
        let first = start(&h, spec.clone()).await;

        let error = h
            .coordinator
            .start(spec.clone(), token_for(&spec))
            .await
            .expect_err("already active");
        assert_eq!(
            error,
            LifecycleError::AlreadyActive {
                instance: spec.instance.clone(),
                current: first.activation.clone(),
            }
        );
        assert!(h.gate.is_valid(&first));
    }

    #[tokio::test]
    async fn runtime_coordinator_start_refused_while_switch_off_or_shutting_down() {
        let h = harness(TestTransport::new());
        let spec = activation_spec("acme.board", resident("acme.board"));

        h.switch.set(false);
        let error = h
            .coordinator
            .start(spec.clone(), token_for(&spec))
            .await
            .expect_err("the switch is off");
        assert!(is_unavailable(error));

        h.switch.set(true);
        h.coordinator.begin_shutdown();
        let error = h
            .coordinator
            .start(spec.clone(), token_for(&spec))
            .await
            .expect_err("shutting down");
        assert!(is_unavailable(error));

        assert!(h.fakes.spawned().is_empty());
        assert_eq!(h.gate.current(&spec.instance), None);
    }

    // -- revoke ---------------------------------------------------------------------

    #[tokio::test]
    async fn runtime_coordinator_revoke_with_wrong_expectation_revokes_nothing() {
        let h = harness(TestTransport::new());
        let spec = activation_spec("acme.board", resident("acme.board"));
        let current = start(&h, spec.clone()).await;
        let other = ActivationId::new("other").expect("valid id");

        let error = h
            .coordinator
            .revoke_and_drain(
                &spec.instance,
                ExpectedActivation::Exactly(other.clone()),
                RevokeReason::Disabled,
            )
            .await
            .expect_err("not the current activation");
        assert_eq!(
            error,
            LifecycleError::Revoke(RevokeError::NotCurrent {
                instance: spec.instance.clone(),
                expected: other,
                current: Some(current.activation.clone()),
            })
        );
        assert!(h.gate.is_valid(&current));
        assert!(h.board.current().is_current(&current));
        let process = &h.fakes.spawned()[0];
        assert_eq!(process.terminations(), 0);
        assert!(!process.has_exited());
    }

    #[tokio::test]
    async fn runtime_coordinator_revoke_drains_transport_then_ends_process() {
        let transport = TestTransport::new();
        let h = harness(transport.clone());
        probed(&transport, &h);
        let spec = activation_spec("acme.board", resident("acme.board"));
        let current = start(&h, spec.clone()).await;

        let outcome = h
            .coordinator
            .revoke_and_drain(
                &spec.instance,
                ExpectedActivation::Current,
                RevokeReason::Disabled,
            )
            .await
            .expect("revoke");
        assert_eq!(outcome.revoked, Some(current.clone()));
        assert_eq!(outcome.drained, 1, "the process's own item");
        assert!(!outcome.forced);

        // The gate revoked and the board withdrew before the transport
        // drained; the process was still running then, and ended after.
        assert_eq!(
            *lock(&transport.drains),
            [DrainSeen {
                activation: current.clone(),
                gate_current: false,
                on_board: false,
                processes_exited: false,
            }]
        );
        let process = &h.fakes.spawned()[0];
        assert_eq!(process.terminations(), 1);
        assert_eq!(process.kills(), 0);
        assert!(process.has_exited());
        assert_eq!(h.gate.in_flight(&current), 0);
        assert!(h.processes.running().is_empty());
        assert_eq!(*lock(&h.observer.detached), std::slice::from_ref(&current));
        assert_eq!(
            h.coordinator.runtime_state(&spec.instance),
            RuntimeState::NotRunning
        );
    }

    #[tokio::test]
    async fn runtime_coordinator_revoke_tells_the_revoked_hook_once() {
        let h = harness(TestTransport::new());
        let seen: Arc<Mutex<Vec<ActivationRef>>> = Arc::default();
        {
            let seen = Arc::clone(&seen);
            h.coordinator
                .set_revoked_hook(Arc::new(move |activation: &ActivationRef| {
                    lock(&*seen).push(activation.clone());
                }));
        }
        let spec = activation_spec("acme.board", resident("acme.board"));
        let current = start(&h, spec.clone()).await;
        assert!(lock(&*seen).is_empty(), "starting revokes nothing");

        h.coordinator
            .revoke_and_drain(
                &spec.instance,
                ExpectedActivation::Current,
                RevokeReason::Disabled,
            )
            .await
            .expect("revoke");
        assert_eq!(*lock(&*seen), std::slice::from_ref(&current));

        // Nothing is current any more: nothing more is told.
        let outcome = h
            .coordinator
            .revoke_and_drain(
                &spec.instance,
                ExpectedActivation::Current,
                RevokeReason::Disabled,
            )
            .await
            .expect("nothing to revoke");
        assert_eq!(outcome.revoked, None);
        assert_eq!(*lock(&*seen), [current]);
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_coordinator_revoke_kills_after_the_stop_budget() {
        let h = harness(TestTransport::new());
        h.fakes.set_ignore_terminate(true);
        let spec = activation_spec("acme.board", resident("acme.board"));
        let current = start(&h, spec.clone()).await;

        let began = Instant::now();
        let outcome = h
            .coordinator
            .revoke_and_drain(
                &spec.instance,
                ExpectedActivation::Exactly(current.activation.clone()),
                RevokeReason::Disabled,
            )
            .await
            .expect("revoke");
        assert!(outcome.forced);
        assert!(began.elapsed() >= STOP_BUDGET);
        let process = &h.fakes.spawned()[0];
        assert_eq!(process.terminations(), 1);
        assert!(process.kills() >= 1);
        assert!(process.has_exited());
        assert_eq!(h.gate.in_flight(&current), 0);
    }

    #[tokio::test]
    async fn runtime_coordinator_revoke_waits_for_in_flight_items() {
        let h = harness(FakeTransport::new());
        let spec = activation_spec("acme.board", on_demand("acme.board"));
        let current = start(&h, spec.clone()).await;

        // An MCP server registered under the activation, ended by the task
        // that watches its cancellation, once the test lets it.
        let (_, guard) = h
            .gate
            .commit(
                std::slice::from_ref(&current),
                InFlightKind::McpServer,
                |_| Ok::<(), ExtError>(()),
            )
            .expect("commit")
            .into_parts();
        let (saw_cancel_tx, saw_cancel) = tokio::sync::oneshot::channel();
        let (release_tx, release) = tokio::sync::oneshot::channel::<()>();
        let holder = tokio::spawn(async move {
            guard.cancelled().await;
            let _ = saw_cancel_tx.send(());
            let _ = release.await;
            drop(guard);
        });

        let revoking = tokio::spawn({
            let coordinator = Arc::clone(&h.coordinator);
            let instance = spec.instance.clone();
            async move {
                coordinator
                    .revoke_and_drain(
                        &instance,
                        ExpectedActivation::Current,
                        RevokeReason::Disabled,
                    )
                    .await
            }
        });
        saw_cancel.await.expect("the item was cancelled");
        settle().await;
        assert!(!revoking.is_finished(), "revoke waits for the item");

        release_tx.send(()).expect("release the item");
        let outcome = revoking.await.expect("the revoke task").expect("revoke");
        assert_eq!(outcome.revoked, Some(current));
        assert_eq!(outcome.drained, 1);
        assert!(!outcome.forced);
        holder.await.expect("the holder task");
    }

    // -- crashes ----------------------------------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn runtime_coordinator_crash_restarts_three_times_then_errored() {
        let transport = TestTransport::new();
        let h = harness(transport.clone());
        let background = CancellationToken::new();
        let tasks = h.coordinator.spawn_background(background.clone());
        let spec = activation_spec("acme.board", resident("acme.board"));
        let instance = spec.instance.clone();
        let current = start(&h, spec).await;

        // From now on every process ends as soon as it starts.
        h.fakes.set_exit_at_once(true);
        h.fakes.spawned()[0].crash(1);
        settle().await;
        assert_eq!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::Restarting { attempt: 1 }
        );
        assert_eq!(h.fakes.spawned().len(), 1);

        tokio::time::advance(Duration::from_millis(499)).await;
        settle().await;
        assert_eq!(h.fakes.spawned().len(), 1, "not before 0.5 s");
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        assert_eq!(h.fakes.spawned().len(), 2);
        assert_eq!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::Restarting { attempt: 2 }
        );

        tokio::time::advance(Duration::from_millis(1999)).await;
        settle().await;
        assert_eq!(h.fakes.spawned().len(), 2, "not before 2 s");
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        assert_eq!(h.fakes.spawned().len(), 3);
        assert_eq!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::Restarting { attempt: 3 }
        );

        tokio::time::advance(Duration::from_secs(5)).await;
        settle().await;
        assert_eq!(h.fakes.spawned().len(), 4);
        assert!(matches!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::Errored { .. }
        ));

        // Nothing restarts any more; the activation stays the same one.
        tokio::time::advance(Duration::from_secs(60)).await;
        settle().await;
        assert_eq!(h.fakes.spawned().len(), 4);
        assert!(h.gate.is_valid(&current));
        assert!(transport
            .attached_activations()
            .iter()
            .all(|attached| attached == &current));
        let error = h
            .coordinator
            .ensure_running(&current)
            .await
            .err()
            .expect("errored until restarted by hand");
        assert!(
            matches!(error, LifecycleError::StartFailed { .. }),
            "{error:?}"
        );

        background.cancel();
        for task in tasks {
            task.await.expect("a background task");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_coordinator_crash_after_a_stable_run_counts_as_the_first() {
        let transport = TestTransport::new();
        let h = harness(transport.clone());
        let background = CancellationToken::new();
        let tasks = h.coordinator.spawn_background(background.clone());
        let spec = activation_spec("acme.board", resident("acme.board"));
        let instance = spec.instance.clone();
        start(&h, spec).await;

        // Two crashes in a row: restart 2 is pending.
        h.fakes.spawned()[0].crash(1);
        settle().await;
        tokio::time::advance(Duration::from_millis(500)).await;
        settle().await;
        assert_eq!(h.fakes.spawned().len(), 2);
        h.fakes.spawned()[1].crash(1);
        settle().await;
        assert_eq!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::Restarting { attempt: 2 }
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        settle().await;
        assert_eq!(h.fakes.spawned().len(), 3);
        assert!(matches!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::Running { .. }
        ));

        // The third process runs for STABLE_RUN: its crash starts the count
        // over instead of being the third in a row.
        tokio::time::advance(STABLE_RUN).await;
        settle().await;
        h.fakes.spawned()[2].crash(1);
        settle().await;
        assert_eq!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::Restarting { attempt: 1 }
        );

        // A quick crash after that is the second in a row again.
        tokio::time::advance(Duration::from_millis(500)).await;
        settle().await;
        assert_eq!(h.fakes.spawned().len(), 4);
        h.fakes.spawned()[3].crash(1);
        settle().await;
        assert_eq!(
            h.coordinator.runtime_state(&instance),
            RuntimeState::Restarting { attempt: 2 }
        );

        background.cancel();
        for task in tasks {
            task.await.expect("a background task");
        }
    }

    // -- ensure_running -----------------------------------------------------------------

    #[tokio::test]
    async fn runtime_coordinator_ensure_running_shares_one_start() {
        let transport = TestTransport::new();
        let h = harness(transport.clone());
        let spec = activation_spec("acme.board", on_demand("acme.board"));
        let current = start(&h, spec.clone()).await;

        let (first, second) = tokio::join!(
            h.coordinator.ensure_running(&current),
            h.coordinator.ensure_running(&current)
        );
        let first = first.expect("running");
        let second = second.expect("running");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.activation(), &current);
        assert_eq!(h.fakes.spawned().len(), 1);
        assert_eq!(transport.attached_activations().len(), 1);
        assert!(matches!(
            h.coordinator.runtime_state(&spec.instance),
            RuntimeState::Running { .. }
        ));

        // Running already: the same handle, no new process.
        let again = h
            .coordinator
            .ensure_running(&current)
            .await
            .expect("running");
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(h.fakes.spawned().len(), 1);
    }

    #[tokio::test]
    async fn runtime_coordinator_ensure_running_errors() {
        let h = harness(TestTransport::new());

        // Not published.
        let stranger = activation("acme.stranger", "a1");
        let error = h
            .coordinator
            .ensure_running(&stranger)
            .await
            .err()
            .expect("not active");
        assert!(
            matches!(error, LifecycleError::NotActive { .. }),
            "{error:?}"
        );

        // Declarative: nothing to run.
        let declarative = activation_spec("acme.plain", minimal_manifest("acme.plain"));
        let plain = start(&h, declarative).await;
        let error = h
            .coordinator
            .ensure_running(&plain)
            .await
            .err()
            .expect("no runtime");
        assert!(
            matches!(error, LifecycleError::NoRuntime { .. }),
            "{error:?}"
        );

        // No Node.js this new anywhere: needs Node, nothing downloaded or
        // spawned.
        let node = activation_spec(
            "acme.node",
            manifest(
                "acme.node",
                Some(json!({ "node": ">=999", "main": "index.js" })),
                json!({ "commands": [{ "id": "sync", "title": { "en": "Sync" } }] }),
            ),
        );
        let node_instance = node.instance.clone();
        let needs_node = start(&h, node).await;
        let error = h
            .coordinator
            .ensure_running(&needs_node)
            .await
            .err()
            .expect("needs a newer node");
        assert!(
            matches!(&error, LifecycleError::NodeUnavailable { required, .. } if required == ">=999"),
            "{error:?}"
        );
        assert!(matches!(
            h.coordinator.runtime_state(&node_instance),
            RuntimeState::NeedsNode { required, .. } if required == ">=999"
        ));

        // The operating system refuses to start it.
        let spec = activation_spec("acme.board", on_demand("acme.board"));
        let board = start(&h, spec.clone()).await;
        h.fakes.fail_next_spawn("no such file");
        let error = h
            .coordinator
            .ensure_running(&board)
            .await
            .err()
            .expect("the spawn failed");
        assert!(
            matches!(error, LifecycleError::StartFailed { .. }),
            "{error:?}"
        );
        // A start that failed counts against the three restarts, as a failed
        // crash restart does: the restart is scheduled, and callers wait for
        // it instead of starting another meanwhile.
        assert_eq!(
            h.coordinator.runtime_state(&spec.instance),
            RuntimeState::Restarting { attempt: 1 }
        );
        assert!(h.fakes.spawned().is_empty());
        let error = h
            .coordinator
            .ensure_running(&board)
            .await
            .err()
            .expect("in backoff");
        assert!(
            matches!(&error, LifecycleError::Ext(error) if error.is(ExtErrorCode::Unavailable)),
            "{error:?}"
        );
        assert!(h.fakes.spawned().is_empty());
    }

    #[tokio::test]
    async fn runtime_coordinator_ensure_running_spawn_is_revocable() {
        let transport = TestTransport::new();
        transport.hold_handshakes();
        let h = harness(transport.clone());
        let spec = activation_spec("acme.board", on_demand("acme.board"));
        let current = start(&h, spec.clone()).await;

        let ensuring = tokio::spawn({
            let coordinator = Arc::clone(&h.coordinator);
            let current = current.clone();
            async move { coordinator.ensure_running(&current).await.map(|_| ()) }
        });
        transport.attach_seen.notified().await;
        assert_eq!(h.gate.in_flight(&current), 1, "the spawn is in flight");

        let outcome = h
            .coordinator
            .revoke_and_drain(
                &spec.instance,
                ExpectedActivation::Current,
                RevokeReason::Disabled,
            )
            .await
            .expect("revoke");
        assert_eq!(outcome.drained, 1);
        let error = ensuring
            .await
            .expect("the ensure task")
            .expect_err("revoked while starting");
        assert!(is_unavailable(error));
        let spawned = h.fakes.spawned();
        assert_eq!(spawned.len(), 1);
        assert!(spawned[0].has_exited());
        settle().await;
        assert!(h.processes.running().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_coordinator_reaps_idle_on_demand_processes_only() {
        let h = harness(TestTransport::new());
        let background = CancellationToken::new();
        let tasks = h.coordinator.spawn_background(background.clone());

        let resident_one = start(
            &h,
            activation_spec("acme.resident", resident("acme.resident")),
        )
        .await;
        let idle = start(&h, activation_spec("acme.idle", on_demand("acme.idle"))).await;
        let busy = start(&h, activation_spec("acme.busy", on_demand("acme.busy"))).await;
        h.coordinator.ensure_running(&idle).await.expect("running");
        h.coordinator.ensure_running(&busy).await.expect("running");
        let spawned = h.fakes.spawned();
        assert_eq!(spawned.len(), 3);
        let (resident_process, idle_process, busy_process) =
            (&spawned[0], &spawned[1], &spawned[2]);
        // A call in flight on `busy` the whole time.
        let call = h
            .gate
            .commit(std::slice::from_ref(&busy), InFlightKind::ToolCall, |_| {
                Ok::<(), ExtError>(())
            })
            .expect("commit");
        // An MCP server and an agent of `idle` running the whole time: their
        // own process trees, which do not keep it from its reap.
        let held_apart: Vec<_> = [InFlightKind::McpServer, InFlightKind::AgentProcess]
            .into_iter()
            .map(|kind| {
                h.gate
                    .commit(
                        std::slice::from_ref(&idle),
                        kind,
                        |_| Ok::<(), ExtError>(()),
                    )
                    .expect("commit")
            })
            .collect();

        tokio::time::advance(IDLE_RECYCLE_AFTER + REAP_TICK * 2).await;
        settle().await;

        assert!(idle_process.has_exited(), "idle for 5 minutes: reaped");
        assert_eq!(
            h.coordinator.runtime_state(&idle.instance),
            RuntimeState::NotRunning
        );
        assert!(h.gate.is_valid(&idle), "the activation stays published");
        assert!(!resident_process.has_exited(), "resident: never reaped");
        assert!(!busy_process.has_exited(), "a call in flight: kept");
        assert!(h.gate.is_valid(&resident_one));
        drop(call);
        drop(held_apart);

        background.cancel();
        for task in tasks {
            task.await.expect("a background task");
        }
    }

    fn region(value: &str) -> LaunchSettings {
        let mut values = Map::new();
        values.insert("region".to_owned(), json!(value));
        LaunchSettings {
            values,
            set_secret_keys: Default::default(),
        }
    }

    fn settings_changed(runtime: &FakeRuntime) -> Vec<Value> {
        runtime
            .notifications()
            .into_iter()
            .filter(|message| message.method == SETTINGS_CHANGED)
            .map(|message| message.params)
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_coordinator_replaced_settings_reach_restarts_and_starts_in_progress() {
        // Replaced while running: the caller gets the handle (the coordinator
        // sends nothing itself); the process after an idle reap starts with
        // the new values.
        let transport = TestTransport::new();
        let h = harness(transport.clone());
        let background = CancellationToken::new();
        let tasks = h.coordinator.spawn_background(background.clone());
        let mut spec = activation_spec("acme.board", on_demand("acme.board"));
        spec.settings = region("eu");
        let current = start(&h, spec.clone()).await;
        let first = h
            .coordinator
            .ensure_running(&current)
            .await
            .expect("running");
        let delivery = h
            .coordinator
            .replace_settings(&current, region("us"))
            .expect("replaced");
        match &delivery {
            SettingsDelivery::Running(handle) => assert!(Arc::ptr_eq(handle, &first)),
            SettingsDelivery::NotRunning => panic!("the process runs: {delivery:?}"),
        }
        let runtimes = transport.runtimes();
        assert_eq!(runtimes.len(), 1);
        assert!(
            settings_changed(&runtimes[0]).is_empty(),
            "the caller tells it"
        );

        tokio::time::advance(IDLE_RECYCLE_AFTER + REAP_TICK * 2).await;
        settle().await;
        assert!(h.fakes.spawned()[0].has_exited(), "reaped");
        let delivery = h
            .coordinator
            .replace_settings(&current, region("ap"))
            .expect("replaced");
        assert!(matches!(delivery, SettingsDelivery::NotRunning));
        h.coordinator
            .ensure_running(&current)
            .await
            .expect("started again");
        assert_eq!(
            transport.started_with(),
            vec![region("eu").values, region("ap").values]
        );
        let runtimes = transport.runtimes();
        assert!(settings_changed(&runtimes[1]).is_empty(), "started current");

        // Not the published activation: nothing replaced.
        let stranger = activation("acme.board", "someone-else");
        let error = h
            .coordinator
            .replace_settings(&stranger, region("xx"))
            .expect_err("not active");
        assert!(
            matches!(error, LifecycleError::NotActive { .. }),
            "{error:?}"
        );
        background.cancel();
        for task in tasks {
            task.await.expect("a background task");
        }

        // Replaced while a start is handshaking with the old values: no
        // handle for the caller, and the process is told once it runs.
        let transport = TestTransport::new();
        transport.hold_handshakes();
        let h = harness(transport.clone());
        let mut spec = activation_spec("acme.feed", on_demand("acme.feed"));
        spec.settings = region("eu");
        let current = start(&h, spec).await;
        let ensuring = tokio::spawn({
            let coordinator = Arc::clone(&h.coordinator);
            let current = current.clone();
            async move { coordinator.ensure_running(&current).await }
        });
        transport.attach_seen.notified().await;
        let delivery = h
            .coordinator
            .replace_settings(&current, region("us"))
            .expect("replaced");
        assert!(matches!(delivery, SettingsDelivery::NotRunning));
        transport.release.notify_one();
        let handle = ensuring.await.expect("the ensure task").expect("running");
        assert_eq!(transport.started_with(), vec![region("eu").values]);
        let runtimes = transport.runtimes();
        assert_eq!(runtimes.len(), 1);
        assert!(Arc::ptr_eq(
            &handle,
            &(Arc::clone(&runtimes[0]) as Arc<dyn RuntimeHandle>)
        ));
        assert_eq!(
            settings_changed(&runtimes[0]),
            vec![json!({ "values": { "region": "us" } })]
        );
    }

    #[tokio::test]
    async fn runtime_coordinator_refused_catch_up_relaunches_after_the_old_process_exits() {
        let transport = TestTransport::new();
        transport.hold_handshakes();
        let h = harness(transport.clone());
        let mut spec = activation_spec("acme.feed", on_demand("acme.feed"));
        spec.settings = region("eu");
        let current = start(&h, spec.clone()).await;
        // The first process's queue is full: it refuses the catch-up while
        // its connection stays open.
        *lock(&transport.fail_next_notifications) =
            Some(ExtError::rate_limited("too many messages are queued"));
        let ensuring = tokio::spawn({
            let coordinator = Arc::clone(&h.coordinator);
            let current = current.clone();
            async move { coordinator.ensure_running(&current).await }
        });
        transport.attach_seen.notified().await;
        let delivery = h
            .coordinator
            .replace_settings(&current, region("us"))
            .expect("replaced");
        assert!(matches!(delivery, SettingsDelivery::NotRunning));
        transport.release.notify_one();

        // It is ended, and the relaunch spawns only once it has exited.
        transport.attach_seen.notified().await;
        let spawned = h.fakes.spawned();
        assert_eq!(spawned.len(), 2);
        assert!(spawned[0].has_exited(), "the refused process is gone first");
        transport.release.notify_one();
        let handle = ensuring.await.expect("the ensure task").expect("running");

        assert_eq!(
            transport.started_with(),
            vec![region("eu").values, region("us").values]
        );
        let runtimes = transport.runtimes();
        assert_eq!(runtimes.len(), 2);
        assert!(Arc::ptr_eq(
            &handle,
            &(Arc::clone(&runtimes[1]) as Arc<dyn RuntimeHandle>)
        ));
        assert!(
            settings_changed(&runtimes[1]).is_empty(),
            "started with the current settings"
        );
        settle().await;
        // A relaunch, not a crash: no restart pending, nothing charged.
        assert!(
            matches!(
                h.coordinator.runtime_state(&spec.instance),
                RuntimeState::Running { .. }
            ),
            "{:?}",
            h.coordinator.runtime_state(&spec.instance)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_coordinator_settings_relaunch_allowance_survives_a_put_back_retry() {
        let h = harness(TestTransport::new());
        let spec = activation_spec("acme.feed", on_demand("acme.feed"));
        let current = start(&h, spec.clone()).await;
        let crash = ProcessExit {
            code: Some(1),
            description: "exit status: 1".to_owned(),
        };
        // A crash: restart 1 is scheduled.
        h.coordinator.after_exit(&current, &crash);
        assert_eq!(
            h.coordinator.runtime_state(&spec.instance),
            RuntimeState::Restarting { attempt: 1 }
        );
        assert!(h.coordinator.take_relaunch(&current), "restart 1 has one");
        // Its wait for a process it ended timed out: the same retry is put
        // back, nothing charged, and the relaunch stays spent.
        h.coordinator.keep_retry_pending(&current);
        assert_eq!(
            h.coordinator.runtime_state(&spec.instance),
            RuntimeState::Restarting { attempt: 1 }
        );
        assert!(
            !h.coordinator.take_relaunch(&current),
            "still spent after the retry was put back"
        );
        // The next crash attempt gets its own.
        h.coordinator.after_exit(&current, &crash);
        assert_eq!(
            h.coordinator.runtime_state(&spec.instance),
            RuntimeState::Restarting { attempt: 2 }
        );
        assert!(h.coordinator.take_relaunch(&current), "restart 2 has one");
    }

    // -- run_migration ----------------------------------------------------------------

    fn migrate_spec(id: &str) -> ActivationSpec {
        let mut spec = activation_spec(id, on_demand(id));
        spec.mode = RunMode::Migrate;
        spec
    }

    fn migration_request() -> MigrationRequest {
        let mut value = Map::new();
        value.insert("team".to_owned(), json!("a"));
        MigrationRequest {
            from_version: 1,
            value,
            set_secret_keys: std::collections::BTreeSet::from(["token".to_owned()]),
        }
    }

    #[tokio::test]
    async fn runtime_coordinator_run_migration_returns_the_object_and_publishes_nothing() {
        let transport = TestTransport::new();
        transport.reply(
            SETTINGS_MIGRATE,
            Reply::Value(json!({ "value": { "team": "b", "size": 3 } })),
        );
        let h = harness(transport.clone());
        let spec = migrate_spec("acme.board");
        let instance = spec.instance.clone();
        let token = token_for(&spec);

        let migrated = h
            .coordinator
            .run_migration(spec, migration_request(), token)
            .await
            .expect("migrated");
        let mut expected = Map::new();
        expected.insert("team".to_owned(), json!("b"));
        expected.insert("size".to_owned(), json!(3));
        assert_eq!(migrated, expected);

        let runtime = &transport.runtimes()[0];
        assert_eq!(
            runtime.requests_for(SETTINGS_MIGRATE),
            [json!({ "fromVersion": 1, "value": { "team": "a" }, "setSecretKeys": ["token"] })]
        );
        assert_eq!(*lock(&transport.modes), [RunMode::Migrate]);
        // The process ended; nothing was published.
        assert!(h.fakes.spawned()[0].has_exited());
        settle().await;
        assert!(h.processes.running().is_empty());
        assert_eq!(h.gate.current(&instance), None);
        assert!(h.board.current().is_empty());
        assert!(lock(&h.observer.attached).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_coordinator_run_migration_failures() {
        let cases = [
            Reply::Value(json!(5)),
            Reply::Value(json!({ "team": "b" })),
            Reply::Error(ExtError::internal("boom")),
            // Never answers: times out after 30 s (paused time).
            Reply::Hold,
        ];
        for reply in cases {
            let transport = TestTransport::new();
            transport.reply(SETTINGS_MIGRATE, reply.clone());
            let h = harness(transport.clone());
            let spec = migrate_spec("acme.board");
            let token = token_for(&spec);
            let error = h
                .coordinator
                .run_migration(spec, migration_request(), token)
                .await
                .expect_err("the migration fails");
            assert!(
                matches!(error, LifecycleError::MigrationFailed { .. }),
                "{reply:?}: {error:?}"
            );
            assert!(h.fakes.spawned().iter().all(|process| process.has_exited()));
            settle().await;
            assert!(h.processes.running().is_empty());
        }

        // Revoked before: nothing starts.
        let h = harness(TestTransport::new());
        let spec = migrate_spec("acme.board");
        let token = token_for(&spec);
        token.revoke();
        let error = h
            .coordinator
            .run_migration(spec, migration_request(), token)
            .await
            .expect_err("taken over");
        assert!(
            matches!(error, LifecycleError::SwitchRevoked { .. }),
            "{error:?}"
        );
        assert!(h.fakes.spawned().is_empty());

        // Revoked while the extension works on it.
        let transport = TestTransport::new();
        transport.reply(SETTINGS_MIGRATE, Reply::Hold);
        let h = harness(transport.clone());
        let spec = migrate_spec("acme.board");
        let token = token_for(&spec);
        let revoker = token.clone();
        let (result, ()) = tokio::join!(
            h.coordinator
                .run_migration(spec, migration_request(), token),
            async {
                // Yield (not sleep): paused time must not move meanwhile.
                for _ in 0..1000 {
                    let asked = transport
                        .runtimes()
                        .first()
                        .is_some_and(|runtime| !runtime.requests_for(SETTINGS_MIGRATE).is_empty());
                    if asked {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                revoker.revoke();
            }
        );
        let error = result.expect_err("taken over");
        assert!(
            matches!(error, LifecycleError::SwitchRevoked { .. }),
            "{error:?}"
        );
        assert!(h.fakes.spawned().iter().all(|process| process.has_exited()));
    }

    // CCR(G0-1)
    #[tokio::test(start_paused = true)]
    async fn runtime_coordinator_migration_is_live_only_while_its_run_owns_it() {
        let transport = TestTransport::new();
        transport.reply(SETTINGS_MIGRATE, Reply::Hold);
        let h = harness(transport.clone());
        // A published activation is never a live migration.
        let published = start(&h, activation_spec("acme.other", on_demand("acme.other"))).await;
        assert!(!h.coordinator.migration_is_live(&published));

        let spec = migrate_spec("acme.board");
        let token = token_for(&spec);
        let revoker = token.clone();
        let coordinator = &h.coordinator;
        let (result, migration) = tokio::join!(
            coordinator.run_migration(spec, migration_request(), token),
            async {
                // Yield (not sleep): paused time must not move meanwhile.
                let mut migration = None;
                for _ in 0..1000 {
                    migration = transport
                        .runtimes()
                        .first()
                        .filter(|runtime| !runtime.requests_for(SETTINGS_MIGRATE).is_empty())
                        .map(|runtime| runtime.activation().clone());
                    if migration.is_some() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                let migration = migration.expect("the migration was asked for");
                assert!(coordinator.migration_is_live(&migration));
                revoker.revoke();
                // At once, before `run_migration` returned.
                assert!(!coordinator.migration_is_live(&migration));
                migration
            }
        );
        assert!(
            matches!(result, Err(LifecycleError::SwitchRevoked { .. })),
            "{result:?}"
        );
        assert!(!h.coordinator.migration_is_live(&migration));
        assert!(h.coordinator.state().migrations.is_empty());

        // A run that ends normally is deregistered too.
        let transport = TestTransport::new();
        transport.reply(SETTINGS_MIGRATE, Reply::Value(json!({ "value": {} })));
        let h = harness(transport.clone());
        let spec = migrate_spec("acme.board");
        let token = token_for(&spec);
        h.coordinator
            .run_migration(spec, migration_request(), token.clone())
            .await
            .expect("migrated");
        let migration = transport.runtimes()[0].activation().clone();
        assert!(token.is_valid());
        assert!(!h.coordinator.migration_is_live(&migration));
        assert!(h.coordinator.state().migrations.is_empty());
    }

    // -- the observer, dev links, everything ----------------------------------------------

    #[tokio::test]
    async fn runtime_coordinator_handshake_is_reported_to_the_observer() {
        let transport = TestTransport::new();
        let handlers = Handlers {
            commands: vec!["sync".to_owned()],
            events: vec![EventName::TurnCompleted],
            ..Handlers::default()
        };
        transport.set_initialize(InitializeResult {
            handlers: handlers.clone(),
            ..InitializeResult::default()
        });
        let h = harness(transport.clone());
        let background = CancellationToken::new();
        let tasks = h.coordinator.spawn_background(background.clone());
        let current = start(&h, activation_spec("acme.board", resident("acme.board"))).await;

        let attached = lock(&h.observer.attached).clone();
        assert_eq!(attached.len(), 1);
        assert_eq!(attached[0].0, current);
        assert_eq!(attached[0].1.handlers, handlers);
        assert_eq!(h.coordinator.handlers(&current), Some(handlers));
        assert!(lock(&h.observer.detached).is_empty());

        // The process goes away: the observer hears it.
        h.fakes.spawned()[0].crash(1);
        for _ in 0..50 {
            if !lock(&h.observer.detached).is_empty() {
                break;
            }
            settle().await;
        }
        assert_eq!(*lock(&h.observer.detached), [current]);

        background.cancel();
        for task in tasks {
            task.await.expect("a background task");
        }
    }

    #[tokio::test]
    async fn runtime_coordinator_dev_activation_watches_its_folder() {
        let h = harness(FakeTransport::new());
        let folder = tempfile::tempdir().expect("tempdir");
        let mut spec = activation_spec("dev:acme.board", on_demand("acme.board"));
        spec.package_dir = folder.path().to_path_buf();
        spec.revision = Revision::Dev {
            link_generation: LinkGeneration::new(3),
        };
        let extension = spec.instance.extension_id().clone();
        start(&h, spec.clone()).await;

        assert!(h.dev_watch.is_watching(&extension));
        let watched = h.dev_watch.watched();
        assert_eq!(watched.len(), 1);
        assert_eq!(watched[0].generation, LinkGeneration::new(3));
        assert_eq!(watched[0].folder, folder.path());

        h.coordinator
            .revoke_and_drain(
                &spec.instance,
                ExpectedActivation::Current,
                RevokeReason::Unlinked,
            )
            .await
            .expect("revoke");
        assert!(!h.dev_watch.is_watching(&extension));
    }

    // E2Efix6 (E2E-E L-1): a handshake that failed because the process
    // ended says how it ended, not only that its stdout ended.
    #[tokio::test]
    async fn runtime_coordinator_failed_handshake_says_how_the_process_ended() {
        let (ended, exit) = watch::channel(None);
        ended.send_replace(Some(ProcessExit {
            code: Some(127),
            description: "exit status: 127".to_owned(),
        }));
        let message = with_exit("the extension's stdout ended".to_owned(), exit).await;
        assert!(
            message.starts_with("the extension's stdout ended"),
            "{message}"
        );
        assert!(message.contains("exit status: 127"), "{message}");
        if cfg!(unix) {
            assert!(message.contains("could not be executed"), "{message}");
        }

        // Still running (a handshake that timed out): the message as it was.
        let (_running, exit) = watch::channel(None);
        assert_eq!(with_exit("timed out".to_owned(), exit).await, "timed out");
    }

    // E2Efix6 (E2E-E L-4): a development folder that cannot be watched is
    // said in the extension's log (what `codeg-cli extension dev` follows),
    // not only in Codeg's.
    #[tokio::test]
    async fn runtime_coordinator_dev_folder_not_watched_is_said_in_the_extension_log() {
        let h = harness(FakeTransport::new());
        let folder = tempfile::tempdir().expect("tempdir");
        let mut spec = activation_spec("dev:acme.board", on_demand("acme.board"));
        spec.package_dir = folder.path().join("gone");
        spec.revision = Revision::Dev {
            link_generation: LinkGeneration::new(3),
        };
        let instance = spec.instance.clone();
        start(&h, spec).await;

        assert!(!h.dev_watch.is_watching(instance.extension_id()));
        let page = h.logs.read(&instance, 0);
        assert!(
            page.lines.iter().any(|line| line.source == LogSource::Host
                && line.level == LogLevel::Warn
                && line.message.contains("not watched")),
            "{:?}",
            page.lines
        );
    }

    #[tokio::test]
    async fn runtime_coordinator_stop_all_revokes_everything_and_keeps_nothing_running() {
        let h = harness(TestTransport::new());
        let a = start(&h, activation_spec("acme.a", resident("acme.a"))).await;
        let b = start(&h, activation_spec("acme.b", resident("acme.b"))).await;
        let c = start(&h, activation_spec("acme.c", on_demand("acme.c"))).await;
        h.coordinator.ensure_running(&c).await.expect("running");
        assert_eq!(h.processes.running().len(), 3);

        let report = h
            .coordinator
            .stop_all(RevokeReason::Disabled, STOP_BUDGET)
            .await;
        assert_eq!(
            report,
            ShutdownReport {
                revoked: 3,
                forced: 0,
                timed_out: false,
            }
        );
        assert!(h.board.current().is_empty());
        for activation in [&a, &b, &c] {
            assert!(!h.gate.is_valid(activation));
        }
        assert!(h.processes.running().is_empty());
        assert!(h.fakes.spawned().iter().all(|process| process.has_exited()));
        // Not a shutdown: nothing is counted towards one, and starts go on.
        assert_eq!(h.coordinator.shutdown_report(), ShutdownReport::default());
        start(&h, activation_spec("acme.a", resident("acme.a"))).await;
    }

    #[tokio::test]
    async fn runtime_coordinator_shutdown_is_idempotent_and_refuses_new_starts() {
        let h = harness(TestTransport::new());
        let spec = activation_spec("acme.board", resident("acme.board"));
        let current = start(&h, spec.clone()).await;

        let report = h.coordinator.shutdown(STOP_BUDGET).await;
        assert_eq!(report.revoked, 1);
        assert_eq!(report.forced, 0);
        assert!(!h.gate.is_valid(&current));
        assert!(h.fakes.spawned()[0].has_exited());

        let again = h
            .coordinator
            .shutdown(STOP_BUDGET)
            .now_or_never()
            .expect("the second shutdown returns at once");
        assert_eq!(again, report);

        let error = h
            .coordinator
            .start(spec.clone(), token_for(&spec))
            .await
            .expect_err("shutting down");
        assert!(is_unavailable(error));
        let error = h
            .coordinator
            .ensure_running(&current)
            .await
            .err()
            .expect("shutting down");
        assert!(is_unavailable(error));
        assert_eq!(h.fakes.spawned().len(), 1);
    }

    // E2Efix7 (E2E-R-vm N-1): the extension's log says which node was found
    // and why it cannot be used, not only that Node.js is needed.
    #[test]
    fn runtime_coordinator_start_failure_line_names_the_node_found() {
        let instance = activation("acme.node", "a1").instance;
        let unusable = LifecycleError::NodeUnavailable {
            instance: instance.clone(),
            required: ">=20".to_owned(),
            found: Some(
                r"C:\tools\%x%\node.cmd, which cannot be used: it is a batch file".to_owned(),
            ),
        };
        let line = start_failure_line(&unusable);
        assert!(line.starts_with("could not start: "), "{line}");
        assert!(line.contains(r"C:\tools\%x%\node.cmd"), "{line}");
        assert!(line.contains("cannot be used"), "{line}");
        assert!(matches!(
            failure_state(&unusable),
            RuntimeState::NeedsNode { found: Some(found), .. } if found.contains("cannot be used")
        ));

        let none = LifecycleError::NodeUnavailable {
            instance,
            required: ">=20".to_owned(),
            found: None,
        };
        assert_eq!(
            start_failure_line(&none),
            "could not start: extension acme.node needs Node.js >=20"
        );
    }
}
