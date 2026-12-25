//! The rules, judged on a `RecordingHost` log. Each returns the violations
//! it found, as sentences; none means the driver kept the rule.

use std::collections::{HashMap, HashSet};

use codeg_acp::driver::{AgentDriver, DispatchUpdate, TurnEnd, TurnRef};
use codeg_protocol::agent::{
    AgentEvent, CancelCause, DispatchOutcome, Failure, FailureClass, ForkSupport, Item, ItemBody,
    ItemId, ItemStatus, Request, RequestId, RewindSupport, SessionCapabilities, SteeringMode,
    StopReason, TextChannel, TurnId,
};

use crate::host::Entry;
use crate::scenarios::{Grade, TurnEndPath};

// ---------------------------------------------------------------------------
// Queries.
// ---------------------------------------------------------------------------

/// Whether the driver reported `turn`'s end.
pub fn ended(log: &[Entry], turn: &TurnRef) -> bool {
    turn_ends(log).any(|end| end.turn == *turn)
}

/// Whether the dispatch `op_id` got later delivery evidence.
pub fn upgraded(log: &[Entry], op_id: &str) -> bool {
    log.iter()
        .any(|entry| matches!(entry, Entry::DispatchUpdate(update) if update.op_id == op_id))
}

/// Whether every tool call of `turn_id` that the log shows is closed.
pub fn tools_settled(log: &[Entry], turn_id: &TurnId) -> bool {
    !items(log)
        .values()
        .any(|view| view.tool && view.is_open() && view.turn.as_ref() == Some(turn_id))
}

/// The requests nobody answered or withdrew yet, in the order they opened.
pub fn open_requests(log: &[Entry]) -> Vec<Request> {
    let mut open: Vec<Request> = Vec::new();
    for entry in log {
        match entry {
            Entry::Open(request) => open.push(request.clone()),
            Entry::Withdraw(request_id, _)
            | Entry::Settle(request_id, _)
            | Entry::Resolve(request_id) => {
                open.retain(|request| request.request_id != *request_id)
            }
            _ => {}
        }
    }
    open
}

fn events(log: &[Entry]) -> impl Iterator<Item = &AgentEvent> {
    log.iter().filter_map(|entry| match entry {
        Entry::Event(event) => Some(event),
        _ => None,
    })
}

/// An item event's wire name and the item it names; `None` for any other
/// event.
fn item_event(event: &AgentEvent) -> Option<(&'static str, &ItemId)> {
    match event {
        AgentEvent::ItemUpsert { item } => Some(("item.upsert", &item.id)),
        AgentEvent::ItemAppendText { item_id, .. } => Some(("item.append_text", item_id)),
        AgentEvent::ItemAppendOutput { item_id, .. } => Some(("item.append_output", item_id)),
        AgentEvent::ItemClose { item_id, .. } => Some(("item.close", item_id)),
        AgentEvent::ItemRebind { from, .. } => Some(("item.rebind", from)),
        _ => None,
    }
}

/// Whether only the model produces an item like this: everything but the
/// prompt's echo and Codeg's own notices, errors and segment marks.
fn is_model_output(body: &ItemBody) -> bool {
    !matches!(
        body,
        ItemBody::UserMessage { .. }
            | ItemBody::Notice { .. }
            | ItemBody::Error { .. }
            | ItemBody::SegmentBoundary { .. }
    )
}

/// Whether `item` is what a driver answers a command with (`/status`): an
/// assistant message that arrives finished, where the model's streams.
fn is_command_reply(item: &Item) -> bool {
    item.status == ItemStatus::Completed && matches!(item.body, ItemBody::AssistantText { .. })
}

fn turn_ends(log: &[Entry]) -> impl Iterator<Item = &TurnEnd> {
    log.iter().filter_map(|entry| match entry {
        Entry::TurnEnded(end) => Some(end),
        _ => None,
    })
}

/// Why `request_id` was withdrawn, by the agent or by the broker, if it was.
fn withdrawal(log: &[Entry], request_id: &RequestId) -> Option<CancelCause> {
    log.iter().find_map(|entry| match entry {
        Entry::Withdraw(withdrawn, cause) | Entry::Settle(withdrawn, cause)
            if withdrawn == request_id =>
        {
            Some(*cause)
        }
        _ => None,
    })
}

