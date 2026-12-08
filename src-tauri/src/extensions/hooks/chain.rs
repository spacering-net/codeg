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
use codeg_extension::ids::ActivationRef;
use codeg_extension::manifest::{HookContribution, HookOnError};
use codeg_extension::protocol::{HookOutput, HOOK_RUN};
use codeg_extension::runtime::{
    ActivationSet, ActiveExtension, ExtensionLifecycle, RequestOptions,
};
use codeg_extension::ExtErrorCode;
use codeg_history::acp::agent_mentions::ROUTE_FRAME_SEPARATOR;
use serde_json::Value;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{HandlerLookup, HookChain, HookChainDeps, SwitchInProgress};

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

    /// Whether a failure denies the action: `onError: "deny"`, on a hook that
    /// can deny. `conversation.create.before` cannot (manifest validation
    /// refuses `onError: "deny"` on it; should one slip through, its failures
    /// still carry on).
    pub fn denies_on_error(&self) -> bool {
        self.hook.on_error == HookOnError::Deny && hook_can_deny(self.hook.event)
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
        .filter_map(|active| participant_of(active, event, handlers))
        .collect()
}

/// `active` as a participant of `event`, when it takes part (see
/// [`participants`]).
fn participant_of(
    active: Arc<ActiveExtension>,
    event: HookEvent,
    handlers: &HandlerLookup,
) -> Option<Participant> {
    let hook = active
        .manifest
        .contributes
        .hooks
        .iter()
        .find(|hook| hook.event == event)?
        .clone();
    // Manifest validation already ties each hook to its capability; the
    // grant is checked again because the user may have granted less than
    // the manifest asks for.
    if !active.has_capability(event.required_capability()) {
        return None;
    }
    if !may_handle(handlers, &active.activation, event) {
        return None;
    }
    Some(Participant { active, hook })
}

/// The state switches a chain of `event` waits for (E2Efix5): noted by the
/// installer as on their way to a new activation, with neither a current
/// activation of the instance (in the gate) nor a start of it in progress
/// yet — the window between revoking the old activation and the new
/// `start` listing itself, during which the instance is in no list. Only
/// those whose stand-in takes part in `event` (and, for
/// `permission.request`, whose "answer permissions automatically" switch is
/// on); one without a stand-in (nothing was current) may take part in
/// anything.
///
/// Read in the order a switch moves through them: noted switches, then the
/// starts in progress, then the gate. A switch that moves on in between is
/// at worst taken as still waiting (looked at again a moment later), never
/// missed.
pub(super) fn waiting_switches(deps: &HookChainDeps, event: HookEvent) -> Vec<SwitchInProgress> {
    let noted = (deps.switching.as_ref())();
    if noted.is_empty() {
        return noted;
    }
    let starting = (deps.starting.as_ref())();
    noted
        .into_iter()
        .filter(|switch| {
            !starting
                .iter()
                .any(|active| *active.instance() == switch.instance)
                && deps.gate.current(&switch.instance).is_none()
                && switch_concerns(deps, switch, event)
        })
        .collect()
}

/// Whether `switch` may take part in `event` once through (see
/// [`waiting_switches`]).
fn switch_concerns(deps: &HookChainDeps, switch: &SwitchInProgress, event: HookEvent) -> bool {
    if event == HookEvent::PermissionRequest && !(deps.auto_answer.as_ref())(&switch.instance) {
        return false;
    }
    match &switch.stand_in {
        Some(stand_in) => participant_of(Arc::clone(stand_in), event, &deps.handlers).is_some(),
        None => true,
    }
}

/// The activations a chain sees: the published ones, plus the resident ones
/// whose start is in progress (plan §7.1), which replace their instance's
/// entry (a start begins only once the instance has no current activation,
/// so a different entry there is one the gate already revoked and the board
/// has not dropped yet). Also returns the activations taken in that way that
/// are not published.
///
/// The starts are read before the board: a start lists its activation until
/// after it published it, so one that finishes between the two reads is on
/// the board by then.
pub(super) fn snapshot(deps: &HookChainDeps) -> (Arc<ActivationSet>, Vec<ActivationRef>) {
    snapshot_with(deps, Vec::new(), Vec::new())
}

