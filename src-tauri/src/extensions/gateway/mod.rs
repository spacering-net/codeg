//! The host API gateway (extensions plan §6.1, §6.3): every call an extension
//! makes on Codeg — from its process (through the transport) or from one of
//! its iframe panels (through the frame bridge) — comes in here as an
//! `InboundDispatcher` call, is checked, and is handed to the method's
//! handler in [`methods`].
//!
//! Owner after wave 0: G0 (this file); M1–M3 (the handlers);
//! [`methods`]`/mod.rs` (the routing table) is the integrator's.
//!
//! # The checks, in order (all before any service lock is taken)
//!
//! 1. **Extensions are on**: the experimental switch (`unavailable` with
//!    `{"extensionsDisabled": true}` for every call, known method or not).
//! 2. **The method exists** and **the caller may call it from there**
//!    (process or iframe): `method_not_found` either way, whatever the state
//!    of the caller's activation.
//! 3. **It is sent as what it is**: a request with an id, a notification
//!    without (`invalid_request`). Params are not read yet.
//! 4. **The caller is admitted**:
//!    - a process in settings migration mode (plan §4) has no published
//!      activation (the lifecycle never publishes one): it is admitted while
//!      the lifecycle's migration run holds its activation and the switch
//!      behind the run still owns the instance
//!      (`ExtensionLifecycle::migration_is_live`, read synchronously as the
//!      call arrives, `unavailable` otherwise); it may then call `log` and
//!      `settings/get` only (`invalid_state` otherwise), and the gateway
//!      serves both itself, `settings/get` without secret values;
//!    - anyone else: the call's activation is the published one (the
//!      activation source and the gate agree), else `unavailable`; then
//!      `MethodSpec::authorize_call` against the caller's grants:
//!      **the capability** (`capability_denied`) and **not in a hook** for a
//!      mutating method (`invalid_state`; plan §6.3, and `ui/*` is allowed
//!      in a hook, deltas D73, already encoded in the table's
//!      `allowed_in_hook`).
//! 5. **The params** read as the method's params type (`invalid_params`), so
//!    a caller without the capability always gets `capability_denied`.
//!
//! The caller's identity is always the [`CallContext`] the transport or the
//! frame bridge built from the authenticated connection — never anything in
//! the params. Every handler derives namespaces (storage, secrets, settings)
//! and the `origin: extension:<instance>` of what it starts from it.
//!
//! # Handler signature (M1–M3 write against it)
//!
//! A request handler is
//! `pub async fn <name>(cx: &MethodContext<'_>, params: P) -> ExtResult<R>`
//! with `P` and `R` the method's params and result types from
//! `codeg_extension::api`. A notification handler (`ui/panelPost`,
//! `ui/statusBar`, `ui/navBadge`, `log`) is
//! `pub fn <name>(cx: &MethodContext<'_>, params: P) -> ExtResult<()>`:
//! synchronous and short, since notifications are handled one at a time in
//! arrival order. `methods/mod.rs` matches every `HostCall` variant to its
//! handler, so a method without a handler does not compile.

pub mod methods;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use async_trait::async_trait;
use codeg_extension::api::logging::{LogLevel, LogParams, MAX_LOG_MESSAGE_BYTES};
use codeg_extension::api::storage::{SettingsGetParams, SettingsValues};
use codeg_extension::api::{method_spec, surface_name, HostCall, MethodKind, MethodSpec, METHODS};
use codeg_extension::cli_wire::LogSource;
use codeg_extension::gate::RevocationGate;
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::runtime::{
    ActivationSource, ActiveExtension, CallContext, CallSurface, ExtensionLifecycle,
    InboundDispatcher, RunMode,
};
use codeg_extension::settings::{SecretInclusion, SettingsAccess};
use codeg_extension::{ExtError, ExtResult};
use codeg_harness::harness::extensions::ExtensionInstaller;
use serde_json::{json, Map, Value};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::contributions::ContributionStore;
use super::hooks::AutoAnswerLookup;
use super::runtime::process::LogSink;
use super::HostServices;
use crate::commands::experimental::ExtensionsSwitch;

/// The prefix of the `origin` Codeg records for what an extension starts
/// (conversations, prompts, permission answers): `extension:<instance>`
/// (plan §6.2 "调用者身份").
pub const ORIGIN_PREFIX: &str = "extension:";

/// The `origin` label of `instance`: `extension:acme.board`,
/// `extension:dev:acme.board`.
pub fn origin_label(instance: &InstanceId) -> String {
    format!("{ORIGIN_PREFIX}{instance}")
}

/// What the gateway and its handlers need.
pub struct GatewayDeps {
    /// The experimental switch: off means every call is `unavailable`.
    pub switch: ExtensionsSwitch,
    /// Codeg's services (database, connections, IM channels, emitter).
    pub services: Arc<HostServices>,
    /// The host's revocation gate (handlers that start something commit
    /// through it against the caller's activation).
    pub gate: Arc<RevocationGate>,
    /// The current activations.
    pub activations: Arc<dyn ActivationSource>,
    /// The lifecycle coordinator.
    pub lifecycle: Arc<dyn ExtensionLifecycle>,
    /// Settings, generation-checked (`settings/get`).
    pub settings: Arc<dyn SettingsAccess>,
    /// The contribution store (`ui/*`).
    pub contributions: Arc<ContributionStore>,
    /// The "answer permissions automatically" switches
    /// (`permissions/respond`).
    pub auto_answer: AutoAnswerLookup,
    /// The extensions' logs (`log`).
    pub logs: Arc<dyn LogSink>,
    /// The installer: the extension's own secrets (`secrets/*`) go through
    /// it, so the key index, `extensions.lock` and the one secret backend
    /// are shared with settings and uninstall (CCR M3-1).
    pub installer: Arc<ExtensionInstaller>,
}

/// What one method handler gets: who is calling (already checked) and the
/// gateway's services.
pub struct MethodContext<'a> {
    /// The call as the transport or the frame bridge received it.
    pub call: &'a CallContext,
    /// The caller's active extension (its manifest, grants, data directory),
    /// as published when the call was admitted.
    pub active: Arc<ActiveExtension>,
    /// The gateway's services.
    pub deps: &'a GatewayDeps,
    /// The gateway's per-instance limits.
    pub limits: &'a CallLimits,
}

/// How many database-bound calls of one instance run at once; the others
/// wait. The database pool has a handful of connections for all of Codeg,
/// and an extension may have dozens of calls in flight: without this one
/// busy extension could hold every connection.
pub const DB_CALLS_PER_INSTANCE: usize = 2;

/// How many notifications (`notify/toast`, `notify/system`,
/// `notify/channel` together) one instance may send at once; past it, and
/// past [`NOTIFY_PER_SECOND`] after that, a call is `rate_limited`. A loop
/// in an extension would otherwise flood the user with toasts, desktop
/// notifications or IM messages.
pub const NOTIFY_BURST: f64 = 5.0;

/// How many notifications per second one instance may send after its
/// [`NOTIFY_BURST`].
pub const NOTIFY_PER_SECOND: f64 = 1.0;

/// The gateway's per-instance limits: database-bound calls at once and the
/// notification rate. Entries live as long as the gateway (one small entry
/// per instance that ever called).
#[derive(Default)]
pub struct CallLimits {
    db: Mutex<HashMap<InstanceId, Arc<Semaphore>>>,
    notify: Mutex<HashMap<InstanceId, NotifyBucket>>,
}

/// A token bucket: `tokens` as of `at`.
struct NotifyBucket {
    tokens: f64,
    at: Instant,
}

impl CallLimits {
    /// Waits for one of `instance`'s [`DB_CALLS_PER_INSTANCE`] slots.
    pub async fn db_permit(&self, instance: &InstanceId) -> Option<OwnedSemaphorePermit> {
        let semaphore = Arc::clone(
            self.db
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(instance.clone())
                .or_insert_with(|| Arc::new(Semaphore::new(DB_CALLS_PER_INSTANCE))),
        );
        // Never closed, so always a permit.
        semaphore.acquire_owned().await.ok()
    }

