//! Live and reloaded transcripts are the same (DESIGN §2.3 "History:
//! codeg-history parsers emit the same items with the same IDs as live
//! sessions").
//!
//! Each case is a recording of one session: the CLI's stdin / stdout
//! (`wire*.ndjson`) and the transcript files the CLI wrote in it, both under
//! `tests/recordings/<agent>/<version>/<case>`. The wire is played to the
//! real driver on its in-memory transport by a [`Player`], which takes the
//! steps the recording's client took; the files are read by the kind's
//! parser (`read_events`). Both event streams go through the one reducer
//! ([`Transcript`]) and [`check`] compares what comes out:
//!
//! - the turns: how many, who started them, how they ended and the failure's
//!   message (a turn's id is Codeg's own live and native in history, so ids
//!   aren't compared);
//! - the items: id, turn, parent, status and every body field, and the order
//!   of the items under the same parent. `at` isn't compared: live it is
//!   when the frame came, in history when the CLI wrote the record.
//!
//! History opens a turn at every user message, so a live turn with a steer
//! counts as two here: see [`Reading`].
//!
//! What may differ is listed, with the reason: [`SHARED`] for every kind, a
//! table per kind, and per case what only that recording shows. Anything
//! else fails, and so does a case's allowance that nothing needed.
//!
//! No recording is written by hand, but for those under
//! `tests/recordings/zcode/by-source`, which say so. What has no pair yet:
//!
//! - Claude: a compaction, `TodoWrite`, a plan, an `Edit` (only `Write`), a
//!   steer sent `now` as Codeg sends it (into a compaction).
//! - Codex: a steer, a file change, reasoning with text, a web search, a
//!   goal, a declined command, a review.
//! - Pi: a steer that reached the model, an edit, thinking with text, a
//!   branch summary, an extension's message.
//! - ACP agents: OpenCode's tool calls, a stop and a failure (its frames
//!   become `AcpEvent`s in the connection, which has no replay seam).
//! - OpenCode over its own server: the output limit, a compaction it starts
//!   itself, a command of the user's, an image, a sub-agent's sub-agent.
//! - ZCode: an image, a goal that is cleared or changed, a workflow, a frame
//!   sent in parts.

mod acp;
mod claude;
mod codex;
mod opencode;
mod pi;
mod zcode;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_acp::acp::session_state::Transcript;
use codeg_acp::driver::{create_driver, AgentDriver, Dispatch, DriverFactory, TurnRef};
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, DispatchOutcome, IntentAction, IntentScope, Item, ItemBody, ItemId, ItemStatus,
    Request, RequestAnswer, RequestPayload, ResolvedLaunch, SteerOutcome, StopReason, TurnId,
    TurnOrigin,
};
use serde_json::{Map, Value};
use tokio::task::JoinHandle;

use crate::harness::FENCE;
use crate::host::{Entry, RecordingHost};

/// The segment both sides key their items in (`harness::open_session`'s).
const SEGMENT: &str = "s0";

// ---------------------------------------------------------------------------
// What is compared.
// ---------------------------------------------------------------------------

/// A transcript as the comparison sees it.
///
/// Its turns are split the way history opens them: a user message in a turn
/// that already has one (a steer), or in a turn the agent started that
/// already shows something, starts another. An item goes with its outermost
/// parent; one of no turn goes with the item before it, as in history.
struct Reading {
    turns: Vec<Turn>,
    items: Vec<Shown>,
}

struct Turn {
    origin: TurnOrigin,
    stop: Option<StopReason>,
    /// The failure's message: history can't tell its class.
    failure: Option<String>,
    /// A steer ended this part of a live turn, so it has no outcome.
    steered: bool,
    has_user: bool,
    has_items: bool,
}

impl Turn {
    fn new(origin: TurnOrigin) -> Self {
        Self {
            origin,
            stop: None,
            failure: None,
            steered: false,
            has_user: false,
            has_items: false,
        }
    }
}

/// One item: what [`check`] compares of it.
#[derive(Clone)]
struct Shown {
    id: ItemId,
    /// Index in [`Reading::turns`].
    turn: usize,
    parent: Option<ItemId>,
    status: ItemStatus,
    /// The body's fields as on the wire (`type` is the item's kind; an
    /// absent field is one that is empty).
    body: Map<String, Value>,
}

