//! ZCode 4.2.1's app-server against the rows of its database.
//!
//! The recordings' client was none of Codeg's, so what is played is what ZCode
//! said: the frames go to the driver's [`Rows`], and what is new in them to its
//! [`Projector`]. The turns are made of the same news here, the way
//! `drivers::zcode::turn` has them. Each user message is taken for one Codeg sent.
//!
//! Every process of a session has rows and a projector of its own, as every
//! connection has.
//!
//! What a turn failed with is the same on both sides, but for its text: live it is
//! the provider's own, which ZCode keeps nowhere. A break may swallow it, and then
//! the driver has it from the database, too.
//!
//! The cases of `by-source` weren't recorded but written after ZCode's source, as
//! their `case.md` says.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use codeg_acp::drivers::zcode::items::{Claim, Out, Projector, ProjectorCx};
use codeg_acp::drivers::zcode::limits::{classify, unexplained};
use codeg_acp::drivers::zcode::rows::{Applied, News, Rows, Turn};
use codeg_acp::drivers::zcode::scripted::Recording;
use codeg_acp::drivers::zcode::types::{
    self, Frame, FramePayload, Row, RowId, RowsPage, RowsWindow, SessionError, Snapshot, TurnState,
};
use codeg_history::parsers::zcode::ZCodeParser;
use codeg_history::parsers::AgentParser;
use codeg_protocol::agent::{
    AgentEvent, CredentialBinding, Failure, FailureClass, ItemStatus, RequestId, StopReason,
    TurnId, TurnOrigin, UserMessageSource,
};
use rusqlite::{params, Connection};
use serde_json::Value;

use super::acp::rows as table;
use super::{check, differences, Allow, Difference, Reading, SEGMENT, SHARED};

struct Case {
    /// Under [`Recording::folder`].
    dir: &'static str,
    /// One wire per process of the session, in order.
    wires: &'static [&'static str],
    session: &'static str,
    /// How many requests ZCode made.
    asks: usize,
    gaps: &'static [Allow],
}

impl Case {
    const fn new(dir: &'static str, session: &'static str) -> Self {
        Self {
            dir,
            wires: &["wire.ndjson"],
            session,
            asks: 0,
            gaps: &[],
        }
    }

    fn recording(&self, wire: &str) -> Recording {
        Recording::load(&format!("{}/{wire}", self.dir))
    }

    /// What ZCode said of the session and its sub-agents.
    fn frames(&self, recording: &Recording) -> Vec<Frame> {
        let mut frames = recording.frames();
        frames.retain(|frame| {
            frame.session == self.session || frame.session.starts_with("sess_subagent_")
        });
        frames
    }
}

