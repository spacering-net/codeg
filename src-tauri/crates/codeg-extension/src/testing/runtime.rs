//! Doubles for the runtime and lifecycle contracts ([`crate::runtime`]).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::api::logging::LogLevel;
use crate::error::ExtError;
use crate::gate::{ExpectedActivation, PublishError, RevocationGate};
use crate::ids::{ActivationId, ActivationRef, InstanceId};
use crate::protocol::InitializeResult;
use crate::runtime::{
    ActivationSet, ActivationSource, ActivationSpec, ActiveExtension, AttachedRuntime,
    BeforeInitialized, CallContext, CallSurface, DevLinkReload, DevLinkReloadRequest,
    ExtensionLifecycle, InboundDispatcher, LaunchSettings, LifecycleError, MigrationRequest,
    PendingCall, ProcessAttachment, RequestOptions, RevokeOutcome, RevokeReason, RunMode,
    RuntimeHandle, RuntimeState, SettingsDelivery, StartOutcome, SwitchEnd, SwitchToken,
    TransportLifecycle,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn cancelled_error(method: &str) -> ExtError {
    ExtError::unavailable(format!("{method} was cancelled"))
}

// ---------------------------------------------------------------------------
// Replies
// ---------------------------------------------------------------------------

/// How a double answers one method.
#[derive(Clone)]
pub enum Reply {
    /// Answer at once with this value.
    Value(Value),
    /// Fail at once with this error.
    Error(ExtError),
    /// Answer with this result after this (tokio) delay; cancelling the call
    /// first settles it with `unavailable`.
    After(Duration, Result<Value, ExtError>),
    /// Never answer by itself: the call waits until the test settles it (see
    /// [`FakeRuntime::take_held`]) or it is cancelled.
    Hold,
    /// Compute the answer from the params.
    With(ReplyFn),
}

/// Computes a scripted answer from the request params.
pub type ReplyFn = Arc<dyn Fn(&Value) -> Result<Value, ExtError> + Send + Sync>;

impl fmt::Debug for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reply::Value(value) => f.debug_tuple("Value").field(value).finish(),
            Reply::Error(error) => f.debug_tuple("Error").field(error).finish(),
            Reply::After(delay, result) => {
                f.debug_tuple("After").field(delay).field(result).finish()
            }
            Reply::Hold => f.write_str("Hold"),
            Reply::With(_) => f.write_str("With(..)"),
        }
    }
}

/// A request or notification a double received.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedMessage {
    /// The method.
    pub method: String,
    /// Its params.
    pub params: Value,
}

/// A call a [`FakeRuntime`] is holding ([`Reply::Hold`]): settle it through
/// `completer`, or watch `completer.is_cancelled()` to see whether the caller
/// gave up (dropped or cancelled its [`PendingCall`]).
#[derive(Debug)]
pub struct HeldCall {
    /// The method.
    pub method: String,
    /// Its params.
    pub params: Value,
    /// Settles the caller's [`PendingCall`].
    pub completer: crate::runtime::CallCompleter,
}

// ---------------------------------------------------------------------------
// FakeRuntime
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeRuntimeState {
    closed: bool,
    replies: HashMap<String, Reply>,
    requests: Vec<RecordedMessage>,
    notifications: Vec<RecordedMessage>,
    held: Vec<HeldCall>,
    notify_error: Option<ExtError>,
}

/// A [`RuntimeHandle`] double: answers each method as programmed (by
/// default with `null`) and records every request and notification.
pub struct FakeRuntime {
    activation: ActivationRef,
    state: Mutex<FakeRuntimeState>,
}

impl fmt::Debug for FakeRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeRuntime")
            .field("activation", &self.activation)
            .finish_non_exhaustive()
    }
}

impl FakeRuntime {
    /// An open runtime for `activation`.
    pub fn new(activation: ActivationRef) -> Arc<Self> {
        Arc::new(Self {
            activation,
            state: Mutex::new(FakeRuntimeState::default()),
        })
    }

    /// Answers `method` with `reply` from now on.
    pub fn set_reply(&self, method: &str, reply: Reply) {
        lock(&self.state).replies.insert(method.to_owned(), reply);
    }

    /// Answers `method` with `value`.
    pub fn reply(&self, method: &str, value: Value) {
        self.set_reply(method, Reply::Value(value));
    }

    /// Fails `method` with `error`.
    pub fn fail(&self, method: &str, error: ExtError) {
        self.set_reply(method, Reply::Error(error));
    }

    /// Answers `method` with `value` after `delay`.
    pub fn reply_after(&self, method: &str, delay: Duration, value: Value) {
        self.set_reply(method, Reply::After(delay, Ok(value)));
    }

    /// Holds every `method` call until the test settles it.
    pub fn hold(&self, method: &str) {
        self.set_reply(method, Reply::Hold);
    }

    /// Answers `method` by calling `answer` with the params.
    pub fn reply_with(
        &self,
        method: &str,
        answer: impl Fn(&Value) -> Result<Value, ExtError> + Send + Sync + 'static,
    ) {
        self.set_reply(method, Reply::With(Arc::new(answer)));
    }

    /// Makes `notify` fail with `error` (or succeed again with `None`).
    pub fn fail_notifications(&self, error: Option<ExtError>) {
        lock(&self.state).notify_error = error;
    }