    /// Takes one notification of `instance` at `now`; `rate_limited` when
    /// its bucket is empty.
    pub fn take_notification(&self, instance: &InstanceId, now: Instant) -> ExtResult<()> {
        let mut buckets = self.notify.lock().unwrap_or_else(PoisonError::into_inner);
        let bucket = buckets
            .entry(instance.clone())
            .or_insert_with(|| NotifyBucket {
                tokens: NOTIFY_BURST,
                at: now,
            });
        let elapsed = now.saturating_duration_since(bucket.at).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * NOTIFY_PER_SECOND).min(NOTIFY_BURST);
        bucket.at = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            Err(ExtError::rate_limited(format!(
                "extension {instance} sends notifications too fast: at most {NOTIFY_BURST} at once and {NOTIFY_PER_SECOND} per second"
            )))
        }
    }
}

/// Whether `call` is a short database query or write that takes one of the
/// caller's [`DB_CALLS_PER_INSTANCE`] slots. Calls that start or wait on
/// something else (prompts, agents, tasks starting, channels, git) do not:
/// holding a slot through them would stall the instance's quick reads.
fn db_bound(call: &HostCall) -> bool {
    matches!(
        call,
        HostCall::AgentsList(_)
            | HostCall::ConversationsList(_)
            | HostCall::ConversationsGet(_)
            | HostCall::ConversationsMessages(_)
            | HostCall::FoldersList(_)
            | HostCall::FoldersGet(_)
            | HostCall::TasksList(_)
            | HostCall::TasksGet(_)
            | HostCall::TasksAddNote(_)
            | HostCall::AutomationsList(_)
            | HostCall::StorageGet(_)
            | HostCall::StorageSet(_)
            | HostCall::StorageDelete(_)
            | HostCall::StorageKeys(_)
            | HostCall::UsageSummary(_)
            | HostCall::ConversationsAppendTimelineItem(_)
            | HostCall::ConversationsRemoveTimelineItem(_)
    )
}

impl MethodContext<'_> {
    /// The calling instance: the namespace of its storage, secrets and
    /// settings.
    pub fn instance(&self) -> &InstanceId {
        self.call.instance()
    }

    /// The calling activation: what anything the call starts is committed
    /// against.
    pub fn activation(&self) -> &ActivationRef {
        &self.call.activation
    }

    /// The `origin` label of what the call starts ([`origin_label`]).
    pub fn origin(&self) -> String {
        origin_label(self.instance())
    }
}

/// The gateway. One per host; the transport and the frame registry hold it
/// as `Arc<dyn InboundDispatcher>`.
pub struct Gateway {
    deps: GatewayDeps,
    limits: CallLimits,
}

impl Gateway {
    /// A gateway over `deps`.
    pub fn new(deps: GatewayDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            limits: CallLimits::default(),
        })
    }

    /// The gateway's services.
    pub fn deps(&self) -> &GatewayDeps {
        &self.deps
    }

    /// Admits a call from a published activation (check 4 of the module
    /// docs, normal mode): the switch is on and `ctx.activation` is the
    /// published activation of its instance (in the activation set and valid
    /// in the gate). Returns the caller's active extension.
    ///
    /// Synchronous and short: it only takes the brief read locks that copy
    /// the switch, the activation set and the gate's current entry, so it is
    /// safe to call before any service lock is taken. The snapshot can go
    /// stale right after; whatever the handler starts still commits through
    /// the gate against `ctx.activation`.
    ///
    /// Errors: `unavailable` ("extensions are off", with data
    /// `{"extensionsDisabled": true}`; "the extension was disabled or
    /// updated").
    pub fn admit(&self, ctx: &CallContext) -> ExtResult<Arc<ActiveExtension>> {
        if !self.deps.switch.is_on() {
            return Err(extensions_disabled());
        }
        let set = self.deps.activations.current();
        let active = match set.get(ctx.instance()) {
            Some(active) if set.is_current(&ctx.activation) => Arc::clone(active),
            Some(_) => {
                return Err(ExtError::unavailable(format!(
                    "extension {} was disabled or updated: activation {} is no longer current",
                    ctx.instance(),
                    ctx.activation.activation
                )))
            }
            None => {
                return Err(ExtError::unavailable(format!(
                    "extension {} is not active",
                    ctx.instance()
                )))
            }
        };
        if !self.deps.gate.is_valid(&ctx.activation) {
            return Err(ExtError::unavailable(format!(
                "extension {} was disabled or updated: activation {} was revoked",
                ctx.instance(),
                ctx.activation.activation
            )));
        }
        Ok(active)
    }

    /// Admits a call from a process in settings migration mode (check 4 of
    /// the module docs): the switch is on, the call's connection lives, and
    /// `ctx.activation` is a migration run the lifecycle still holds —
    /// `run_migration` has not returned and the switch that started it still
    /// owns the instance ([`ExtensionLifecycle::migration_is_live`]).
    ///
    /// The switch token is read as the call arrives, so a call made after
    /// the switch lost ownership is refused even while the transport is
    /// still being torn down (its `ctx.cancel` only fires then).
    /// Synchronous: a brief lock in the lifecycle, no service lock.
    ///
    /// Errors: `unavailable`.
    fn admit_migration(&self, ctx: &CallContext) -> ExtResult<()> {
        if !self.deps.switch.is_on() {
            return Err(extensions_disabled());
        }
        // CCR(G0-1)
        if ctx.cancel.is_cancelled() || !self.deps.lifecycle.migration_is_live(&ctx.activation) {
            return Err(migration_ended(ctx));
        }
        Ok(())
    }

    /// The method table's rules for `spec` against `active`'s grants
    /// (`MethodSpec::authorize_call`: the surface, the capability, the hook
    /// rule, the migration rule), with the gateway's own logging of refused
    /// calls.
    ///
    /// Pure apart from the log lines (deltas D73 is in the table's
    /// `allowed_in_hook`). A refusal writes one line to the extension's log
    /// and one to Codeg's (target `codeg_lib::extensions::gateway`), naming
    /// the method, never the params.
    ///
    /// Errors: `method_not_found` (the surface may not call it),
    /// `capability_denied`, `invalid_state` (in a hook, or migrating).
    pub fn authorize(
        &self,
        ctx: &CallContext,
        spec: &MethodSpec,
        active: &ActiveExtension,
    ) -> ExtResult<()> {
        check_grants(ctx, spec, active).map_err(|error| self.refused(ctx, spec, error, true))
    }

    /// The host methods `active`'s iframe panels may call: callable from a
    /// frame and granted (for `FrameDocument.methods` and `frame/ready`), in
    /// method table order.
    pub fn frame_methods(&self, active: &ActiveExtension) -> Vec<String> {
        METHODS
            .iter()
            .filter(|spec| spec.allows_surface(CallSurface::Frame))
            .filter(|spec| match spec.capability {
                None => true,
                Some(capability) => active.has_capability(capability),
            })
            .map(|spec| spec.name.to_owned())
            .collect()
    }

    /// Every check of a call, in the order of the module docs, before any
    /// handler runs and before any service lock is taken.
    ///
    /// `log_refusal`: whether a refusal by the table's rules (surface,
    /// capability, hook, migration) is logged here as by
    /// [`Gateway::authorize`]; notifications log every failure once
    /// themselves.
    fn check_call(
        &self,
        ctx: &CallContext,
        method: &str,
        params: Value,
        kind: MethodKind,
        log_refusal: bool,
    ) -> ExtResult<Admitted> {
        if !self.deps.switch.is_on() {
            return Err(extensions_disabled());
        }
        let Some(spec) = method_spec(method) else {
            return Err(ExtError::method_not_found(format!(
                "Codeg has no host method `{method}`"
            )));
        };
        if !spec.allows_surface(ctx.surface) {
            let error = ExtError::method_not_found(format!(
                "`{}` cannot be called from {}",
                spec.name,
                surface_name(ctx.surface)
            ));
            return Err(self.refused(ctx, spec, error, log_refusal));
        }
        if spec.kind != kind {
            return Err(wrong_kind(spec));
        }
        if ctx.mode == RunMode::Migrate {
            // The lifecycle never publishes a migration's activation (it is
            // `ExtensionLifecycle::run_migration`'s own process): the
            // lifecycle's migration run is what admits it, checked first as
            // `admit` is for everyone else. The table's migration rule runs
            // before any capability is looked at, so no grants are needed.
            self.admit_migration(ctx)?;
            spec.authorize_call(ctx, |_| false)
                .map_err(|error| self.refused(ctx, spec, error, log_refusal))?;
            return parse_call(spec, params, kind).map(Admitted::Migration);
        }
        let active = self.admit(ctx)?;
        if log_refusal {
            self.authorize(ctx, spec, &active)?;
        } else {
            check_grants(ctx, spec, &active)?;
        }
        let call = parse_call(spec, params, kind)?;
        Ok(Admitted::Active { call, active })
    }

    /// `error` for a call the table's rules refused, logged first when `log`
    /// (see [`Gateway::authorize`]).
    fn refused(
        &self,
        ctx: &CallContext,
        spec: &MethodSpec,
        error: ExtError,
        log: bool,
    ) -> ExtError {
        if log {
            self.deps.logs.append(
                ctx.instance(),
                LogLevel::Warn,
                LogSource::Host,
                &format!(
                    "refused the `{}` call from {}: {}",
                    spec.name,
                    surface_name(ctx.surface),
                    error
                ),
            );
            tracing::warn!(
                target: "codeg_lib::extensions::gateway",
                ext_id = %ctx.instance(),
                method = spec.name,
                surface = surface_name(ctx.surface),
                code = error.code.name(),
                "[extensions] refused a host call: {}",
                error.message
            );
        }
        error
    }

    /// Serves a request from a process in settings migration mode: only
    /// `settings/get`, and only the non-secret values (plan §4).
    async fn migration_request(&self, ctx: &CallContext, call: HostCall) -> ExtResult<Value> {
        match call {
            HostCall::SettingsGet(params) => {
                let values = self.migration_settings(ctx, params).await?;
                serde_json::to_value(SettingsValues { values }).map_err(|error| {
                    ExtError::internal(format!("serializing the settings failed: {error}"))
                })
            }
            other => Err(not_in_migration(other.spec())),
        }
    }

    /// The instance's settings without secret values, limited to
    /// `params.keys` when given.
    async fn migration_settings(
        &self,
        ctx: &CallContext,
        params: SettingsGetParams,
    ) -> ExtResult<Map<String, Value>> {
        let values = self
            .deps
            .settings
            .resolve(ctx.instance(), SecretInclusion::Exclude)
            .await?;
        // The run may have been taken over while the values were read: they
        // go to a live migration only.
        self.admit_migration(ctx)?;
        Ok(match params.keys {
            None => values,
            Some(keys) => values
                .into_iter()
                .filter(|(key, _)| keys.iter().any(|wanted| wanted.as_str() == key.as_str()))
                .collect(),
        })
    }

    /// Handles a notification from a process in settings migration mode:
    /// only `log`, into the instance's log.
    fn migration_notification(&self, ctx: &CallContext, call: HostCall) -> ExtResult<()> {
        match call {
            HostCall::Log(params) => {
                self.deps.logs.append(
                    ctx.instance(),
                    params.level,
                    LogSource::Log,
                    &log_line(&params),
                );
                Ok(())
            }
            other => Err(not_in_migration(other.spec())),
        }
    }
}