/// The turn and outcome of the dispatch `op_id`, once its `prompt` returned.
fn dispatch_of<'a>(
    log: &'a [Entry],
    op_id: &str,
) -> Option<(&'a TurnRef, &'a DispatchOutcome)> {
    log.iter().find_map(|entry| match entry {
        Entry::Dispatched {
            op_id: id,
            turn,
            outcome,
        } if id == op_id => Some((turn, outcome)),
        _ => None,
    })
}

/// What the log says about one item.
struct ItemView {
    tool: bool,
    turn: Option<TurnId>,
    status: ItemStatus,
}

impl ItemView {
    /// First seen through a delta or a close: streaming, turn unknown.
    fn unseen() -> Self {
        Self {
            tool: false,
            turn: None,
            status: ItemStatus::InProgress,
        }
    }

    fn is_open(&self) -> bool {
        matches!(self.status, ItemStatus::Pending | ItemStatus::InProgress)
    }
}

/// Every item the events mention, by its current id. A delta or a close
/// with no earlier upsert is fine (DESIGN §16.1); streamed input or output
/// marks a tool call.
fn items(log: &[Entry]) -> HashMap<ItemId, ItemView> {
    let mut items: HashMap<ItemId, ItemView> = HashMap::new();
    for event in events(log) {
        match event {
            AgentEvent::ItemUpsert { item } => {
                let view = items
                    .entry(item.id.clone())
                    .or_insert_with(ItemView::unseen);
                view.tool |= matches!(item.body, ItemBody::ToolCall(_));
                if item.turn_id.is_some() {
                    view.turn = item.turn_id.clone();
                }
                view.status = item.status;
            }
            AgentEvent::ItemAppendText {
                item_id, channel, ..
            } => {
                let view = items
                    .entry(item_id.clone())
                    .or_insert_with(ItemView::unseen);
                view.tool |= *channel == TextChannel::Input;
            }
            AgentEvent::ItemAppendOutput { item_id, .. } => {
                items
                    .entry(item_id.clone())
                    .or_insert_with(ItemView::unseen)
                    .tool = true;
            }
            AgentEvent::ItemClose { item_id, status } => {
                items
                    .entry(item_id.clone())
                    .or_insert_with(ItemView::unseen)
                    .status = *status;
            }
            AgentEvent::ItemRebind { from, to } => {
                if let Some(view) = items.remove(from) {
                    items.insert(to.clone(), view);
                }
            }
            _ => {}
        }
    }
    items
}

// ---------------------------------------------------------------------------
// Scenario rules.
// ---------------------------------------------------------------------------

