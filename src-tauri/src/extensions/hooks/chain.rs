//! What every hook shares (extensions plan §7.1): who takes part, running one
//! extension's handler inside the chain budget, and how a failure becomes a
//! trace entry.
//!
//! Owner after wave 0: H.

use std::sync::Arc;
use std::time::Duration;

use codeg_extension::api::logging::LogLevel;
use codeg_extension::capability::HookEvent;
use codeg_extension::cli_wire::LogSource;
use codeg_extension::hooks::{HookAction, HookDeps, HookFailure, HookPayload, HookTraceEntry};
use codeg_extension::manifest::{HookContribution, HookOnError};
use codeg_extension::protocol::{HookOutput, HOOK_RUN};
use codeg_extension::runtime::{
    ActivationSet, ActiveExtension, ExtensionLifecycle, RequestOptions,
};
use codeg_extension::ExtErrorCode;
use codeg_history::acp::agent_mentions::ROUTE_FRAME_SEPARATOR;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{HandlerLookup, HookChain};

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
    set.in_chain_order()
        .into_iter()
        .filter_map(|active| {
            let hook = active
                .manifest
                .contributes
                .hooks
                .iter()
                .find(|hook| hook.event == event)?
                .clone();
            // Manifest validation already ties each hook to its capability;
            // the grant is checked again because the user may have granted
            // less than the manifest asks for.
            if !active.has_capability(event.required_capability()) {
                return None;
            }
            if let Some(registered) = (handlers.as_ref())(&active.activation) {
                if !registered.hooks.contains(&event) {
                    return None;
                }
            }
            Some(Participant { active, hook })
        })
        .collect()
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

fn failed(failure: HookFailure, message: String) -> StepOutcome {
    StepOutcome::Failed { failure, message }
}

/// What is left of the time until `deadline` (zero once it passed).
fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn budget_spent() -> String {
    format!(
        "the hook chain's {} s budget was spent before this extension's turn",
        CHAIN_BUDGET.as_secs()
    )
}

fn timed_out(limit: Duration) -> String {
    format!(
        "the extension did not answer within {} ms",
        limit.as_millis()
    )
}

/// Runs one participant: `ensure_running` (at most [`STARTUP_WAIT`], and
/// never past `deadline`), then `hook/run` with `payload`, limited to the
/// participant's timeout and what is left until `deadline`; decodes the
/// answer with `HookOutput::decode`. Never fails: every failure is a
/// [`StepOutcome::Failed`]. Holds no lock across its awaits.
///
/// When nothing is left until `deadline`, nothing is sent and the
/// participant fails with [`HookFailure::Timeout`]. Dropping the returned
/// future cancels a request in flight (the host then sends
/// `$/cancelRequest`).
pub async fn run_participant(
    lifecycle: &dyn ExtensionLifecycle,
    participant: &Participant,
    payload: &HookPayload,
    deadline: Instant,
) -> StepOutcome {
    let event = payload.event();
    let activation = &participant.active.activation;

    let startup = remaining(deadline).min(STARTUP_WAIT);
    if startup.is_zero() {
        return failed(HookFailure::Timeout, budget_spent());
    }
    let handle = match tokio::time::timeout(startup, lifecycle.ensure_running(activation)).await {
        Ok(Ok(handle)) => handle,
        Ok(Err(error)) => {
            return failed(
                HookFailure::NotRunning,
                format!("the extension's process is not running: {error}"),
            );
        }
        Err(_elapsed) => {
            return failed(
                HookFailure::NotRunning,
                format!(
                    "the extension's process did not start within {} ms",
                    startup.as_millis()
                ),
            );
        }
    };

    let params = match serde_json::to_value(payload) {
        Ok(params) => params,
        Err(error) => {
            return failed(
                HookFailure::Error,
                format!("the hook input could not be encoded: {error}"),
            );
        }
    };

    let limit = participant.timeout().min(remaining(deadline));
    if limit.is_zero() {
        return failed(HookFailure::Timeout, budget_spent());
    }
    // Cancels the request explicitly when this future ends early (the chain
    // is abandoned, or the outer timeout below fires first), so the
    // extension is told with `$/cancelRequest` rather than left working.
    let cancel = CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let options = RequestOptions::with_timeout(limit).cancelled_by(cancel);
    // The request carries its own timeout; the outer one only guarantees the
    // chain budget even if a transport were slow to honour it.
    let answer = match tokio::time::timeout(limit, handle.request(HOOK_RUN, params, options)).await
    {
        Ok(Ok(answer)) => answer,
        Ok(Err(error)) if error.is(ExtErrorCode::Timeout) => {
            return failed(HookFailure::Timeout, timed_out(limit));
        }
        Ok(Err(error)) => return failed(HookFailure::Error, error.to_string()),
        Err(_elapsed) => return failed(HookFailure::Timeout, timed_out(limit)),
    };

    match HookOutput::decode(event, answer) {
        Ok(output) if output.event() == event => StepOutcome::Answered(output),
        Ok(output) => failed(
            HookFailure::InvalidResult,
            format!(
                "the answer is a {} result, not a {} one",
                output.event().as_str(),
                event.as_str()
            ),
        ),
        Err(error) => failed(
            HookFailure::InvalidResult,
            format!(
                "the answer does not match the {} result: {error}",
                event.as_str()
            ),
        ),
    }
}

