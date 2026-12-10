//! The hook chain (extensions plan §7.1–§7.5, the half that does not depend
//! on where the hook is called from): the root crate's implementation of
//! `ExtensionHooks`, injected into `codeg-acp` through `ext_bridge`.
//!
//! Owner after wave 0: H.
//!
//! # Layout
//!
//! - this file: [`HookChain`] (the `ExtensionHooks` implementation);
//! - [`chain`]: what every hook shares — who takes part, running one
//!   extension's handler with its timeout inside the chain budget, `onError`,
//!   the trace;
//! - [`session`], [`prompt`], [`permission`], [`host_tool`]: each hook's
//!   field whitelist, validation and merge rule.
//!
//! # Rules (plan §7.1)
//!
//! - Participants run one after another in extension id order (installed
//!   copy before the development link): `ActivationSet::in_chain_order`.
//!   The output of one is the input of the next where the hook rewrites
//!   (prompt text). The first `deny` stops the chain.
//! - Each handler gets its own limit (3 s default, at most 10 s), the whole
//!   chain at most 10 s; a resident process still starting is waited for at
//!   most 5 s. A failure (error, timeout, invalid result, not running) is
//!   `onError: pass` (go on) or `deny`. An extension that timed out on
//!   [`chain::BREAKER_TIMEOUTS`] hooks in a row is not asked for
//!   [`chain::BREAKER_PAUSE`]: each of its turns then fails at once.
//! - The chain never commits: it returns the merged result with its
//!   [`codeg_extension::hooks::HookDeps`] (every participant's activation)
//!   and the trace; the seam commits through the gate.
//! - While the switch is off: `enabled() == false`, `handles() == false`,
//!   and the async methods return the neutral result at once.

pub mod chain;
pub mod host_tool;
pub mod permission;
pub mod prompt;
pub mod session;
pub mod workspace;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::capability::{Capability, HookEvent};
use codeg_extension::gate::RevocationGate;
use codeg_extension::hooks::{
    ExtensionHooks, HostToolBeforeInput, HostToolHookResult, PermissionHookResult,
    PermissionRequestInput, PromptBeforeInput, PromptHookResult, SessionOpenHookResult,
    SessionOpenInput,
};
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::protocol::Handlers;
use codeg_extension::runtime::{ActivationSource, ActiveExtension, ExtensionLifecycle};
use tokio::sync::watch;

pub use super::runtime::coordinator::SwitchInProgress;
use super::runtime::process::LogSink;
use crate::commands::experimental::ExtensionsSwitch;

/// The handlers a process registered in its last handshake (`None` before
/// it, or when it never ran). The coordinator answers it
/// (`Coordinator::handlers`); tests pass a closure.
pub type HandlerLookup = Arc<dyn Fn(&ActivationRef) -> Option<Handlers> + Send + Sync>;

/// Whether an instance's "answer permissions automatically" switch is on
/// (plan §7.4 "用户控制"; on by default). The installer keeps the switch
/// (`ExtensionInstaller::auto_answer_permissions`, synchronous, memory
/// only); tests pass a closure. Must be cheap and lock-safe: the permission
/// settle path asks it in the responder's critical section.
pub type AutoAnswerLookup = Arc<dyn Fn(&InstanceId) -> bool + Send + Sync>;

/// The resident activations whose start is in progress, not yet published
/// (plan §7.1: a resident extension still starting takes part and is waited
/// for). The coordinator answers it (`Coordinator::starting`); tests pass a
/// closure. Must be cheap and lock-safe.
pub type StartingLookup = Arc<dyn Fn() -> Vec<Arc<ActiveExtension>> + Send + Sync>;

/// Whether a resident start ended without publishing its activation (the
/// coordinator answers it: `Coordinator::start_failed`; tests pass a
/// closure). Must be cheap and lock-safe.
pub type StartFailedLookup = Arc<dyn Fn(&ActivationRef) -> bool + Send + Sync>;

/// The state switches the installer noted as on their way to a new
/// activation (a reload, restart, update, enable…) and has not ended
/// (E2Efix5): between revoking the old activation and the new start listing
/// itself the instance is in no other list, and the chain waits for it
/// (plan §7.1). The coordinator answers it (`Coordinator::switching`);
/// tests pass a closure. Must be cheap and lock-safe.
pub type SwitchingLookup = Arc<dyn Fn() -> Vec<SwitchInProgress> + Send + Sync>;

/// Whether a noted switch (instance, serial) ended failed (the coordinator
/// answers it: `Coordinator::switch_failed`; tests pass a closure). Must be
/// cheap and lock-safe.
pub type SwitchFailedLookup = Arc<dyn Fn(&InstanceId, u64) -> bool + Send + Sync>;

/// Whether a noted switch (instance, serial) published after the board's
/// version given (a chain's snapshot) an activation no stop ended since
/// (`Coordinator::switch_came_back`; tests pass a closure). Must be cheap
/// and lock-safe.
pub type SwitchCameBackLookup = Arc<dyn Fn(&InstanceId, u64, u64) -> bool + Send + Sync>;

/// What Codeg's own start of the extensions is about to start: every
/// installed extension the records enable, with what it brings to a chain,
/// read before the activations begin. An extension only takes part in a
/// hook whose capability it holds, so a chain that begins meanwhile only
/// waits for the ones that may take part in its hook.
pub type BootPlan = BTreeMap<InstanceId, PlannedStart>;

/// One extension of a [`BootPlan`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlannedStart {
    /// The capabilities granted to it.
    pub granted: BTreeSet<Capability>,
    /// Whether it declares MCP servers or model tools: every session launch
    /// takes those in, with no capability and whether or not it handles
    /// `session.open.before`, so a launch during the start waits for it.
    pub joins_sessions: bool,
}

/// Codeg's own start of the enabled extensions, as the hook chain sees it
/// ([`HookChainDeps::booting`]).
#[derive(Debug, Clone)]
pub enum Boot {
    /// Not running: nothing to wait for.
    Done,
    /// Running, or about to. `None` while what it starts is not known yet:
    /// every hook waits for it then.
    Running(Option<Arc<BootPlan>>),
}

/// What [`HookChain`] needs.
pub struct HookChainDeps {
    /// The experimental switch: off means `enabled() == false`.
    pub switch: ExtensionsSwitch,
    /// The host's revocation gate (only read: the seams commit).
    pub gate: Arc<RevocationGate>,
    /// The current activations: who takes part.
    pub activations: Arc<dyn ActivationSource>,
    /// Starts on-demand processes and hands out their handles.
    pub lifecycle: Arc<dyn ExtensionLifecycle>,
    /// Which hooks each running process registered.
    pub handlers: HandlerLookup,
    /// The resident starts in progress: they take part too.
    pub starting: StartingLookup,
    /// Which of the starts a chain saw in progress failed: they still take
    /// part (their failure counts by `onError`).
    pub start_failed: StartFailedLookup,
    /// Which activations a stop ended or is ending (revoked for a stop, or
    /// a start whose switch a stop took over): a start the chain took in
    /// that never got its process to it takes no part
    /// (`Coordinator::stopped`).
    pub stopped: StartFailedLookup,
    /// The state switches on their way to a new activation: a chain waits
    /// for those that may take part (at most [`chain::STARTUP_WAIT`]).
    pub switching: SwitchingLookup,
    /// Which of the switches a chain waited for ended failed: their
    /// `onError` applies.
    pub switch_failed: SwitchFailedLookup,
    /// Which of the switches a chain waited for came back (their start
    /// published an activation no stop ended since), maybe too late for it:
    /// past the wait, their `onError` applies (`Coordinator::switch_came_back`).
    pub switch_came_back: SwitchCameBackLookup,
    /// Codeg's own start of the enabled extensions (the installer's
    /// startup, which activates them): while it runs, a chain that begins
    /// meanwhile waits, at most [`chain::STARTUP_WAIT`], before it takes its
    /// participants — only while one of the extensions it starts that may
    /// take part in the hook has not shown up yet ([`chain::boot_waits`]).
    pub booting: watch::Receiver<Boot>,
    /// The "answer permissions automatically" switches.
    pub auto_answer: AutoAnswerLookup,
    /// Where per-extension failures and dropped fields are logged.
    pub logs: Arc<dyn LogSink>,
}

/// The hook chain. One per host.
pub struct HookChain {
    deps: HookChainDeps,
    /// The extensions that keep timing out ([`chain::Breakers`]).
    breakers: chain::Breakers,
}

