//! OpenCode 2.6.7 over its server's own API against the rows of its
//! `opencode.db`.
//!
//! The recordings' client was none of Codeg's, so what is played is what the
//! server said: the events go to the driver's [`Projector`], and its turns are
//! made of them here the way `drivers::opencode::turn` has them. Each user
//! message is taken for one Codeg sent, in the middle of a turn for a steer.
//!
//! Every process of a session has a projector of its own, as every connection
//! has.

use std::collections::BTreeSet;

use codeg_acp::drivers::opencode::events::Standing;
use codeg_acp::drivers::opencode::items::{Claim, Out, Projector, ProjectorCx};
use codeg_acp::drivers::opencode::types::{Event, EventBody, InboxKind, SessionMessage};
use codeg_history::item_ids::opencode::{history_id, HistoryRef};
use codeg_history::parsers::opencode::{OpenCodeParser, OPENCODE_DB_FILE};
use codeg_history::parsers::AgentParser;
use codeg_protocol::agent::{
    AgentEvent, CredentialBinding, Failure, FailureClass, ItemStatus, RequestId, StopReason,
    TurnId, TurnOrigin, UserMessageSource,
};
use serde_json::Value;

use super::acp::{rows, write_database};
use super::{check, differences, recording, records, Allow, Difference, Reading, SEGMENT, SHARED};

const VERSION: &str = "2.6.7-server";

struct Case {
    dir: &'static str,
    /// One wire per process of the session, in order.
    wires: &'static [&'static str],
    session: &'static str,
    /// How many turns it has from the session it was forked from: no event
    /// tells of them.
    forked: usize,
    /// How many requests the server made.
    asks: usize,
    gaps: &'static [Allow],
}

impl Case {
    const fn new(dir: &'static str, session: &'static str) -> Self {
        Self {
            dir,
            wires: &["wire.ndjson"],
            session,
            forked: 0,
            asks: 0,
            gaps: &[],
        }
    }
}

/// Those whose session one process ran from its start to its end.
const WHOLE: &[Case] = &[
    Case::new("text-and-tools", "ses_d45105003ffeJ38Nu1o9LCbNMq"),
    Case::new("mcp", "ses_d450ed151ffeCRV2BWQlGhX9vJ"),
    // Stopped in a text and in a command.
    Case::new("stop", "ses_d450df4faffeJ0lhUUlaNMXqh5"),
    // Refused requests, retries that were stopped, a used-up limit.
    Case::new("failure", "ses_d4510a978ffeS7F1M3utrFh40P"),
    // Once, rejected with a note and without, always, stopped while it asks.
    Case {
        asks: 5,
        ..Case::new("permission", "ses_d4510ec00ffebIHDKZgYQNgnh3")
    },
    // Answered, and cancelled.
    Case {
        asks: 2,
        ..Case::new("question", "ses_d450e02cdffe324qOeFfgXAtcK")
    },
    // Into a command, with nothing running, and into one that went to the
    // background.
    Case {
        gaps: &[Allow {
            why: WAKE,
            fits: |found| matches!(found, Difference::Turns { live: 7, history: 6 }),
        }],
        ..Case::new("steer", "ses_d4510e673ffeQBB7YsSU04w5sn")
    },
    // One command that ends, and one that is stopped.
    Case {
        gaps: &[Allow {
            why: WAKE,
            fits: |found| matches!(found, Difference::Turns { live: 3, history: 2 }),
        }],
        ..Case::new("background", "ses_d450f2b5bffeVUOCzT3nqejZjh")
    },
    Case {
        gaps: &[Allow {
            why: WAKE,
            fits: |found| matches!(found, Difference::Turns { live: 2, history: 1 }),
        }],
        ..Case::new("subagent", "ses_d450f3029ffeZ1bNp0VWvsNmSW")
    },
    Case {
        gaps: &[Allow {
            why: "a compaction the user asks for is a turn of its own, and in history part of \
                  the one before",
            fits: |found| matches!(found, Difference::Turns { live: 4, history: 3 }),
        }],
        ..Case::new("compact", "ses_d450f3470ffeuYgIgFcdF2Zlvv")
    },
    Case {
        wires: &["wire.a.ndjson"],
        gaps: &[
            Allow {
                why: "each round of a goal is a turn, and in history part of the one before",
                fits: |found| matches!(found, Difference::Turns { live: 3, history: 1 }),
            },
            Allow {
                why: "the goal's cards are the driver's (`drivers::opencode::goal`): no event \
                      tells of the goal",
                fits: |found| {
                    let card = found.history_item("tool_call");
                    let name = card.and_then(|item| item.body.get("name")?.as_str());
                    name.is_some_and(|name| name.ends_with("_goal"))
                },
            },
        ],
        ..Case::new("goal", "ses_d450eccdfffeRV4jjjveE4XRpo")
    },
];