/// The trace entry of `participant` doing `action`.
pub(super) fn trace_entry(participant: &Participant, action: HookAction) -> HookTraceEntry {
    HookTraceEntry {
        instance: participant.active.instance().clone(),
        activation: participant.active.activation.activation.clone(),
        hook: participant.hook.event,
        action,
    }
}

/// The trace entry of a failed participant (`denied` per its `onError`).
pub fn failure_trace(
    participant: &Participant,
    failure: HookFailure,
    message: &str,
) -> HookTraceEntry {
    trace_entry(
        participant,
        HookAction::Failed {
            failure,
            message: message.to_owned(),
            denied: participant.denies_on_error(),
        },
    )
}

fn failure_name(failure: HookFailure) -> &'static str {
    match failure {
        HookFailure::Error => "error",
        HookFailure::Timeout => "timeout",
        HookFailure::InvalidResult => "invalid result",
        HookFailure::NotRunning => "not running",
    }
}

/// Removes the route separator from text an extension produced, so that
/// only Codeg can write frames (plan §7.3).
pub(super) fn strip_route_separator(text: &mut String) {
    text.retain(|c| c != ROUTE_FRAME_SEPARATOR);
}

/// Appends the trace entries of `actions` by `participant` to `trace`, and
/// logs dropped fields to the extension's log.
pub(super) fn record(
    chain: &HookChain,
    participant: &Participant,
    actions: Vec<HookAction>,
    trace: &mut Vec<HookTraceEntry>,
) {
    for action in actions {
        if let HookAction::Dropped { fields } = &action {
            chain.deps().logs.append(
                participant.active.instance(),
                LogLevel::Warn,
                LogSource::Host,
                &format!(
                    "{}: ignored {} of the answer (outside what the hook may change, or over its limits)",
                    participant.hook.event.as_str(),
                    fields.join(", ")
                ),
            );
        }
        trace.push(trace_entry(participant, action));
    }
}

/// How one participant's turn ended, for the hook's merge rule.
pub(super) enum Step {
    /// It answered with this hook's output.
    Answered(HookOutput),
    /// It failed; the failure is already traced and logged.
    Failed {
        /// Detail (the reason given when the failure denies).
        message: String,
        /// Whether its `onError` denies the action.
        denies: bool,
    },
}

/// One run of a chain: the activation snapshot it started from, its
/// participants and its deadline. Holds no lock: only the copied-out
/// `Arc<ActivationSet>` is kept across the awaits.
pub(super) struct ChainRun {
    /// The activations as the chain started.
    pub(super) set: Arc<ActivationSet>,
    /// The participants, in chain order (a hook may narrow them further).
    pub(super) participants: Vec<Participant>,
    /// When the whole chain's budget runs out.
    pub(super) deadline: Instant,
}

impl ChainRun {
    /// Takes one snapshot of the activations and the participants of
    /// `event`; the budget starts now.
    pub(super) fn start(chain: &HookChain, event: HookEvent) -> Self {
        let deps = chain.deps();
        let set = deps.activations.current();
        let participants = participants(&set, event, &deps.handlers);
        Self {
            set,
            participants,
            deadline: Instant::now() + CHAIN_BUDGET,
        }
    }