impl Shown {
    fn new(item: &Item, turn: usize) -> Self {
        let mut body = match serde_json::to_value(item) {
            Ok(Value::Object(fields)) => fields,
            other => panic!("{} is no JSON object: {other:?}", item.id),
        };
        for common in ["id", "turn_id", "parent_id", "status", "at"] {
            body.remove(common);
        }
        Self {
            id: item.id.clone(),
            turn,
            parent: item.parent_id.clone(),
            status: item.status,
            body,
        }
    }

    fn kind(&self) -> &str {
        self.body
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
}

impl fmt::Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (turn {}, parent {:?}, {:?}): {}",
            self.id,
            self.turn,
            self.parent,
            self.status,
            json(&self.body)
        )
    }
}

impl Reading {
    fn of(events: &[AgentEvent]) -> Self {
        let mut transcript = Transcript::new();
        for (at, event) in events.iter().enumerate() {
            transcript.apply_event(at as u64 + 1, event, DateTime::<Utc>::UNIX_EPOCH);
        }
        let summaries: Vec<_> = transcript.turns().collect();
        let numbers: HashMap<&TurnId, usize> = summaries
            .iter()
            .enumerate()
            .map(|(number, summary)| (&summary.turn_id, number))
            .collect();
        // The parts of each turn, and (turn, part) of each item.
        let mut parts: Vec<Vec<Turn>> = summaries
            .iter()
            .map(|summary| vec![Turn::new(summary.origin)])
            .collect();
        let mut places: Vec<(&Item, (usize, usize))> = Vec::new();
        let mut of_item: HashMap<&ItemId, (usize, usize)> = HashMap::new();
        let mut last = (0, 0);
        for item in transcript.items() {
            if parts.is_empty() {
                parts.push(vec![Turn::new(TurnOrigin::Prompt)]);
            }
            let own = item
                .turn_id
                .as_ref()
                .and_then(|id| numbers.get(id))
                .copied();
            let nested_in = item
                .parent_id
                .as_ref()
                .and_then(|id| of_item.get(id))
                .copied();
            let place = match (nested_in, own) {
                (Some(place), _) => place,
                (None, Some(number)) => {
                    let split = &mut parts[number];
                    let current = split.last_mut().expect("a turn has a part");
                    let user = item.parent_id.is_none()
                        && matches!(item.body, ItemBody::UserMessage { .. });
                    let opens = user
                        && (current.has_user
                            || (current.origin == TurnOrigin::Agent && current.has_items));
                    if opens {
                        current.steered = true;
                        split.push(Turn::new(TurnOrigin::Prompt));
                    }
                    let current = split.last_mut().expect("a turn has a part");
                    current.has_user |= user;
                    current.has_items = true;
                    (number, split.len() - 1)
                }
                (None, None) => last,
            };
            of_item.insert(&item.id, place);
            places.push((item, place));
            last = place;
        }
        for (number, summary) in summaries.iter().enumerate() {
            let end = parts[number].last_mut().expect("a turn has a part");
            end.stop = summary.stop_reason;
            end.failure = summary
                .failure
                .as_ref()
                .map(|failure| failure.message.clone());
        }
        let mut offsets = Vec::with_capacity(parts.len());
        let mut turns = Vec::new();
        for split in parts {
            offsets.push(turns.len());
            turns.extend(split);
        }
        let items = places
            .into_iter()
            .map(|(item, (number, part))| Shown::new(item, offsets[number] + part))
            .collect();
        Self { turns, items }
    }

    fn by_id(&self) -> BTreeMap<&ItemId, &Shown> {
        self.items.iter().map(|item| (&item.id, item)).collect()
    }
}

// ---------------------------------------------------------------------------
// How two readings differ.
// ---------------------------------------------------------------------------

/// One thing live and history don't agree on, or that can't show whether they
/// do. An absent value is `Null`.
enum Difference {
    /// A side with no turn or fewer than two items, which looks like a
    /// recording that wasn't played or read.
    Bare {
        side: &'static str,
        /// How each turn ended.
        stops: Vec<Option<StopReason>>,
        items: Vec<Shown>,
    },
    /// The number of turns; their fields and the items' turns are then not
    /// compared.
    Turns { live: usize, history: usize },
    /// `origin`, `stop_reason` or `failure` (its message) of a turn.
    Turn {
        at: usize,
        field: &'static str,
        live: Value,
        history: Value,
    },
    LiveOnly(Shown),
    HistoryOnly(Shown),
    /// `turn`, `parent`, `status` or a body field of `item` (as live has
    /// it). Items of two types differ in the one field `type`, whose values
    /// are then the whole bodies.
    Field {
        item: Shown,
        field: String,
        live: Value,
        history: Value,
    },
    /// The order of the items both have under `parent`.
    Order {
        parent: Option<ItemId>,
        live: Vec<ItemId>,
        history: Vec<ItemId>,
    },
}