    /// Closes the runtime: every later call fails with `unavailable`, as it
    /// does once an activation is revoked.
    pub fn close(&self) {
        lock(&self.state).closed = true;
    }

    /// Every request so far (`request` and `reserve_call`), in order.
    pub fn requests(&self) -> Vec<RecordedMessage> {
        lock(&self.state).requests.clone()
    }

    /// The params of every `method` request so far.
    pub fn requests_for(&self, method: &str) -> Vec<Value> {
        lock(&self.state)
            .requests
            .iter()
            .filter(|message| message.method == method)
            .map(|message| message.params.clone())
            .collect()
    }

    /// Every notification so far, in order.
    pub fn notifications(&self) -> Vec<RecordedMessage> {
        lock(&self.state).notifications.clone()
    }

    /// Takes the calls held so far.
    pub fn take_held(&self) -> Vec<HeldCall> {
        std::mem::take(&mut lock(&self.state).held)
    }

    fn closed_error(&self) -> ExtError {
        ExtError::unavailable(format!(
            "extension activation {} is not running",
            self.activation
        ))
    }
}

#[async_trait]
impl RuntimeHandle for FakeRuntime {
    fn activation(&self) -> &ActivationRef {
        &self.activation
    }

    fn is_open(&self) -> bool {
        !lock(&self.state).closed
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        options: RequestOptions,
    ) -> Result<Value, ExtError> {
        let pending = self.reserve_call(method, params)?;
        let cancel = options.cancel.unwrap_or_default();
        tokio::select! {
            result = pending.wait_timeout(options.timeout) => result,
            _ = cancel.cancelled() => Err(cancelled_error(method)),
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), ExtError> {
        let mut state = lock(&self.state);
        if state.closed {
            return Err(self.closed_error());
        }
        if let Some(error) = &state.notify_error {
            return Err(error.clone());
        }
        state.notifications.push(RecordedMessage {
            method: method.to_owned(),
            params,
        });
        Ok(())
    }

    fn reserve_call(&self, method: &str, params: Value) -> Result<PendingCall, ExtError> {
        let reply = {
            let mut state = lock(&self.state);
            if state.closed {
                return Err(self.closed_error());
            }
            state.requests.push(RecordedMessage {
                method: method.to_owned(),
                params: params.clone(),
            });
            state
                .replies
                .get(method)
                .cloned()
                .unwrap_or(Reply::Value(Value::Null))
        };
        let (pending, completer) = PendingCall::new(CancellationToken::new());
        match reply {
            Reply::Value(value) => {
                completer.complete(Ok(value));
            }
            Reply::Error(error) => {
                completer.complete(Err(error));
            }
            Reply::With(answer) => {
                completer.complete((answer.as_ref())(&params));
            }
            Reply::After(delay, result) => {
                let method = method.to_owned();
                tokio::spawn(async move {
                    let cancel = completer.cancellation().clone();
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {
                            completer.complete(result);
                        }
                        _ = cancel.cancelled() => {
                            completer.complete(Err(cancelled_error(&method)));
                        }
                    }
                });
            }
            Reply::Hold => {
                lock(&self.state).held.push(HeldCall {
                    method: method.to_owned(),
                    params,
                    completer,
                });
            }
        }
        Ok(pending)
    }
}

// ---------------------------------------------------------------------------
// FakeActivationSource
// ---------------------------------------------------------------------------

/// An [`ActivationSource`] the test drives by hand.
pub struct FakeActivationSource {
    tx: watch::Sender<Arc<ActivationSet>>,
}

impl fmt::Debug for FakeActivationSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeActivationSource")
            .field("version", &self.tx.borrow().version)
            .finish_non_exhaustive()
    }
}

impl FakeActivationSource {
    /// An empty source (version 0).
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            tx: watch::Sender::new(Arc::new(ActivationSet::default())),
        })
    }

    /// Publishes `active` (replacing its instance's previous entry) and bumps
    /// the version.
    pub fn activate(&self, active: ActiveExtension) {
        self.tx.send_modify(|set| {
            let mut next: ActivationSet = (**set).clone();
            next.version += 1;
            next.active
                .insert(active.activation.instance.clone(), Arc::new(active));
            *set = Arc::new(next);
        });
    }

    /// Removes `instance`'s entry and bumps the version; returns the entry.
    pub fn deactivate(&self, instance: &InstanceId) -> Option<Arc<ActiveExtension>> {
        let mut removed = None;
        self.tx.send_modify(|set| {
            let mut next: ActivationSet = (**set).clone();
            next.version += 1;
            removed = next.active.remove(instance);
            *set = Arc::new(next);
        });
        removed
    }

    /// Removes every entry and bumps the version.
    pub fn clear(&self) {
        self.tx.send_modify(|set| {
            let version = set.version + 1;
            *set = Arc::new(ActivationSet {
                version,
                active: Default::default(),
            });
        });
    }
}

impl ActivationSource for FakeActivationSource {
    fn current(&self) -> Arc<ActivationSet> {
        Arc::clone(&*self.tx.borrow())
    }

    fn subscribe(&self) -> watch::Receiver<Arc<ActivationSet>> {
        self.tx.subscribe()
    }
}

// ---------------------------------------------------------------------------
// FakeLifecycle
// ---------------------------------------------------------------------------