const PARTIAL: &[Case] = &[
    Case {
        wires: &["wire.ndjson", "wire.again.ndjson"],
        ..Case::new("resume", "ses_d450f1374ffepIc2xQuRjoGQYf")
    },
    // Rewound to its second message, with the files, and killed in a text.
    Case {
        gaps: CUT,
        ..Case::new("fork-and-rewind", "ses_d450dfe20ffeWQ1sB5C3beAwgq")
    },
    // Its fork, before that message.
    Case {
        forked: 1,
        ..Case::new("fork-and-rewind", "ses_d450dfb33ffe6XxQezpwUO8RHd")
    },
    // Killed in a text, and once more in a command.
    Case {
        wires: &[
            "wire.ndjson",
            "wire.after.ndjson",
            "wire.after-tool.ndjson",
        ],
        gaps: CUT,
        ..Case::new("interrupted-stream", "ses_d45089bc9ffe5PyeRF0iR567Mf")
    },
];

const WAKE: &str = "what the agent does once its background work is done is a turn it started, and \
                    in history part of the one before";

const OPENCODE: &[Allow] = &[
    Allow {
        why: "a message's row doesn't say that the agent was at work when it came",
        fits: |found| {
            found
                .field("user_message", "source")
                .is_some_and(|(live, history)| live == "steer" && history == "prompt")
        },
    },
    Allow {
        why: "OpenCode keeps no row of background work: the call that started it says how it ended",
        fits: |found| found.live_item("background_task"),
    },
    Allow {
        why: "the parser leaves out which session a sub-agent has",
        fits: |found| found.live_field("subagent", "child_session_id"),
    },
];

const CUT: &[Allow] = &[Allow {
    why: "what the server was at when it was killed: live ends it as it was last seen, while \
          OpenCode, once it runs again, marks the call failed and keeps no text, or a part of it",
    fits: |found| match found {
        Difference::Field { item, .. } | Difference::LiveOnly(item) => {
            item.status == ItemStatus::Cancelled
        }
        Difference::Turn {
            field: "stop_reason",
            live,
            ..
        } => live == "cancelled",
        _ => false,
    },
}];