impl Difference {
    /// A side whose one turn has its prompt only and was stopped.
    fn stopped_prompt(&self) -> bool {
        let Self::Bare { stops, items, .. } = self else {
            return false;
        };
        *stops == [Some(StopReason::Cancelled)]
            && matches!(items.as_slice(), [item] if item.kind() == "user_message")
    }

    /// A reply that only the live side has, cut off by a stop.
    fn stopped_reply(&self) -> bool {
        matches!(self, Self::LiveOnly(item)
            if item.kind() == "assistant_text" && item.status == ItemStatus::Cancelled)
    }

    /// An item of this type that only the live side has.
    fn live_item(&self, kind: &str) -> bool {
        matches!(self, Self::LiveOnly(item) if item.kind() == kind)
    }

    /// The text of a notice that only the live side has and the driver itself
    /// numbered: one no record of the CLI's is behind.
    fn driver_notice(&self) -> Option<&str> {
        match self {
            Self::LiveOnly(item)
                if item.kind() == "notice" && item.id.as_str().contains(":~notice@") =>
            {
                item.body.get("text").and_then(Value::as_str)
            }
            _ => None,
        }
    }

    /// The item of this type that only history has.
    fn history_item(&self, kind: &str) -> Option<&Shown> {
        match self {
            Self::HistoryOnly(item) if item.kind() == kind => Some(item),
            _ => None,
        }
    }

    /// The two values of `field` on an item of type `kind`.
    fn field(&self, kind: &str, name: &str) -> Option<(&Value, &Value)> {
        match self {
            Self::Field {
                item,
                field,
                live,
                history,
            } if item.kind() == kind && field == name => Some((live, history)),
            _ => None,
        }
    }

    /// The two values of `field` when both are texts.
    fn texts(&self, kind: &str, name: &str) -> Option<(&str, &str)> {
        let (live, history) = self.field(kind, name)?;
        Some((live.as_str()?, history.as_str()?))
    }

    /// `name` of an item of type `kind` that history doesn't have.
    fn live_field(&self, kind: &str, name: &str) -> bool {
        self.field(kind, name)
            .is_some_and(|(_, history)| history.is_null())
    }

    /// The two values of `name` on a turn.
    fn turn(&self, name: &str) -> Option<(&Value, &Value)> {
        match self {
            Self::Turn {
                field,
                live,
                history,
                ..
            } if *field == name => Some((live, history)),
            _ => None,
        }
    }
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bare { side, .. } => write!(f, "the {side} transcript is all but empty"),
            Self::Turns { live, history } => {
                write!(f, "{live} turns live, {history} in history")
            }
            Self::Turn {
                at,
                field,
                live,
                history,
            } => write!(f, "turn {at}: {field} is {live} live, {history} in history"),
            Self::LiveOnly(item) => write!(f, "only live has {item}"),
            Self::HistoryOnly(item) => write!(f, "only history has {item}"),
            Self::Field {
                item,
                field,
                live,
                history,
            } => write!(
                f,
                "{} ({}): {field} is {live} live, {history} in history",
                item.id,
                item.kind()
            ),
            Self::Order {
                parent,
                live,
                history,
            } => write!(
                f,
                "the order under {parent:?} is {live:?} live, {history:?} in history"
            ),
        }
    }
}