/// A call a [`FakeLifecycle`] received.
#[derive(Debug, Clone, PartialEq)]
pub enum LifecycleCall {
    /// [`ExtensionLifecycle::start`].
    Start {
        /// The instance.
        instance: InstanceId,
        /// The spec's mode.
        mode: RunMode,
        /// Whether the switch token was valid when the call arrived.
        token_valid: bool,
    },
    /// [`ExtensionLifecycle::revoke_and_drain`].
    RevokeAndDrain {
        /// The instance.
        instance: InstanceId,
        /// The expectation.
        expected: ExpectedActivation,
        /// The reason.
        reason: RevokeReason,
    },
    /// [`ExtensionLifecycle::run_migration`].
    RunMigration {
        /// The instance.
        instance: InstanceId,
        /// The request.
        request: MigrationRequest,
    },
    /// [`ExtensionLifecycle::ensure_running`].
    EnsureRunning {
        /// The activation.
        activation: ActivationRef,
    },
    /// [`ExtensionLifecycle::replace_settings`] (recorded whether or not it
    /// replaced anything).
    ReplaceSettings {
        /// The activation.
        activation: ActivationRef,
        /// The settings it was given.
        settings: LaunchSettings,
    },
}

#[derive(Default)]
struct FakeLifecycleState {
    calls: Vec<LifecycleCall>,
    next_ids: VecDeque<ActivationId>,
    start_errors: HashMap<InstanceId, LifecycleError>,
    ensure_errors: HashMap<ActivationRef, LifecycleError>,
    migration: Option<Result<Map<String, Value>, LifecycleError>>,
    runtimes: HashMap<ActivationRef, Arc<dyn RuntimeHandle>>,
    fakes: HashMap<ActivationRef, Arc<FakeRuntime>>,
    states: HashMap<InstanceId, RuntimeState>,
    migrations: HashMap<ActivationRef, SwitchToken>,
    /// The settings a process of each activation `start` minted would start
    /// with now: the spec's, then each `replace_settings`'.
    launch: HashMap<ActivationRef, LaunchSettings>,
    /// Every `host_log` line, in order.
    host_logs: Vec<(InstanceId, LogLevel, String)>,
    /// Every `switch_began` / `switch_ended`, in order.
    switch_notes: Vec<SwitchNote>,
}

/// What [`FakeLifecycle`] was told through
/// [`ExtensionLifecycle::switch_began`] and
/// [`ExtensionLifecycle::switch_ended`] ([`FakeLifecycle::switch_notes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchNote {
    /// `switch_began(instance, switch, coming)`.
    Began {
        /// The instance.
        instance: InstanceId,
        /// The switch.
        switch: u64,
        /// Whether it was told what is coming.
        coming: bool,
    },
    /// `switch_ended(instance, switch, end)`.
    Ended {
        /// The instance.
        instance: InstanceId,
        /// The switch.
        switch: u64,
        /// How it ended.
        end: SwitchEnd,
    },
}

/// An [`ExtensionLifecycle`] double.
///
/// - `start` mints an activation id (queued ones first, else a random one),
///   checks the switch token and, with a gate, publishes the activation in it
///   (with a source, also activates it there); it starts no process.
/// - `revoke_and_drain` revokes and drains in the gate (and deactivates in
///   the source); without a gate it revokes nothing.
/// - `run_migration` checks the token and returns the preset result, else the
///   request's value unchanged.
/// - `ensure_running` fails with `NotActive` when a gate says the activation
///   is not current, else returns the handle set for it, creating a
///   [`FakeRuntime`] on first use ([`FakeLifecycle::runtime_for`]).
/// - `replace_settings` fails with `NotActive` when a gate says the
///   activation is not current, or (without a gate) when `start` did not
///   mint it; else keeps the settings as what a later start of it uses
///   ([`FakeLifecycle::launch_settings`]) and returns the handle
///   `ensure_running` would when `runtime_state` of its instance is
///   `Running` (see [`FakeLifecycle::set_runtime_state`]), else `NotRunning`.
pub struct FakeLifecycle {
    gate: Option<Arc<RevocationGate>>,
    source: Option<Arc<FakeActivationSource>>,
    state: Mutex<FakeLifecycleState>,
}

impl fmt::Debug for FakeLifecycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeLifecycle")
            .field("gate", &self.gate.is_some())
            .field("source", &self.source.is_some())
            .finish_non_exhaustive()
    }
}