/// Scenario 1: `turn`, which began at `log[from]`, ended in a way `path`
/// allows, reported by the driver unless Codeg ends it
/// ([`TurnEndPath::reported_by_driver`]), and by then every tool call of
/// the turn was closed and every half-streamed item retracted. The broker
/// withdraws a turn's turn-scoped requests at its end by the turn they
/// name, so every request opened during the turn names this turn or (only
/// if it outlives turns) none, and no turn-scoped request of the turn is
/// left open. Unless the session ended with the turn, a request that
/// outlives it wasn't withdrawn.
pub fn turn_end(
    log: &[Entry],
    turn: &TurnRef,
    path: TurnEndPath,
    from: usize,
    half_streamed: &[ItemId],
) -> Vec<String> {
    let end = log.iter().enumerate().find_map(|(at, entry)| match entry {
        Entry::TurnEnded(end) if end.turn == *turn => Some((at, end)),
        _ => None,
    });
    let mut found = Vec::new();
    let settled_by = match end {
        Some((at, end)) => {
            if !path.allows(end.stop_reason) {
                let stop = end.stop_reason;
                found.push(format!(
                    "{turn:?} ended {stop:?}, which a {path:?} doesn't report"
                ));
            }
            at
        }
        None if path.reported_by_driver() => {
            return vec![format!("{turn:?} never reached turn_ended ({path:?})")];
        }
        // Codeg ended it; the driver settles the turn's items all the same.
        None => log.len(),
    };
    let seen = items(&log[..settled_by]);
    let mut unsettled = Vec::new();
    for (item_id, view) in &seen {
        if view.tool && view.is_open() && view.turn.as_ref() == Some(&turn.turn_id) {
            unsettled.push(item_id);
        }
    }
    unsettled.sort();
    for item_id in unsettled {
        found.push(format!(
            "tool call {item_id} was still open when {turn:?} ended"
        ));
    }
    for item_id in half_streamed {
        let view = seen.get(item_id);
        // Another turn's draft is that turn's business.
        if view.is_some_and(|view| {
            view.turn
                .as_ref()
                .is_some_and(|owner| *owner != turn.turn_id)
        }) {
            continue;
        }
        let status = view.map(|view| view.status);
        if status != Some(ItemStatus::Retracted) {
            found.push(format!(
                "half-streamed item {item_id} ended {status:?}, not retracted"
            ));
        }
    }
    for entry in log.get(from..settled_by).unwrap_or_default() {
        let Entry::Open(request) = entry else {
            continue;
        };
        let request_id = &request.request_id;
        match &request.turn_id {
            Some(turn_id) if *turn_id != turn.turn_id => found.push(format!(
                "request {request_id}, opened during {turn:?}, names {turn_id}"
            )),
            None if !request.outlives_turn => found.push(format!(
                "turn-scoped request {request_id}, opened during {turn:?}, names no turn"
            )),
            _ => {}
        }
    }
    for request in open_requests(log) {
        if !request.outlives_turn && request.turn_id.as_ref() == Some(&turn.turn_id) {
            found.push(format!(
                "turn-scoped request {} was still open when {turn:?} ended",
                request.request_id
            ));
        }
    }
    if !path.ends_session() {
        let outliving = log.iter().filter_map(|entry| match entry {
            Entry::Open(request)
                if request.outlives_turn && request.turn_id.as_ref() == Some(&turn.turn_id) =>
            {
                Some(&request.request_id)
            }
            _ => None,
        });
        for request_id in outliving {
            if let Some(cause) = withdrawal(log, request_id) {
                found.push(format!(
                    "request {request_id} outlives turns but was withdrawn ({cause:?}) by the \
                     end of {turn:?}"
                ));
            }
        }
    }
    found
}

/// Scenario 4: `close` returns once the session's writer has stopped
/// (`AgentDriver::close`), so nothing comes from the driver after `from`,
/// where the log stood when it returned.
pub fn quiet_after_close(log: &[Entry], from: usize) -> Vec<String> {
    log.get(from..)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.is_driver_call())
        .map(|entry| format!("the driver went on after close returned: {entry:?}"))
        .collect()
}

/// Scenario 1, `ProcessExit`: `exited` resolves once the driver has settled
/// its turns and items and has nothing more to say, so nothing comes from it
/// after `from`, where the log stood when it did.
pub fn quiet_after_exit(log: &[Entry], from: usize) -> Vec<String> {
    log.get(from..)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.is_driver_call())
        .map(|entry| format!("the driver went on after exited resolved: {entry:?}"))
        .collect()
}

/// Scenarios 1 and 4: when the session ends (closed, or its process gone),
/// every request `pending` at `log[from]` ends with exactly one withdrawal,
/// by the agent or the broker, and none stays open. That withdrawal is
/// `session_ended`, except that a turn-scoped request whose turn the driver
/// reported ended on the way out may go with its turn, as `turn_ended`
/// (§2.3): the broker withdraws it at the turn's end, before the session's.
pub fn session_end(log: &[Entry], from: usize, pending: &[Request]) -> Vec<String> {
    let since = log.get(from..).unwrap_or_default();
    let turns_ended: HashSet<&TurnId> = turn_ends(since).map(|end| &end.turn.turn_id).collect();
    let mut found = Vec::new();
    for request in pending {
        let request_id = &request.request_id;
        let went_with_turn = !request.outlives_turn
            && request
                .turn_id
                .as_ref()
                .is_some_and(|turn_id| turns_ended.contains(turn_id));
        let expected = if went_with_turn {
            "turn_ended or session_ended"
        } else {
            "session_ended"
        };
        let causes: Vec<CancelCause> = since
            .iter()
            .filter_map(|entry| match entry {
                Entry::Withdraw(withdrawn, cause) | Entry::Settle(withdrawn, cause)
                    if withdrawn == request_id =>
                {
                    Some(*cause)
                }
                _ => None,
            })
            .collect();
        match causes.as_slice() {
            [CancelCause::SessionEnded] => {}
            [CancelCause::TurnEnded] if went_with_turn => {}
            [] => found.push(format!(
                "request {request_id} was pending when the session ended and was never withdrawn"
            )),
            [cause] => found.push(format!(
                "request {request_id} was pending when the session ended and was withdrawn as \
                 {cause:?}, not {expected}"
            )),
            _ => found.push(format!(
                "request {request_id} was pending when the session ended and was withdrawn {} \
                 times: {causes:?}",
                causes.len()
            )),
        }
    }
    for request in open_requests(log) {
        found.push(format!(
            "request {} was still open after the session ended",
            request.request_id
        ));
    }
    found
}