fn differences(live: &Reading, history: &Reading) -> Vec<Difference> {
    let mut found = Vec::new();
    for (side, reading) in [("live", live), ("history", history)] {
        if reading.turns.is_empty() || reading.items.len() < 2 {
            found.push(Difference::Bare {
                side,
                stops: reading.turns.iter().map(|turn| turn.stop).collect(),
                items: reading.items.clone(),
            });
        }
    }
    let same_turns = live.turns.len() == history.turns.len();
    if !same_turns {
        found.push(Difference::Turns {
            live: live.turns.len(),
            history: history.turns.len(),
        });
    }
    for (at, (ours, theirs)) in live.turns.iter().zip(&history.turns).enumerate() {
        if !same_turns {
            break;
        }
        let mut fields = vec![("origin", json(&ours.origin), json(&theirs.origin))];
        if !ours.steered && !theirs.steered {
            fields.push(("stop_reason", json(&ours.stop), json(&theirs.stop)));
            fields.push(("failure", json(&ours.failure), json(&theirs.failure)));
        }
        for (field, live, history) in fields {
            if live != history {
                found.push(Difference::Turn {
                    at,
                    field,
                    live,
                    history,
                });
            }
        }
    }

    let (ours, theirs) = (live.by_id(), history.by_id());
    for item in &live.items {
        let Some(other) = theirs.get(&item.id) else {
            found.push(Difference::LiveOnly(item.clone()));
            continue;
        };
        found.extend(field_differences(item, other, same_turns));
    }
    found.extend(
        history
            .items
            .iter()
            .filter(|item| !ours.contains_key(&item.id))
            .map(|item| Difference::HistoryOnly(item.clone())),
    );

    // Only items under the same parent on both sides have an order there.
    let under = |reading: &Reading, parent: &Option<ItemId>| -> Vec<ItemId> {
        let has_it = |side: &BTreeMap<&ItemId, &Shown>, id: &ItemId| {
            side.get(id).is_some_and(|item| item.parent == *parent)
        };
        reading
            .items
            .iter()
            .map(|item| &item.id)
            .filter(|id| has_it(&ours, id) && has_it(&theirs, id))
            .cloned()
            .collect()
    };
    let parents: BTreeSet<&Option<ItemId>> = live.items.iter().map(|item| &item.parent).collect();
    for parent in parents {
        let (live, history) = (under(live, parent), under(history, parent));
        if live != history {
            found.push(Difference::Order {
                parent: parent.clone(),
                live,
                history,
            });
        }
    }
    found
}

fn field_differences(live: &Shown, history: &Shown, same_turns: bool) -> Vec<Difference> {
    let mut pairs: Vec<(&str, Value, Value)> = vec![
        ("parent", json(&live.parent), json(&history.parent)),
        ("status", json(&live.status), json(&history.status)),
    ];
    if same_turns {
        pairs.push(("turn", json(&live.turn), json(&history.turn)));
    }
    if live.kind() == history.kind() {
        let names: BTreeSet<&String> = live.body.keys().chain(history.body.keys()).collect();
        let value = |body: &Map<String, Value>, name: &str| {
            body.get(name).cloned().unwrap_or(Value::Null)
        };
        for name in names {
            pairs.push((name.as_str(), value(&live.body, name), value(&history.body, name)));
        }
    } else {
        let whole = |body: &Map<String, Value>| Value::Object(body.clone());
        pairs.push(("type", whole(&live.body), whole(&history.body)));
    }
    pairs
        .into_iter()
        .filter(|(_, ours, theirs)| ours != theirs)
        .map(|(field, ours, theirs)| Difference::Field {
            item: live.clone(),
            field: field.to_owned(),
            live: ours,
            history: theirs,
        })
        .collect()
}

fn json(value: &impl serde::Serialize) -> Value {
    serde_json::to_value(value).expect("a JSON value")
}

// ---------------------------------------------------------------------------
// What may differ.
// ---------------------------------------------------------------------------

/// A difference that is right, or that a recording can't avoid.
struct Allow {
    why: &'static str,
    fits: fn(&Difference) -> bool,
}

/// Allowed for every kind.
const SHARED: &[Allow] = &[
    Allow {
        why: "the dispatch that sent a message is Codeg's to know, no CLI records it",
        fits: |found| found.live_field("user_message", "op_id"),
    },
    Allow {
        why: "how a call is shown while it runs (its title, files, terminal and approval) and \
              the file changes the driver works out: a parser gives the call and its output",
        fits: |found| {
            [
                "title",
                "kind",
                "locations",
                "terminal_ref",
                "approval",
                "changes",
            ]
            .iter()
            .any(|name| found.live_field("tool_call", name))
        },
    },
    Allow {
        why: "a failure's class and codes come from the live error; the message is the same",
        fits: |found| {
            found
                .field("error", "failure")
                .is_some_and(|(live, history)| live["message"] == history["message"])
        },
    },
];