impl FakeLifecycle {
    fn build(
        gate: Option<Arc<RevocationGate>>,
        source: Option<Arc<FakeActivationSource>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            gate,
            source,
            state: Mutex::new(FakeLifecycleState::default()),
        })
    }

    /// A lifecycle without a gate or a source.
    pub fn new() -> Arc<Self> {
        Self::build(None, None)
    }

    /// A lifecycle that publishes and revokes in `gate`.
    pub fn with_gate(gate: Arc<RevocationGate>) -> Arc<Self> {
        Self::build(Some(gate), None)
    }

    /// A lifecycle that publishes and revokes in `gate` and mirrors the
    /// activations into `source`.
    pub fn with_gate_and_source(
        gate: Arc<RevocationGate>,
        source: Arc<FakeActivationSource>,
    ) -> Arc<Self> {
        Self::build(Some(gate), Some(source))
    }

    /// The id the next `start` mints (queued in order).
    pub fn queue_activation_id(&self, id: ActivationId) {
        lock(&self.state).next_ids.push_back(id);
    }

    /// Makes the next `start` of `instance` fail with `error`.
    pub fn fail_next_start(&self, instance: InstanceId, error: LifecycleError) {
        lock(&self.state).start_errors.insert(instance, error);
    }

    /// Makes every `ensure_running(activation)` fail with `error`.
    pub fn fail_ensure_running(&self, activation: ActivationRef, error: LifecycleError) {
        lock(&self.state).ensure_errors.insert(activation, error);
    }

    /// What `run_migration` returns from now on.
    pub fn set_migration_result(&self, result: Result<Map<String, Value>, LifecycleError>) {
        lock(&self.state).migration = Some(result);
    }

    /// The handle `ensure_running(activation)` returns.
    pub fn set_runtime(&self, activation: ActivationRef, runtime: Arc<dyn RuntimeHandle>) {
        lock(&self.state).runtimes.insert(activation, runtime);
    }

    /// The [`FakeRuntime`] `ensure_running(activation)` returns, created on
    /// first use; program it before the code under test runs.
    pub fn runtime_for(&self, activation: &ActivationRef) -> Arc<FakeRuntime> {
        let mut state = lock(&self.state);
        if let Some(fake) = state.fakes.get(activation) {
            return Arc::clone(fake);
        }
        let fake = FakeRuntime::new(activation.clone());
        state.fakes.insert(activation.clone(), Arc::clone(&fake));
        let handle: Arc<dyn RuntimeHandle> = fake.clone();
        state.runtimes.insert(activation.clone(), handle);
        fake
    }

    /// What `runtime_state(instance)` returns.
    pub fn set_runtime_state(&self, instance: InstanceId, state: RuntimeState) {
        lock(&self.state).states.insert(instance, state);
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<LifecycleCall> {
        lock(&self.state).calls.clone()
    }

    /// Holds `activation` as a live migration run of the switch holding
    /// `token` (what `run_migration` does while it runs), until
    /// [`FakeLifecycle::end_migration`].
    pub fn begin_migration(&self, activation: ActivationRef, token: SwitchToken) {
        lock(&self.state).migrations.insert(activation, token);
    }

    /// Ends the migration run of `activation` (`run_migration` returned).
    pub fn end_migration(&self, activation: &ActivationRef) {
        lock(&self.state).migrations.remove(activation);
    }

    /// The settings a process of `activation` would start with now: those
    /// of the spec `start` published it with, as replaced since by
    /// `replace_settings`. `None` for an activation `start` did not mint.
    pub fn launch_settings(&self, activation: &ActivationRef) -> Option<LaunchSettings> {
        lock(&self.state).launch.get(activation).cloned()
    }

    /// Every line given to `host_log` so far, in order (instance, level,
    /// message).
    pub fn host_logs(&self) -> Vec<(InstanceId, LogLevel, String)> {
        lock(&self.state).host_logs.clone()
    }

    /// Every `switch_began` / `switch_ended` so far, in order (not in
    /// `calls()`, like `host_log`).
    pub fn switch_notes(&self) -> Vec<SwitchNote> {
        lock(&self.state).switch_notes.clone()
    }
}

#[async_trait]
impl ExtensionLifecycle for FakeLifecycle {
    async fn start(
        &self,
        spec: ActivationSpec,
        token: SwitchToken,
    ) -> Result<StartOutcome, LifecycleError> {
        let (id, failure) = {
            let mut state = lock(&self.state);
            state.calls.push(LifecycleCall::Start {
                instance: spec.instance.clone(),
                mode: spec.mode,
                token_valid: token.is_valid(),
            });
            let failure = state.start_errors.remove(&spec.instance);
            let id = state
                .next_ids
                .pop_front()
                .unwrap_or_else(ActivationId::generate);
            (id, failure)
        };
        if let Some(error) = failure {
            return Err(error);
        }
        let activation = ActivationRef::new(spec.instance.clone(), id);
        match &self.gate {
            Some(gate) => gate
                .publish(activation.clone(), || token.check())
                .map_err(|error| match error {
                    PublishError::AlreadyActive { instance, current } => {
                        LifecycleError::AlreadyActive { instance, current }
                    }
                    PublishError::Rejected(error) => error,
                })?,
            None => token.check()?,
        }
        lock(&self.state)
            .launch
            .insert(activation.clone(), spec.settings.clone());
        if let Some(source) = &self.source {
            source.activate(ActiveExtension {
                activation: activation.clone(),
                revision: spec.revision.clone(),
                package_dir: spec.package_dir.clone(),
                data_dir: spec.data_dir.clone(),
                manifest: Arc::clone(&spec.manifest),
                granted: spec.granted.clone(),
            });
        }
        Ok(StartOutcome {
            activation,
            process_started: false,
        })
    }