/// [`snapshot`], also taking in `observed`: resident starts seen in progress
/// earlier in this chain (while it waited for Codeg's start of the
/// extensions). One that failed meanwhile is gone from the coordinator's
/// list, yet the chain began while it was starting: it takes part, and its
/// failure counts by its `onError` (plan §7.1). Also takes in `stand_ins`:
/// the stand-ins of state switches the chain waited for that failed or were
/// not through in time (E2Efix5, [`switch_failures`]), before everything
/// else. Later sightings of an instance replace earlier ones; the board's
/// current entry wins over all of them.
fn snapshot_with(
    deps: &HookChainDeps,
    observed: Vec<Arc<ActiveExtension>>,
    stand_ins: Vec<Arc<ActiveExtension>>,
) -> (Arc<ActivationSet>, Vec<ActivationRef>) {
    let now_starting = (deps.starting.as_ref())();
    let mut starting: Vec<Arc<ActiveExtension>> = stand_ins;
    // Of the starts seen earlier that are no longer in progress, only those
    // that failed take part; one that published is the board's (and when it
    // was revoked meanwhile, it takes no part at all).
    starting.extend(observed.into_iter().filter(|seen| {
        !now_starting
            .iter()
            .any(|active| active.activation == seen.activation)
            && (deps.start_failed.as_ref())(&seen.activation)
    }));
    starting.extend(now_starting);
    let set = deps.activations.current();
    if starting.is_empty() {
        return (set, Vec::new());
    }
    let mut merged = (*set).clone();
    let mut pending: Vec<ActivationRef> = Vec::new();
    for active in starting {
        let instance = active.instance().clone();
        if set.get(&instance).is_some_and(|published| {
            deps.gate.is_valid(&published.activation) || published.activation == active.activation
        }) {
            // Published (this start, or one after it): the board's entry
            // stands.
            continue;
        }
        pending.retain(|seen| seen.instance != instance);
        pending.push(active.activation.clone());
        merged.active.insert(instance, active);
    }
    if pending.is_empty() {
        return (set, pending);
    }
    (Arc::new(merged), pending)
}

/// How often a chain waiting for Codeg's start of the extensions, or for a
/// state switch, looks at the resident starts in progress (to keep those
/// that fail meanwhile) and at the switches.
const BOOT_LOOK: Duration = Duration::from_millis(50);

/// What a chain saw while it waited ([`wait_for_starts`]).
#[derive(Default)]
struct Observed {
    /// The resident starts seen in progress.
    starts: Vec<Arc<ActiveExtension>>,
    /// The state switches seen waiting ([`waiting_switches`]).
    switches: Vec<SwitchInProgress>,
}

/// Waits until Codeg's own start of the enabled extensions is through
/// (`booting` reads `false`, or its sender is gone) and no state switch
/// that may take part in `event` is between its old and its new activation
/// ([`waiting_switches`], E2Efix5), but not past `until`. Returns at once
/// when there is nothing to wait for. Returns what it saw meanwhile (looked
/// at every [`BOOT_LOOK`]): the resident starts in progress, so a start
/// that fails during the wait still takes part ([`snapshot_with`]), and the
/// switches waited for, so one that failed or is not through by `until`
/// still takes part ([`switch_failures`]).
async fn wait_for_starts(deps: &HookChainDeps, event: HookEvent, until: Instant) -> Observed {
    let mut observed = Observed::default();
    let mut booting = deps.booting.clone();
    let mut boot_on = *booting.borrow();
    loop {
        let switches = waiting_switches(deps, event);
        let waiting = !switches.is_empty();
        if !boot_on && !waiting {
            return observed;
        }
        for switch in switches {
            observed
                .switches
                .retain(|seen| seen.instance != switch.instance || seen.serial != switch.serial);
            observed.switches.push(switch);
        }
        for active in (deps.starting.as_ref())() {
            observed
                .starts
                .retain(|seen| seen.activation != active.activation);
            observed.starts.push(active);
        }
        if Instant::now() >= until {
            return observed;
        }
        let look = (Instant::now() + BOOT_LOOK).min(until);
        if boot_on {
            // `Ok(true)`: through; `Ok(false)`: the host is gone (nothing is
            // starting any more); `Err`: still running at this look.
            let waited =
                tokio::time::timeout_at(look, async { booting.wait_for(|on| !*on).await.is_ok() })
                    .await;
            if waited.is_ok() {
                boot_on = false;
            }
        } else {
            tokio::time::sleep_until(look).await;
        }
    }
}