impl HookChain {
    /// A chain over `deps`.
    pub fn new(deps: HookChainDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            breakers: chain::Breakers::default(),
        })
    }

    /// The chain's dependencies (for the per-hook modules).
    pub fn deps(&self) -> &HookChainDeps {
        &self.deps
    }

    /// Whether `instance`'s "answer permissions automatically" switch is on,
    /// regardless of the experimental switch.
    pub(crate) fn auto_answers(&self, instance: &InstanceId) -> bool {
        (self.deps.auto_answer.as_ref())(instance)
    }
}

#[async_trait]
impl ExtensionHooks for HookChain {
    fn enabled(&self) -> bool {
        self.deps.switch.is_on()
    }

    fn handles(&self, event: HookEvent) -> bool {
        if !self.enabled() {
            return false;
        }
        // While Codeg's start of the extensions runs, one it starts that may
        // take part has not shown up yet: the chain runs, waits for it and
        // finds out.
        let boot = self.deps.booting.borrow().clone();
        if chain::boot_waits(&self.deps, &boot, event) {
            return true;
        }
        // The switches are read before and after the snapshot (E2Efix5): one
        // noted when the request came, whose instance the snapshot then had
        // nothing of, is found even if it ended in between.
        let noted_before = (self.deps.switching.as_ref())();
        let (set, _starting) = chain::snapshot(&self.deps);
        let mut participants = chain::participants(&set, event, &self.deps.handlers);
        if event == HookEvent::PermissionRequest {
            // An instance whose "answer permissions automatically" switch is
            // off is not asked (see `permission::run`).
            participants.retain(|participant| self.auto_answers(participant.active.instance()));
        }
        // Likewise while an extension that may take part is between its old
        // and its new activation.
        !participants.is_empty()
            || !chain::missing_switches(&self.deps, event, &set).is_empty()
            || noted_before.iter().any(|switch| {
                set.get(&switch.instance).is_none()
                    && chain::switch_concerns(&self.deps, switch, event)
            })
    }

    fn auto_answer_permissions(&self, instance: &InstanceId) -> bool {
        self.enabled() && self.auto_answers(instance)
    }

    async fn session_open_before(&self, input: SessionOpenInput) -> SessionOpenHookResult {
        if !self.enabled() {
            return SessionOpenHookResult::default();
        }
        session::run(self, input).await
    }

    async fn prompt_before(&self, input: PromptBeforeInput) -> PromptHookResult {
        if !self.enabled() {
            return PromptHookResult::default();
        }
        prompt::run(self, input).await
    }

    async fn permission_request(&self, input: PermissionRequestInput) -> PermissionHookResult {
        if !self.enabled() {
            return PermissionHookResult::default();
        }
        permission::run(self, input).await
    }

    async fn host_tool_before(&self, input: HostToolBeforeInput) -> HostToolHookResult {
        if !self.enabled() {
            return HostToolHookResult::default();
        }
        host_tool::run(self, input).await
    }
}

#[cfg(test)]
mod tests {
    //! The chain's own tests, and the fixture the per-hook modules' tests
    //! share (`pub(super)` items: visible in `hooks` and its children).

    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::Duration;

    use codeg_extension::api::logging::LogLevel;
    use codeg_extension::cli_wire::LogSource;
    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::hooks::{
        ExtensionText, HookAction, HookDenial, HookFailure, HookTraceEntry, HostToolCall, Origin,
        PermissionOption, PermissionOptionKind, PermissionToolCall, PromptKind, SessionOpenReason,
        MAX_INSTRUCTION_BYTES,
    };
    use codeg_extension::manifest::{
        ContributionId, HookContribution, HookOnError, Manifest, McpAgents, McpCommand,
        McpServerContribution,
    };
    use codeg_extension::protocol::HOOK_RUN;
    use codeg_extension::runtime::{
        ActivationSpec, ActiveExtension, LifecycleError, MigrationRequest, RevokeOutcome,
        RevokeReason, RuntimeHandle, RuntimeState, StartOutcome, SwitchToken,
    };
    use codeg_extension::testing::{self, FakeActivationSource, FakeLifecycle, FakeRuntime};
    use codeg_extension::ExtError;
    use serde_json::{json, Map, Value};
    use tokio::time::Instant;

    use super::chain::{Participant, BREAKER_PAUSE, BREAKER_TIMEOUTS, CHAIN_BUDGET};
    use super::*;

    // -----------------------------------------------------------------------
    // Fixture (shared with the per-hook modules' tests)
    // -----------------------------------------------------------------------

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A `LogSink` that keeps every line.
    #[derive(Default)]
    pub(super) struct RecordingLogs {
        lines: Mutex<Vec<(InstanceId, LogLevel, LogSource, String)>>,
    }

    impl RecordingLogs {
        /// The messages logged for `instance`, all checked to be host
        /// warnings.
        pub(super) fn messages(&self, instance: &InstanceId) -> Vec<String> {
            lock(&self.lines)
                .iter()
                .filter(|(logged, ..)| logged == instance)
                .map(|(_, level, source, message)| {
                    assert_eq!(*level, LogLevel::Warn);
                    assert_eq!(*source, LogSource::Host);
                    message.clone()
                })
                .collect()
        }
    }

    impl LogSink for RecordingLogs {
        fn append(&self, instance: &InstanceId, level: LogLevel, source: LogSource, message: &str) {
            lock(&self.lines).push((instance.clone(), level, source, message.to_owned()));
        }
    }

    /// A `FakeLifecycle` whose `ensure_running` can be made to take a while
    /// (a resident process still starting).
    pub(super) struct SlowLifecycle {
        inner: Arc<FakeLifecycle>,
        delays: Mutex<HashMap<ActivationRef, Duration>>,
    }

    #[async_trait]
    impl ExtensionLifecycle for SlowLifecycle {
        async fn start(
            &self,
            spec: ActivationSpec,
            token: SwitchToken,
        ) -> Result<StartOutcome, LifecycleError> {
            self.inner.start(spec, token).await
        }

        async fn revoke_and_drain(
            &self,
            instance: &InstanceId,
            expected: ExpectedActivation,
            reason: RevokeReason,
        ) -> Result<RevokeOutcome, LifecycleError> {
            self.inner
                .revoke_and_drain(instance, expected, reason)
                .await
        }

        async fn run_migration(
            &self,
            spec: ActivationSpec,
            request: MigrationRequest,
            token: SwitchToken,
        ) -> Result<Map<String, Value>, LifecycleError> {
            self.inner.run_migration(spec, request, token).await
        }

        async fn ensure_running(
            &self,
            activation: &ActivationRef,
        ) -> Result<Arc<dyn RuntimeHandle>, LifecycleError> {
            let delay = lock(&self.delays).get(activation).copied();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            self.inner.ensure_running(activation).await
        }

        fn replace_settings(
            &self,
            activation: &ActivationRef,
            settings: codeg_extension::runtime::LaunchSettings,
        ) -> Result<codeg_extension::runtime::SettingsDelivery, LifecycleError> {
            self.inner.replace_settings(activation, settings)
        }

        fn runtime_state(&self, instance: &InstanceId) -> RuntimeState {
            self.inner.runtime_state(instance)
        }
    }

    /// A hook chain over doubles, with the switch on.
    pub(super) struct Fixture {
        pub(super) switch: ExtensionsSwitch,
        pub(super) gate: Arc<RevocationGate>,
        pub(super) source: Arc<FakeActivationSource>,
        pub(super) lifecycle: Arc<SlowLifecycle>,
        pub(super) logs: Arc<RecordingLogs>,
        handlers: Arc<Mutex<HashMap<ActivationRef, Handlers>>>,
        auto_answer_off: Arc<Mutex<BTreeSet<InstanceId>>>,
        starting: Arc<Mutex<Vec<Arc<ActiveExtension>>>>,
        failed_starts: Arc<Mutex<Vec<ActivationRef>>>,
        stopped: Arc<Mutex<Vec<ActivationRef>>>,
        switching: Arc<Mutex<Vec<SwitchInProgress>>>,
        failed_switches: Arc<Mutex<Vec<(InstanceId, u64)>>>,
        came_back: Arc<Mutex<Vec<(InstanceId, u64)>>>,
        last_switch: Mutex<u64>,
        booting: watch::Sender<Boot>,
        pub(super) chain: Arc<HookChain>,
    }