    async fn revoke_and_drain(
        &self,
        instance: &InstanceId,
        expected: ExpectedActivation,
        reason: RevokeReason,
    ) -> Result<RevokeOutcome, LifecycleError> {
        lock(&self.state).calls.push(LifecycleCall::RevokeAndDrain {
            instance: instance.clone(),
            expected: expected.clone(),
            reason,
        });
        let outcome = match &self.gate {
            Some(gate) => {
                let report = gate.revoke_and_drain(instance, &expected).await?;
                RevokeOutcome {
                    revoked: report.revoked,
                    drained: report.drained,
                    forced: false,
                }
            }
            None => RevokeOutcome {
                revoked: None,
                drained: 0,
                forced: false,
            },
        };
        if outcome.revoked.is_some() {
            if let Some(source) = &self.source {
                source.deactivate(instance);
            }
        }
        Ok(outcome)
    }

    async fn run_migration(
        &self,
        spec: ActivationSpec,
        request: MigrationRequest,
        token: SwitchToken,
    ) -> Result<Map<String, Value>, LifecycleError> {
        let preset = {
            let mut state = lock(&self.state);
            state.calls.push(LifecycleCall::RunMigration {
                instance: spec.instance.clone(),
                request: request.clone(),
            });
            state.migration.clone()
        };
        token.check()?;
        match preset {
            Some(result) => result,
            None => Ok(request.value),
        }
    }

    async fn ensure_running(
        &self,
        activation: &ActivationRef,
    ) -> Result<Arc<dyn RuntimeHandle>, LifecycleError> {
        {
            let mut state = lock(&self.state);
            state.calls.push(LifecycleCall::EnsureRunning {
                activation: activation.clone(),
            });
            if let Some(error) = state.ensure_errors.get(activation) {
                return Err(error.clone());
            }
        }
        if let Some(gate) = &self.gate {
            if !gate.is_valid(activation) {
                return Err(LifecycleError::NotActive {
                    activation: activation.clone(),
                });
            }
        }
        let existing = lock(&self.state).runtimes.get(activation).cloned();
        match existing {
            Some(handle) => Ok(handle),
            None => {
                let fake: Arc<dyn RuntimeHandle> = self.runtime_for(activation);
                Ok(fake)
            }
        }
    }

    fn replace_settings(
        &self,
        activation: &ActivationRef,
        settings: LaunchSettings,
    ) -> Result<SettingsDelivery, LifecycleError> {
        let current = self.gate.as_ref().map(|gate| gate.is_valid(activation));
        let running = {
            let mut state = lock(&self.state);
            state.calls.push(LifecycleCall::ReplaceSettings {
                activation: activation.clone(),
                settings: settings.clone(),
            });
            let known = state.launch.contains_key(activation);
            if !current.unwrap_or(known) {
                return Err(LifecycleError::NotActive {
                    activation: activation.clone(),
                });
            }
            state.launch.insert(activation.clone(), settings);
            matches!(
                state.states.get(&activation.instance),
                Some(RuntimeState::Running { .. })
            )
        };
        if !running {
            return Ok(SettingsDelivery::NotRunning);
        }
        let existing = lock(&self.state).runtimes.get(activation).cloned();
        let handle = match existing {
            Some(handle) => handle,
            None => {
                let fake: Arc<dyn RuntimeHandle> = self.runtime_for(activation);
                fake
            }
        };
        Ok(SettingsDelivery::Running(handle))
    }

    fn runtime_state(&self, instance: &InstanceId) -> RuntimeState {
        lock(&self.state)
            .states
            .get(instance)
            .cloned()
            .unwrap_or_default()
    }

    // Not recorded in `calls()`, like `runtime_state`.
    fn migration_is_live(&self, activation: &ActivationRef) -> bool {
        lock(&self.state)
            .migrations
            .get(activation)
            .is_some_and(SwitchToken::is_valid)
    }

    // Not recorded in `calls()` either: see `FakeLifecycle::host_logs`.
    fn host_log(&self, instance: &InstanceId, level: LogLevel, message: &str) {
        lock(&self.state)
            .host_logs
            .push((instance.clone(), level, message.to_owned()));
    }

    // Not recorded in `calls()` either: see `FakeLifecycle::switch_notes`.
    fn switch_began(&self, instance: &InstanceId, switch: u64, coming: Option<&ActivationSpec>) {
        lock(&self.state).switch_notes.push(SwitchNote::Began {
            instance: instance.clone(),
            switch,
            coming: coming.is_some(),
        });
    }

    fn switch_ended(&self, instance: &InstanceId, switch: u64, end: SwitchEnd) {
        lock(&self.state).switch_notes.push(SwitchNote::Ended {
            instance: instance.clone(),
            switch,
            end,
        });
    }
}

// ---------------------------------------------------------------------------
// FakeTransport
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeTransportState {
    attached: Vec<(ActivationRef, RunMode)>,
    attachments: Vec<ProcessAttachment>,
    attach_error: Option<ExtError>,
    initialize_result: Option<InitializeResult>,
    runtimes: HashMap<ActivationRef, Arc<FakeRuntime>>,
    drains: Vec<(ActivationRef, Duration)>,
}

/// A [`TransportLifecycle`] double: the receiving end of
/// [`ProcessAttachment`]s. Keeps every attachment (take them to drive the
/// pipes), answers the handshake at once with a preset `initialize` result
/// (by default empty handlers), and hands out one [`FakeRuntime`] per
/// activation; `drain` records the call and closes that runtime.
pub struct FakeTransport {
    state: Mutex<FakeTransportState>,
}

impl fmt::Debug for FakeTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeTransport").finish_non_exhaustive()
    }
}

