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
//! 1. **The method exists**: `HostCall::parse` finds it in the method table
//!    and reads its params (`method_not_found`, `invalid_params`).
//! 2. **The caller may call it from there**, **has the capability**, is
//!    **not in a hook** for a mutating method (plan §6.3; `ui/*` is allowed
//!    in a hook, plan deltas D73: it starts no agent and sends no prompt),
//!    and is **not migrating** for anything but `log` and `settings/get`:
//!    `MethodSpec::authorize_call` against the caller's granted set (the
//!    table's `allowed_in_hook` already encodes D73).
//! 3. **The extension is enabled and its consent current**: the experimental
//!    switch is on, and the call's activation is the published one (the
//!    activation source and the gate agree); otherwise `unavailable`.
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

use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::api::MethodSpec;
use codeg_extension::gate::RevocationGate;
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::runtime::{
    ActivationSource, ActiveExtension, CallContext, ExtensionLifecycle, InboundDispatcher,
};
use codeg_extension::settings::SettingsAccess;
use codeg_extension::{ExtError, ExtResult};
use serde_json::Value;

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
}

impl Gateway {
    /// A gateway over `deps`.
    pub fn new(deps: GatewayDeps) -> Arc<Self> {
        Arc::new(Self { deps })
    }

    /// The gateway's services.
    pub fn deps(&self) -> &GatewayDeps {
        &self.deps
    }

    /// Check 3 of the module docs for a call already authorized against the
    /// method table: the switch is on and `ctx.activation` is the published
    /// activation of its instance (in the activation set and valid in the
    /// gate). Returns the caller's active extension.
    ///
    /// Errors: `unavailable` ("extensions are off", "the extension was
    /// disabled or updated").
    pub fn admit(&self, ctx: &CallContext) -> ExtResult<Arc<ActiveExtension>> {
        // NOT_IMPLEMENTED(G0)
        let _ = ctx;
        Err(ExtError::not_implemented("G0"))
    }

    /// Checks 1–2 for `spec` against `active`'s grants
    /// (`MethodSpec::authorize_call`), with the gateway's own logging of
    /// refused calls.
    pub fn authorize(
        &self,
        ctx: &CallContext,
        spec: &MethodSpec,
        active: &ActiveExtension,
    ) -> ExtResult<()> {
        // NOT_IMPLEMENTED(G0)
        let _ = (ctx, spec, active);
        Err(ExtError::not_implemented("G0"))
    }

    /// The host methods `active`'s iframe panels may call: callable from a
    /// frame and granted (for `FrameDocument.methods` and `frame/ready`).
    pub fn frame_methods(&self, active: &ActiveExtension) -> Vec<String> {
        // NOT_IMPLEMENTED(G0)
        let _ = active;
        Vec::new()
    }
}

#[async_trait]
impl InboundDispatcher for Gateway {
    async fn dispatch(
        &self,
        ctx: CallContext,
        method: &str,
        params: Value,
    ) -> Result<Value, ExtError> {
        // NOT_IMPLEMENTED(G0)
        let _ = (ctx, method, params);
        Err(ExtError::not_implemented("G0"))
    }

    async fn notify(&self, ctx: CallContext, method: &str, params: Value) {
        // NOT_IMPLEMENTED(G0)
        let _ = (ctx, method, params);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_origin_label_names_the_instance() {
        let installed: InstanceId = "acme.board".parse().expect("valid instance");
        let dev: InstanceId = "dev:acme.board".parse().expect("valid instance");
        assert_eq!(origin_label(&installed), "extension:acme.board");
        assert_eq!(origin_label(&dev), "extension:dev:acme.board");
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_unknown_method_is_method_not_found() {
        // dispatch("nope/nothing"): method_not_found; no handler ran.
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_invalid_params_are_rejected_before_any_handler() {
        // conversations/get with params `[1]` and with `{"id": 5}`:
        // invalid_params.
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_missing_capability_is_capability_denied() {
        // An extension granted nothing calls conversations/list, tasks/create,
        // notify/toast, agents/list: each capability_denied.
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_every_method_without_its_capability_is_refused() {
        // For every Method with a capability: a caller lacking exactly that
        // capability is refused with capability_denied (plan §11.10 "未授权的
        // 调用一律拒绝").
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_frame_surface_only_reaches_frame_methods() {
        // A Frame-surface CallContext calling a process-only method:
        // method_not_found; a frame-callable granted one goes through.
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_mutating_call_in_hook_is_invalid_state_before_any_lock() {
        // in_hook = true: conversations/sendPrompt, permissions/respond,
        // tasks/start, automations/runNow → invalid_state, and the handler's
        // services were never touched; conversations/list, log, notify/toast,
        // storage/set, settings/get, secrets/get, ui/openPanel and
        // ui/statusBar still work (plan §6.3, deltas D73).
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_migrate_mode_allows_only_log_and_settings_get() {
        // mode Migrate: storage/get → invalid_state; log and settings/get go
        // through.
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_revoked_or_stale_activation_is_unavailable() {
        // A call whose activation is not the published one (revoked, or a
        // newer activation exists): unavailable, nothing ran.
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_switch_off_refuses_every_call() {
        // switch off: every method → unavailable with extensionsDisabled.
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_identity_comes_from_the_context_not_the_params() {
        // storage/set with params naming another extension: the value lands
        // in the caller's namespace.
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_notifications_route_in_order_and_errors_are_logged() {
        // notify(ui/panelPost) ×3: the store's commits happen in order; a
        // malformed one is logged to the extension's log and not answered.
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_request_sent_as_notification_and_vice_versa_is_refused() {
        // dispatch("log") → invalid_request; notify("storage/get") → logged
        // and dropped.
    }

    #[tokio::test]
    #[ignore = "G0: pending"]
    async fn gateway_frame_methods_are_frame_callable_and_granted() {
        // frame_methods for an extension granted conversations:read lists
        // conversations/list (frame-callable) and not tasks/list (not
        // granted).
    }
}