    /// Runs `participant` with `payload`: adds its activation to `deps`,
    /// and on failure traces and logs it.
    pub(super) async fn step(
        &self,
        chain: &HookChain,
        participant: &Participant,
        payload: &HookPayload,
        deps: &mut HookDeps,
        trace: &mut Vec<HookTraceEntry>,
    ) -> Step {
        deps.insert(participant.active.activation.clone());
        let outcome = run_participant(
            chain.deps().lifecycle.as_ref(),
            participant,
            payload,
            self.deadline,
        )
        .await;
        match outcome {
            StepOutcome::Answered(output) => Step::Answered(output),
            StepOutcome::Failed { failure, message } => {
                let denies = participant.denies_on_error();
                trace.push(failure_trace(participant, failure, &message));
                chain.deps().logs.append(
                    participant.active.instance(),
                    LogLevel::Warn,
                    LogSource::Host,
                    &format!(
                        "{} failed ({}): {message}; {}",
                        participant.hook.event.as_str(),
                        failure_name(failure),
                        if denies {
                            "denied the action (onError: deny)"
                        } else {
                            "carried on (onError: pass)"
                        }
                    ),
                );
                Step::Failed { message, denies }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use codeg_extension::hooks::PromptBeforeOutput;
    use codeg_extension::ids::ActivationRef;
    use codeg_extension::protocol::Handlers;
    use codeg_extension::runtime::LifecycleError;
    use codeg_extension::testing::{self, FakeLifecycle};
    use codeg_extension::ExtError;
    use serde_json::json;

    use super::super::tests::{extension, hook, prompt_input};
    use super::*;

    fn set_of(extensions: Vec<ActiveExtension>) -> ActivationSet {
        ActivationSet {
            version: 1,
            active: extensions
                .into_iter()
                .map(|active| (active.activation.instance.clone(), Arc::new(active)))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    fn no_handlers() -> HandlerLookup {
        Arc::new(|_: &ActivationRef| -> Option<Handlers> { None })
    }

    fn ids(participants: &[Participant]) -> Vec<String> {
        participants
            .iter()
            .map(|participant| participant.active.instance().to_string())
            .collect()
    }

    fn prompt_participant(id: &str) -> Participant {
        let active = extension(id, vec![hook(HookEvent::PromptBefore)], Vec::new());
        Participant {
            active: Arc::new(active),
            hook: hook(HookEvent::PromptBefore),
        }
    }

    fn prompt_payload() -> HookPayload {
        HookPayload::PromptBefore(prompt_input("hi"))
    }

    #[test]
    fn hooks_chain_participants_filter_by_declaration_capability_and_handler() {
        let declared = extension("acme.a", vec![hook(HookEvent::PromptBefore)], Vec::new());
        let mut ungranted = extension("acme.b", vec![hook(HookEvent::PromptBefore)], Vec::new());
        ungranted.granted = BTreeSet::new();
        let unregistered = extension("acme.c", vec![hook(HookEvent::PromptBefore)], Vec::new());
        let undeclared = extension(
            "acme.d",
            vec![hook(HookEvent::PermissionRequest)],
            Vec::new(),
        );
        let unregistered_activation = unregistered.activation.clone();
        let set = set_of(vec![declared, ungranted, unregistered, undeclared]);

        let handlers: HandlerLookup =
            Arc::new(move |activation: &ActivationRef| -> Option<Handlers> {
                if *activation == unregistered_activation {
                    Some(Handlers {
                        hooks: vec![HookEvent::PermissionRequest],
                        ..Handlers::default()
                    })
                } else {
                    None
                }
            });
        let found = participants(&set, HookEvent::PromptBefore, &handlers);
        assert_eq!(ids(&found), ["acme.a"]);
        assert_eq!(found[0].hook.event, HookEvent::PromptBefore);

        // Once acme.c registers prompt.before it takes part too.
        let registered: HandlerLookup = Arc::new(|_: &ActivationRef| -> Option<Handlers> {
            Some(Handlers {
                hooks: vec![HookEvent::PromptBefore],
                ..Handlers::default()
            })
        });
        let found = participants(&set, HookEvent::PromptBefore, &registered);
        assert_eq!(ids(&found), ["acme.a", "acme.c"]);
    }

    #[test]
    fn hooks_chain_participants_are_in_chain_order() {
        let set = set_of(vec![
            extension("acme.b", vec![hook(HookEvent::PromptBefore)], Vec::new()),
            extension(
                "dev:acme.a",
                vec![hook(HookEvent::PromptBefore)],
                Vec::new(),
            ),
            extension("acme.a", vec![hook(HookEvent::PromptBefore)], Vec::new()),
        ]);
        let found = participants(&set, HookEvent::PromptBefore, &no_handlers());
        assert_eq!(ids(&found), ["acme.a", "dev:acme.a", "acme.b"]);
    }

    #[tokio::test]
    async fn hooks_chain_run_participant_sends_hook_run_with_the_payload() {
        let participant = prompt_participant("acme.a");
        let lifecycle = FakeLifecycle::new();
        let runtime = lifecycle.runtime_for(&participant.active.activation);
        runtime.reply(HOOK_RUN, json!({ "replace": "hello" }));
        let payload = prompt_payload();

        let outcome = run_participant(
            &*lifecycle,
            &participant,
            &payload,
            Instant::now() + CHAIN_BUDGET,
        )
        .await;

        let sent = runtime.requests_for(HOOK_RUN);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["event"], json!("prompt.before"));
        assert_eq!(sent[0]["payload"]["text"], json!("hi"));
        assert_eq!(
            sent[0],
            serde_json::to_value(&payload).expect("payload serializes")
        );
        assert_eq!(
            outcome,
            StepOutcome::Answered(HookOutput::PromptBefore(PromptBeforeOutput {
                replace: Some("hello".to_owned()),
                ..PromptBeforeOutput::default()
            }))
        );
    }

    #[tokio::test]
    async fn hooks_chain_null_result_is_no_change() {
        let participant = prompt_participant("acme.a");
        let lifecycle = FakeLifecycle::new();
        // A FakeRuntime answers `null` unless told otherwise.
        let runtime = lifecycle.runtime_for(&participant.active.activation);

        let outcome = run_participant(
            &*lifecycle,
            &participant,
            &prompt_payload(),
            Instant::now() + CHAIN_BUDGET,
        )
        .await;

        assert_eq!(runtime.requests_for(HOOK_RUN).len(), 1);
        assert_eq!(
            outcome,
            StepOutcome::Answered(HookOutput::PromptBefore(PromptBeforeOutput::default()))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_chain_run_participant_respects_the_deadline() {
        let participant = prompt_participant("acme.a");
        assert_eq!(participant.timeout(), Duration::from_secs(3));
        let lifecycle = FakeLifecycle::new();
        let runtime = lifecycle.runtime_for(&participant.active.activation);
        runtime.hold(HOOK_RUN);

        let started = Instant::now();
        let outcome = run_participant(
            &*lifecycle,
            &participant,
            &prompt_payload(),
            started + Duration::from_secs(1),
        )
        .await;
        let elapsed = started.elapsed();

        assert!(
            matches!(
                outcome,
                StepOutcome::Failed {
                    failure: HookFailure::Timeout,
                    ..
                }
            ),
            "{outcome:?}"
        );
        assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(1100), "{elapsed:?}");
        let held = runtime.take_held();
        assert_eq!(held.len(), 1);
        // The request was cancelled: the transport sends $/cancelRequest.
        assert!(held[0].completer.is_cancelled());

        // A deadline already passed: nothing is sent.
        let outcome =
            run_participant(&*lifecycle, &participant, &prompt_payload(), Instant::now()).await;
        assert!(matches!(
            outcome,
            StepOutcome::Failed {
                failure: HookFailure::Timeout,
                ..
            }
        ));
        assert_eq!(runtime.requests_for(HOOK_RUN).len(), 1);
    }

    #[tokio::test]
    async fn hooks_chain_error_and_not_running_are_failures() {
        let participant = prompt_participant("acme.a");
        let lifecycle = FakeLifecycle::new();
        let runtime = lifecycle.runtime_for(&participant.active.activation);
        runtime.fail(HOOK_RUN, ExtError::internal("boom"));

        let outcome = run_participant(
            &*lifecycle,
            &participant,
            &prompt_payload(),
            Instant::now() + CHAIN_BUDGET,
        )
        .await;
        match outcome {
            StepOutcome::Failed { failure, message } => {
                assert_eq!(failure, HookFailure::Error);
                assert!(message.contains("boom"), "{message}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }

        // A result that does not decode is a failure too.
        runtime.reply(HOOK_RUN, json!({ "replace": 5 }));
        let outcome = run_participant(
            &*lifecycle,
            &participant,
            &prompt_payload(),
            Instant::now() + CHAIN_BUDGET,
        )
        .await;
        assert!(matches!(
            outcome,
            StepOutcome::Failed {
                failure: HookFailure::InvalidResult,
                ..
            }
        ));

        lifecycle.fail_ensure_running(
            participant.active.activation.clone(),
            LifecycleError::StartFailed {
                instance: participant.active.instance().clone(),
                message: "no node".to_owned(),
            },
        );
        let outcome = run_participant(
            &*lifecycle,
            &participant,
            &prompt_payload(),
            Instant::now() + CHAIN_BUDGET,
        )
        .await;
        assert!(matches!(
            outcome,
            StepOutcome::Failed {
                failure: HookFailure::NotRunning,
                ..
            }
        ));
        // Not started, so nothing more was sent.
        assert_eq!(runtime.requests_for(HOOK_RUN).len(), 2);
    }

    #[test]
    fn hooks_chain_failure_trace_follows_on_error() {
        let mut participant = prompt_participant("acme.a");
        participant.hook.on_error = HookOnError::Deny;
        let entry = failure_trace(&participant, HookFailure::Timeout, "too slow");
        assert_eq!(entry.instance, testing::instance("acme.a"));
        assert_eq!(entry.activation, participant.active.activation.activation);
        assert_eq!(entry.hook, HookEvent::PromptBefore);
        assert_eq!(
            entry.action,
            HookAction::Failed {
                failure: HookFailure::Timeout,
                message: "too slow".to_owned(),
                denied: true,
            }
        );

        participant.hook.on_error = HookOnError::Pass;
        let entry = failure_trace(&participant, HookFailure::Error, "boom");
        assert_eq!(
            entry.action,
            HookAction::Failed {
                failure: HookFailure::Error,
                message: "boom".to_owned(),
                denied: false,
            }
        );
    }
}
