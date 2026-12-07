//! What every hook shares (extensions plan §7.1): who takes part, running one
//! extension's handler inside the chain budget, and how a failure becomes a
//! trace entry.
//!
//! Owner after wave 0: H.

use std::sync::Arc;
use std::time::Duration;

use codeg_extension::capability::HookEvent;
use codeg_extension::hooks::{HookAction, HookFailure, HookPayload, HookTraceEntry};
use codeg_extension::manifest::{HookContribution, HookOnError};
use codeg_extension::protocol::HookOutput;
use codeg_extension::runtime::{ActivationSet, ActiveExtension, ExtensionLifecycle};
use tokio::time::Instant;

use super::HandlerLookup;

/// The whole chain's budget (10 s).
pub const CHAIN_BUDGET: Duration = codeg_extension::protocol::HOOK_CHAIN_BUDGET;

/// How long a resident process that is still starting is waited for (5 s).
pub const STARTUP_WAIT: Duration = codeg_extension::protocol::HOOK_STARTUP_WAIT;

/// One extension taking part in a chain.
#[derive(Debug, Clone)]
pub struct Participant {
    /// The active extension.
    pub active: Arc<ActiveExtension>,
    /// Its declaration of the hook (`onError`, `timeoutMs`).
    pub hook: HookContribution,
}

impl Participant {
    /// The participant's own time limit (declared, capped at 10 s).
    pub fn timeout(&self) -> Duration {
        self.hook.timeout()
    }

    /// Whether a failure denies the action.
    pub fn denies_on_error(&self) -> bool {
        self.hook.on_error == HookOnError::Deny
    }
}

/// The participants of `event` in `set`, in chain order: the extensions that
/// declare the hook, hold its capability, and whose process — once it has
/// run — registered a handler for it (`handlers`). An extension whose
/// process has not run yet takes part (its start is waited for).
pub fn participants(
    set: &ActivationSet,
    event: HookEvent,
    handlers: &HandlerLookup,
) -> Vec<Participant> {
    // NOT_IMPLEMENTED(H)
    let _ = (set, event, handlers);
    Vec::new()
}

/// How one participant's run ended.
#[derive(Debug, Clone, PartialEq)]
pub enum StepOutcome {
    /// It answered with this output (already decoded for the hook).
    Answered(HookOutput),
    /// It failed.
    Failed {
        /// How.
        failure: HookFailure,
        /// Detail for the trace and the extension's log.
        message: String,
    },
}

/// Runs one participant: `ensure_running` (at most [`STARTUP_WAIT`], and
/// never past `deadline`), then `hook/run` with `payload`, limited to the
/// participant's timeout and what is left until `deadline`; decodes the
/// answer with `HookOutput::decode`. Never fails: every failure is a
/// [`StepOutcome::Failed`]. Holds no lock across its awaits.
pub async fn run_participant(
    lifecycle: &dyn ExtensionLifecycle,
    participant: &Participant,
    payload: &HookPayload,
    deadline: Instant,
) -> StepOutcome {
    // NOT_IMPLEMENTED(H)
    let _ = (lifecycle, participant, payload, deadline);
    StepOutcome::Failed {
        failure: HookFailure::NotRunning,
        message: "the hook chain is not implemented yet".to_owned(),
    }
}

/// The trace entry of a failed participant (`denied` per its `onError`).
pub fn failure_trace(
    participant: &Participant,
    failure: HookFailure,
    message: &str,
) -> HookTraceEntry {
    // NOT_IMPLEMENTED(H)
    let _ = (participant, failure, message);
    HookTraceEntry {
        instance: participant.active.instance().clone(),
        activation: participant.active.activation.activation.clone(),
        hook: participant.hook.event,
        action: HookAction::Failed {
            failure,
            message: String::new(),
            denied: false,
        },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "H: pending"]
    fn hooks_chain_participants_filter_by_declaration_capability_and_handler() {
        // Three active extensions: one declaring prompt.before with
        // hooks:prompt, one declaring it without the capability (impossible
        // after validation, but defended), one whose process registered no
        // handler for it: only the first takes part.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_chain_participants_are_in_chain_order() {
        // acme.b, dev:acme.a, acme.a: participants come out acme.a,
        // dev:acme.a, acme.b.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_chain_run_participant_sends_hook_run_with_the_payload() {
        // A FakeRuntime answering hook/run: the request's params are the
        // HookPayload's JSON ({"event": "prompt.before", "payload": {…}}); the
        // answer decodes into HookOutput::PromptBefore.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_chain_null_result_is_no_change() {
        // A handler answering null: Answered with the default output.
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "H: pending"]
    async fn hooks_chain_run_participant_respects_the_deadline() {
        // A deadline 1 s away and a 3 s handler limit: Failed Timeout after
        // 1 s; the request was cancelled ($/cancelRequest recorded).
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_chain_error_and_not_running_are_failures() {
        // The runtime answers an error: Failed Error; ensure_running fails:
        // Failed NotRunning.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_chain_failure_trace_follows_on_error() {
        // onError deny: trace Failed {denied: true}; pass: denied false; the
        // message is kept.
    }
}