impl FakeTransport {
    /// A transport that accepts every attachment.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeTransportState::default()),
        })
    }

    /// Makes the next `attach` fail with `error` (the attachment is still
    /// kept).
    pub fn fail_next_attach(&self, error: ExtError) {
        lock(&self.state).attach_error = Some(error);
    }

    /// The `initialize` result every later handshake returns.
    pub fn set_initialize_result(&self, result: InitializeResult) {
        lock(&self.state).initialize_result = Some(result);
    }

    /// The runtime handed out for `activation`, if attached.
    pub fn runtime(&self, activation: &ActivationRef) -> Option<Arc<FakeRuntime>> {
        lock(&self.state).runtimes.get(activation).cloned()
    }

    /// Every activation attached so far, with the spec's mode, in order.
    pub fn attached(&self) -> Vec<(ActivationRef, RunMode)> {
        lock(&self.state).attached.clone()
    }

    /// Takes the attachments kept so far (pipes and exit receivers).
    pub fn take_attachments(&self) -> Vec<ProcessAttachment> {
        std::mem::take(&mut lock(&self.state).attachments)
    }

    /// Every `drain` so far, with its grace period.
    pub fn drains(&self) -> Vec<(ActivationRef, Duration)> {
        lock(&self.state).drains.clone()
    }
}

#[async_trait]
impl TransportLifecycle for FakeTransport {
    async fn attach(
        &self,
        attachment: ProcessAttachment,
        spec: Arc<ActivationSpec>,
        before_initialized: Option<BeforeInitialized>,
    ) -> Result<AttachedRuntime, ExtError> {
        let (runtime, initialize_result) = {
            let mut state = lock(&self.state);
            let activation = attachment.activation.clone();
            state.attached.push((activation.clone(), spec.mode));
            state.attachments.push(attachment);
            if let Some(error) = state.attach_error.take() {
                return Err(error);
            }
            let runtime = Arc::clone(
                state
                    .runtimes
                    .entry(activation.clone())
                    .or_insert_with(|| FakeRuntime::new(activation)),
            );
            let initialize_result = state.initialize_result.clone().unwrap_or_default();
            (runtime, initialize_result)
        };
        // Called with no lock held: the hook calls the revocation gate.
        if let Some(hook) = before_initialized {
            hook(&initialize_result)?;
        }
        Ok(AttachedRuntime {
            handle: runtime,
            initialize_result,
        })
    }

    async fn drain(&self, activation: &ActivationRef, grace: Duration) -> Result<(), ExtError> {
        let mut state = lock(&self.state);
        state.drains.push((activation.clone(), grace));
        if let Some(runtime) = state.runtimes.get(activation) {
            runtime.close();
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// FakeDispatcher
// ---------------------------------------------------------------------------

/// A call a [`FakeDispatcher`] received.
#[derive(Debug, Clone)]
pub struct DispatchedCall {
    /// Who called.
    pub context: CallContext,
    /// The method.
    pub method: String,
    /// Its params.
    pub params: Value,
}

#[derive(Default)]
struct FakeDispatcherState {
    replies: HashMap<String, Reply>,
    calls: Vec<DispatchedCall>,
    notifications: Vec<DispatchedCall>,
}

/// An [`InboundDispatcher`] double: answers each method as programmed
/// ([`Reply::Hold`] waits for the call's cancellation), fails unknown ones
/// with `method_not_found`, and records every call and notification.
pub struct FakeDispatcher {
    state: Mutex<FakeDispatcherState>,
}

impl fmt::Debug for FakeDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeDispatcher").finish_non_exhaustive()
    }
}

impl FakeDispatcher {
    /// A dispatcher that knows no method yet.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeDispatcherState::default()),
        })
    }

    /// Answers `method` with `reply`.
    pub fn set_reply(&self, method: &str, reply: Reply) {
        lock(&self.state).replies.insert(method.to_owned(), reply);
    }

    /// Answers `method` with `value`.
    pub fn reply(&self, method: &str, value: Value) {
        self.set_reply(method, Reply::Value(value));
    }

    /// Fails `method` with `error`.
    pub fn fail(&self, method: &str, error: ExtError) {
        self.set_reply(method, Reply::Error(error));
    }

    /// Every request so far, in order.
    pub fn calls(&self) -> Vec<DispatchedCall> {
        lock(&self.state).calls.clone()
    }

    /// Every notification so far, in order.
    pub fn notifications(&self) -> Vec<DispatchedCall> {
        lock(&self.state).notifications.clone()
    }
}

#[async_trait]
impl InboundDispatcher for FakeDispatcher {
    async fn dispatch(
        &self,
        ctx: CallContext,
        method: &str,
        params: Value,
    ) -> Result<Value, ExtError> {
        let reply = {
            let mut state = lock(&self.state);
            state.calls.push(DispatchedCall {
                context: ctx.clone(),
                method: method.to_owned(),
                params: params.clone(),
            });
            state.replies.get(method).cloned()
        };
        match reply {
            None => Err(ExtError::method_not_found(format!(
                "no such method: {method}"
            ))),
            Some(Reply::Value(value)) => Ok(value),
            Some(Reply::Error(error)) => Err(error),
            Some(Reply::With(answer)) => (answer.as_ref())(&params),
            Some(Reply::After(delay, result)) => {
                tokio::select! {
                    _ = tokio::time::sleep(delay) => result,
                    _ = ctx.cancel.cancelled() => Err(cancelled_error(method)),
                }
            }
            Some(Reply::Hold) => {
                ctx.cancel.cancelled().await;
                Err(cancelled_error(method))
            }
        }
    }