/// Compares a case's live and reloaded events. Every difference that neither
/// [`SHARED`], `kind` nor `gaps` allows is a problem, and so is an entry of
/// `gaps` (what only this case may differ in) that nothing needed.
fn check(
    case: &str,
    live: &[AgentEvent],
    history: &[AgentEvent],
    kind: &[Allow],
    gaps: &[Allow],
) -> Vec<String> {
    let (live, history) = (Reading::of(live), Reading::of(history));
    let mut problems = Vec::new();
    let mut needed = vec![false; gaps.len()];
    for difference in differences(&live, &history) {
        if let Some(at) = gaps.iter().position(|allow| (allow.fits)(&difference)) {
            needed[at] = true;
            continue;
        }
        let mut allowed = SHARED.iter().chain(kind);
        if allowed.any(|allow| (allow.fits)(&difference)) {
            continue;
        }
        let shown: String = difference.to_string().chars().take(2_000).collect();
        problems.push(format!("{case}: {shown}"));
    }
    for (allow, needed) in gaps.iter().zip(needed) {
        if !needed {
            problems.push(format!("{case}: nothing needs the allowance {:?}", allow.why));
        }
    }
    problems
}

// ---------------------------------------------------------------------------
// Playing a recording.
// ---------------------------------------------------------------------------

/// The directory of a recorded case.
fn recording(agent: &str, version: &str, case: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/recordings")
        .join(agent)
        .join(version)
        .join(case)
}

/// The records of a wire file: `{seq, ts_ms, dir, line}`.
fn records(wire: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(wire)
        .unwrap_or_else(|error| panic!("{}: {error}", wire.display()));
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("{}: {error}", wire.display()))
        })
        .collect()
}

/// Something the recording's client did in a session.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    Prompt { op_id: String, text: String },
    Steer { op_id: String, text: String },
    /// Stop.
    Cancel,
    Compact,
    /// Rewind to just before the last user message.
    RewindLast,
}

/// Long enough for everything in memory to be done with (the clock is
/// paused, so it moves only then), and shorter than any wait of the drivers
/// that would change what they do.
const SETTLE: Duration = Duration::from_secs(1);

/// Codeg's side of one conversation: it opens the drivers (one after the
/// other), takes the recorded client's steps, allows what is asked, and
/// keeps the events as the TurnController publishes them.
struct Player {
    host: Arc<RecordingHost>,
    /// Each prompt's turn and where the log was when it was sent.
    prompts: Vec<(usize, TurnRef)>,
    running: Option<(Arc<dyn AgentDriver>, JoinHandle<()>)>,
}

impl Player {
    fn new() -> Self {
        Self {
            host: RecordingHost::new(FENCE),
            prompts: Vec::new(),
            running: None,
        }
    }

    /// Start a driver; the caller opens its session.
    async fn start(
        &mut self,
        factory: &dyn DriverFactory,
        launch: ResolvedLaunch,
    ) -> Arc<dyn AgentDriver> {
        assert!(self.running.is_none(), "one driver at a time");
        let driver = create_driver(factory, FENCE, launch, self.host.context())
            .await
            .unwrap_or_else(|error| panic!("no driver: {error}"));
        driver
            .initialize(FENCE)
            .await
            .unwrap_or_else(|error| panic!("initialize: {error}"));
        let answers = tokio::spawn(allow_everything(
            self.host.clone(),
            driver.clone(),
            self.host.cursor(),
        ));
        self.running = Some((driver.clone(), answers));
        driver
    }

    fn driver(&self) -> Arc<dyn AgentDriver> {
        let (driver, _) = self.running.as_ref().expect("a driver runs");
        driver.clone()
    }

    /// Take `steps`, each once everything before it has played out.
    async fn play(&mut self, steps: &[Step]) {
        tokio::time::sleep(SETTLE).await;
        for step in steps {
            match step {
                Step::Prompt { op_id, text } => self.prompt(op_id, text).await,
                Step::Steer { op_id, text } => self.steer(op_id, text).await,
                Step::Cancel => self.driver().cancel(FENCE).await.expect("cancel"),
                Step::Compact => {
                    let driver = self.driver();
                    let compacting = driver.compacting().expect("the driver compacts");
                    compacting.compact(FENCE).await.expect("compact");
                }
                Step::RewindLast => {
                    let last = self.last_user_message();
                    let driver = self.driver();
                    let rewinding = driver.rewinding().expect("the driver rewinds");
                    rewinding.rewind(FENCE, last, false).await.expect("rewind");
                }
            }
            tokio::time::sleep(SETTLE).await;
        }
    }

    async fn prompt(&mut self, op_id: &str, text: &str) {
        let turn = TurnRef {
            turn_id: TurnId::new(format!("turn-{}", self.prompts.len() + 1)),
            attempt: 1,
        };
        self.prompts.push((self.host.cursor(), turn.clone()));
        let outcome = self.driver().prompt(FENCE, dispatch(op_id, turn, text)).await;
        assert!(
            matches!(outcome, DispatchOutcome::Accepted | DispatchOutcome::Admitted),
            "the prompt {text:?} was not taken: {outcome:?}"
        );
    }