#[test]
fn opencode_sessions_read_back_as_they_were_live() {
    let mut problems = Vec::new();
    for case in WHOLE.iter().chain(PARTIAL) {
        let mut played = Played::new(case.session);
        for wire in case.wires {
            let mut asked = Asked::default();
            for event in &events(case, wire) {
                played.event(event, &mut asked);
            }
            let name = format!("{}/{wire}", case.dir);
            assert!(asked.open.is_empty(), "{name}: left open {:?}", asked.open);
            assert_eq!(asked.count, case.asks, "{name}: requests");
            played.stop();
        }
        let name = format!("opencode {} {}", case.dir, case.session);
        let history = history(case);
        problems.extend(check(&name, &played.events, &history, OPENCODE, case.gaps));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

/// The stream breaks after any event, and nothing of what follows is seen but
/// how it all ended. Then it is told again, since a stream that runs before the
/// messages are read may bring what is in them.
#[test]
fn a_break_anywhere_loses_nothing_and_doubles_nothing() {
    let mut problems = Vec::new();
    for case in WHOLE {
        let events = events(case, case.wires[0]);
        let history = history(case);
        let history = Reading::of(&history);
        let standing = standing(case);
        for cut in 0..=events.len() {
            let mut played = Played::new(case.session);
            let mut asked = Asked::default();
            for event in &events[..cut] {
                played.event(event, &mut asked);
            }
            let outs = played.projector.caught_up(&standing);
            played.show(outs, &mut asked);
            played.read_sub_agents(&standing, &mut asked);
            let left: Vec<_> = asked.open.iter().cloned().collect();
            let read_back = unlike(&played.events, &history, case);
            for event in &events[cut..] {
                let outs = played.projector.apply(event);
                played.show(outs, &mut asked);
                played.read_sub_agents(&standing, &mut asked);
            }
            let told_again = unlike(&played.events, &history, case);

            let name = format!("{} broke after {cut} events", case.dir);
            let found = read_back.iter().map(|found| format!("read back: {found}"));
            let again = told_again.iter().map(|found| format!("told again: {found}"));
            let left = left.iter().map(|id| format!("left open: {id}"));
            let left = left.chain(asked.open.iter().map(|id| format!("left open: {id}")));
            problems.extend(
                found
                    .chain(again)
                    .chain(left)
                    .map(|found| format!("{name}: {found}")),
            );
        }
    }
    problems.truncate(20);
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

/// How the items differ, but for their turns: what was missed goes with the turn
/// that runs when it is read back.
fn unlike(live: &[AgentEvent], history: &Reading, case: &Case) -> Vec<String> {
    let of_turns = |found: &Difference| match found {
        Difference::Turns { .. } | Difference::Turn { .. } => true,
        Difference::Field { field, .. } => field == "turn",
        _ => false,
    };
    differences(&Reading::of(live), history)
        .into_iter()
        .filter(|found| !of_turns(found))
        .filter(|found| {
            let mut allowed = SHARED.iter().chain(OPENCODE).chain(case.gaps);
            !allowed.any(|allow| (allow.fits)(found))
        })
        .map(|found| found.to_string().chars().take(2_000).collect())
        .collect()
}

/// A session's conversation as its clients get it.
struct Played {
    session: &'static str,
    projector: Projector,
    events: Vec<AgentEvent>,
    /// The turn that runs.
    turn: Option<(TurnId, TurnOrigin)>,
    turns: usize,
    /// What the user sent and the agent hasn't taken up yet.
    waiting: BTreeSet<String>,
}

/// The requests of one process.
#[derive(Default)]
struct Asked {
    open: BTreeSet<RequestId>,
    count: usize,
}

impl Played {
    fn new(session: &'static str) -> Self {
        Self {
            session,
            projector: projector(session),
            events: Vec::new(),
            turn: None,
            turns: 0,
            waiting: BTreeSet::new(),
        }
    }

    fn event(&mut self, event: &Event, asked: &mut Asked) {
        let own = event.is_of(self.session);
        match &event.body {
            EventBody::InboxEnqueued(enqueued) if own => {
                if enqueued.item.kind != InboxKind::Synthetic {
                    self.waiting.insert(enqueued.inbox_id.clone());
                }
            }
            EventBody::InboxCancelled(cancelled) if own => {
                self.waiting.remove(&cancelled.inbox_id);
            }
            // With something to take up, that is what the turn is for.
            EventBody::ExecutionStarted if own && self.waiting.is_empty() => {
                self.start(TurnOrigin::Agent);
            }
            EventBody::InboxDelivered(delivered)
                if own && self.waiting.remove(&delivered.inbox_id) =>
            {
                let source = if self.turn.is_some() {
                    UserMessageSource::Steer
                } else {
                    self.start(TurnOrigin::Prompt);
                    UserMessageSource::Prompt
                };
                let claim = Claim {
                    op_id: format!("op-{}", delivered.inbox_id),
                    source,
                };
                self.projector.claim(&delivered.inbox_id, claim);
            }
            _ => {}
        }

        let outs = self.projector.apply(event);
        self.show(outs, asked);

        match &event.body {
            _ if !own => {}
            EventBody::ExecutionSucceeded => self.end(StopReason::EndTurn, None),
            EventBody::ExecutionInterrupted(_) => self.end(StopReason::Cancelled, None),
            EventBody::ExecutionFailed(failed) => {
                let failure = Failure::new(FailureClass::Other, failed.error.message.clone());
                self.end(StopReason::Error, Some(failure));
            }
            EventBody::RevertCommitted(reverted) => {
                let first = HistoryRef::Message {
                    message_id: &reverted.to,
                };
                let item_id = history_id(SEGMENT, self.session, first);
                self.events.push(AgentEvent::ThreadTruncate { item_id });
            }
            _ => {}
        }
    }

    fn show(&mut self, outs: Vec<Out>, asked: &mut Asked) {
        for out in outs {
            match out {
                Out::Event(event) => self.events.push(event),
                Out::Open(request) => {
                    asked.count += 1;
                    assert!(asked.open.insert(request.request_id), "asked for twice");
                }
                Out::Withdraw { request_id, .. } => {
                    assert!(asked.open.remove(&request_id), "{request_id} isn't open");
                }
                Out::Reply(reply) => panic!("nobody was asked: {reply:?}"),
                Out::Declined { name } => panic!("{name} can be asked for"),
            }
        }
    }

    /// The messages the projector asks for, as they are in `standing`.
    fn read_sub_agents(&mut self, standing: &Standing, asked: &mut Asked) {
        for child in self.projector.unread_sub_agents() {
            let mut messages = standing.messages.iter();
            let (_, rows) = messages.find(|(session, _)| *session == child).unwrap();
            let outs = self.projector.sub_agent_messages(&child, rows);
            self.show(outs, asked);
        }
    }

    /// The process is gone, and the next one's connection has another projector.
    fn stop(&mut self) {
        let outs = self.projector.settle(ItemStatus::Cancelled);
        self.show(outs, &mut Asked::default());
        self.end(StopReason::Cancelled, None);
        self.waiting.clear();
        self.projector = projector(self.session);
    }

    fn start(&mut self, origin: TurnOrigin) {
        self.turns += 1;
        let turn_id = TurnId::new(format!("turn-{}", self.turns));
        self.events.push(AgentEvent::TurnStarted {
            turn_id: turn_id.clone(),
            attempt: 1,
            origin,
        });
        self.projector.set_turn(Some(turn_id.clone()));
        self.turn = Some((turn_id, origin));
    }

    fn end(&mut self, stop_reason: StopReason, failure: Option<Failure>) {
        let Some((turn_id, origin)) = self.turn.take() else {
            return;
        };
        self.events.push(AgentEvent::TurnCompleted {
            turn_id,
            attempt: 1,
            origin,
            stop_reason,
            failure,
        });
        self.projector.set_turn(None);
    }
}

fn projector(session: &str) -> Projector {
    Projector::new(ProjectorCx {
        segment: SEGMENT.to_owned(),
        session: session.to_owned(),
        directory: "/project".into(),
        binding: CredentialBinding::new("open_code:parity"),
    })
}

/// What the server said in one of the case's processes.
fn events(case: &Case, wire: &str) -> Vec<Event> {
    records(&recording("opencode", VERSION, case.dir).join(wire))
        .iter_mut()
        .filter_map(|record| Event::read(record["line"].get_mut("event")?.take()))
        .collect()
}

fn dump(case: &Case) -> Value {
    let dir = recording("opencode", VERSION, case.dir);
    let dump = std::fs::read_to_string(dir.join("transcript/opencode-db.json")).unwrap();
    serde_json::from_str(&dump).unwrap()
}

/// The session's events as its rows give them, without the turns it was forked
/// with.
fn history(case: &Case) -> Vec<AgentEvent> {
    let dir = tempfile::tempdir().unwrap();
    write_database(&dir.path().join(OPENCODE_DB_FILE), &dump(case));
    let events = OpenCodeParser::with_base_dir(dir.path().to_path_buf())
        .read_events(case.session, SEGMENT)
        .unwrap();
    let mut ended = 0;
    events
        .into_iter()
        .skip_while(|event| {
            let copied = ended < case.forked;
            if matches!(event, AgentEvent::TurnCompleted { .. }) {
                ended += 1;
            }
            copied
        })
        .collect()
}

/// What the server answers once the session and its sub-agents are done: every
/// message, and nothing that runs or waits.
fn standing(case: &Case) -> Standing {
    let dump = dump(case);
    let of = |session: &str| -> (String, Vec<SessionMessage>) {
        let mut messages: Vec<&Value> = rows(&dump, "session_message")
            .iter()
            .filter(|row| row["session_id"] == session)
            .collect();
        messages.sort_by_key(|row| row["seq"].as_i64());
        let messages = messages.into_iter().map(|row| message(&dump, row));
        (session.to_owned(), messages.collect())
    };
    let sub_agents = rows(&dump, "session_v2")
        .iter()
        .filter(|row| row["parent_id"] == case.session)
        .filter_map(|row| row["id"].as_str());
    Standing {
        jobs: Some(Vec::new()),
        messages: std::iter::once(case.session)
            .chain(sub_agents)
            .map(of)
            .collect(),
        ..Standing::default()
    }
}

/// A stored message with its parts in it, which have a table of their own.
fn message(dump: &Value, row: &Value) -> SessionMessage {
    let mut data = row["data"].clone();
    if row["type"] == "assistant" {
        let mut parts: Vec<&Value> = rows(dump, "session_part")
            .iter()
            .filter(|part| part["message_id"] == row["id"])
            .collect();
        parts.sort_by_key(|part| part["ordinal"].as_i64());
        data["content"] = parts.into_iter().map(|part| part["data"].clone()).collect();
    }
    SessionMessage {
        id: row["id"].as_str().unwrap().to_owned(),
        kind: row["type"].as_str().unwrap().to_owned(),
        data,
    }
}