/// A call that passed every check.
enum Admitted {
    /// A call from a published activation, for its handler.
    Active {
        call: HostCall,
        active: Arc<ActiveExtension>,
    },
    /// A call from a process in settings migration mode (`log`,
    /// `settings/get`), served by the gateway itself: there is no published
    /// activation to hand a handler.
    Migration(HostCall),
}

/// The table's rules for `ctx` calling `spec` with `active`'s grants.
fn check_grants(ctx: &CallContext, spec: &MethodSpec, active: &ActiveExtension) -> ExtResult<()> {
    spec.authorize_call(ctx, |capability| active.has_capability(capability))
}

/// Reads `params` as `spec`'s params type. A request gets serde's reason
/// back; a notification's failure is only logged, and serde's reason can
/// quote the offending value, so it gets a fixed message instead.
fn parse_call(spec: &MethodSpec, params: Value, kind: MethodKind) -> ExtResult<HostCall> {
    HostCall::parse(spec.name, Some(params)).map_err(|error| match kind {
        MethodKind::Request => error,
        MethodKind::Notification => ExtError::new(
            error.code,
            format!("the params do not match `{}`'s params type", spec.name),
        ),
    })
}

/// What every call gets while "Experimental: Extensions" is off (the same
/// error and data as the command shells' `disabled_error`).
fn extensions_disabled() -> ExtError {
    ExtError::unavailable("Experimental: Extensions is off")
        .with_data(json!({ "extensionsDisabled": true }))
}

/// What a request gets when the extension cancels it or its activation is
/// revoked.
fn call_cancelled() -> ExtError {
    ExtError::unavailable("the call was cancelled")
}

/// What a call from a settings migration gets once the run is over: it
/// returned, its switch lost ownership, or its connection ended.
fn migration_ended(ctx: &CallContext) -> ExtError {
    ExtError::unavailable(format!(
        "the settings migration of extension {} has ended",
        ctx.instance()
    ))
}

/// The error for a request sent as a notification, or the other way round.
fn wrong_kind(spec: &MethodSpec) -> ExtError {
    match spec.kind {
        MethodKind::Notification => ExtError::invalid_request(format!(
            "`{}` is a notification: send it without an id",
            spec.name
        )),
        MethodKind::Request => {
            ExtError::invalid_request(format!("`{}` is a request: send it with an id", spec.name))
        }
    }
}

/// The error for a method a migrating process may not call (the table's
/// migration rule already refuses it; this guards the gateway's own
/// migration handlers).
fn not_in_migration(spec: &MethodSpec) -> ExtError {
    ExtError::invalid_state(format!(
        "`{}` cannot be called while the extension migrates its settings",
        spec.name
    ))
}

/// A `log` notification as one log line: the message cut to
/// [`MAX_LOG_MESSAGE_BYTES`], then the data as JSON.
fn log_line(params: &LogParams) -> String {
    let message = cut_to_char_boundary(&params.message, MAX_LOG_MESSAGE_BYTES);
    match &params.data {
        Some(data) => format!("{message} {data}"),
        None => message.to_owned(),
    }
}