/// Of the state switches a chain waited for (`seen`), those that still take
/// part, with why they fail (E2Efix5): one that ended
/// `SwitchEnd::Failed`, or one still between its old and its new
/// activation now that the wait is over, fails as not running and its
/// stand-in's `onError` applies (plan §7.1: waited for at most 5 s, then
/// `onError`). One that ended otherwise (a stop took it over, the
/// eligibility check refused it) takes no part; one whose new activation is
/// starting or published takes part as that one ([`snapshot_with`] lets it
/// replace the stand-in). A switch without a stand-in has no `onError` to
/// apply and takes no part.
fn switch_failures(
    deps: &HookChainDeps,
    event: HookEvent,
    seen: Vec<SwitchInProgress>,
) -> Vec<(Arc<ActiveExtension>, String)> {
    if seen.is_empty() {
        return Vec::new();
    }
    let still_waiting = waiting_switches(deps, event);
    seen.into_iter()
        .filter_map(|switch| {
            let SwitchInProgress {
                instance,
                serial,
                stand_in,
            } = switch;
            let stand_in = stand_in?;
            let message = if still_waiting
                .iter()
                .any(|waiting| waiting.instance == instance && waiting.serial == serial)
            {
                format!(
                    "the extension was restarting (reload, update or enable) and did not start again within {} s",
                    STARTUP_WAIT.as_secs()
                )
            } else if (deps.switch_failed.as_ref())(&instance, serial) {
                "the extension was restarting (reload, update or enable) and its new start failed"
                    .to_owned()
            } else {
                return None;
            };
            Some((stand_in, message))
        })
        .collect()
}

/// Whether the process of `activation` may handle `event`: it registered
/// the hook in its last handshake, or it has not run yet (no handshake to go
/// by). Only an explicit registration without the hook rules it out.
fn may_handle(handlers: &HandlerLookup, activation: &ActivationRef, event: HookEvent) -> bool {
    match (handlers.as_ref())(activation) {
        Some(registered) => registered.hooks.contains(&event),
        None => true,
    }
}