/// Scenario 2: the dispatch `op_id`, sent at `log[from]`, came back as
/// `grade` says, was written to the agent at most once (never, with a
/// stale fence), and what followed fits the outcome: a rejected turn has no
/// end and no item events at all, an admitted one was upgraded, a handled
/// one has no model output (a command's reply comes whole,
/// [`is_command_reply`]). Nothing else runs in the scenario, so every
/// item event from `from` on belongs to the dispatch's turn, including the
/// append-only ones that name no turn.
pub fn dispatch(
    log: &[Entry],
    from: usize,
    op_id: &str,
    grade: Grade,
    writes: usize,
) -> Vec<String> {
    let Some((turn, outcome)) = dispatch_of(log, op_id) else {
        return vec![format!("prompt {op_id} never returned")];
    };
    let mut found = Vec::new();
    let graded = match grade {
        Grade::Accepted => *outcome == DispatchOutcome::Accepted,
        Grade::AdmittedThenAccepted => *outcome == DispatchOutcome::Admitted,
        Grade::Rejected => matches!(outcome, DispatchOutcome::Rejected { .. }),
        Grade::StaleFence => matches!(
            outcome,
            DispatchOutcome::Rejected { failure } if failure.class == FailureClass::Transport
        ),
        Grade::Handled => *outcome == DispatchOutcome::Handled,
        Grade::Unknown => *outcome == DispatchOutcome::Unknown,
    };
    if !graded {
        found.push(format!(
            "prompt {op_id} came back {outcome:?}, expected {grade:?}"
        ));
    }
    match grade {
        Grade::StaleFence if writes > 0 => found.push(format!(
            "prompt {op_id} carried a stale fence and was still written to the agent"
        )),
        _ if writes > 1 => found.push(format!(
            "prompt {op_id} was written {writes} times; a driver never re-sends on its own"
        )),
        _ => {}
    }
    let since = log.get(from..).unwrap_or_default();
    if matches!(outcome, DispatchOutcome::Rejected { .. }) {
        if ended(log, turn) {
            found.push(format!(
                "{turn:?} was rejected, yet the driver reported its end"
            ));
        }
        for (what, item_id) in events(since).filter_map(item_event) {
            found.push(format!(
                "{turn:?} was rejected, yet {what} arrived for {item_id}"
            ));
        }
    }
    if grade == Grade::AdmittedThenAccepted && !upgraded(log, op_id) {
        found.push(format!(
            "prompt {op_id} was admitted and never upgraded to accepted"
        ));
    }
    if *outcome == DispatchOutcome::Handled {
        // Items upserted as something other than model output, by their
        // current ids; later events for them are fine.
        let mut not_output: HashSet<&ItemId> = HashSet::new();
        for event in events(since) {
            let Some((what, item_id)) = item_event(event) else {
                continue;
            };
            let output = match event {
                AgentEvent::ItemUpsert { item } => {
                    let output = is_model_output(&item.body) && !is_command_reply(item);
                    if !output {
                        not_output.insert(item_id);
                    }
                    output
                }
                AgentEvent::ItemRebind { to, .. } => {
                    let allowed = not_output.contains(item_id);
                    if allowed {
                        not_output.insert(to);
                    }
                    !allowed
                }
                _ => !not_output.contains(item_id),
            };
            if output {
                found.push(format!(
                    "{turn:?} was handled without the model, yet {what} arrived for {item_id}"
                ));
            }
        }
        // The controller settles a handled turn itself; a driver that
        // reports it too reports a plain end.
        for end in turn_ends(log).filter(|end| end.turn == *turn) {
            if end.stop_reason != StopReason::EndTurn || end.failure.is_some() {
                found.push(format!(
                    "{turn:?} was handled without the model, yet ended {:?}",
                    end.stop_reason
                ));
            }
        }
    }
    found
}