    async fn steer(&mut self, op_id: &str, text: &str) {
        let (_, turn) = self.prompts.last().expect("a prompt to steer").clone();
        let driver = self.driver();
        let steering = driver.steering().expect("the driver steers");
        let outcome = steering
            .steer(FENCE, dispatch(op_id, turn, text))
            .await
            .expect("steer");
        assert_eq!(outcome, SteerOutcome::Injected, "the steer {text:?}");
    }

    fn last_user_message(&self) -> ItemId {
        Reading::of(&self.events())
            .items
            .iter()
            .rev()
            .find(|item| item.kind() == "user_message")
            .map(|item| item.id.clone())
            .expect("a user message")
    }

    /// Close the driver: what it settles on the way out counts.
    async fn stop(&mut self) {
        let (driver, answers) = self.running.take().expect("a driver runs");
        driver.close(FENCE).await.expect("close");
        tokio::time::sleep(SETTLE).await;
        answers.abort();
    }

    /// What the session's clients got: the driver's events with the
    /// TurnController's own around them.
    fn events(&self) -> Vec<AgentEvent> {
        let started = |turn: &TurnRef, origin: TurnOrigin| AgentEvent::TurnStarted {
            turn_id: turn.turn_id.clone(),
            attempt: turn.attempt,
            origin,
        };
        let mut prompts = self.prompts.iter().peekable();
        let mut agents_own: BTreeSet<TurnId> = BTreeSet::new();
        let mut events = Vec::new();
        for (at, entry) in self.host.log().into_iter().enumerate() {
            while let Some((_, turn)) = prompts.next_if(|(sent, _)| *sent <= at) {
                events.push(started(turn, TurnOrigin::Prompt));
            }
            match entry {
                Entry::Event(event) => events.push(event),
                Entry::AgentTurnStarted(turn) => {
                    agents_own.insert(turn.turn_id.clone());
                    events.push(started(&turn, TurnOrigin::Agent));
                }
                Entry::TurnEnded(end) => {
                    let origin = if agents_own.contains(&end.turn.turn_id) {
                        TurnOrigin::Agent
                    } else {
                        TurnOrigin::Prompt
                    };
                    events.push(AgentEvent::TurnCompleted {
                        turn_id: end.turn.turn_id,
                        attempt: end.turn.attempt,
                        origin,
                        stop_reason: end.stop_reason,
                        failure: end.failure,
                    });
                }
                _ => {}
            }
        }
        events.extend(prompts.map(|(_, turn)| started(turn, TurnOrigin::Prompt)));
        events
    }
}

fn dispatch(op_id: &str, turn: TurnRef, text: &str) -> Dispatch {
    Dispatch {
        op_id: op_id.to_owned(),
        turn,
        input: vec![PromptInputBlock::Text {
            text: text.to_owned(),
        }],
    }
}

/// Answer every approval the log gets from `seen` on with the option that
/// allows it, once when there is one. (Every recording's client allowed what
/// it was asked.)
async fn allow_everything(
    host: Arc<RecordingHost>,
    driver: Arc<dyn AgentDriver>,
    mut seen: usize,
) {
    loop {
        let log = host.log();
        let asked: Vec<Request> = log[seen..]
            .iter()
            .filter_map(|entry| match entry {
                Entry::Open(request) => Some(request.clone()),
                _ => None,
            })
            .collect();
        seen = log.len();
        for request in asked {
            let Some(answer) = allowing(&request) else {
                continue;
            };
            host.resolve(&request.request_id);
            // A refusal leaves the call unanswered, which the comparison
            // then shows.
            if let Err(error) = driver.respond(FENCE, &request.request_id, answer).await {
                eprintln!("{:?} was not answered: {error}", request.request_id);
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn allowing(request: &Request) -> Option<RequestAnswer> {
    let RequestPayload::Approval { options, .. } = &request.payload else {
        return None;
    };
    let allows = |scope: Option<IntentScope>| {
        options.iter().find(|option| {
            option.intent.is_some_and(|intent| {
                intent.action == IntentAction::Allow
                    && scope.is_none_or(|scope| intent.scope == scope)
            })
        })
    };
    let option = allows(Some(IntentScope::Once)).or_else(|| allows(None))?;
    Some(RequestAnswer::Option {
        option_id: option.option_id.clone(),
        feedback: None,
    })
}