/// How one participant's run ended.
#[derive(Debug, Clone, PartialEq)]
pub enum StepOutcome {
    /// It answered with this output (already decoded for the hook).
    Answered(HookOutput),
    /// It no longer takes part, so nothing was sent: its process (as it runs
    /// now) did not register the hook, or the caller's admission check (e.g.
    /// the "answer permissions automatically" switch) turned it away. Not a
    /// failure and not a dependency of the result.
    Skipped,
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

/// What a JSON value is, for messages.
fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// Checks the shape the wire contract allows for a `hook/run` answer
/// before it is decoded: the answer is an object or `null`, and so is every
/// nested object (`deny`; each `mcp` / `append` entry); a permission
/// `decision` is a string. serde alone is not enough: it also reads a struct
/// from a JSON array by position (and an enum from a one-key object), so a
/// malformed answer could otherwise decode into something the extension
/// never said instead of failing.
pub(super) fn check_answer_shape(event: HookEvent, answer: &Value) -> Result<(), String> {
    let fields = match answer {
        Value::Null => return Ok(()),
        Value::Object(fields) => fields,
        other => {
            return Err(format!(
                "the answer is {}; only an object or null is allowed",
                json_kind(other)
            ));
        }
    };
    let objects: &[&str] = match event {
        HookEvent::PermissionRequest => &[],
        // It cannot deny: a `deny` there is an unknown field, ignored.
        HookEvent::ConversationCreateBefore => &[],
        _ => &["deny"],
    };
    for name in objects {
        match fields.get(*name) {
            None | Some(Value::Null) | Some(Value::Object(_)) => {}
            Some(other) => {
                return Err(format!(
                    "`{name}` is {}; only an object or null is allowed",
                    json_kind(other)
                ));
            }
        }
    }
    let lists: &[&str] = match event {
        HookEvent::SessionOpenBefore => &["mcp"],
        HookEvent::PromptBefore => &["append"],
        _ => &[],
    };
    for name in lists {
        if let Some(Value::Array(items)) = fields.get(*name) {
            for (index, item) in items.iter().enumerate() {
                if !item.is_object() {
                    return Err(format!(
                        "`{name}[{index}]` is {}; only an object is allowed",
                        json_kind(item)
                    ));
                }
            }
        }
    }
    if event == HookEvent::PermissionRequest {
        match fields.get("decision") {
            None | Some(Value::String(_)) => {}
            Some(other) => {
                return Err(format!(
                    "`decision` is {}; only a string is allowed",
                    json_kind(other)
                ));
            }
        }
    }
    Ok(())
}

/// Runs one participant: `ensure_running` (at most [`STARTUP_WAIT`], and
/// never past `deadline`), then `hook/run` with `payload`, limited to the
/// participant's timeout and what is left until `deadline`; checks the
/// answer's shape and decodes it with `HookOutput::decode`. Never fails:
/// every failure is a [`StepOutcome::Failed`]. Holds no lock across its
/// awaits.
///
/// Whether the participant still takes part is checked again right before
/// anything is sent, after the process is up: `admit` (the caller's own
/// check, e.g. the "answer permissions automatically" switch, asked before
/// the start and again after it) and the handlers the process registered
/// as it runs now (`handlers`; a start or restart may have changed them).
/// When either rules it out, nothing is sent and the outcome is
/// [`StepOutcome::Skipped`].
///
/// The request has one absolute deadline: the participant's own timeout
/// from when it is sent, never past `deadline`. An answer that is only
/// taken after that deadline (it and the timer were ready together) is a
/// timeout, not an answer. When nothing is left until `deadline`, nothing is
/// sent and the participant fails with [`HookFailure::Timeout`]. Dropping
/// the returned future cancels a request in flight (the host then sends
/// `$/cancelRequest`).
pub async fn run_participant(
    lifecycle: &dyn ExtensionLifecycle,
    handlers: &HandlerLookup,
    participant: &Participant,
    payload: &HookPayload,
    deadline: Instant,
    admit: &(dyn Fn() -> bool + Sync),
) -> StepOutcome {
    let startup_deadline = Instant::now() + STARTUP_WAIT;
    let mut got_process = false;
    run_participant_within(
        lifecycle,
        handlers,
        participant,
        payload,
        deadline,
        startup_deadline,
        admit,
        &mut got_process,
    )
    .await
}

/// [`run_participant`], waiting for the process to start until
/// `startup_deadline` (never past `deadline`) instead of [`STARTUP_WAIT`]
/// from now: a resident start in progress when the chain began is waited
/// for at most [`STARTUP_WAIT`] from then, whatever came before its turn.
/// `got_process` is set once the lifecycle handed out the participant's
/// process (its activation was current then).
#[allow(clippy::too_many_arguments)]
async fn run_participant_within(
    lifecycle: &dyn ExtensionLifecycle,
    handlers: &HandlerLookup,
    participant: &Participant,
    payload: &HookPayload,
    deadline: Instant,
    startup_deadline: Instant,
    admit: &(dyn Fn() -> bool + Sync),
    got_process: &mut bool,
) -> StepOutcome {
    let event = payload.event();
    let activation = &participant.active.activation;

    if !admit() {
        return StepOutcome::Skipped;
    }
    if remaining(deadline).is_zero() {
        return failed(HookFailure::Timeout, budget_spent());
    }
    // A startup deadline that already passed still takes a process that is
    // up (`timeout_at` polls the start first); it only stops the waiting.
    let startup_deadline = startup_deadline.min(deadline);
    let startup = remaining(startup_deadline);
    let started =
        tokio::time::timeout_at(startup_deadline, lifecycle.ensure_running(activation)).await;
    // The switch may have been turned off, or the process may have
    // (re)started with other handlers, while it was being waited for.
    if !admit() {
        return StepOutcome::Skipped;
    }
    let handle = match started {
        Ok(Ok(handle)) => {
            *got_process = true;
            handle
        }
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
    if !may_handle(handlers, activation, event) {
        return StepOutcome::Skipped;
    }

    let params = match serde_json::to_value(payload) {
        Ok(params) => params,
        Err(error) => {
            return failed(
                HookFailure::Error,
                format!("the hook input could not be encoded: {error}"),
            );
        }
    };

    let request_deadline = (Instant::now() + participant.timeout()).min(deadline);
    let limit = remaining(request_deadline);
    if limit.is_zero() {
        return failed(HookFailure::Timeout, budget_spent());
    }
    // Cancels the request explicitly when this future ends early (the chain
    // is abandoned, or the outer deadline below passes first), so the
    // extension is told with `$/cancelRequest` rather than left working.
    let cancel = CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let options = RequestOptions::with_timeout(limit).cancelled_by(cancel);
    // The request carries its own timeout; the outer deadline guarantees the
    // chain budget even if a transport were slow to honour it.
    let answer =
        match tokio::time::timeout_at(request_deadline, handle.request(HOOK_RUN, params, options))
            .await
        {
            // `timeout_at` polls the request before its timer, so an answer
            // taken when the deadline has already passed is still checked here.
            Ok(Ok(answer)) if Instant::now() < request_deadline => answer,
            Ok(Ok(_late)) => return failed(HookFailure::Timeout, timed_out(limit)),
            Ok(Err(error)) if error.is(ExtErrorCode::Timeout) => {
                return failed(HookFailure::Timeout, timed_out(limit));
            }
            Ok(Err(error)) => return failed(HookFailure::Error, error.to_string()),
            Err(_elapsed) => return failed(HookFailure::Timeout, timed_out(limit)),
        };

    if let Err(message) = check_answer_shape(event, &answer) {
        return failed(
            HookFailure::InvalidResult,
            format!(
                "the answer does not match the {} result: {message}",
                event.as_str()
            ),
        );
    }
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

/// Whether `event` can stop the action at all (a failure under
/// `onError: "deny"` included). Only `conversation.create.before` cannot: it
/// only suggests a title.
fn hook_can_deny(event: HookEvent) -> bool {
    event != HookEvent::ConversationCreateBefore
}

/// What a failure of `participant` did, for its extension's log.
fn failure_effect(participant: &Participant) -> &'static str {
    if participant.denies_on_error() {
        "denied the action (onError: deny)"
    } else if participant.hook.on_error == HookOnError::Deny {
        "carried on (this hook cannot deny)"
    } else {
        "carried on (onError: pass)"
    }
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
    /// It no longer takes part ([`StepOutcome::Skipped`]): nothing was sent,
    /// nothing is traced, and it is not a dependency of the result.
    Skipped,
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
    /// The activations as the chain started, including the resident starts
    /// in progress then ([`snapshot`]).
    pub(super) set: Arc<ActivationSet>,
    /// The activations in `set` that were starting, not yet published, when
    /// the chain began.
    pub(super) pending: Vec<ActivationRef>,
    /// The stand-ins in `set` (old activations of switches that failed or
    /// were not through in time, E2Efix5), each with why it fails: never
    /// asked, they fail as not running and their `onError` applies.
    pub(super) stand_ins: Vec<(ActivationRef, String)>,
    /// The participants, in chain order (a hook may narrow them further).
    pub(super) participants: Vec<Participant>,
    /// When the whole chain's budget runs out.
    pub(super) deadline: Instant,
    /// How long the starts in progress (and Codeg's own start of the
    /// extensions) are waited for: [`STARTUP_WAIT`] from the chain's start.
    pub(super) startup_deadline: Instant,
    /// Only instances whose "answer permissions automatically" switch is on
    /// take part (`permission.request`); checked again before every
    /// dispatch.
    pub(super) auto_answer_only: bool,
}

impl ChainRun {
    /// Takes one snapshot of the activations (the resident starts in
    /// progress included) and the participants of `event`; the budget
    /// starts now. While Codeg's own start of the extensions runs, or a
    /// state switch that may take part is between its old and its new
    /// activation (E2Efix5), waits for it first (at most [`STARTUP_WAIT`],
    /// within the budget), so the extensions about to start are not left
    /// out.
    pub(super) async fn start(chain: &HookChain, event: HookEvent) -> Self {
        let deps = chain.deps();
        let began = Instant::now();
        let startup_deadline = began + STARTUP_WAIT;
        let Observed { starts, switches } = wait_for_starts(deps, event, startup_deadline).await;
        let failures = switch_failures(deps, event, switches);
        let (set, pending) = snapshot_with(
            deps,
            starts,
            failures
                .iter()
                .map(|(stand_in, _)| Arc::clone(stand_in))
                .collect(),
        );
        // Only the stand-ins nothing newer of their instance replaced.
        let stand_ins = failures
            .into_iter()
            .filter(|(stand_in, _)| pending.contains(&stand_in.activation))
            .map(|(stand_in, message)| (stand_in.activation.clone(), message))
            .collect();
        let participants = participants(&set, event, &deps.handlers);
        Self {
            set,
            pending,
            stand_ins,
            participants,
            deadline: began + CHAIN_BUDGET,
            startup_deadline,
            auto_answer_only: false,
        }
    }

    /// The activations taken in as starts in progress that the gate does not
    /// have (yet): their start failed, was given up, or is still running.
    pub(super) fn unpublished(&self, chain: &HookChain) -> Vec<ActivationRef> {
        self.pending
            .iter()
            .filter(|activation| !chain.deps().gate.is_valid(activation))
            .cloned()
            .collect()
    }

    /// Runs `participant` with `payload`: unless it was skipped, adds its
    /// activation to `deps`, and on failure traces and logs it.
    pub(super) async fn step(
        &self,
        chain: &HookChain,
        participant: &Participant,
        payload: &HookPayload,
        deps: &mut HookDeps,
        trace: &mut Vec<HookTraceEntry>,
    ) -> Step {
        let auto_answer_only = self.auto_answer_only;
        let instance = participant.active.instance();
        let admit = move || !auto_answer_only || chain.auto_answers(instance);
        let activation = &participant.active.activation;
        let pending = self.pending.contains(activation);
        // A start in progress is waited for until the chain's startup
        // deadline; a published process that is not running gets its own
        // [`STARTUP_WAIT`].
        let startup_deadline = if pending {
            self.startup_deadline
        } else {
            Instant::now() + STARTUP_WAIT
        };
        // Published at its turn: a dependency whatever happens next (a
        // revocation must void the result), even when no time was left to
        // ask it.
        let published_before = pending && chain.deps().gate.is_valid(activation);
        let mut got_process = false;
        let stand_in = self
            .stand_ins
            .iter()
            .find(|(stand_in, _)| stand_in == activation)
            .map(|(_, message)| message.clone());
        let outcome = match stand_in {
            // A switch's old activation: never asked (it was revoked).
            Some(message) if admit() => failed(HookFailure::NotRunning, message),
            Some(_) => StepOutcome::Skipped,
            None => {
                run_participant_within(
                    chain.deps().lifecycle.as_ref(),
                    &chain.deps().handlers,
                    participant,
                    payload,
                    self.deadline,
                    startup_deadline,
                    &admit,
                    &mut got_process,
                )
                .await
            }
        };
        if outcome == StepOutcome::Skipped {
            return Step::Skipped;
        }
        // A start given up because a stop (disable, uninstall, unlink,
        // suspension) took its switch over, before it published (E2Efix5):
        // the extension is going away and decides nothing.
        if pending
            && !got_process
            && matches!(outcome, StepOutcome::Failed { .. })
            && !chain.deps().gate.is_valid(activation)
            && (chain.deps().start_withdrawn.as_ref())(activation)
        {
            return Step::Skipped;
        }
        // A start that never got its process to the chain (it failed, was
        // given up, is still handshaking after the wait, or the budget ran
        // out before its turn) and is not current now is no dependency: the
        // result must not hinge on an activation that may never be current.
        // Its failure still counts by its `onError`. Once its process was
        // handed out it was published, and any later failure keeps it a
        // dependency, so a revocation still voids the result.
        let independent = pending
            && !published_before
            && !got_process
            && matches!(outcome, StepOutcome::Failed { .. })
            && !chain.deps().gate.is_valid(activation);
        if !independent {
            deps.insert(activation.clone());
        }
        match outcome {
            StepOutcome::Answered(output) => Step::Answered(output),
            StepOutcome::Skipped => Step::Skipped,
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
                        failure_effect(participant)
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
    use codeg_extension::protocol::Handlers;
    use codeg_extension::runtime::LifecycleError;
    use codeg_extension::testing::{self, FakeLifecycle};
    use codeg_extension::ExtError;
    use serde_json::json;

    use codeg_extension::hooks::ExtensionHooks;

    use super::super::tests::{
        denying, extension, hook, host_tool_input, permission_input, prompt_input, Fixture,
    };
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

    fn always() -> bool {
        true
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
            &no_handlers(),
            &participant,
            &payload,
            Instant::now() + CHAIN_BUDGET,
            &always,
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
            &no_handlers(),
            &participant,
            &prompt_payload(),
            Instant::now() + CHAIN_BUDGET,
            &always,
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
            &no_handlers(),
            &participant,
            &prompt_payload(),
            started + Duration::from_secs(1),
            &always,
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
        let outcome = run_participant(
            &*lifecycle,
            &no_handlers(),
            &participant,
            &prompt_payload(),
            Instant::now(),
            &always,
        )
        .await;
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
            &no_handlers(),
            &participant,
            &prompt_payload(),
            Instant::now() + CHAIN_BUDGET,
            &always,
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
            &no_handlers(),
            &participant,
            &prompt_payload(),
            Instant::now() + CHAIN_BUDGET,
            &always,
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
            &no_handlers(),
            &participant,
            &prompt_payload(),
            Instant::now() + CHAIN_BUDGET,
            &always,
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

    #[test]
    fn hooks_chain_answer_shape_is_checked_before_decoding() {
        // serde reads these structs from arrays by position; the wire
        // contract does not.
        assert!(
            check_answer_shape(HookEvent::PermissionRequest, &json!(["allow_once", "fine"]))
                .is_err()
        );
        assert!(HookOutput::decode(HookEvent::PermissionRequest, json!(["allow_once"])).is_ok());
        assert!(check_answer_shape(HookEvent::PromptBefore, &json!("hi")).is_err());
        assert!(check_answer_shape(HookEvent::HostToolBefore, &json!({ "deny": ["no"] })).is_err());
        assert!(check_answer_shape(
            HookEvent::SessionOpenBefore,
            &json!({ "mcp": [["sentry", false]] })
        )
        .is_err());
        assert!(check_answer_shape(
            HookEvent::PromptBefore,
            &json!({ "append": [["text", false]] })
        )
        .is_err());
        assert!(check_answer_shape(
            HookEvent::PermissionRequest,
            &json!({ "decision": { "allow_once": null } })
        )
        .is_err());

        // What the contract allows.
        assert!(check_answer_shape(HookEvent::PermissionRequest, &Value::Null).is_ok());
        assert!(check_answer_shape(
            HookEvent::PermissionRequest,
            &json!({ "decision": "allow_once", "reason": "ok" })
        )
        .is_ok());
        assert!(check_answer_shape(
            HookEvent::SessionOpenBefore,
            &json!({ "mcp": [{ "id": "sentry", "enabled": false }], "deny": null })
        )
        .is_ok());
        assert!(check_answer_shape(
            HookEvent::PromptBefore,
            &json!({ "append": [{ "text": "x" }], "deny": { "reason": "no" } })
        )
        .is_ok());
    }

    #[tokio::test]
    async fn hooks_chain_positional_answer_is_an_invalid_result() {
        let active = extension(
            "acme.a",
            vec![hook(HookEvent::PermissionRequest)],
            Vec::new(),
        );
        let participant = Participant {
            active: Arc::new(active),
            hook: hook(HookEvent::PermissionRequest),
        };
        let lifecycle = FakeLifecycle::new();
        let runtime = lifecycle.runtime_for(&participant.active.activation);
        runtime.reply(HOOK_RUN, json!(["allow_once"]));

        let outcome = run_participant(
            &*lifecycle,
            &no_handlers(),
            &participant,
            &HookPayload::PermissionRequest(permission_input(Vec::new())),
            Instant::now() + CHAIN_BUDGET,
            &always,
        )
        .await;

        assert!(
            matches!(
                outcome,
                StepOutcome::Failed {
                    failure: HookFailure::InvalidResult,
                    ..
                }
            ),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn hooks_chain_run_participant_skips_who_no_longer_takes_part() {
        let participant = prompt_participant("acme.a");
        let lifecycle = FakeLifecycle::new();
        let runtime = lifecycle.runtime_for(&participant.active.activation);

        // Turned away by the caller's check: nothing is sent.
        let outcome = run_participant(
            &*lifecycle,
            &no_handlers(),
            &participant,
            &prompt_payload(),
            Instant::now() + CHAIN_BUDGET,
            &|| false,
        )
        .await;
        assert_eq!(outcome, StepOutcome::Skipped);

        // The running process registered other hooks only.
        let other_hooks: HandlerLookup = Arc::new(|_: &ActivationRef| -> Option<Handlers> {
            Some(Handlers {
                hooks: vec![HookEvent::PermissionRequest],
                ..Handlers::default()
            })
        });
        let outcome = run_participant(
            &*lifecycle,
            &other_hooks,
            &participant,
            &prompt_payload(),
            Instant::now() + CHAIN_BUDGET,
            &always,
        )
        .await;
        assert_eq!(outcome, StepOutcome::Skipped);
        assert!(runtime.requests_for(HOOK_RUN).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_chain_answer_at_the_deadline_is_a_timeout() {
        let participant = prompt_participant("acme.a");
        let lifecycle = FakeLifecycle::new();
        let runtime = lifecycle.runtime_for(&participant.active.activation);
        // The answer and the deadline come due at the same instant.
        runtime.reply_after(
            HOOK_RUN,
            Duration::from_secs(1),
            json!({ "replace": "late" }),
        );

        let outcome = run_participant(
            &*lifecycle,
            &no_handlers(),
            &participant,
            &prompt_payload(),
            Instant::now() + Duration::from_secs(1),
            &always,
        )
        .await;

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
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_chain_registration_is_checked_again_after_the_start() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![denying(HookEvent::HostToolBefore)],
            Vec::new(),
        ));
        let runtime = fx.runtime(&a);
        runtime.fail(HOOK_RUN, ExtError::internal("boom"));
        fx.delay_start(&a, Duration::from_secs(1));

        let chain = Arc::clone(&fx.chain);
        let running = tokio::spawn(async move { chain.host_tool_before(host_tool_input()).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        // The process comes up registering other hooks only.
        fx.register(&a, vec![HookEvent::PromptBefore]);
        let result = running.await.expect("the chain ran");

        assert!(result.deny.is_none(), "{:?}", result.deny);
        assert!(result.deps.is_empty());
        assert!(result.trace.is_empty());
        assert!(runtime.requests().is_empty());
    }
}