    async fn notify(&self, ctx: CallContext, method: &str, params: Value) {
        lock(&self.state).notifications.push(DispatchedCall {
            context: ctx,
            method: method.to_owned(),
            params,
        });
    }
}

/// A [`CallContext`] for a process call from `activation`, outside any hook,
/// in normal mode, with a fresh cancellation token.
pub fn process_call(activation: ActivationRef) -> CallContext {
    CallContext {
        activation,
        surface: CallSurface::Process,
        frame: None,
        in_hook: false,
        mode: RunMode::Normal,
        cancel: CancellationToken::new(),
    }
}

// ---------------------------------------------------------------------------
// FakeDevLinkReload
// ---------------------------------------------------------------------------

/// A [`DevLinkReload`] double that records every request.
#[derive(Debug, Default)]
pub struct FakeDevLinkReload {
    requests: Mutex<Vec<DevLinkReloadRequest>>,
}

impl FakeDevLinkReload {
    /// A recorder with no requests yet.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Every request so far, in order.
    pub fn requests(&self) -> Vec<DevLinkReloadRequest> {
        lock(&self.requests).clone()
    }
}

impl DevLinkReload for FakeDevLinkReload {
    fn request_reload(&self, request: DevLinkReloadRequest) {
        lock(&self.requests).push(request);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{activation, instance};
    use serde_json::json;

    #[tokio::test]
    async fn testing_fake_runtime_answers_records_and_closes() {
        let runtime = FakeRuntime::new(activation("acme.board", "a1"));
        runtime.reply("panel/request", json!({ "rows": 2 }));
        runtime.fail("command/invoke", ExtError::internal("boom"));

        let answer = runtime
            .request(
                "panel/request",
                json!({ "name": "rows" }),
                RequestOptions::with_timeout(Duration::from_secs(30)),
            )
            .await;
        assert_eq!(answer, Ok(json!({ "rows": 2 })));
        let failed = runtime
            .reserve_call("command/invoke", json!({}))
            .expect("queued")
            .await;
        assert!(failed.is_err());
        let default = runtime
            .reserve_call("other", Value::Null)
            .expect("queued")
            .await;
        assert_eq!(default, Ok(Value::Null));
        runtime
            .notify("event/deliver", json!({ "event": "turn.completed" }))
            .expect("notified");

        assert_eq!(runtime.requests().len(), 3);
        assert_eq!(
            runtime.requests_for("panel/request"),
            [json!({ "name": "rows" })]
        );
        assert_eq!(runtime.notifications()[0].method, "event/deliver");

        runtime.close();
        assert!(!runtime.is_open());
        assert!(runtime.reserve_call("panel/request", Value::Null).is_err());
        assert!(runtime.notify("event/deliver", Value::Null).is_err());
    }

    #[tokio::test]
    async fn testing_fake_runtime_hold_sees_cancellation() {
        let runtime = FakeRuntime::new(activation("acme.board", "a1"));
        runtime.hold("tool/call");
        let pending = runtime
            .reserve_call("tool/call", json!({ "tool": "search" }))
            .expect("queued");
        let mut held = runtime.take_held();
        assert_eq!(held.len(), 1);
        let call = held.remove(0);
        assert_eq!(call.params, json!({ "tool": "search" }));
        assert!(!call.completer.is_cancelled());
        pending.cancel();
        assert!(call.completer.is_cancelled());
    }

    #[tokio::test(start_paused = true)]
    async fn testing_fake_runtime_delayed_reply_and_timeout() {
        let runtime = FakeRuntime::new(activation("acme.board", "a1"));
        runtime.reply_after("hook/run", Duration::from_secs(5), json!({}));
        let late = runtime
            .request(
                "hook/run",
                Value::Null,
                RequestOptions::with_timeout(Duration::from_secs(3)),
            )
            .await
            .expect_err("times out");
        assert!(late.is(crate::error::ExtErrorCode::Timeout));
        let in_time = runtime
            .request(
                "hook/run",
                Value::Null,
                RequestOptions::with_timeout(Duration::from_secs(10)),
            )
            .await;
        assert_eq!(in_time, Ok(json!({})));
    }

    #[tokio::test]
    async fn testing_fake_activation_source_publishes_changes() {
        let source = FakeActivationSource::new();
        let mut rx = source.subscribe();
        assert_eq!(source.current().version, 0);
        assert!(source.deactivate(&instance("acme.board")).is_none());
        rx.changed().await.expect("changed");
        assert_eq!(rx.borrow_and_update().version, 1);
        source.clear();
        assert_eq!(source.current().version, 2);
        assert!(source.current().is_empty());
    }

    #[tokio::test]
    async fn testing_fake_lifecycle_ensure_running_follows_the_gate() {
        let gate = Arc::new(RevocationGate::new());
        let lifecycle = FakeLifecycle::with_gate(Arc::clone(&gate));
        let a1 = activation("acme.board", "a1");

        let Err(error) = lifecycle.ensure_running(&a1).await else {
            panic!("not published");
        };
        assert!(matches!(error, LifecycleError::NotActive { .. }));

        gate.publish(a1.clone(), || Ok::<(), ExtError>(()))
            .expect("publish");
        let fake = lifecycle.runtime_for(&a1);
        fake.reply("command/invoke", json!("done"));
        let handle = lifecycle.ensure_running(&a1).await.expect("running");
        assert_eq!(handle.activation(), &a1);
        let answer = handle
            .reserve_call("command/invoke", Value::Null)
            .expect("queued")
            .await;
        assert_eq!(answer, Ok(json!("done")));

        let outcome = lifecycle
            .revoke_and_drain(
                &a1.instance,
                ExpectedActivation::Exactly(a1.activation.clone()),
                RevokeReason::Disabled,
            )
            .await
            .expect("revoked");
        assert_eq!(outcome.revoked, Some(a1.clone()));
        assert!(!gate.is_valid(&a1));
        assert_eq!(lifecycle.calls().len(), 3);
        assert_eq!(
            lifecycle.runtime_state(&a1.instance),
            RuntimeState::NotRunning
        );
    }

    #[tokio::test]
    async fn testing_fake_dispatcher_answers_and_records() {
        let dispatcher = FakeDispatcher::new();
        dispatcher.reply("folders/list", json!([]));
        let caller = process_call(activation("acme.board", "a1"));
        assert_eq!(
            dispatcher
                .dispatch(caller.clone(), "folders/list", Value::Null)
                .await,
            Ok(json!([]))
        );
        let unknown = dispatcher
            .dispatch(caller.clone(), "nope/nope", Value::Null)
            .await
            .expect_err("unknown");
        assert!(unknown.is(crate::error::ExtErrorCode::MethodNotFound));
        dispatcher
            .notify(caller, "log", json!({ "level": "info" }))
            .await;
        assert_eq!(dispatcher.calls().len(), 2);
        assert_eq!(dispatcher.notifications()[0].method, "log");
    }

    #[test]
    fn testing_fake_dev_link_reload_records() {
        let reload = FakeDevLinkReload::new();
        reload.request_reload(DevLinkReloadRequest {
            extension: crate::testing::ext_id("acme.board"),
            generation: crate::ids::LinkGeneration::new(2),
            changed: Vec::new(),
        });
        assert_eq!(reload.requests().len(), 1);
    }

    #[tokio::test]
    async fn testing_fake_lifecycle_start_publishes_and_revoke_withdraws() {
        use crate::testing::{activation_spec, minimal_manifest};

        let gate = Arc::new(RevocationGate::new());
        let source = FakeActivationSource::new();
        let lifecycle = FakeLifecycle::with_gate_and_source(Arc::clone(&gate), Arc::clone(&source));
        lifecycle.queue_activation_id(ActivationId::new("a1").expect("valid id"));
        let spec = activation_spec("acme.board", minimal_manifest("acme.board"));
        let token = SwitchToken::new(spec.instance.clone());

        let outcome = lifecycle
            .start(spec.clone(), token.clone())
            .await
            .expect("start");
        assert_eq!(outcome.activation, activation("acme.board", "a1"));
        assert!(gate.is_valid(&outcome.activation));
        assert!(source.current().is_current(&outcome.activation));

        let again = lifecycle
            .start(spec.clone(), token.clone())
            .await
            .expect_err("already active");
        assert!(matches!(again, LifecycleError::AlreadyActive { .. }));

        let revoked = lifecycle
            .revoke_and_drain(
                &spec.instance,
                ExpectedActivation::Current,
                RevokeReason::Disabled,
            )
            .await
            .expect("revoke");
        assert_eq!(revoked.revoked, Some(outcome.activation.clone()));
        assert!(!gate.is_valid(&outcome.activation));
        assert!(source.current().is_empty());

        token.revoke();
        let refused = lifecycle
            .start(spec.clone(), token)
            .await
            .expect_err("the token was revoked");
        assert!(matches!(refused, LifecycleError::SwitchRevoked { .. }));
        assert_eq!(gate.current(&spec.instance), None);

        let mut migrate = spec;
        migrate.mode = RunMode::Migrate;
        let mut value = Map::new();
        value.insert("team".to_owned(), json!("a"));
        let migrated = lifecycle
            .run_migration(
                migrate,
                MigrationRequest {
                    from_version: 1,
                    value: value.clone(),
                    set_secret_keys: std::collections::BTreeSet::new(),
                },
                SwitchToken::new(instance("acme.board")),
            )
            .await
            .expect("migrate");
        assert_eq!(migrated, value);
        assert_eq!(lifecycle.calls().len(), 5);
    }

    #[test]
    fn testing_activation_set_chain_order_puts_dev_links_by_id() {
        use crate::testing::{active_extension, minimal_manifest};

        let source = FakeActivationSource::new();
        for id in ["dev:b.b", "c.c", "a.a"] {
            let reference = activation(id, "1");
            let manifest = minimal_manifest(reference.instance.extension_id().as_str());
            source.activate(active_extension(reference, manifest));
        }
        let order: Vec<String> = source
            .current()
            .in_chain_order()
            .iter()
            .map(|active| active.instance().to_string())
            .collect();
        assert_eq!(order, ["a.a", "dev:b.b", "c.c"]);
        assert_eq!(source.current().version, 3);
    }
}