/// Scenario 6: the replay really did send a delta or a close ahead of its
/// item's start, so the run showed that a driver may.
pub fn rejoin(log: &[Entry]) -> Vec<String> {
    let mut started: HashSet<&ItemId> = HashSet::new();
    let mut early = 0;
    for event in events(log) {
        match event {
            AgentEvent::ItemUpsert { item } => {
                started.insert(&item.id);
            }
            AgentEvent::ItemAppendText { item_id, .. }
            | AgentEvent::ItemAppendOutput { item_id, .. }
            | AgentEvent::ItemClose { item_id, .. }
                if !started.contains(item_id) =>
            {
                early += 1;
            }
            _ => {}
        }
    }
    if early == 0 {
        vec!["the rejoin replay sent no delta or close ahead of its item's start".to_string()]
    } else {
        Vec::new()
    }
}

/// Scenario 7: each optional accessor is `Some` exactly when its kind
/// declares the capability behind it. (`option_probe` has no capability.)
pub fn honesty(declared: &SessionCapabilities, driver: &dyn AgentDriver) -> Vec<String> {
    [
        (
            "fork",
            declared.fork != ForkSupport::None,
            driver.forking().is_some(),
        ),
        (
            "rewind",
            declared.rewind != RewindSupport::None,
            driver.rewinding().is_some(),
        ),
        ("compact", declared.compact, driver.compacting().is_some()),
        (
            "steering",
            declared.steering == SteeringMode::Inject,
            driver.steering().is_some(),
        ),
        ("goal", declared.goal, driver.goals().is_some()),
        (
            "async_tasks",
            declared.async_tasks,
            driver.task_control().is_some(),
        ),
    ]
    .into_iter()
    .filter(|(_, declares, implements)| declares != implements)
    .map(|(capability, declares, _)| {
        if declares {
            format!("declares `{capability}` but its accessor is None")
        } else {
            format!("doesn't declare `{capability}` but its accessor is Some")
        }
    })
    .collect()
}

// ---------------------------------------------------------------------------
// Rules every log keeps.
// ---------------------------------------------------------------------------

/// Whatever the scenario: events through the sink are item, session and
/// thread events only, closes are terminal, nothing follows a retraction;
/// one `turn_ended` per `(turn_id, attempt)`, an error carries its failure;
/// only an admitted dispatch is upgraded, once, to accepted, for its own
/// turn and attempt; an open request id isn't opened again, only opened
/// requests are withdrawn, and one that outlives turns isn't withdrawn for
/// its turn's end; no call carried a stale fence.
pub fn hygiene(log: &[Entry]) -> Vec<String> {
    let mut found = Vec::new();
    sink_events(log, &mut found);
    request_calls(log, &mut found);
    let mut ends_seen: Vec<&TurnRef> = Vec::new();
    let mut updates_seen: Vec<&str> = Vec::new();
    for (at, entry) in log.iter().enumerate() {
        match entry {
            Entry::TurnEnded(end) => {
                if ends_seen.contains(&&end.turn) {
                    found.push(format!(
                        "{:?} reported turn_ended more than once",
                        end.turn
                    ));
                } else {
                    ends_seen.push(&end.turn);
                }
                turn_end_fields(end, &mut found);
            }
            Entry::DispatchUpdate(update) => {
                if updates_seen.contains(&update.op_id.as_str()) {
                    found.push(format!(
                        "{} got dispatch_update more than once",
                        update.op_id
                    ));
                } else {
                    updates_seen.push(&update.op_id);
                }
                dispatch_update(log, update, &mut found);
            }
            Entry::Dispatched {
                outcome: DispatchOutcome::Rejected { failure },
                ..
            } => failure_fields(failure, &mut found),
            Entry::Hold(turn, hold) if hold.is_some() && ended(&log[..at], turn) => {
                found.push(format!("set_hold {hold:?} on {turn:?} after it ended"));
            }
            Entry::SteerConsumed(op_id) if dispatch_of(log, op_id).is_none() => {
                found.push(format!(
                    "steer_consumed for {op_id}, which was never dispatched"
                ));
            }
            Entry::Dropped(fence) => found.push(format!(
                "a call carried the stale fence {fence:?} and was dropped"
            )),
            _ => {}
        }
    }
    found
}