    impl Fixture {
        pub(super) fn new() -> Self {
            let switch = ExtensionsSwitch::new(true);
            let gate = Arc::new(RevocationGate::new());
            let source = FakeActivationSource::new();
            let lifecycle = Arc::new(SlowLifecycle {
                inner: FakeLifecycle::new(),
                delays: Mutex::default(),
            });
            let logs = Arc::new(RecordingLogs::default());
            let handlers: Arc<Mutex<HashMap<ActivationRef, Handlers>>> = Arc::default();
            let auto_answer_off: Arc<Mutex<BTreeSet<InstanceId>>> = Arc::default();
            let lookup_handlers = Arc::clone(&handlers);
            let lookup_off = Arc::clone(&auto_answer_off);
            let starting: Arc<Mutex<Vec<Arc<ActiveExtension>>>> = Arc::default();
            let lookup_starting = Arc::clone(&starting);
            let failed_starts: Arc<Mutex<Vec<ActivationRef>>> = Arc::default();
            let lookup_failed = Arc::clone(&failed_starts);
            let stopped: Arc<Mutex<Vec<ActivationRef>>> = Arc::default();
            let lookup_stopped = Arc::clone(&stopped);
            let switching: Arc<Mutex<Vec<SwitchInProgress>>> = Arc::default();
            let lookup_switching = Arc::clone(&switching);
            let failed_switches: Arc<Mutex<Vec<(InstanceId, u64)>>> = Arc::default();
            let lookup_failed_switches = Arc::clone(&failed_switches);
            let came_back: Arc<Mutex<Vec<(InstanceId, u64)>>> = Arc::default();
            let lookup_came_back = Arc::clone(&came_back);
            let (booting, booting_now) = watch::channel(Boot::Done);
            let chain = HookChain::new(HookChainDeps {
                switch: switch.clone(),
                gate: Arc::clone(&gate),
                activations: source.clone(),
                lifecycle: lifecycle.clone(),
                handlers: Arc::new(move |activation: &ActivationRef| -> Option<Handlers> {
                    lock(&lookup_handlers).get(activation).cloned()
                }),
                starting: Arc::new(move || lock(&lookup_starting).clone()),
                start_failed: Arc::new(move |activation: &ActivationRef| -> bool {
                    lock(&lookup_failed).contains(activation)
                }),
                stopped: Arc::new(move |activation: &ActivationRef| -> bool {
                    lock(&lookup_stopped).contains(activation)
                }),
                switching: Arc::new(move || lock(&lookup_switching).clone()),
                switch_failed: Arc::new(move |instance: &InstanceId, serial: u64| -> bool {
                    lock(&lookup_failed_switches)
                        .iter()
                        .any(|(failed, at)| failed == instance && *at == serial)
                }),
                switch_came_back: Arc::new(
                    move |instance: &InstanceId, serial: u64, _after: u64| -> bool {
                        lock(&lookup_came_back)
                            .iter()
                            .any(|(back, at)| back == instance && *at == serial)
                    },
                ),
                booting: booting_now,
                auto_answer: Arc::new(move |instance: &InstanceId| -> bool {
                    !lock(&lookup_off).contains(instance)
                }),
                logs: logs.clone(),
            });
            Self {
                switch,
                gate,
                source,
                lifecycle,
                logs,
                handlers,
                auto_answer_off,
                starting,
                failed_starts,
                stopped,
                switching,
                failed_switches,
                came_back,
                last_switch: Mutex::new(0),
                booting,
                chain,
            }
        }

        /// Lists `active` as a resident start in progress (not published:
        /// not in the activation source) and returns its activation.
        pub(super) fn add_starting(&self, active: ActiveExtension) -> ActivationRef {
            let activation = active.activation.clone();
            lock(&self.starting).push(Arc::new(active));
            activation
        }

        /// The start of `activation` ended: it is no longer listed, and
        /// published (in the source and the gate) when `published`, else
        /// recorded as failed.
        pub(super) fn finish_starting(&self, activation: &ActivationRef, published: bool) {
            let active = {
                let mut starting = lock(&self.starting);
                let index = starting
                    .iter()
                    .position(|active| active.activation == *activation)
                    .expect("listed as starting");
                starting.remove(index)
            };
            if published {
                assert!(self
                    .gate
                    .publish(activation.clone(), || Ok::<(), ()>(()))
                    .is_ok());
                self.source.activate((*active).clone());
            } else {
                lock(&self.failed_starts).push(activation.clone());
            }
        }

        /// The start of `activation` was given up because a stop took its
        /// switch over: no longer listed, recorded as stopped.
        pub(super) fn stop_starting(&self, activation: &ActivationRef) {
            lock(&self.starting).retain(|active| active.activation != *activation);
            lock(&self.stopped).push(activation.clone());
        }

        /// Notes a state switch of `instance` on its way to a new activation,
        /// with `stand_in` (the activation current when it began, already
        /// revoked here: not in the gate) standing in; returns its serial.
        /// Like the coordinator's, the note stays until [`Self::end_switch`],
        /// whether or not a start of the instance is listed meanwhile.
        pub(super) fn begin_switch(
            &self,
            instance: &InstanceId,
            stand_in: Option<ActiveExtension>,
        ) -> u64 {
            let serial = {
                let mut last = lock(&self.last_switch);
                *last += 1;
                *last
            };
            lock(&self.switching).push(SwitchInProgress {
                instance: instance.clone(),
                serial,
                stand_in: stand_in.map(Arc::new),
            });
            serial
        }

        /// Ends the switch `serial` of `instance`; `failed` records it as
        /// failed.
        pub(super) fn end_switch(&self, instance: &InstanceId, serial: u64, failed: bool) {
            lock(&self.switching)
                .retain(|switch| switch.instance != *instance || switch.serial != serial);
            if failed {
                lock(&self.failed_switches).push((instance.clone(), serial));
            }
        }

        /// The switch `serial` of `instance` published its start after any
        /// snapshot a chain took (as the coordinator records it).
        pub(super) fn switch_came_back(&self, instance: &InstanceId, serial: u64) {
            lock(&self.came_back).push((instance.clone(), serial));
        }

        /// Whether Codeg's own start of the extensions runs (what it starts
        /// not known yet).
        pub(super) fn set_booting(&self, on: bool) {
            self.booting
                .send_replace(if on { Boot::Running(None) } else { Boot::Done });
        }

        /// Codeg's own start of the extensions runs, about to start `plan`:
        /// each instance with the capabilities granted to it and whether it
        /// declares MCP servers or model tools.
        pub(super) fn set_boot_plan(&self, plan: &[(&str, &[Capability], bool)]) {
            let plan: BootPlan = plan
                .iter()
                .map(|(id, granted, joins_sessions)| {
                    (
                        testing::instance(id),
                        PlannedStart {
                            granted: granted.iter().copied().collect(),
                            joins_sessions: *joins_sessions,
                        },
                    )
                })
                .collect();
            self.booting
                .send_replace(Boot::Running(Some(Arc::new(plan))));
        }

        /// Publishes `active` in the activation source (replacing its
        /// instance's entry) and returns its activation.
        pub(super) fn add(&self, active: ActiveExtension) -> ActivationRef {
            let activation = active.activation.clone();
            self.source.activate(active);
            activation
        }

        /// The runtime `ensure_running(activation)` hands out; program it
        /// before running a chain.
        pub(super) fn runtime(&self, activation: &ActivationRef) -> Arc<FakeRuntime> {
            self.lifecycle.inner.runtime_for(activation)
        }

        /// What `activation`'s process registered in its handshake.
        pub(super) fn register(&self, activation: &ActivationRef, hooks: Vec<HookEvent>) {
            lock(&self.handlers).insert(
                activation.clone(),
                Handlers {
                    hooks,
                    ..Handlers::default()
                },
            );
        }

        /// Moves `instance`'s "answer permissions automatically" switch.
        pub(super) fn set_auto_answer(&self, instance: &InstanceId, on: bool) {
            let mut off = lock(&self.auto_answer_off);
            if on {
                off.remove(instance);
            } else {
                off.insert(instance.clone());
            }
        }

        /// Makes `ensure_running(activation)` take `delay`.
        pub(super) fn delay_start(&self, activation: &ActivationRef, delay: Duration) {
            lock(&self.lifecycle.delays).insert(activation.clone(), delay);
        }
    }

    /// A declaration of `event` with `onError: pass` and the default time.
    pub(super) fn hook(event: HookEvent) -> HookContribution {
        HookContribution {
            event,
            on_error: HookOnError::Pass,
            timeout_ms: None,
        }
    }

    /// A declaration of `event` with `onError: deny`.
    pub(super) fn denying(event: HookEvent) -> HookContribution {
        HookContribution {
            on_error: HookOnError::Deny,
            ..hook(event)
        }
    }

