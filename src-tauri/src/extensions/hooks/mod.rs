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
//!   `onError: pass` (go on) or `deny`.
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

use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::capability::HookEvent;
use codeg_extension::gate::RevocationGate;
use codeg_extension::hooks::{
    ExtensionHooks, HostToolBeforeInput, HostToolHookResult, PermissionHookResult,
    PermissionRequestInput, PromptBeforeInput, PromptHookResult, SessionOpenHookResult,
    SessionOpenInput,
};
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::protocol::Handlers;
use codeg_extension::runtime::{ActivationSource, ExtensionLifecycle};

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
    /// The "answer permissions automatically" switches.
    pub auto_answer: AutoAnswerLookup,
    /// Where per-extension failures and dropped fields are logged.
    pub logs: Arc<dyn LogSink>,
}

/// The hook chain. One per host.
pub struct HookChain {
    // Skeleton (H): read once the chain is implemented.
    #[allow(dead_code)]
    deps: HookChainDeps,
}

impl HookChain {
    /// A chain over `deps`.
    pub fn new(deps: HookChainDeps) -> Arc<Self> {
        Arc::new(Self { deps })
    }

    /// The chain's dependencies (for the per-hook modules).
    pub fn deps(&self) -> &HookChainDeps {
        &self.deps
    }
}

#[async_trait]
impl ExtensionHooks for HookChain {
    fn enabled(&self) -> bool {
        // NOT_IMPLEMENTED(H)
        false
    }

    fn handles(&self, event: HookEvent) -> bool {
        // NOT_IMPLEMENTED(H)
        let _ = event;
        false
    }

    fn auto_answer_permissions(&self, instance: &InstanceId) -> bool {
        // NOT_IMPLEMENTED(H)
        let _ = instance;
        false
    }

    async fn session_open_before(&self, input: SessionOpenInput) -> SessionOpenHookResult {
        // NOT_IMPLEMENTED(H)
        let _ = input;
        SessionOpenHookResult::default()
    }

    async fn prompt_before(&self, input: PromptBeforeInput) -> PromptHookResult {
        // NOT_IMPLEMENTED(H)
        let _ = input;
        PromptHookResult::default()
    }

    async fn permission_request(&self, input: PermissionRequestInput) -> PermissionHookResult {
        // NOT_IMPLEMENTED(H)
        let _ = input;
        PermissionHookResult::default()
    }

    async fn host_tool_before(&self, input: HostToolBeforeInput) -> HostToolHookResult {
        // NOT_IMPLEMENTED(H)
        let _ = input;
        HostToolHookResult::default()
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_switch_off_is_disabled_and_neutral() {
        // switch off, an active extension handling every hook: enabled() and
        // handles() are false; each async method returns the Default result
        // without sending any hook/run.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_handles_only_with_declared_granted_and_registered_hook() {
        // handles(prompt.before) is true only when an active extension
        // declares the hook, holds hooks:prompt, and (once its process ran)
        // registered a handler for it.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_auto_answer_permissions_reads_the_table() {
        // auto_answer_permissions follows the AutoAnswerLookup; false while
        // the switch is off.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_chain_runs_in_extension_id_order_installed_before_dev() {
        // acme.b, acme.a and dev:acme.a all rewrite the prompt by appending
        // their id: the final text ends "acme.a dev:acme.a acme.b" (plan
        // §11.10 "链式顺序").
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_first_deny_stops_the_chain() {
        // acme.a denies: acme.b is never asked; the result's deny names acme.a
        // and the trace has one Denied entry.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_on_error_pass_goes_on_and_deny_denies() {
        // acme.a fails (error) with onError pass: the chain goes on, trace
        // Failed {denied: false}; with onError deny: the action is denied,
        // trace Failed {denied: true} (plan §11.10 "两种 onError").
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "H: pending"]
    async fn hooks_per_hook_timeout_and_chain_budget() {
        // A handler that never answers with timeoutMs 3000: Timeout after 3 s;
        // four 3 s handlers: the fourth gets only the remaining 1 s of the
        // 10 s budget, later ones are skipped as Timeout.
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "H: pending"]
    async fn hooks_waits_at_most_five_seconds_for_a_starting_resident_process() {
        // ensure_running held for 6 s: the participant fails NotRunning after
        // 5 s and onError applies.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_result_deps_are_every_participant_activation() {
        // Two participants, one changing nothing: deps lists both
        // activations, sorted.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_invalid_result_is_a_failure_and_dropped_fields_are_traced() {
        // A result that does not decode: InvalidResult failure; a result with
        // an over-long instruction: that entry dropped, trace Dropped.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_never_commit_and_never_hold_a_lock_across_the_chain() {
        // A gate revocation of a participant while its handler runs proceeds
        // at once (the chain holds no gate lock); the returned result still
        // lists the revoked activation in deps for the seam to reject.
    }
}