/// Those whose session one process ran from its start to its end.
const WHOLE: &[Case] = &[
    // A command that ends, and one that is stopped.
    Case::new("background", "sess_7526f35a-5f17-4906-ac12-1c0846efc67a"),
    Case::new("compact", "sess_956f15e5-25cf-4d3b-94fb-3db8c50835ed"),
    // Refused requests, and retries that were stopped.
    Case::new("failure", "sess_a3401aff-bb77-4489-be9c-ddd38f632247"),
    Case::new("fork", "sess_676228d8-5410-4621-964b-8f206284c68d"),
    Case::new("fork", "sess_8a0ad903-5a12-4ab5-b674-92a37bd58699"),
    // Into a turn that runs, too.
    Case::new("guide", "sess_a406323b-2a6c-4415-a5a7-9b573ca5359e"),
    Case {
        asks: 1,
        ..Case::new("mcp", "sess_98981a9f-a5a7-449f-9859-de7c30ed9f6d")
    },
    Case::new("mcp", "sess_e730fe44-acb4-4a61-b669-fdb3dcea08ce"),
    Case {
        asks: 4,
        ..Case::new("permission", "sess_9624d333-b351-4be6-a4bd-ec338eafc428")
    },
    Case {
        asks: 2,
        ..Case::new("plan", "sess_de6fd2ce-38ca-46c7-b44e-0352e1a865df")
    },
    Case::new("provider-chat", "sess_8ba14aa2-8ec2-4d68-9187-0319c7f2a3fc"),
    Case::new("provider-responses", "sess_106b6e71-808b-4ac3-a04f-ae07dd59e0da"),
    Case {
        asks: 2,
        ..Case::new("question", "sess_40e034aa-946d-4aad-a9aa-b76a7f14f93e")
    },
    Case::new("rewind", "sess_17c1bddf-7e4b-4a1c-9c8d-b6bfd0dd9e6e"),
    Case {
        asks: 1,
        ..Case::new("rewind-v1", "sess_a5f8084a-a4b1-418c-bfbd-b1934f6b0319")
    },
    // Stopped in a text and in a command.
    Case::new("stop", "sess_470c2b0a-ba27-4678-b15e-af4a1c2fb105"),
    Case {
        gaps: &[Allow {
            why: "the recording's client never followed the second sub-agent",
            fits: |found| {
                let Difference::HistoryOnly(item) = found else {
                    return false;
                };
                item.id.as_str().contains(":sess_subagent_agent_9f1ad020")
            },
        }],
        ..Case::new("subagent", "sess_e3d8b925-be3c-437f-90ef-f511b5eac872")
    },
    Case {
        wires: &["wire.app-server.ndjson"],
        ..Case::new("bridge", "sess_ff514b43-c361-440c-861f-5fe1a9b707a8")
    },
    Case::new("../by-source/goal", "sess_goal"),
    Case::new("../by-source/long", "sess_long"),
    Case {
        asks: 1,
        ..Case::new("../by-source/nested", "sess_nested")
    },
];

const PARTIAL: &[Case] = &[
    Case {
        wires: &["wire.ndjson", "wire.subscribe.ndjson", "wire.resume.ndjson"],
        ..Case::new("resume", "sess_95d2897d-0008-4336-971b-7844dbce4854")
    },
    // Killed in a text, and once more in a command.
    Case {
        wires: &["wire.ndjson", "wire.after.ndjson", "wire.after-tool.ndjson"],
        gaps: &[Allow {
            why: "what the process was at when it was killed: live ends it as it was last seen, \
                  and ZCode had kept less of it",
            fits: |found| match found {
                Difference::Field { item, .. } | Difference::LiveOnly(item) => {
                    item.status == ItemStatus::Cancelled
                }
                _ => false,
            },
        }],
        ..Case::new("interrupted-stream", "sess_3eeda853-1beb-4ba7-a9d0-a6307415f8d6")
    },
];

const ZCODE: &[Allow] = &[
    Allow {
        why: "the text of a turn's failure: ZCode's database has a sentence of ZCode's own for \
              it (`message.data.error`, `model_usage.error_message`), and nowhere the \
              provider's words. The rest of it is compared in `unlike_failures`",
        fits: |found| {
            let texts = found.turn("failure");
            texts.is_some_and(|(live, history)| live.is_string() && history.is_string())
        },
    },
    Allow {
        why: "the same on its item, where a limit is live only, too: it is one of the credential \
              the turn ran on, and history knows of none",
        fits: |found| {
            let but_for_them = |failure: &Value| {
                let mut failure = failure.clone();
                for name in ["message", "limit"] {
                    failure[name] = Value::Null;
                }
                failure
            };
            let failures = found.field("error", "failure");
            failures.is_some_and(|(live, history)| {
                let is_there = live.is_object() && history.is_object();
                is_there && but_for_them(live) == but_for_them(history)
            })
        },
    },
    Allow {
        why: "ZCode keeps no row of background work: the call that started it says how it ended",
        fits: |found| found.live_item("background_task"),
    },
];