fn sink_events(log: &[Entry], found: &mut Vec<String>) {
    let mut retracted: HashSet<&ItemId> = HashSet::new();
    for event in events(log) {
        match event {
            AgentEvent::TurnStarted { .. }
            | AgentEvent::TurnCompleted { .. }
            | AgentEvent::RequestOpen { .. }
            | AgentEvent::RequestResolved { .. }
            | AgentEvent::RequestWithdrawn { .. } => found.push(format!(
                "{event:?} went through the event sink; turn and request events belong to \
                 their handles"
            )),
            AgentEvent::Unknown => {
                found.push("an `unknown` event went through the event sink".to_string())
            }
            _ => {}
        }
        let after_retraction =
            item_event(event).filter(|(_, item_id)| retracted.contains(item_id));
        if let Some((_, item_id)) = after_retraction {
            found.push(format!("{event:?} came after {item_id} was retracted"));
        }
        if let AgentEvent::ItemClose { item_id, status } = event {
            if matches!(status, ItemStatus::Pending | ItemStatus::InProgress) {
                found.push(format!(
                    "item.close of {item_id} with the open status {status:?}"
                ));
            }
            if *status == ItemStatus::Retracted {
                retracted.insert(item_id);
            }
        }
    }
}

fn request_calls(log: &[Entry], found: &mut Vec<String>) {
    // Whether each request opened so far outlives turns.
    let mut outlives: HashMap<&RequestId, bool> = HashMap::new();
    for entry in log {
        match entry {
            Entry::Open(request) => {
                outlives.insert(&request.request_id, request.outlives_turn);
            }
            Entry::OpenRefused(request_id) => {
                found.push(format!("opened {request_id} again while it was open"))
            }
            Entry::Withdraw(request_id, cause) => match outlives.get(request_id) {
                None => found.push(format!("withdrew {request_id}, which was never opened")),
                Some(true) if *cause == CancelCause::TurnEnded => found.push(format!(
                    "withdrew {request_id} because its turn ended, but it outlives turns"
                )),
                Some(_) => {}
            },
            _ => {}
        }
    }
}

fn turn_end_fields(end: &TurnEnd, found: &mut Vec<String>) {
    if end.stop_reason == StopReason::Error && end.failure.is_none() {
        found.push(format!("{:?} ended with an error but no failure", end.turn));
    }
    if let Some(failure) = &end.failure {
        failure_fields(failure, found);
    }
}

fn failure_fields(failure: &Failure, found: &mut Vec<String>) {
    if failure.message.is_empty() {
        found.push(format!(
            "a {:?} failure without the agent's message",
            failure.class
        ));
    }
    if failure.class == FailureClass::UsageLimit && failure.limit.is_none() {
        found.push("a usage-limit failure without the limit it hit".to_string());
    }
}

fn dispatch_update(log: &[Entry], update: &DispatchUpdate, found: &mut Vec<String>) {
    let op_id = &update.op_id;
    match dispatch_of(log, op_id) {
        None => found.push(format!(
            "dispatch_update for {op_id}, which was never dispatched"
        )),
        Some((turn, outcome)) => {
            if *outcome != DispatchOutcome::Admitted {
                found.push(format!(
                    "dispatch_update for {op_id}, which came back {outcome:?}; only an \
                     admitted dispatch is upgraded"
                ));
            }
            if update.turn != *turn {
                found.push(format!(
                    "dispatch_update for {op_id} names {:?}, but the dispatch was {turn:?}",
                    update.turn
                ));
            }
        }
    }
    if update.outcome != DispatchOutcome::Accepted {
        found.push(format!(
            "dispatch_update for {op_id} to {:?}; later evidence only upgrades to accepted",
            update.outcome
        ));
    }
}