/// `text`'s longest prefix of at most `max` bytes that ends on a character
/// boundary.
fn cut_to_char_boundary(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[async_trait]
impl InboundDispatcher for Gateway {
    async fn dispatch(
        &self,
        ctx: CallContext,
        method: &str,
        params: Value,
    ) -> Result<Value, ExtError> {
        // The handler first in each race: a call that finishes as it is
        // cancelled still answers with its result. A handler that must not
        // stop half-way moves that part into a task of its own (M1, M2);
        // dropping its future here only stops waiting for it.
        match self.check_call(&ctx, method, params, MethodKind::Request, true)? {
            Admitted::Active { call, active } => {
                let cx = MethodContext {
                    call: &ctx,
                    active,
                    deps: &self.deps,
                    limits: &self.limits,
                };
                let run = async {
                    let _slot = if db_bound(&call) {
                        self.limits.db_permit(ctx.instance()).await
                    } else {
                        None
                    };
                    methods::dispatch_request(&cx, call).await
                };
                tokio::select! {
                    biased;
                    result = run => result,
                    () = ctx.cancel.cancelled() => Err(call_cancelled()),
                }
            }
            Admitted::Migration(call) => {
                tokio::select! {
                    biased;
                    result = self.migration_request(&ctx, call) => result,
                    () = ctx.cancel.cancelled() => Err(call_cancelled()),
                }
            }
        }
    }

    async fn notify(&self, ctx: CallContext, method: &str, params: Value) {
        // Synchronous from here on: notifications are handled one at a time,
        // in arrival order, and never answered.
        let outcome = self
            .check_call(&ctx, method, params, MethodKind::Notification, false)
            .and_then(|admitted| match admitted {
                Admitted::Active { call, active } => {
                    let cx = MethodContext {
                        call: &ctx,
                        active,
                        deps: &self.deps,
                        limits: &self.limits,
                    };
                    methods::dispatch_notification(&cx, call)
                }
                Admitted::Migration(call) => self.migration_notification(&ctx, call),
            });
        if let Err(error) = outcome {
            self.deps.logs.append(
                ctx.instance(),
                LogLevel::Warn,
                LogSource::Host,
                &format!("dropped the `{method}` notification: {error}"),
            );
        }
    }
}

/// A test fixture for the gateway and its handlers (M1–M3 use it too).
#[cfg(test)]
pub(crate) mod testkit {
    use std::convert::Infallible;
    use std::sync::{Arc, Mutex, PoisonError};

    use codeg_extension::api::logging::LogLevel;
    use codeg_extension::cli_wire::LogSource;
    use codeg_extension::gate::{ExpectedActivation, RevocationGate};
    use codeg_extension::ids::{ActivationId, ActivationRef, InstanceId};
    use codeg_extension::runtime::{ActivationSource, CallContext, ExtensionLifecycle};
    use codeg_extension::settings::SettingsAccess;
    use codeg_extension::testing::settings::FakeSettingsAccess;
    use codeg_extension::testing::{
        active_extension, instance, minimal_manifest, process_call, FakeActivationSource,
        FakeLifecycle,
    };
    use codeg_extension::Capability;

    use super::{Gateway, GatewayDeps, MethodContext};
    use crate::app_state::AppState;
    use crate::commands::experimental::ExtensionsSwitch;
    use crate::extensions::contributions::{ContributionDeps, ContributionStore};
    use crate::extensions::hooks::AutoAnswerLookup;
    use crate::extensions::runtime::process::LogSink;

    /// A gateway that can run the handlers: real `HostServices` (those of
    /// `AppState::new_for_test`'s extension host), a switch that is on, a
    /// `FakeActivationSource`, a `FakeLifecycle`, a `FakeSettingsAccess`, a
    /// real `ContributionStore` and a recording log. The gateway has its own
    /// gate and switch; the app state's extension host stays off and is
    /// never started.
    pub(crate) struct GatewayFixture {
        pub gateway: Arc<Gateway>,
        pub state: AppState,
        pub activations: Arc<FakeActivationSource>,
        pub lifecycle: Arc<FakeLifecycle>,
        pub settings: Arc<FakeSettingsAccess>,
        pub logs: Arc<RecordingLogs>,
        pub data_dir: tempfile::TempDir,
    }

    /// One recorded log line: (instance, level, source, message).
    pub(crate) type LogLine = (InstanceId, LogLevel, LogSource, String);

    /// Records every `append`: (instance, level, source, message).
    #[derive(Default)]
    pub(crate) struct RecordingLogs {
        lines: Mutex<Vec<LogLine>>,
    }

    impl RecordingLogs {
        /// Every line so far, in order.
        pub(crate) fn lines(&self) -> Vec<LogLine> {
            self.lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl LogSink for RecordingLogs {
        fn append(&self, instance: &InstanceId, level: LogLevel, source: LogSource, message: &str) {
            self.lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((instance.clone(), level, source, message.to_owned()));
        }
    }

    /// A fresh fixture over an in-memory database and a temporary data
    /// directory.
    pub(crate) async fn fixture() -> GatewayFixture {
        let data_dir = tempfile::tempdir().expect("a temporary data directory");
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let state = AppState::new_for_test(db, data_dir.path().to_path_buf());
        let services = Arc::clone(state.extensions.services());

        let gate = Arc::new(RevocationGate::new());
        let activations = FakeActivationSource::new();
        let lifecycle =
            FakeLifecycle::with_gate_and_source(Arc::clone(&gate), Arc::clone(&activations));
        let settings = Arc::new(FakeSettingsAccess::new());
        let logs = Arc::new(RecordingLogs::default());

        let source: Arc<dyn ActivationSource> = activations.clone();
        let log_sink: Arc<dyn LogSink> = logs.clone();
        let lifecycle_dyn: Arc<dyn ExtensionLifecycle> = lifecycle.clone();
        let settings_dyn: Arc<dyn SettingsAccess> = settings.clone();
        let auto_answer: AutoAnswerLookup = Arc::new(|_: &InstanceId| false);
        let contributions = ContributionStore::new(ContributionDeps {
            gate: Arc::clone(&gate),
            activations: Arc::clone(&source),
            emitter: state.emitter.clone(),
            logs: Arc::clone(&log_sink),
            keep_pages: Arc::new(|_: &InstanceId| None),
        });

        let gateway = Gateway::new(GatewayDeps {
            switch: ExtensionsSwitch::new(true),
            services,
            gate,
            activations: source,
            lifecycle: lifecycle_dyn,
            settings: settings_dyn,
            contributions,
            auto_answer,
            logs: log_sink,
            installer: Arc::clone(state.extensions.installer()),
        });

        GatewayFixture {
            gateway,
            state,
            activations,
            lifecycle,
            settings,
            logs,
            data_dir,
        }
    }

    impl GatewayFixture {
        /// Publishes a new activation of `ext` (an instance id: `acme.board`
        /// or `dev:acme.board`) granted `caps`, in the activation source and
        /// in the gateway's gate (replacing any earlier activation of the
        /// instance), and returns it. Its manifest is the minimal one; its
        /// package and data directories are under the fixture's data
        /// directory (the data directory exists).
        pub(crate) fn activate(&self, ext: &str, caps: &[Capability]) -> ActivationRef {
            let instance = instance(ext);
            let activation = ActivationRef::new(instance.clone(), ActivationId::generate());
            let mut active = active_extension(
                activation.clone(),
                minimal_manifest(instance.extension_id().as_str()),
            );
            active.granted = caps.iter().copied().collect();
            let layout = self.state.extensions.layout();
            active.package_dir = self
                .data_dir
                .path()
                .join("packages")
                .join(if instance.is_dev() {
                    "dev"
                } else {
                    "installed"
                })
                .join(instance.extension_id().as_str());
            active.data_dir = layout.data_dir(&instance);
            std::fs::create_dir_all(&active.data_dir).expect("create the data directory");

            let gate = &self.gateway.deps().gate;
            // Nothing to drain: the fixture's activations run nothing.
            let _ = gate.revoke(&instance, &ExpectedActivation::Current);
            gate.publish(activation.clone(), || Ok::<(), Infallible>(()))
                .expect("publish the activation");
            self.activations.activate(active);
            activation
        }

        /// This activation's process call context (`process_call`: outside
        /// any hook, normal mode, a fresh cancellation token).
        pub(crate) fn call(&self, activation: &ActivationRef) -> CallContext {
            process_call(activation.clone())
        }

        /// The handlers' context for `call`, with the active extension
        /// published for its instance. Panics when the instance is not
        /// active.
        pub(crate) fn method_cx<'a>(&'a self, call: &'a CallContext) -> MethodContext<'a> {
            let active = self
                .activations
                .current()
                .get(call.instance())
                .cloned()
                .unwrap_or_else(|| panic!("{} is not active in the fixture", call.instance()));
            MethodContext {
                call,
                active,
                deps: self.gateway.deps(),
                limits: &self.gateway.limits,
            }
        }

        /// Turns the gateway's "Experimental: Extensions" switch on or off.
        pub(crate) fn set_switch(&self, on: bool) {
            self.gateway.deps().switch.set(on);
        }
    }
}

#[cfg(test)]
mod tests {
    // `super::*` brings the gateway's own imports (`HostCall`, `METHODS`,
    // `method_spec`, `LogLevel`, `LogSource`, `CallSurface`, `RunMode`,
    // `SecretInclusion`, `json`, …).
    use codeg_extension::api::Method;
    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::runtime::SwitchToken;
    use codeg_extension::settings::SettingsTarget;
    use codeg_extension::testing::settings::SettingsCall;
    use codeg_extension::{Capability, ExtErrorCode, LinkGeneration};
    use sea_orm::EntityTrait;

    use super::testkit::{fixture, GatewayFixture};
    use super::*;
    use crate::db::entities::{conversation, extension_storage};

    /// Params that read as `method`'s params type (checked by
    /// `gateway_every_method_without_its_capability_is_refused`), so a test
    /// reaches the checks after parsing.
    fn params_for(method: Method) -> Value {
        match method {
            Method::ConversationsList => json!({}),
            Method::ConversationsGet => json!({ "id": "c-1" }),
            Method::ConversationsMessages => json!({ "id": "c-1" }),
            Method::ConversationsCreate => json!({ "folderId": "1", "agent": "claude_code" }),
            Method::ConversationsSendPrompt => json!({ "id": "c-1", "text": "hello" }),
            Method::ConversationsCancel => json!({ "id": "c-1" }),
            Method::PermissionsRespond => json!({ "requestId": "r-1", "decision": "allow_once" }),
            Method::FoldersList => json!({}),
            Method::FoldersGet => json!({ "id": "1" }),
            Method::GitStatus => json!({ "folderId": "1" }),
            Method::GitHead => json!({ "folderId": "1" }),
            Method::TasksList => json!({}),
            Method::TasksGet => json!({ "id": "1" }),
            Method::TasksCreate => json!({ "folderId": "1", "title": "t", "prompt": "p" }),
            Method::TasksStart => json!({ "id": "1" }),
            Method::TasksCancel => json!({ "id": "1" }),
            Method::TasksAddNote => json!({ "id": "1", "text": "note" }),
            Method::AutomationsList => json!({}),
            Method::AutomationsCreate => {
                json!({ "name": "n", "prompt": "p", "agent": "claude_code" })
            }
            Method::AutomationsRunNow => json!({ "id": "1" }),
            Method::NotifySystem => json!({ "title": "t", "body": "b" }),
            Method::NotifyToast => json!({ "message": "m" }),
            Method::NotifyChannel => json!({ "text": "t" }),
            Method::UiOpenPanel => json!({ "panel": "main" }),
            Method::UiPanelPost => json!({ "panel": "main" }),
            Method::UiStatusBar => json!({ "id": "count", "text": "1" }),
            Method::UiNavBadge => json!({ "panel": "main", "count": 1 }),
            Method::StorageGet => json!({ "key": "k" }),
            Method::StorageSet => json!({ "key": "k", "value": 1 }),
            Method::StorageDelete => json!({ "key": "k" }),
            Method::StorageKeys => json!({}),
            Method::SettingsGet => json!({}),
            Method::SecretsGet => json!({ "key": "token" }),
            Method::SecretsSet => json!({ "key": "token", "value": "s" }),
            Method::SecretsDelete => json!({ "key": "token" }),
            Method::AgentsList => json!({}),
            Method::UsageSummary => json!({ "range": {} }),
            Method::Log => json!({ "level": "info", "message": "hello" }),
            Method::ConversationsAppendTimelineItem => json!({
                "conversationId": "c-1", "kind": "report", "id": "a", "data": {}
            }),
            Method::ConversationsRemoveTimelineItem => {
                json!({ "conversationId": "c-1", "kind": "report", "id": "a" })
            }
        }
    }

    fn spec_of(name: &str) -> &'static MethodSpec {
        method_spec(name).unwrap_or_else(|| panic!("no method {name}"))
    }

    fn params_of(name: &str) -> Value {
        params_for(spec_of(name).method)
    }

    fn code_of(result: &Result<Value, ExtError>) -> Option<ExtErrorCode> {
        result.as_ref().err().map(|error| error.code)
    }

    async fn conversation_rows(fx: &GatewayFixture) -> usize {
        conversation::Entity::find()
            .all(&fx.state.db.conn)
            .await
            .expect("read conversations")
            .len()
    }

    async fn storage_rows(fx: &GatewayFixture) -> Vec<extension_storage::Model> {
        extension_storage::Entity::find()
            .all(&fx.state.db.conn)
            .await
            .expect("read extension storage")
    }

    fn frame_call(fx: &GatewayFixture, activation: &ActivationRef) -> CallContext {
        CallContext {
            surface: CallSurface::Frame,
            frame: Some("frame-1".to_owned()),
            ..fx.call(activation)
        }
    }

    #[test]
    fn gateway_agents_list_takes_a_db_slot() {
        // Its known models are a DISTINCT over the whole conversation table.
        assert!(db_bound(&HostCall::AgentsList(Default::default())));
    }

    #[test]
    fn gateway_origin_label_names_the_instance() {
        let installed: InstanceId = "acme.board".parse().expect("valid instance");
        let dev: InstanceId = "dev:acme.board".parse().expect("valid instance");
        assert_eq!(origin_label(&installed), "extension:acme.board");
        assert_eq!(origin_label(&dev), "extension:dev:acme.board");
    }

    #[tokio::test]
    async fn gateway_unknown_method_is_method_not_found() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", Capability::ALL);

        let result = fx
            .gateway
            .dispatch(fx.call(&activation), "nope/nothing", json!({}))
            .await;
        assert_eq!(code_of(&result), Some(ExtErrorCode::MethodNotFound));

        // As a notification: dropped and logged, nothing else.
        fx.gateway
            .notify(fx.call(&activation), "nope/nothing", json!({}))
            .await;
        let lines = fx.logs.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].0, activation.instance);
        assert_eq!(lines[0].2, LogSource::Host);
        assert!(lines[0].3.contains("nope/nothing"), "{lines:?}");
        assert!(fx.lifecycle.calls().is_empty());
        assert!(fx.settings.calls().is_empty());
    }

    #[tokio::test]
    async fn gateway_invalid_params_are_rejected_before_any_handler() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[Capability::ConversationsRead]);

        for params in [json!([1]), json!({ "id": 5 }), json!("c-1")] {
            let result = fx
                .gateway
                .dispatch(fx.call(&activation), "conversations/get", params.clone())
                .await;
            assert_eq!(
                code_of(&result),
                Some(ExtErrorCode::InvalidParams),
                "{params}: {result:?}"
            );
        }
        // A write with bad params never reaches storage.
        let result = fx
            .gateway
            .dispatch(fx.call(&activation), "storage/set", json!({ "key": "k" }))
            .await;
        assert_eq!(code_of(&result), Some(ExtErrorCode::InvalidParams));
        assert!(storage_rows(&fx).await.is_empty());
        assert!(fx.lifecycle.calls().is_empty());
        assert!(
            fx.logs.lines().is_empty(),
            "invalid params are answered, not logged"
        );
    }

    #[tokio::test]
    async fn gateway_missing_capability_is_capability_denied() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[]);

        let marker = "do-not-log-this-param";
        let calls = [
            ("conversations/list", params_of("conversations/list")),
            (
                "tasks/create",
                json!({ "folderId": "1", "title": marker, "prompt": marker }),
            ),
            ("notify/toast", json!({ "message": marker })),
            ("agents/list", params_of("agents/list")),
        ];
        for (method, params) in calls.clone() {
            let result = fx
                .gateway
                .dispatch(fx.call(&activation), method, params)
                .await;
            assert_eq!(
                code_of(&result),
                Some(ExtErrorCode::CapabilityDenied),
                "{method}: {result:?}"
            );
        }

        // One warning per refusal in the extension's log, naming the method
        // and never the params.
        let lines = fx.logs.lines();
        assert_eq!(lines.len(), calls.len(), "{lines:?}");
        for ((instance, level, source, message), (method, _)) in lines.iter().zip(calls.iter()) {
            assert_eq!(instance, &activation.instance);
            assert_eq!(*level, LogLevel::Warn);
            assert_eq!(*source, LogSource::Host);
            assert!(message.contains(method), "{message}");
            assert!(!message.contains(marker), "{message}");
        }

        // The capability is checked before the params are read.
        let result = fx
            .gateway
            .dispatch(
                fx.call(&activation),
                "tasks/create",
                json!({ "folderId": 5 }),
            )
            .await;
        assert_eq!(code_of(&result), Some(ExtErrorCode::CapabilityDenied));
        assert!(fx.lifecycle.calls().is_empty());
    }

    #[tokio::test]
    async fn gateway_every_method_without_its_capability_is_refused() {
        let fx = fixture().await;
        let mut checked = 0;
        for spec in METHODS {
            // The sample params read as the method's params, so the refusal
            // below is the capability check's, not the parser's.
            HostCall::parse(spec.name, Some(params_for(spec.method)))
                .unwrap_or_else(|error| panic!("sample params of {}: {error}", spec.name));
            let Some(needed) = spec.capability else {
                continue;
            };
            let others: Vec<Capability> = Capability::ALL
                .iter()
                .copied()
                .filter(|capability| *capability != needed)
                .collect();
            let activation = fx.activate("acme.board", &others);
            let ctx = fx.call(&activation);
            if spec.is_request() {
                let result = fx
                    .gateway
                    .dispatch(ctx, spec.name, params_for(spec.method))
                    .await;
                assert_eq!(
                    code_of(&result),
                    Some(ExtErrorCode::CapabilityDenied),
                    "{}: {result:?}",
                    spec.name
                );
            } else {
                let before = fx.logs.lines().len();
                fx.gateway
                    .notify(ctx, spec.name, params_for(spec.method))
                    .await;
                let lines = fx.logs.lines();
                assert_eq!(lines.len(), before + 1, "{}: {lines:?}", spec.name);
                assert!(lines[before].3.contains("capability"), "{lines:?}");
            }
            checked += 1;
        }
        assert!(checked > 0, "the table has capability-gated methods");
        assert!(fx.lifecycle.calls().is_empty());
        assert_eq!(conversation_rows(&fx).await, 0);
    }

    #[tokio::test]
    async fn gateway_frame_surface_only_reaches_frame_methods() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", Capability::ALL);

        for method in [
            "secrets/get",
            "secrets/set",
            "settings/get",
            "permissions/respond",
        ] {
            let result = fx
                .gateway
                .dispatch(frame_call(&fx, &activation), method, params_of(method))
                .await;
            assert_eq!(
                code_of(&result),
                Some(ExtErrorCode::MethodNotFound),
                "{method}: {result:?}"
            );
        }
        assert!(fx.settings.calls().is_empty(), "settings/get never ran");

        // The surface comes before anything about the caller: a frame of an
        // activation that is no longer published gets `method_not_found`
        // too, and so does a process-only notification sent as a request.
        let stale = codeg_extension::testing::activation("acme.board", "gone");
        let result = fx
            .gateway
            .dispatch(
                frame_call(&fx, &stale),
                "secrets/get",
                params_of("secrets/get"),
            )
            .await;
        assert_eq!(
            code_of(&result),
            Some(ExtErrorCode::MethodNotFound),
            "{result:?}"
        );
        let result = fx
            .gateway
            .dispatch(
                frame_call(&fx, &activation),
                "ui/statusBar",
                params_of("ui/statusBar"),
            )
            .await;
        assert_eq!(
            code_of(&result),
            Some(ExtErrorCode::MethodNotFound),
            "{result:?}"
        );

        // A process-only notification from a frame is dropped and logged.
        let before = fx.logs.lines().len();
        fx.gateway
            .notify(
                frame_call(&fx, &activation),
                "ui/statusBar",
                params_of("ui/statusBar"),
            )
            .await;
        let lines = fx.logs.lines();
        assert_eq!(lines.len(), before + 1, "{lines:?}");
        assert!(lines[before].3.contains("frame"), "{lines:?}");

        // A frame-callable, granted method goes through to its handler.
        let result = fx
            .gateway
            .dispatch(
                frame_call(&fx, &activation),
                "storage/get",
                json!({ "key": "missing" }),
            )
            .await;
        assert_eq!(result.ok(), Some(json!({ "found": false })));
    }

    #[tokio::test]
    async fn gateway_mutating_call_in_hook_is_invalid_state_before_any_lock() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", Capability::ALL);
        let in_hook = || CallContext {
            in_hook: true,
            ..fx.call(&activation)
        };

        for method in [
            "conversations/sendPrompt",
            "conversations/create",
            "permissions/respond",
            "tasks/start",
            "tasks/create",
            "automations/runNow",
        ] {
            let result = fx
                .gateway
                .dispatch(in_hook(), method, params_of(method))
                .await;
            assert_eq!(
                code_of(&result),
                Some(ExtErrorCode::InvalidState),
                "{method}: {result:?}"
            );
        }
        // The handlers' services were never touched.
        assert!(fx.lifecycle.calls().is_empty());
        assert_eq!(conversation_rows(&fx).await, 0);
        assert!(fx
            .state
            .connection_manager
            .list_connections()
            .await
            .is_empty());

        // What a hook handler may still call (plan §6.3, deltas D73) passes
        // the gateway's checks.
        let active = fx.gateway.admit(&in_hook()).expect("admitted");
        for method in [
            "conversations/list",
            "log",
            "notify/toast",
            "storage/set",
            "settings/get",
            "secrets/get",
            "ui/openPanel",
            "ui/statusBar",
        ] {
            fx.gateway
                .authorize(&in_hook(), spec_of(method), &active)
                .unwrap_or_else(|error| panic!("{method} in a hook: {error}"));
        }
        // And reaches the handlers: a storage write and a status bar update.
        let result = fx
            .gateway
            .dispatch(in_hook(), "storage/set", json!({ "key": "k", "value": 1 }))
            .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(storage_rows(&fx).await.len(), 1);
        let before = fx.logs.lines().len();
        fx.gateway
            .notify(in_hook(), "ui/statusBar", params_of("ui/statusBar"))
            .await;
        let lines = fx.logs.lines();
        assert!(
            lines[before..]
                .iter()
                .all(|line| !line.3.contains("handling a hook")),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn gateway_migrate_mode_allows_only_log_and_settings_get() {
        let fx = fixture().await;
        // A migration's process serves an activation the lifecycle never
        // publishes (`ExtensionLifecycle::run_migration`).
        let migration = codeg_extension::testing::activation("dev:acme.board", "migration-1");
        let migrating = || CallContext {
            mode: RunMode::Migrate,
            ..fx.call(&migration)
        };
        fx.settings.add_instance(
            migration.instance.clone(),
            SettingsTarget::Dev {
                link: LinkGeneration::new(1),
            },
            None,
        );
        let mut stored = Map::new();
        stored.insert("color".to_owned(), json!("blue"));
        fx.settings.set_values(&migration.instance, stored);
        fx.settings
            .set_secret(&migration.instance, "token", "s3cret-value");
        let log_lines_of = |message: &str| {
            fx.logs
                .lines()
                .iter()
                .filter(|line| line.2 == LogSource::Log && line.3.contains(message))
                .count()
        };

        // Before the lifecycle runs it: nothing.
        let result = fx
            .gateway
            .dispatch(migrating(), "settings/get", json!({}))
            .await;
        assert_eq!(
            code_of(&result),
            Some(ExtErrorCode::Unavailable),
            "{result:?}"
        );
        fx.gateway
            .notify(
                migrating(),
                "log",
                json!({ "level": "info", "message": "too early" }),
            )
            .await;
        assert_eq!(log_lines_of("too early"), 0);

        // CCR(G0-1): the run, as `run_migration` holds it.
        let token = SwitchToken::new(migration.instance.clone());
        fx.lifecycle
            .begin_migration(migration.clone(), token.clone());

        for method in [
            "storage/get",
            "storage/set",
            "notify/toast",
            "conversations/list",
        ] {
            let result = fx
                .gateway
                .dispatch(migrating(), method, params_of(method))
                .await;
            assert_eq!(
                code_of(&result),
                Some(ExtErrorCode::InvalidState),
                "{method}: {result:?}"
            );
        }
        assert!(storage_rows(&fx).await.is_empty());
        let before = fx.logs.lines().len();
        fx.gateway
            .notify(migrating(), "ui/statusBar", params_of("ui/statusBar"))
            .await;
        let lines = fx.logs.lines();
        assert_eq!(lines.len(), before + 1, "{lines:?}");
        assert!(lines[before].3.contains("migrates"), "{lines:?}");

        // settings/get: the non-secret values only.
        let result = fx
            .gateway
            .dispatch(migrating(), "settings/get", json!({}))
            .await;
        assert_eq!(result.ok(), Some(json!({ "values": { "color": "blue" } })));
        let result = fx
            .gateway
            .dispatch(migrating(), "settings/get", json!({ "keys": ["token"] }))
            .await;
        assert_eq!(result.ok(), Some(json!({ "values": {} })));
        let calls = fx.settings.calls();
        assert!(!calls.is_empty());
        assert!(
            calls.iter().all(|call| matches!(
                call,
                SettingsCall::Resolve {
                    secrets: SecretInclusion::Exclude,
                    ..
                }
            )),
            "{calls:?}"
        );

        // log: one line in the instance's log.
        let before = fx.logs.lines().len();
        fx.gateway
            .notify(
                migrating(),
                "log",
                json!({ "level": "info", "message": "migrating now" }),
            )
            .await;
        let lines = fx.logs.lines();
        assert_eq!(lines.len(), before + 1, "{lines:?}");
        assert_eq!(lines[before].0, migration.instance);
        assert_eq!(lines[before].1, LogLevel::Info);
        assert_eq!(lines[before].2, LogSource::Log);
        assert!(lines[before].3.contains("migrating now"), "{lines:?}");

        // Once the migration's connection has ended, nothing more.
        let ended = migrating();
        ended.cancel.cancel();
        let result = fx.gateway.dispatch(ended, "settings/get", json!({})).await;
        assert_eq!(
            code_of(&result),
            Some(ExtErrorCode::Unavailable),
            "{result:?}"
        );

        // Once the switch has lost ownership, nothing more either, though
        // the connection (and its contexts' tokens) is still up.
        token.revoke();
        let result = fx
            .gateway
            .dispatch(migrating(), "settings/get", json!({}))
            .await;
        assert_eq!(
            code_of(&result),
            Some(ExtErrorCode::Unavailable),
            "{result:?}"
        );
        fx.gateway
            .notify(
                migrating(),
                "log",
                json!({ "level": "info", "message": "after the takeover" }),
            )
            .await;
        assert_eq!(log_lines_of("after the takeover"), 0);

        // Nor once `run_migration` has returned.
        let finished = codeg_extension::testing::activation("dev:acme.board", "migration-2");
        fx.lifecycle.begin_migration(
            finished.clone(),
            SwitchToken::new(finished.instance.clone()),
        );
        let finishing = || CallContext {
            mode: RunMode::Migrate,
            ..fx.call(&finished)
        };
        let result = fx
            .gateway
            .dispatch(finishing(), "settings/get", json!({}))
            .await;
        assert!(result.is_ok(), "{result:?}");
        fx.lifecycle.end_migration(&finished);
        let result = fx
            .gateway
            .dispatch(finishing(), "settings/get", json!({}))
            .await;
        assert_eq!(
            code_of(&result),
            Some(ExtErrorCode::Unavailable),
            "{result:?}"
        );
        fx.gateway
            .notify(
                finishing(),
                "log",
                json!({ "level": "info", "message": "after the run" }),
            )
            .await;
        assert_eq!(log_lines_of("after the run"), 0);
        // The queries are not lifecycle calls.
        assert!(fx.lifecycle.calls().is_empty());
    }

    #[tokio::test]
    async fn gateway_revoked_or_stale_activation_is_unavailable() {
        let fx = fixture().await;
        let write = || json!({ "key": "k", "value": 1 });
        let assert_unavailable = |result: &Result<Value, ExtError>| {
            let error = result.as_ref().expect_err("refused");
            assert!(error.is(ExtErrorCode::Unavailable), "{error:?}");
            assert_eq!(error.data, None, "not the switch: {error:?}");
        };

        // Revoked in the gate, still in the activation set.
        let first = fx.activate("acme.board", &[]);
        let _ = fx
            .gateway
            .deps()
            .gate
            .revoke(&first.instance, &ExpectedActivation::Current)
            .expect("revoke");
        let result = fx
            .gateway
            .dispatch(fx.call(&first), "storage/set", write())
            .await;
        assert_unavailable(&result);

        // Superseded by a newer activation.
        let second = fx.activate("acme.board", &[]);
        assert_ne!(first, second);
        let result = fx
            .gateway
            .dispatch(fx.call(&first), "storage/set", write())
            .await;
        assert_unavailable(&result);

        // No longer in the activation set (disabled), though the gate still
        // has it.
        fx.activations.deactivate(&second.instance);
        let result = fx
            .gateway
            .dispatch(fx.call(&second), "storage/set", write())
            .await;
        assert_unavailable(&result);

        // Never activated.
        let other = codeg_extension::testing::activation("other.ext", "a1");
        let result = fx
            .gateway
            .dispatch(fx.call(&other), "storage/set", write())
            .await;
        assert_unavailable(&result);

        // Notifications from a stale activation are dropped and logged.
        fx.gateway
            .notify(
                fx.call(&first),
                "log",
                json!({ "level": "info", "message": "stale" }),
            )
            .await;
        let lines = fx.logs.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].2, LogSource::Host);

        assert!(storage_rows(&fx).await.is_empty(), "nothing ran");
        assert!(fx.lifecycle.calls().is_empty());
    }

    #[tokio::test]
    async fn gateway_switch_off_refuses_every_call() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", Capability::ALL);
        fx.set_switch(false);

        let mut notifications = 0;
        for spec in METHODS {
            if spec.is_request() {
                let result = fx
                    .gateway
                    .dispatch(fx.call(&activation), spec.name, params_for(spec.method))
                    .await;
                let error = result.expect_err("refused");
                assert!(
                    error.is(ExtErrorCode::Unavailable),
                    "{}: {error:?}",
                    spec.name
                );
                assert_eq!(
                    error.data,
                    Some(json!({ "extensionsDisabled": true })),
                    "{}",
                    spec.name
                );
            } else {
                fx.gateway
                    .notify(fx.call(&activation), spec.name, params_for(spec.method))
                    .await;
                notifications += 1;
            }
        }
        // Before the method is even looked up.
        let error = fx
            .gateway
            .dispatch(fx.call(&activation), "nope/nothing", json!([]))
            .await
            .expect_err("refused");
        assert_eq!(error.data, Some(json!({ "extensionsDisabled": true })));
        let error = fx
            .gateway
            .admit(&fx.call(&activation))
            .expect_err("refused");
        assert!(error.is(ExtErrorCode::Unavailable));

        // Every notification was dropped (logged by the gateway, none
        // handled).
        let lines = fx.logs.lines();
        assert_eq!(lines.len(), notifications, "{lines:?}");
        assert!(
            lines.iter().all(|line| line.2 == LogSource::Host),
            "{lines:?}"
        );
        assert!(storage_rows(&fx).await.is_empty());
        assert_eq!(conversation_rows(&fx).await, 0);
        assert!(fx.lifecycle.calls().is_empty());
        assert!(fx.settings.calls().is_empty());
    }

    #[tokio::test]
    async fn gateway_identity_comes_from_the_context_not_the_params() {
        let fx = fixture().await;
        let caller = fx.activate("acme.board", &[]);
        let other = fx.activate("other.ext", &[]);

        let result = fx
            .gateway
            .dispatch(
                fx.call(&caller),
                "storage/set",
                json!({
                    "key": "k",
                    "value": "mine",
                    "instance": "other.ext",
                    "extension": "other.ext",
                    "activation": other.activation.as_str(),
                }),
            )
            .await;
        assert!(result.is_ok(), "{result:?}");

        let rows = storage_rows(&fx).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].instance_id, "acme.board");

        let mine = fx
            .gateway
            .dispatch(fx.call(&caller), "storage/get", json!({ "key": "k" }))
            .await;
        assert_eq!(mine.ok(), Some(json!({ "found": true, "value": "mine" })));
        let theirs = fx
            .gateway
            .dispatch(fx.call(&other), "storage/get", json!({ "key": "k" }))
            .await;
        assert_eq!(theirs.ok(), Some(json!({ "found": false })));

        // The handlers' view of the caller.
        let ctx = fx.call(&caller);
        let cx = fx.method_cx(&ctx);
        assert_eq!(cx.instance(), &caller.instance);
        assert_eq!(cx.activation(), &caller);
        assert_eq!(cx.origin(), "extension:acme.board");
    }

    #[tokio::test]
    async fn gateway_notifications_route_in_order_and_errors_are_logged() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[]);

        for message in ["one", "two"] {
            fx.gateway
                .notify(
                    fx.call(&activation),
                    "log",
                    json!({ "level": "info", "message": message }),
                )
                .await;
        }
        // Malformed: a panel id must be a string.
        fx.gateway
            .notify(fx.call(&activation), "ui/panelPost", json!({ "panel": 5 }))
            .await;
        fx.gateway
            .notify(
                fx.call(&activation),
                "log",
                json!({ "level": "warn", "message": "three" }),
            )
            .await;

        let lines = fx.logs.lines();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines.iter().all(|line| line.0 == activation.instance));
        assert_eq!(lines[0].2, LogSource::Log);
        assert!(lines[0].3.contains("one"), "{lines:?}");
        assert_eq!(lines[1].2, LogSource::Log);
        assert!(lines[1].3.contains("two"), "{lines:?}");
        assert_eq!(lines[2].1, LogLevel::Warn);
        assert_eq!(lines[2].2, LogSource::Host);
        assert!(lines[2].3.contains("ui/panelPost"), "{lines:?}");
        assert!(lines[2].3.contains("invalid_params"), "{lines:?}");
        assert_eq!(lines[3].1, LogLevel::Warn);
        assert_eq!(lines[3].2, LogSource::Log);
        assert!(lines[3].3.contains("three"), "{lines:?}");
    }

    #[tokio::test]
    async fn gateway_request_sent_as_notification_and_vice_versa_is_refused() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[]);

        for method in ["log", "ui/panelPost", "ui/statusBar", "ui/navBadge"] {
            let result = fx
                .gateway
                .dispatch(fx.call(&activation), method, params_of(method))
                .await;
            assert_eq!(
                code_of(&result),
                Some(ExtErrorCode::InvalidRequest),
                "{method}: {result:?}"
            );
        }
        assert!(
            fx.logs.lines().is_empty(),
            "the `log` request was not handled"
        );

        for method in ["storage/get", "storage/set"] {
            fx.gateway
                .notify(fx.call(&activation), method, params_of(method))
                .await;
        }
        let lines = fx.logs.lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].3.contains("storage/get"), "{lines:?}");
        assert!(lines[0].3.contains("invalid_request"), "{lines:?}");
        assert!(lines[1].3.contains("storage/set"), "{lines:?}");
        assert!(storage_rows(&fx).await.is_empty(), "storage/set never ran");

        // A request sent as a notification is refused before its params are
        // read, and a malformed notification is logged without them: no
        // param value reaches a log.
        fx.gateway
            .notify(
                fx.call(&activation),
                "secrets/set",
                json!({ "key": "token", "value": 987_654_321 }),
            )
            .await;
        fx.gateway
            .notify(
                fx.call(&activation),
                "log",
                json!({ "level": "info", "message": 123_456_789 }),
            )
            .await;
        let lines = fx.logs.lines();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[2].3.contains("invalid_request"), "{lines:?}");
        assert!(lines[3].3.contains("invalid_params"), "{lines:?}");
        assert!(
            lines
                .iter()
                .all(|line| !line.3.contains("987654321") && !line.3.contains("123456789")),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn gateway_frame_methods_are_frame_callable_and_granted() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[Capability::ConversationsRead]);
        let active = fx.gateway.admit(&fx.call(&activation)).expect("admitted");

        let methods = fx.gateway.frame_methods(&active);
        let has = |name: &str| methods.iter().any(|method| method == name);
        assert!(has("conversations/list"));
        assert!(has("storage/get"));
        assert!(has("ui/openPanel"));
        assert!(!has("tasks/list"), "not granted");
        assert!(!has("settings/get"), "process only");
        assert!(!has("secrets/get"), "process only");
        assert!(!has("log"), "process only");
        assert!(!has("ui/panelPost"), "process only");
        for name in &methods {
            let spec = spec_of(name);
            assert!(spec.allows_surface(CallSurface::Frame), "{name}");
            let granted = match spec.capability {
                None => true,
                Some(capability) => active.has_capability(capability),
            };
            assert!(granted, "{name}");
        }
        // In table order.
        let order: Vec<usize> = methods
            .iter()
            .map(|name| spec_of(name).method as usize)
            .collect();
        assert!(
            order.windows(2).all(|pair| pair[0] < pair[1]),
            "{methods:?}"
        );

        // Granted everything: every frame-callable method (29, K0a-2).
        let all = fx.activate("other.ext", Capability::ALL);
        let all = fx.gateway.admit(&fx.call(&all)).expect("admitted");
        let every = fx.gateway.frame_methods(&all);
        let expected: Vec<String> = METHODS
            .iter()
            .filter(|spec| spec.allows_surface(CallSurface::Frame))
            .map(|spec| spec.name.to_owned())
            .collect();
        assert_eq!(every, expected);
        assert_eq!(every.len(), 29);
    }

    #[test]
    fn gateway_notifications_are_rate_limited_per_instance() {
        let limits = CallLimits::default();
        let board = codeg_extension::testing::instance("acme.board");
        let other = codeg_extension::testing::instance("acme.other");
        let start = Instant::now();

        // The burst, then nothing until the bucket refills.
        for _ in 0..NOTIFY_BURST as usize {
            limits
                .take_notification(&board, start)
                .expect("within the burst");
        }
        let error = limits
            .take_notification(&board, start)
            .expect_err("past the burst");
        assert!(error.is(ExtErrorCode::RateLimited), "{error:?}");
        // Another instance has its own bucket.
        limits.take_notification(&other, start).expect("own bucket");

        // One more per second; the bucket never holds more than the burst.
        let later = start + std::time::Duration::from_secs(1);
        limits
            .take_notification(&board, later)
            .expect("refilled one");
        assert!(limits.take_notification(&board, later).is_err());
        let much_later = start + std::time::Duration::from_secs(3600);
        for _ in 0..NOTIFY_BURST as usize {
            limits
                .take_notification(&board, much_later)
                .expect("a full burst again");
        }
        assert!(limits.take_notification(&board, much_later).is_err());
    }

    #[tokio::test]
    async fn gateway_db_calls_of_one_instance_take_limited_slots() {
        let limits = CallLimits::default();
        let board = codeg_extension::testing::instance("acme.board");
        let other = codeg_extension::testing::instance("acme.other");

        let mut held = Vec::new();
        for _ in 0..DB_CALLS_PER_INSTANCE {
            held.push(limits.db_permit(&board).await.expect("a slot"));
        }
        // The instance's next call waits; another instance's does not.
        let waiting = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            limits.db_permit(&board),
        )
        .await;
        assert!(waiting.is_err(), "every slot is taken");
        let _other = limits.db_permit(&other).await.expect("its own slots");

        // A finished call frees its slot.
        held.pop();
        let _next =
            tokio::time::timeout(std::time::Duration::from_secs(10), limits.db_permit(&board))
                .await
                .expect("a slot was freed")
                .expect("a slot");
    }
}