    /// An MCP server declaration.
    pub(super) fn mcp_server(id: &str, agents: McpAgents) -> McpServerContribution {
        McpServerContribution {
            id: ContributionId::new(id).expect("valid server id"),
            command: McpCommand::Node,
            args: vec!["mcp/server.js".to_owned()],
            env: BTreeMap::new(),
            agents,
        }
    }

    /// `instance_id` (activation `a1`) declaring `hooks` (each granted its
    /// capability) and `mcp`.
    pub(super) fn extension(
        instance_id: &str,
        hooks: Vec<HookContribution>,
        mcp: Vec<McpServerContribution>,
    ) -> ActiveExtension {
        let activation = testing::activation(instance_id, "a1");
        let mut manifest: Manifest =
            (*testing::minimal_manifest(activation.instance.extension_id().as_str())).clone();
        let granted: BTreeSet<_> = hooks
            .iter()
            .map(|hook| hook.event.required_capability())
            .collect();
        manifest.contributes.hooks = hooks;
        manifest.contributes.mcp = mcp;
        let mut active = testing::active_extension(activation, Arc::new(manifest));
        active.granted = granted;
        active
    }

    /// `active` taking part in `event` (its declaration, or a default one).
    pub(super) fn participant(active: ActiveExtension, event: HookEvent) -> Participant {
        let declared = active
            .manifest
            .contributes
            .hooks
            .iter()
            .find(|declared| declared.event == event)
            .cloned()
            .unwrap_or_else(|| hook(event));
        Participant {
            active: Arc::new(active),
            hook: declared,
        }
    }

    /// The actions of a trace, in order.
    pub(super) fn actions(trace: &[HookTraceEntry]) -> Vec<HookAction> {
        trace.iter().map(|entry| entry.action.clone()).collect()
    }

    pub(super) fn session_input(agent: &str) -> SessionOpenInput {
        SessionOpenInput {
            agent: agent.to_owned(),
            folder_id: None,
            conversation_id: None,
            working_dir: Some("/repo".to_owned()),
            reason: SessionOpenReason::New,
            origin: Origin::User,
        }
    }

    pub(super) fn prompt_input(text: &str) -> PromptBeforeInput {
        PromptBeforeInput {
            conversation_id: Some("7".to_owned()),
            folder_id: None,
            agent: "codex".to_owned(),
            kind: PromptKind::Prompt,
            origin: Origin::User,
            text: text.to_owned(),
            attachments: Vec::new(),
        }
    }