#[test]
fn zcode_sessions_read_back_as_they_were_live() {
    let mut problems = Vec::new();
    for case in WHOLE.iter().chain(PARTIAL) {
        let home = home(case);
        let mut played = Played::new(case.session, home.path());
        for wire in case.wires {
            let recording = case.recording(wire);
            for frame in case.frames(&recording) {
                played.hear(frame, &|session, before| {
                    recorded_page(&recording, session, before)
                });
            }
            let name = &recording.name;
            assert!(played.open.is_empty(), "{name}: left open {:?}", played.open);
            played.stop();
        }
        let name = format!("zcode {} {}", case.dir, case.session);
        assert_eq!(played.asked, case.asks, "{name}: requests");
        let history = history(case, home.path());
        problems.extend(check(&name, &played.events, &history, ZCODE, case.gaps));
        let failures = unlike_failures(&played.events, &history);
        problems.extend(failures.map(|found| format!("{name}: {found}")));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

/// The connection breaks after any frame. The conversations are followed anew when
/// there is one more, or when all is over, and begin with a snapshot then: with all
/// their rows, or with the last two, and the others are asked for. What comes after
/// that is heard again.
#[test]
fn a_break_anywhere_loses_nothing_and_doubles_nothing() {
    let mut problems = Vec::new();
    for case in WHOLE {
        let recording = case.recording(case.wires[0]);
        let frames = case.frames(&recording);
        let recorded = |session: &str, before: RowId| recorded_page(&recording, session, before);
        let home = home(case);
        let history = history(case, home.path());
        let reading = Reading::of(&history);
        for cut in 1..frames.len() {
            for back in [cut + 1, frames.len()] {
                let server = after(&frames[..back], &recorded);
                for window in [usize::MAX, 2] {
                    let mut played = Played::new(case.session, home.path());
                    for frame in &frames[..cut] {
                        played.hear(frame.clone(), &recorded);
                    }
                    played.follow_anew(&server, window);
                    for frame in &frames[back..] {
                        played.hear(frame.clone(), &recorded);
                    }
                    let found = unlike(&played.events, &reading, case);
                    let failures = unlike_failures(&played.events, &history);
                    let left = played.open.iter().map(|id| format!("left open: {id}"));
                    let name = format!("{} broke after {cut} until {back}", case.dir);
                    problems.extend(
                        found
                            .into_iter()
                            .chain(failures)
                            .chain(left)
                            .map(|found| format!("{name}, {window} rows: {found}")),
                    );
                }
            }
        }
    }
    problems.truncate(20);
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

fn unlike(live: &[AgentEvent], history: &Reading, case: &Case) -> Vec<String> {
    differences(&Reading::of(live), history)
        .into_iter()
        .filter(|found| {
            let mut allowed = SHARED.iter().chain(ZCODE).chain(case.gaps);
            !allowed.any(|allow| (allow.fits)(found))
        })
        .map(|found| found.to_string().chars().take(2_000).collect())
        .collect()
}

/// How the failures of the turns differ in more than their text.
fn unlike_failures(live: &[AgentEvent], history: &[AgentEvent]) -> Option<String> {
    let (live, history) = (failures(live), failures(history));
    (live != history).then(|| format!("turns failed with {live:?} live, {history:?} in history"))
}

/// The class and the code of what each failed turn failed with, and whether it may
/// go well another time.
fn failures(events: &[AgentEvent]) -> Vec<(FailureClass, Option<&str>, bool)> {
    let failures = events.iter().filter_map(|event| match event {
        AgentEvent::TurnCompleted { failure, .. } => failure.as_ref(),
        _ => None,
    });
    failures
        .map(|failure| (failure.class, failure.native_code.as_deref(), failure.retryable))
        .collect()
}

/// Reads rows of a conversation: those before one that it has.
type Older<'a> = &'a dyn Fn(&str, RowId) -> RowsPage;

/// The page that the recording's client read.
fn recorded_page(recording: &Recording, session: &str, before: RowId) -> RowsPage {
    let mut asked = recording.asked().into_iter();
    let page = asked.find(|(method, params, _)| {
        method.ends_with("/rowsRange")
            && params["sessionId"] == session
            && params["before"] == before
    });
    let Some((.., page)) = page else {
        panic!("{}: nobody read what is before {before}", recording.name);
    };
    serde_json::from_value(page.clone()).unwrap()
}

/// What is new with `frame`, once all that is needed to tell is read.
fn take(rows: &mut Rows, frame: Frame, older: Older) -> Vec<News> {
    let mut applied = rows.apply(frame);
    loop {
        applied = match applied {
            Applied::News(news) => return news,
            Applied::Gap => panic!("a frame of {} is missing", rows.session()),
            Applied::Hole { before } => {
                let page = older(rows.session(), before);
                rows.fill(before, page)
            }
        };
    }
}

/// The conversations as ZCode has them after `frames`.
fn after(frames: &[Frame], older: Older) -> BTreeMap<String, Rows> {
    let mut server: BTreeMap<String, Rows> = BTreeMap::new();
    for frame in frames {
        let session = &frame.session;
        let rows = server
            .entry(session.clone())
            .or_insert_with(|| Rows::of_subagent(session.as_str()));
        take(rows, frame.clone(), older);
    }
    server
}

/// What ZCode sends of `rows` to whoever follows them now, with the last `window`.
fn snapshot(rows: &Rows, window: usize) -> Frame {
    let position = rows.position().unwrap();
    let all: Vec<&Row> = rows.iter().collect();
    let last = &all[all.len().saturating_sub(window)..];
    let snapshot = Snapshot {
        session_id: rows.session().to_owned(),
        log_epoch: position.log_epoch.clone(),
        seq: position.seq,
        rows: RowsWindow {
            window: last.iter().map(|row| (*row).clone()).collect(),
            total_count: all.len() as u64,
            first_row_id: all.first().map(|row| row.id),
        },
        state: rows.state().clone(),
    };
    Frame {
        session: rows.session().to_owned(),
        from: 0,
        to: position.seq,
        payload: FramePayload::Snapshot {
            snapshot: Box::new(snapshot),
        },
    }
}

/// The three rows of `rows` before `before`: few, so that there are more pages.
fn page(rows: &Rows, before: RowId) -> RowsPage {
    let position = rows.position().unwrap();
    let all: Vec<&Row> = rows.iter().filter(|row| row.id < before).collect();
    let first = all.len().saturating_sub(3);
    RowsPage {
        rows: all[first..].iter().map(|row| (*row).clone()).collect(),
        at_seq: position.seq,
        at_log_epoch: position.log_epoch.clone(),
        has_more: first > 0,
    }
}

/// A session's conversation as its clients get it.
struct Played {
    session: &'static str,
    projector: Projector,
    /// The session's own, then those of its sub-agents.
    rows: Vec<Rows>,
    events: Vec<AgentEvent>,
    /// The turn that runs.
    turn: Option<(TurnId, TurnOrigin)>,
    turns: usize,
    open: BTreeSet<RequestId>,
    asked: usize,
}

impl Played {
    /// Of a user with the ZCode home `home`.
    fn new(session: &'static str, home: &Path) -> Self {
        Self {
            session,
            projector: Projector::new(ProjectorCx {
                segment: SEGMENT.to_owned(),
                session: session.to_owned(),
                directory: "/project".into(),
                binding: CredentialBinding::new("zcode:parity"),
                database: Some(home.join(DATABASE)),
            }),
            rows: vec![Rows::of_conversation(session)],
            events: Vec::new(),
            turn: None,
            turns: 0,
            open: BTreeSet::new(),
            asked: 0,
        }
    }

    fn hear(&mut self, frame: Frame, older: Older) {
        let mut rows = self.rows.iter();
        let at = rows.position(|rows| rows.session() == frame.session);
        let at = at.unwrap_or_else(|| panic!("nobody follows {}", frame.session));
        let news = take(&mut self.rows[at], frame, older);
        for news in self.projector.explained(self.rows[at].session(), news) {
            self.tell(at, &news);
        }
    }

    /// Each conversation begins with a snapshot of what `server` has, also one that
    /// is known of only now.
    fn follow_anew(&mut self, server: &BTreeMap<String, Rows>, window: usize) {
        let older = |session: &str, before: RowId| page(&server[session], before);
        let mut at = 0;
        while let Some(rows) = self.rows.get(at) {
            if let Some(there) = server.get(rows.session()) {
                self.hear(snapshot(there, window), &older);
            }
            at += 1;
        }
    }

    /// What the driver does with `news` of the conversation `at`.
    fn tell(&mut self, at: usize, news: &News) {
        let is_own = at == 0;
        match news {
            News::TurnBegan(turn) if is_own => self.start(turn),
            News::Taken { command_id, .. } if is_own => {
                let claim = Claim {
                    op_id: format!("op-{command_id}"),
                    source: UserMessageSource::Prompt,
                };
                self.projector.claim(command_id, claim);
            }
            News::CutOutOfSight => panic!("all rows are here"),
            _ => {}
        }
        let outs = self.projector.apply(news, &self.rows[at]);
        self.show(outs);
        match news {
            News::TurnEnded { turn, error } if is_own => self.end(turn, error.as_deref()),
            News::Subagent { session }
                if !self.rows.iter().any(|rows| rows.session() == session) =>
            {
                self.rows.push(Rows::of_subagent(session.as_str()));
            }
            _ => {}
        }
    }

    fn show(&mut self, outs: Vec<Out>) {
        for out in outs {
            match out {
                Out::Event(event) => self.events.push(event),
                Out::Open(request) => {
                    self.asked += 1;
                    assert!(self.open.insert(request.request_id), "asked for twice");
                }
                Out::Withdraw { request_id, .. } => {
                    assert!(self.open.remove(&request_id), "{request_id} isn't open");
                }
                Out::Reply(reply) => panic!("nobody was asked: {reply:?}"),
                Out::Declined { name } => panic!("{name} can be asked for"),
            }
        }
    }

    fn start(&mut self, turn: &Turn) {
        assert!(self.turn.is_none(), "one turn at a time");
        self.turns += 1;
        let turn_id = TurnId::new(format!("turn-{}", self.turns));
        let origin = match turn.header.origin {
            types::TurnOrigin::UserInput
            | types::TurnOrigin::EditRerun
            | types::TurnOrigin::WorkflowLaunch => TurnOrigin::Prompt,
            _ => TurnOrigin::Agent,
        };
        self.events.push(AgentEvent::TurnStarted {
            turn_id: turn_id.clone(),
            attempt: 1,
            origin,
        });
        self.projector.set_turn(&turn.id, turn_id.clone());
        self.turn = Some((turn_id, origin));
    }

    fn end(&mut self, turn: &Turn, error: Option<&SessionError>) {
        let (stop_reason, failure) = match turn.header.state {
            TurnState::CompletedSuccess => (StopReason::EndTurn, None),
            TurnState::CompletedInterrupted => (StopReason::Cancelled, None),
            TurnState::Failed => {
                let binding = &self.projector.cx().binding;
                let failure = error.map_or_else(unexplained, |error| classify(error, binding));
                (StopReason::Error, Some(failure))
            }
            state => panic!("{state:?} is no end"),
        };
        self.ends(stop_reason, failure);
    }

    fn ends(&mut self, stop_reason: StopReason, failure: Option<Failure>) {
        let (turn_id, origin) = self.turn.take().expect("a turn runs");
        self.events.push(AgentEvent::TurnCompleted {
            turn_id,
            attempt: 1,
            origin,
            stop_reason,
            failure,
        });
    }

    /// The process is gone, and the next one's connection begins afresh.
    fn stop(&mut self) {
        let outs = self.projector.settle(ItemStatus::Cancelled);
        self.show(outs);
        if self.turn.is_some() {
            self.ends(StopReason::Cancelled, None);
        }
        self.projector = Projector::new(self.projector.cx().clone());
        self.rows = vec![Rows::of_conversation(self.session)];
    }
}

/// Where ZCode's database is in its home.
const DATABASE: &str = "cli/db/db.sqlite";

/// A ZCode home with the case's database.
fn home(case: &Case) -> tempfile::TempDir {
    let dump = Recording::folder().join(case.dir).join("transcript/zcode-db.json");
    let dump: Value = serde_json::from_str(&std::fs::read_to_string(dump).unwrap()).unwrap();
    let home = tempfile::tempdir().unwrap();
    write_database(&home.path().join(DATABASE), &dump);
    home
}

/// The session's events as the database in `home` gives them, without the turns it
/// had before the recording: no news tells of them.
fn history(case: &Case, home: &Path) -> Vec<AgentEvent> {
    let events = ZCodeParser::with_base_dir(home.to_path_buf())
        .read_events(case.session, SEGMENT)
        .unwrap();
    let (past, mut ended) = (past_turns(case), 0);
    events
        .into_iter()
        .skip_while(|event| {
            let is_past = ended < past;
            if matches!(event, AgentEvent::TurnCompleted { .. }) {
                ended += 1;
            }
            is_past
        })
        .collect()
}

/// How many turns the session has when it is opened first.
fn past_turns(case: &Case) -> usize {
    let mut frames = case.frames(&case.recording(case.wires[0]));
    match frames.swap_remove(0).payload {
        FramePayload::Snapshot { snapshot } => {
            let window = snapshot.rows.window.iter();
            window.filter(|row| row.header().is_some()).count()
        }
        FramePayload::Deltas { .. } => panic!("a snapshot comes first"),
    }
}

/// ZCode's database, with the tables and columns the parser reads.
fn write_database(database: &Path, dump: &Value) {
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let db = Connection::open(database).unwrap();
    db.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT NOT NULL, \
         title TEXT NOT NULL, parent_id TEXT, task_type TEXT, revert TEXT, \
         time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);\n\
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
         time_created INTEGER NOT NULL, data TEXT NOT NULL, sequence INTEGER);\n\
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, \
         session_id TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL, \
         sequence INTEGER);\n\
         CREATE TABLE session_entry (session_id TEXT NOT NULL, type TEXT NOT NULL, \
         time_created INTEGER NOT NULL, data TEXT NOT NULL);\n\
         CREATE TABLE session_target (session_id TEXT PRIMARY KEY, status TEXT NOT NULL);",
    )
    .unwrap();
    for row in table(dump, "session") {
        db.execute(
            "INSERT INTO session VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row["id"].as_str(),
                row["directory"].as_str(),
                row["title"].as_str(),
                row["parent_id"].as_str(),
                row["task_type"].as_str(),
                row["revert"].as_str(),
                row["time_created"].as_i64(),
                row["time_updated"].as_i64(),
            ],
        )
        .unwrap();
    }
    for row in table(dump, "message") {
        db.execute(
            "INSERT INTO message VALUES (?, ?, ?, ?, ?)",
            params![
                row["id"].as_str(),
                row["session_id"].as_str(),
                row["time_created"].as_i64(),
                row["data"].to_string(),
                row["sequence"].as_i64(),
            ],
        )
        .unwrap();
    }
    // What ZCode tells its model is cut in the dumps. What it says of background
    // work is here as a whole, too.
    let notices: HashMap<&str, &Value> = table(dump, "session_input")
        .iter()
        .filter(|input| input["kind"] == "backgroundNotification")
        .filter_map(|input| Some((input["promoted_message_id"].as_str()?, &input["payload"])))
        .collect();
    for row in table(dump, "part") {
        let mut data = row["data"].clone();
        let notice = row["message_id"].as_str().and_then(|id| notices.get(id));
        if let Some(notice) = notice.filter(|_| data["type"] == "text") {
            data["text"] = notice["text"].clone();
        }
        db.execute(
            "INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)",
            params![
                row["id"].as_str(),
                row["message_id"].as_str(),
                row["session_id"].as_str(),
                row["time_created"].as_i64(),
                data.to_string(),
                row["sequence"].as_i64(),
            ],
        )
        .unwrap();
    }
    for row in table(dump, "session_entry") {
        db.execute(
            "INSERT INTO session_entry VALUES (?, ?, ?, ?)",
            params![
                row["session_id"].as_str(),
                row["type"].as_str(),
                row["time_created"].as_i64(),
                row["data"].to_string(),
            ],
        )
        .unwrap();
    }
    for row in table(dump, "session_target") {
        db.execute(
            "INSERT INTO session_target VALUES (?, ?)",
            params![row["session_id"].as_str(), row["status"].as_str()],
        )
        .unwrap();
    }
}