    pub(super) fn option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
        PermissionOption {
            option_id: id.to_owned(),
            name: id.to_owned(),
            kind,
        }
    }

    pub(super) fn permission_input(options: Vec<PermissionOption>) -> PermissionRequestInput {
        PermissionRequestInput {
            conversation_id: Some("7".to_owned()),
            folder_id: None,
            agent: "codex".to_owned(),
            request_id: "r1".to_owned(),
            tool_call: PermissionToolCall {
                kind: Some("execute".to_owned()),
                title: Some("rm -rf build".to_owned()),
                raw_input: Some(json!({ "command": "rm -rf build" })),
                ..PermissionToolCall::default()
            },
            options,
        }
    }

    pub(super) fn host_tool_input() -> HostToolBeforeInput {
        HostToolBeforeInput {
            conversation_id: Some("7".to_owned()),
            folder_id: None,
            agent: "codex".to_owned(),
            tool: HostToolCall::WriteFile {
                path: "/repo/a.txt".to_owned(),
            },
        }
    }

    fn prompt_ext(id: &str) -> ActiveExtension {
        extension(id, vec![hook(HookEvent::PromptBefore)], Vec::new())
    }

    // -----------------------------------------------------------------------
    // Tests
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn hooks_switch_off_is_disabled_and_neutral() {
        let fx = Fixture::new();
        let every_hook: Vec<HookContribution> = HookEvent::ALL.iter().copied().map(hook).collect();
        let activation = fx.add(extension(
            "acme.a",
            every_hook,
            vec![mcp_server("sentry", McpAgents::All)],
        ));
        fx.register(&activation, HookEvent::ALL.to_vec());
        let runtime = fx.runtime(&activation);
        assert!(fx.chain.enabled());
        assert!(fx.chain.handles(HookEvent::PromptBefore));

        fx.switch.set(false);
        assert!(!fx.chain.enabled());
        for event in HookEvent::ALL.iter().copied() {
            assert!(!fx.chain.handles(event));
        }
        assert!(!fx.chain.auto_answer_permissions(&activation.instance));
        assert_eq!(
            fx.chain.session_open_before(session_input("codex")).await,
            SessionOpenHookResult::default()
        );
        assert_eq!(
            fx.chain.prompt_before(prompt_input("hi")).await,
            PromptHookResult::default()
        );
        assert_eq!(
            fx.chain
                .permission_request(permission_input(vec![option(
                    "ok",
                    PermissionOptionKind::AllowOnce
                )]))
                .await,
            PermissionHookResult::default()
        );
        assert_eq!(
            fx.chain.host_tool_before(host_tool_input()).await,
            HostToolHookResult::default()
        );
        assert!(runtime.requests().is_empty());
    }

    #[tokio::test]
    async fn hooks_handles_only_with_declared_granted_and_registered_hook() {
        let fx = Fixture::new();
        assert!(!fx.chain.handles(HookEvent::PromptBefore));

        // Declared, but the capability was not granted.
        let mut ungranted = prompt_ext("acme.a");
        ungranted.granted.clear();
        let activation = fx.add(ungranted);
        assert!(!fx.chain.handles(HookEvent::PromptBefore));

        // Granted; its process has not run yet, so it takes part.
        fx.add(prompt_ext("acme.a"));
        assert!(fx.chain.handles(HookEvent::PromptBefore));
        assert!(!fx.chain.handles(HookEvent::PermissionRequest));

        // Its handshake registered another hook only.
        fx.register(&activation, vec![HookEvent::PermissionRequest]);
        assert!(!fx.chain.handles(HookEvent::PromptBefore));

        fx.register(&activation, vec![HookEvent::PromptBefore]);
        assert!(fx.chain.handles(HookEvent::PromptBefore));
    }

    #[tokio::test]
    async fn hooks_auto_answer_permissions_reads_the_table() {
        let fx = Fixture::new();
        let activation = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::PermissionRequest)],
            Vec::new(),
        ));
        let instance = activation.instance.clone();
        assert!(fx.chain.auto_answer_permissions(&instance));
        assert!(fx.chain.handles(HookEvent::PermissionRequest));

        fx.set_auto_answer(&instance, false);
        assert!(!fx.chain.auto_answer_permissions(&instance));
        // Nobody else would answer: the request need not wait for extensions.
        assert!(!fx.chain.handles(HookEvent::PermissionRequest));

        fx.set_auto_answer(&instance, true);
        assert!(fx.chain.auto_answer_permissions(&instance));

        fx.switch.set(false);
        assert!(!fx.chain.auto_answer_permissions(&instance));
    }

    #[tokio::test]
    async fn hooks_chain_runs_in_extension_id_order_installed_before_dev() {
        let fx = Fixture::new();
        for id in ["acme.b", "acme.a", "dev:acme.a"] {
            let activation = fx.add(prompt_ext(id));
            let suffix = id.to_owned();
            fx.runtime(&activation)
                .reply_with(HOOK_RUN, move |params: &Value| {
                    let text = params["payload"]["text"].as_str().unwrap_or_default();
                    Ok(json!({ "replace": format!("{text} {suffix}") }))
                });
        }

        let result = fx.chain.prompt_before(prompt_input("hi")).await;

        assert_eq!(
            result.replace_text.as_deref(),
            Some("hi acme.a dev:acme.a acme.b")
        );
        let order: Vec<String> = result
            .trace
            .iter()
            .map(|entry| entry.instance.to_string())
            .collect();
        assert_eq!(order, ["acme.a", "dev:acme.a", "acme.b"]);
    }

    #[tokio::test]
    async fn hooks_first_deny_stops_the_chain() {
        let fx = Fixture::new();
        let a = fx.add(prompt_ext("acme.a"));
        let b = fx.add(prompt_ext("acme.b"));
        fx.runtime(&a)
            .reply(HOOK_RUN, json!({ "deny": { "reason": "secrets" } }));
        let b_runtime = fx.runtime(&b);

        let result = fx.chain.prompt_before(prompt_input("hi")).await;

        assert_eq!(
            result.deny,
            Some(HookDenial {
                instance: a.instance.clone(),
                reason: "secrets".to_owned(),
            })
        );
        assert!(b_runtime.requests().is_empty());
        assert_eq!(
            actions(&result.trace),
            [HookAction::Denied {
                reason: "secrets".to_owned()
            }]
        );
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![a]);
    }

    #[tokio::test]
    async fn hooks_on_error_pass_goes_on_and_deny_denies() {
        // onError: pass.
        let fx = Fixture::new();
        let a = fx.add(prompt_ext("acme.a"));
        let b = fx.add(prompt_ext("acme.b"));
        fx.runtime(&a).fail(HOOK_RUN, ExtError::internal("boom"));
        fx.runtime(&b)
            .reply(HOOK_RUN, json!({ "replace": "from b" }));

        let result = fx.chain.prompt_before(prompt_input("hi")).await;

        assert_eq!(result.replace_text.as_deref(), Some("from b"));
        assert_eq!(result.deny, None);
        assert!(matches!(
            &result.trace[0].action,
            HookAction::Failed {
                failure: HookFailure::Error,
                denied: false,
                ..
            }
        ));
        assert_eq!(result.trace[1].action, HookAction::Rewrote);
        let logged = fx.logs.messages(&a.instance);
        assert_eq!(logged.len(), 1);
        assert!(logged[0].contains("boom"), "{logged:?}");

        // onError: deny.
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        let b = fx.add(prompt_ext("acme.b"));
        fx.runtime(&a).fail(HOOK_RUN, ExtError::internal("boom"));
        let b_runtime = fx.runtime(&b);

        let result = fx.chain.prompt_before(prompt_input("hi")).await;

        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&a.instance)
        );
        assert!(result.replace_text.is_none());
        assert!(b_runtime.requests().is_empty());
        assert!(matches!(
            &result.trace[0].action,
            HookAction::Failed {
                failure: HookFailure::Error,
                denied: true,
                ..
            }
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_per_hook_timeout_and_chain_budget() {
        let fx = Fixture::new();
        let mut runtimes = Vec::new();
        for id in ["acme.a", "acme.b", "acme.c", "acme.d", "acme.e"] {
            let declared = HookContribution {
                timeout_ms: Some(3000),
                ..hook(HookEvent::PromptBefore)
            };
            let activation = fx.add(extension(id, vec![declared], Vec::new()));
            let runtime = fx.runtime(&activation);
            runtime.hold(HOOK_RUN);
            runtimes.push(runtime);
        }

        let started = Instant::now();
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        let elapsed = started.elapsed();

        // 3 s + 3 s + 3 s, then the fourth gets the remaining 1 s; the fifth
        // is not asked at all.
        assert!(elapsed >= CHAIN_BUDGET, "{elapsed:?}");
        assert!(
            elapsed < CHAIN_BUDGET + Duration::from_millis(100),
            "{elapsed:?}"
        );
        assert_eq!(result.trace.len(), 5);
        for entry in &result.trace {
            assert!(
                matches!(
                    &entry.action,
                    HookAction::Failed {
                        failure: HookFailure::Timeout,
                        denied: false,
                        ..
                    }
                ),
                "{entry:?}"
            );
        }
        for runtime in &runtimes[..4] {
            assert_eq!(runtime.requests_for(HOOK_RUN).len(), 1);
        }
        assert!(runtimes[4].requests().is_empty());
        assert_eq!(result.deps.len(), 5);
        assert!(result.is_unchanged());
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_waits_at_most_five_seconds_for_a_starting_resident_process() {
        let fx = Fixture::new();
        let a = fx.add(prompt_ext("acme.a"));
        let b = fx.add(prompt_ext("acme.b"));
        fx.delay_start(&a, Duration::from_secs(6));
        let a_runtime = fx.runtime(&a);
        fx.runtime(&b)
            .reply(HOOK_RUN, json!({ "replace": "from b" }));

        let started = Instant::now();
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        let elapsed = started.elapsed();

        assert!(elapsed >= Duration::from_secs(5), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(5100), "{elapsed:?}");
        assert!(matches!(
            &result.trace[0].action,
            HookAction::Failed {
                failure: HookFailure::NotRunning,
                denied: false,
                ..
            }
        ));
        assert!(a_runtime.requests().is_empty());
        assert_eq!(result.replace_text.as_deref(), Some("from b"));

        // With onError: deny the same wait denies.
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        fx.delay_start(&a, Duration::from_secs(6));
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&a.instance)
        );
    }

    #[tokio::test]
    async fn hooks_result_deps_are_every_participant_activation() {
        let fx = Fixture::new();
        let b = fx.add(prompt_ext("acme.b"));
        let a = fx.add(prompt_ext("acme.a"));
        fx.runtime(&a)
            .reply(HOOK_RUN, json!({ "replace": "from a" }));
        // acme.b answers null: no change.

        let result = fx.chain.prompt_before(prompt_input("hi")).await;

        assert_eq!(
            result.deps.iter().cloned().collect::<Vec<_>>(),
            vec![a.clone(), b]
        );
        assert_eq!(actions(&result.trace), [HookAction::Rewrote]);
        assert_eq!(result.trace[0].instance, a.instance);
    }

    #[tokio::test]
    async fn hooks_invalid_result_is_a_failure_and_dropped_fields_are_traced() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![
                hook(HookEvent::PromptBefore),
                hook(HookEvent::SessionOpenBefore),
            ],
            Vec::new(),
        ));
        let runtime = fx.runtime(&a);

        runtime.reply(HOOK_RUN, json!({ "replace": 5 }));
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        assert!(result.is_unchanged());
        assert!(matches!(
            &result.trace[0].action,
            HookAction::Failed {
                failure: HookFailure::InvalidResult,
                denied: false,
                ..
            }
        ));

        runtime.reply(
            HOOK_RUN,
            json!({ "instructions": ["x".repeat(MAX_INSTRUCTION_BYTES + 1), "short"] }),
        );
        let result = fx.chain.session_open_before(session_input("codex")).await;
        assert_eq!(
            result.instructions,
            vec![ExtensionText {
                instance: a.instance.clone(),
                text: "short".to_owned(),
            }]
        );
        assert_eq!(
            actions(&result.trace),
            [
                HookAction::ChangedLaunch,
                HookAction::Dropped {
                    fields: vec!["instructions[0]".to_owned()],
                },
            ]
        );
        let logged = fx.logs.messages(&a.instance);
        assert!(
            logged.iter().any(|line| line.contains("instructions[0]")),
            "{logged:?}"
        );
    }

    #[tokio::test]
    async fn hooks_never_commit_and_never_hold_a_lock_across_the_chain() {
        let fx = Fixture::new();
        let a = fx.add(prompt_ext("acme.a"));
        assert!(fx.gate.publish(a.clone(), || Ok::<(), ()>(())).is_ok());
        let runtime = fx.runtime(&a);
        runtime.hold(HOOK_RUN);

        let chain = Arc::clone(&fx.chain);
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        let mut spins = 0;
        while runtime.requests_for(HOOK_RUN).is_empty() {
            spins += 1;
            assert!(spins < 10_000, "the chain never sent hook/run");
            tokio::task::yield_now().await;
        }

        // The handler is running. The chain registered nothing in the gate
        // and holds none of its locks: the revocation goes through at once.
        assert_eq!(fx.gate.in_flight(&a), 0);
        let report = tokio::time::timeout(
            Duration::from_secs(5),
            fx.gate
                .revoke_and_drain(&a.instance, &ExpectedActivation::Current),
        )
        .await
        .expect("the revocation waited for the chain")
        .expect("revoke");
        assert_eq!(report.revoked, Some(a.clone()));
        assert_eq!(report.drained, 0);

        for held in runtime.take_held() {
            held.completer.complete(Ok(json!({ "replace": "late" })));
        }
        let result = running.await.expect("the chain task");

        // The result is only proposed: it still names the revoked activation,
        // and the seam's commit will refuse it.
        assert_eq!(result.replace_text.as_deref(), Some("late"));
        assert!(result.deps.contains(&a));
        assert!(!fx.gate.is_valid(&a));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_take_in_a_resident_start_in_progress_and_wait_for_it() {
        let fx = Fixture::new();
        // Handshaking, not published: only the coordinator's list has it.
        let b = fx.add_starting(extension(
            "acme.b",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        assert!(fx.chain.handles(HookEvent::PromptBefore));
        assert!(!fx.chain.handles(HookEvent::PermissionRequest));
        fx.delay_start(&b, Duration::from_secs(2));
        fx.runtime(&b)
            .reply(HOOK_RUN, json!({ "deny": { "reason": "blocked" } }));

        let started = Instant::now();
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        let elapsed = started.elapsed();

        assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(2100), "{elapsed:?}");
        assert_eq!(
            result.deny,
            Some(HookDenial {
                instance: b.instance.clone(),
                reason: "blocked".to_owned(),
            })
        );
        // It answered once its start was through: a dependency like any.
        assert!(result.deps.contains(&b));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_resident_start_not_done_in_five_seconds_counts_by_on_error() {
        let fx = Fixture::new();
        let a = fx.add_starting(extension(
            "acme.a",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        fx.delay_start(&a, Duration::from_secs(9));

        let started = Instant::now();
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        let elapsed = started.elapsed();

        assert!(elapsed >= Duration::from_secs(5), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(5100), "{elapsed:?}");
        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&a.instance)
        );
        assert!(matches!(
            &result.trace[0].action,
            HookAction::Failed {
                failure: HookFailure::NotRunning,
                denied: true,
                ..
            }
        ));
        assert!(fx.runtime(&a).requests().is_empty());
        // Never published: the result does not hinge on it.
        assert!(!result.deps.contains(&a));

        // With onError: pass the chain goes on after the wait.
        let fx = Fixture::new();
        let a = fx.add_starting(prompt_ext("acme.a"));
        fx.delay_start(&a, Duration::from_secs(9));
        let b = fx.add(prompt_ext("acme.b"));
        fx.runtime(&b)
            .reply(HOOK_RUN, json!({ "replace": "from b" }));
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        assert_eq!(result.replace_text.as_deref(), Some("from b"));
        assert!(result.deny.is_none());
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![b]);
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_a_start_that_ran_and_then_failed_stays_a_dependency() {
        let fx = Fixture::new();
        let a = fx.add_starting(extension(
            "acme.a",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        // Its process came up (so it was published), then the hook timed
        // out; the gate here no longer has it, as after a revocation.
        fx.runtime(&a).hold(HOOK_RUN);

        let result = fx.chain.prompt_before(prompt_input("hi")).await;

        assert!(matches!(
            &result.trace[0].action,
            HookAction::Failed {
                failure: HookFailure::Timeout,
                denied: true,
                ..
            }
        ));
        // Its denial stays tied to it: the seam's commit refuses a result
        // whose activation was revoked.
        assert!(result.deny.is_some());
        assert!(result.deps.contains(&a));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_a_start_left_no_budget_is_no_dependency() {
        let fx = Fixture::new();
        // Spends the whole chain budget.
        let a = fx.add(extension(
            "acme.a",
            vec![HookContribution {
                timeout_ms: Some(10_000),
                ..hook(HookEvent::PromptBefore)
            }],
            Vec::new(),
        ));
        fx.runtime(&a).hold(HOOK_RUN);
        // Still starting, never published: its turn comes with no time left.
        let b = fx.add_starting(extension(
            "acme.b",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));

        let result = fx.chain.prompt_before(prompt_input("hi")).await;

        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&b.instance)
        );
        assert!(result.deps.contains(&a));
        // It never got a process: the denial must not hinge on it.
        assert!(!result.deps.contains(&b));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_session_servers_of_a_start_in_progress_only_once_published() {
        let declares = || {
            extension(
                "acme.a",
                vec![hook(HookEvent::SessionOpenBefore)],
                vec![mcp_server("sentry", McpAgents::All)],
            )
        };

        // Still starting when the chain ends: its servers are left out and
        // the result does not depend on it.
        let fx = Fixture::new();
        let a = fx.add_starting(declares());
        fx.delay_start(&a, Duration::from_secs(9));
        let result = fx.chain.session_open_before(session_input("codex")).await;
        assert!(result.mcp.is_empty(), "{:?}", result.mcp);
        assert!(!result.deps.contains(&a));

        // Published within the wait: its servers are in.
        let fx = Fixture::new();
        let a = fx.add_starting(declares());
        fx.delay_start(&a, Duration::from_secs(1));
        let chain = Arc::clone(&fx.chain);
        let running =
            tokio::spawn(async move { chain.session_open_before(session_input("codex")).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        fx.finish_starting(&a, true);
        let result = running.await.expect("the chain task");
        assert_eq!(result.mcp.len(), 1, "{:?}", result.mcp);
        assert_eq!(result.mcp[0].activation, a);
        assert!(result.deps.contains(&a));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_a_start_that_fails_while_codeg_starts_counts_by_on_error() {
        let fx = Fixture::new();
        fx.set_booting(true);
        let b = fx.add_starting(extension(
            "acme.b",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        // Its start will have failed: never published, no process.
        fx.lifecycle.inner.fail_ensure_running(
            b.clone(),
            LifecycleError::NotActive {
                activation: b.clone(),
            },
        );

        let chain = Arc::clone(&fx.chain);
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        // The handshake fails while the chain waits for Codeg's start: the
        // coordinator no longer lists it.
        fx.finish_starting(&b, false);
        tokio::time::sleep(Duration::from_millis(500)).await;
        fx.set_booting(false);
        let result = running.await.expect("the chain task");

        // The chain began while it was starting: its `onError: deny` holds,
        // without depending on an activation that never existed.
        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&b.instance)
        );
        assert!(!result.deps.contains(&b));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_a_start_published_then_withdrawn_while_codeg_starts_takes_no_part() {
        let fx = Fixture::new();
        fx.set_booting(true);
        let b = fx.add_starting(extension(
            "acme.b",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        fx.lifecycle.inner.fail_ensure_running(
            b.clone(),
            LifecycleError::NotActive {
                activation: b.clone(),
            },
        );

        let chain = Arc::clone(&fx.chain);
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        // It published, then was disabled, while the chain waited.
        fx.finish_starting(&b, true);
        drop(
            fx.gate
                .revoke(&b.instance, &ExpectedActivation::Current)
                .expect("revoked"),
        );
        fx.source.deactivate(&b.instance);
        tokio::time::sleep(Duration::from_millis(500)).await;
        fx.set_booting(false);
        let result = running.await.expect("the chain task");

        // A revoked extension decides nothing.
        assert!(result.deny.is_none(), "{:?}", result.deny);
        assert!(!result.deps.contains(&b));
        assert!(result.trace.is_empty(), "{:?}", result.trace);
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_wait_for_codeg_start_of_the_extensions() {
        let fx = Fixture::new();
        fx.set_booting(true);
        // Nobody takes part yet, but who will is not known.
        assert!(fx.chain.handles(HookEvent::PermissionRequest));

        let chain = Arc::clone(&fx.chain);
        let started = Instant::now();
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        // The startup activates an extension, then ends.
        let a = fx.add(prompt_ext("acme.a"));
        fx.runtime(&a)
            .reply(HOOK_RUN, json!({ "replace": "from a" }));
        fx.set_booting(false);
        let result = running.await.expect("the chain task");
        let elapsed = started.elapsed();
        assert_eq!(result.replace_text.as_deref(), Some("from a"));
        assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");

        // A startup that does not end is waited for at most five seconds.
        fx.set_booting(true);
        let started = Instant::now();
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_secs(5), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(5100), "{elapsed:?}");
        assert_eq!(result.replace_text.as_deref(), Some("from a"));

        fx.set_booting(false);
        assert!(!fx.chain.handles(HookEvent::PermissionRequest));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_codeg_start_is_waited_for_only_by_hooks_what_it_starts_may_take_part_in() {
        let fx = Fixture::new();
        // Codeg's start is about to start acme.a, granted the prompt hook
        // only.
        fx.set_boot_plan(&[("acme.a", &[Capability::HooksPrompt], false)]);

        // Nothing it starts may take part in permissions: no wait at all.
        assert!(!fx.chain.handles(HookEvent::PermissionRequest));
        let started = Instant::now();
        let result = fx
            .chain
            .permission_request(permission_input(vec![option(
                "ok",
                PermissionOptionKind::AllowOnce,
            )]))
            .await;
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(result.trace.is_empty(), "{:?}", result.trace);

        // The prompt hook waits for acme.a, until it shows up rather than
        // until Codeg's start is through.
        assert!(fx.chain.handles(HookEvent::PromptBefore));
        let chain = Arc::clone(&fx.chain);
        let started = Instant::now();
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        let a = fx.add(prompt_ext("acme.a"));
        fx.runtime(&a)
            .reply(HOOK_RUN, json!({ "replace": "from a" }));
        let result = running.await.expect("the chain task");
        let elapsed = started.elapsed();
        assert_eq!(result.replace_text.as_deref(), Some("from a"));
        assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(1100), "{elapsed:?}");

        // Nothing to start at all (the switch on, no extension installed):
        // no hook waits.
        fx.source.clear();
        fx.set_boot_plan(&[]);
        for event in HookEvent::ALL.iter().copied() {
            assert!(!fx.chain.handles(event), "{event:?}");
        }
        let started = Instant::now();
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(result.trace.is_empty(), "{:?}", result.trace);
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_codeg_start_of_an_mcp_only_extension_is_waited_for_by_session_launches() {
        let fx = Fixture::new();
        // Codeg's start is about to start acme.m, which declares an MCP
        // server and holds no hook capability.
        fx.set_boot_plan(&[("acme.m", &[], true)]);
        assert!(fx.chain.handles(HookEvent::SessionOpenBefore));
        assert!(!fx.chain.handles(HookEvent::PromptBefore));

        let started_m = extension(
            "acme.m",
            Vec::new(),
            vec![mcp_server("srv", McpAgents::All)],
        );
        let instance = started_m.activation.instance.clone();
        let chain = Arc::clone(&fx.chain);
        let started = Instant::now();
        let running =
            tokio::spawn(async move { chain.session_open_before(session_input("codex")).await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!running.is_finished());
        // The startup notes its switch, with what is coming (as
        // `transition::activate` does): the switch wait does not wait for
        // one without a session hook, Codeg's start still does.
        let serial = fx.begin_switch(&instance, Some(started_m.clone()));
        assert!(fx.chain.handles(HookEvent::SessionOpenBefore));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!running.is_finished());
        // Its start begins (its process still initializing): not published
        // yet, so its server could not be injected; still waited for.
        let m = fx.add_starting(started_m.clone());
        assert!(fx.chain.handles(HookEvent::SessionOpenBefore));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!running.is_finished());
        // Current in the gate, not yet on the board the launch reads: still
        // waited for.
        assert!(fx.gate.publish(m.clone(), || Ok::<(), ()>(())).is_ok());
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!running.is_finished());
        fx.add(started_m);
        let result = running.await.expect("the chain task");
        let elapsed = started.elapsed();
        fx.end_switch(&instance, serial, false);
        assert!(elapsed >= Duration::from_millis(2500), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(2600), "{elapsed:?}");
        // Its server is in the launch.
        assert_eq!(result.mcp.len(), 1, "{:?}", result.mcp);
        assert_eq!(result.mcp[0].activation, m);
        assert_eq!(result.mcp[0].server_id, "srv");

        // Without MCP servers or tools it is not waited for.
        let fx = Fixture::new();
        fx.set_boot_plan(&[("acme.m", &[], false)]);
        assert!(!fx.chain.handles(HookEvent::SessionOpenBefore));
        let started = Instant::now();
        let result = fx.chain.session_open_before(session_input("codex")).await;
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(result.mcp.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_an_extension_that_keeps_timing_out_is_paused_for_a_while() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        let runtime = fx.runtime(&a);
        runtime.hold(HOOK_RUN);
        let timed_out = |result: &PromptHookResult| {
            matches!(
                &result.trace[0].action,
                HookAction::Failed {
                    failure: HookFailure::Timeout,
                    denied: true,
                    ..
                }
            )
        };
        for _ in 0..BREAKER_TIMEOUTS {
            let result = fx.chain.prompt_before(prompt_input("hi")).await;
            assert!(timed_out(&result), "{:?}", result.trace);
        }
        assert_eq!(
            runtime.requests_for(HOOK_RUN).len(),
            BREAKER_TIMEOUTS as usize
        );
        // One line per failure, and one saying it is paused.
        let logged = fx.logs.messages(&a.instance);
        assert_eq!(logged.len(), BREAKER_TIMEOUTS as usize + 1, "{logged:?}");
        assert!(
            logged[logged.len() - 1].contains("not asked for 60 s"),
            "{logged:?}"
        );

        // Paused: not asked, it fails at once by its `onError` (deny), and
        // nothing more is logged.
        let started = Instant::now();
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(timed_out(&result), "{:?}", result.trace);
        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&a.instance)
        );
        assert_eq!(
            runtime.requests_for(HOOK_RUN).len(),
            BREAKER_TIMEOUTS as usize
        );
        assert_eq!(fx.logs.messages(&a.instance).len(), logged.len());

        // After the pause it is asked again; one more timeout pauses it
        // again.
        tokio::time::advance(BREAKER_PAUSE).await;
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        assert!(timed_out(&result), "{:?}", result.trace);
        assert_eq!(
            runtime.requests_for(HOOK_RUN).len(),
            BREAKER_TIMEOUTS as usize + 1
        );
        let started = Instant::now();
        fx.chain.prompt_before(prompt_input("hi")).await;
        assert_eq!(started.elapsed(), Duration::ZERO);

        // A new activation of the instance starts afresh; an answer resets
        // the count.
        let first = fx
            .source
            .current()
            .get(&a.instance)
            .cloned()
            .expect("published");
        let b = fx.add(next_of(&first));
        let next_runtime = fx.runtime(&b);
        next_runtime.hold(HOOK_RUN);
        for _ in 0..BREAKER_TIMEOUTS - 1 {
            let result = fx.chain.prompt_before(prompt_input("hi")).await;
            assert!(timed_out(&result), "{:?}", result.trace);
        }
        next_runtime.reply(HOOK_RUN, json!({}));
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        assert!(result.deny.is_none(), "{:?}", result.deny);
        next_runtime.hold(HOOK_RUN);
        for _ in 0..BREAKER_TIMEOUTS - 1 {
            fx.chain.prompt_before(prompt_input("hi")).await;
        }
        // Two timeouts since the answer: still asked.
        let asked = next_runtime.requests_for(HOOK_RUN).len();
        next_runtime.reply(HOOK_RUN, json!({}));
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        assert!(result.deny.is_none(), "{:?}", result.deny);
        assert_eq!(next_runtime.requests_for(HOOK_RUN).len(), asked + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_start_not_done_while_codeg_starts_names_the_time_waited() {
        let fx = Fixture::new();
        // Codeg's start does not end within the wait; the extension's own
        // start takes longer still.
        fx.set_booting(true);
        let a = fx.add_starting(extension(
            "acme.a",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        fx.delay_start(&a, Duration::from_secs(9));

        let result = fx.chain.prompt_before(prompt_input("hi")).await;

        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&a.instance)
        );
        // The whole window went on Codeg's start, so nothing was left at its
        // turn; the reason still names the five seconds it was waited for.
        let HookAction::Failed {
            failure, message, ..
        } = &result.trace[0].action
        else {
            panic!("not a failure: {:?}", result.trace);
        };
        assert_eq!(*failure, HookFailure::NotRunning);
        let waited_ms: u64 = message
            .split("did not start within ")
            .nth(1)
            .and_then(|rest| rest.split(" ms").next())
            .and_then(|ms| ms.parse().ok())
            .unwrap_or_else(|| panic!("no wait in {message:?}"));
        assert!((5000..5100).contains(&waited_ms), "{message}");
    }

    /// `old` as the next activation (`a2`) of its instance.
    fn next_of(old: &ActiveExtension) -> ActiveExtension {
        let mut next = old.clone();
        next.activation = testing::activation(&old.activation.instance.to_string(), "a2");
        next
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_deny_hook_asked_during_a_reload_switch_waits_for_the_new_start() {
        let fx = Fixture::new();
        let old = extension("acme.b", vec![denying(HookEvent::PromptBefore)], Vec::new());
        let instance = old.activation.instance.clone();
        // A reload revoked `old` (it is in no list any more); the new start
        // has not listed itself yet.
        let serial = fx.begin_switch(&instance, Some(old.clone()));
        assert!(fx.chain.handles(HookEvent::PromptBefore));
        assert!(!fx.chain.handles(HookEvent::PermissionRequest));

        let chain = Arc::clone(&fx.chain);
        let started = Instant::now();
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!running.is_finished());
        // The new start lists itself; its process denies.
        let next = fx.add_starting(next_of(&old));
        fx.runtime(&next)
            .reply(HOOK_RUN, json!({ "deny": { "reason": "blocked" } }));
        let result = running.await.expect("the chain task");
        let elapsed = started.elapsed();
        fx.end_switch(&instance, serial, false);

        assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        assert_eq!(
            result.deny,
            Some(HookDenial {
                instance: instance.clone(),
                reason: "blocked".to_owned(),
            })
        );
        // The new activation answered: the result hangs on it, not on the
        // revoked one.
        assert!(result.deps.contains(&next));
        assert!(!result.deps.contains(&old.activation));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_reload_switch_not_through_in_five_seconds_counts_by_on_error() {
        let fx = Fixture::new();
        let old = extension("acme.b", vec![denying(HookEvent::PromptBefore)], Vec::new());
        let instance = old.activation.instance.clone();
        fx.begin_switch(&instance, Some(old.clone()));

        let started = Instant::now();
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        let elapsed = started.elapsed();

        assert!(elapsed >= Duration::from_secs(5), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(5100), "{elapsed:?}");
        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&instance)
        );
        assert!(matches!(
            &result.trace[0].action,
            HookAction::Failed {
                failure: HookFailure::NotRunning,
                denied: true,
                ..
            }
        ));
        // Never asked, and the result does not hinge on the revoked one.
        assert!(fx.runtime(&old.activation).requests().is_empty());
        assert!(result.deps.is_empty());

        // With onError: pass the chain goes on after the wait.
        let fx = Fixture::new();
        let old = prompt_ext("acme.a");
        fx.begin_switch(&old.activation.instance, Some(old.clone()));
        let b = fx.add(prompt_ext("acme.b"));
        fx.runtime(&b)
            .reply(HOOK_RUN, json!({ "replace": "from b" }));
        let result = fx.chain.prompt_before(prompt_input("hi")).await;
        assert_eq!(result.replace_text.as_deref(), Some("from b"));
        assert!(result.deny.is_none());
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![b]);
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_switch_ended_by_a_stop_no_longer_denies() {
        // Before the new start: a disable takes the switch over.
        let fx = Fixture::new();
        let old = extension("acme.b", vec![denying(HookEvent::PromptBefore)], Vec::new());
        let instance = old.activation.instance.clone();
        let serial = fx.begin_switch(&instance, Some(old.clone()));
        let chain = Arc::clone(&fx.chain);
        let started = Instant::now();
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        fx.end_switch(&instance, serial, false);
        let result = running.await.expect("the chain task");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(result.deny.is_none(), "{:?}", result.deny);
        assert!(result.trace.is_empty(), "{:?}", result.trace);
        assert!(result.deps.is_empty());

        // During the new start's handshake: the stop makes it give up.
        let fx = Fixture::new();
        let serial = fx.begin_switch(&instance, Some(old.clone()));
        let next = fx.add_starting(next_of(&old));
        fx.delay_start(&next, Duration::from_secs(1));
        fx.lifecycle.inner.fail_ensure_running(
            next.clone(),
            LifecycleError::NotActive {
                activation: next.clone(),
            },
        );
        let chain = Arc::clone(&fx.chain);
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        fx.stop_starting(&next);
        fx.end_switch(&instance, serial, false);
        let result = running.await.expect("the chain task");
        assert!(result.deny.is_none(), "{:?}", result.deny);
        assert!(result.trace.is_empty(), "{:?}", result.trace);
        assert!(!result.deps.contains(&next));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_switch_stopped_after_the_wait_no_longer_denies() {
        let fx = Fixture::new();
        // Asked first, answers a second after the wait is over.
        let a = fx.add(prompt_ext("acme.a"));
        fx.runtime(&a)
            .reply_after(HOOK_RUN, Duration::from_secs(1), json!({}));
        let old = extension("acme.b", vec![denying(HookEvent::PromptBefore)], Vec::new());
        let instance = old.activation.instance.clone();
        let serial = fx.begin_switch(&instance, Some(old.clone()));

        let chain = Arc::clone(&fx.chain);
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        // Not through in five seconds: its stand-in would deny at its turn;
        // a disable ends the switch while acme.a still works.
        tokio::time::sleep(Duration::from_millis(5500)).await;
        fx.end_switch(&instance, serial, false);
        let result = running.await.expect("the chain task");

        assert!(result.deny.is_none(), "{:?}", result.deny);
        assert!(
            result.trace.iter().all(|entry| entry.instance != instance),
            "{:?}",
            result.trace
        );
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![a]);
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_switch_back_only_after_the_wait_counts_by_on_error() {
        let fx = Fixture::new();
        let a = fx.add(prompt_ext("acme.a"));
        fx.runtime(&a)
            .reply_after(HOOK_RUN, Duration::from_secs(1), json!({}));
        let old = extension("acme.b", vec![denying(HookEvent::PromptBefore)], Vec::new());
        let instance = old.activation.instance.clone();
        let serial = fx.begin_switch(&instance, Some(old.clone()));

        let chain = Arc::clone(&fx.chain);
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        // Not through in five seconds; it comes back (and is released)
        // while acme.a works.
        tokio::time::sleep(Duration::from_millis(5500)).await;
        let next = next_of(&old);
        assert!(fx
            .gate
            .publish(next.activation.clone(), || Ok::<(), ()>(()))
            .is_ok());
        let next = fx.add(next);
        fx.switch_came_back(&instance, serial);
        fx.end_switch(&instance, serial, false);
        let result = running.await.expect("the chain task");

        // Too late for this chain: its `onError` applies, and the result
        // does not hang on the activation the chain never asked.
        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&instance)
        );
        assert!(fx.runtime(&next).requests().is_empty());
        assert!(!result.deps.contains(&next));
        assert!(!result.deps.contains(&old.activation));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_switch_missing_from_the_snapshot_is_still_waited_for() {
        let fx = Fixture::new();
        let old = extension("acme.b", vec![denying(HookEvent::PromptBefore)], Vec::new());
        let instance = old.activation.instance.clone();
        // The gate still has the old activation, the board no longer lists
        // it: what a chain sees when the revocation lands between its look
        // at the gate and its read of the board.
        assert!(fx
            .gate
            .publish(old.activation.clone(), || Ok::<(), ()>(()))
            .is_ok());
        let serial = fx.begin_switch(&instance, Some(old.clone()));
        assert!(fx.chain.handles(HookEvent::PromptBefore));

        let chain = Arc::clone(&fx.chain);
        let started = Instant::now();
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!running.is_finished());
        drop(
            fx.gate
                .revoke(&instance, &ExpectedActivation::Current)
                .expect("revoked"),
        );
        let next = fx.add_starting(next_of(&old));
        fx.runtime(&next)
            .reply(HOOK_RUN, json!({ "deny": { "reason": "blocked" } }));
        let result = running.await.expect("the chain task");
        fx.end_switch(&instance, serial, false);

        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&instance)
        );
        assert!(result.deps.contains(&next));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_reload_switch_that_failed_counts_by_on_error() {
        let fx = Fixture::new();
        let old = extension("acme.b", vec![denying(HookEvent::PromptBefore)], Vec::new());
        let instance = old.activation.instance.clone();
        let serial = fx.begin_switch(&instance, Some(old.clone()));
        let chain = Arc::clone(&fx.chain);
        let started = Instant::now();
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        fx.end_switch(&instance, serial, true);
        let result = running.await.expect("the chain task");

        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&instance)
        );
        match &result.trace[0].action {
            HookAction::Failed {
                failure: HookFailure::NotRunning,
                message,
                denied: true,
            } => assert!(message.contains("did not come back"), "{message}"),
            other => panic!("expected a failure, got {other:?}"),
        }
        assert!(result.deps.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_enable_switch_is_waited_for_whatever_the_hook() {
        let fx = Fixture::new();
        let instance = testing::instance("acme.b");
        // Nothing was current: which hooks it will take part in is not known.
        let serial = fx.begin_switch(&instance, None);
        assert!(fx.chain.handles(HookEvent::PermissionRequest));

        let chain = Arc::clone(&fx.chain);
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let next = fx.add_starting(extension(
            "acme.b",
            vec![denying(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        fx.runtime(&next)
            .reply(HOOK_RUN, json!({ "deny": { "reason": "blocked" } }));
        let result = running.await.expect("the chain task");
        assert_eq!(
            result.deny.as_ref().map(|denial| &denial.instance),
            Some(&instance)
        );
        fx.end_switch(&instance, serial, false);
        // Started, and it does not take part in permissions.
        assert!(!fx.chain.handles(HookEvent::PermissionRequest));

        // An enable that ends without starting anything: nothing to wait for,
        // nobody to deny.
        let fx = Fixture::new();
        let serial = fx.begin_switch(&instance, None);
        let chain = Arc::clone(&fx.chain);
        let running = tokio::spawn(async move { chain.prompt_before(prompt_input("hi")).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        fx.end_switch(&instance, serial, true);
        let result = running.await.expect("the chain task");
        assert!(result.deny.is_none(), "{:?}", result.deny);
        assert!(result.trace.is_empty(), "{:?}", result.trace);
    }
}
