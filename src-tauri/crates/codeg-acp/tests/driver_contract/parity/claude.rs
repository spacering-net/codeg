//! Claude Code 2.1.352 against its transcripts.
//!
//! The `steer-now` recording is left out: Codeg sends a steer `now` only
//! into a compaction, so no session of its own goes the way that one did. What
//! such a steer may differ in is its `source`: it stops the turn and Claude
//! Code records it as the prompt of the next one, which nothing in the
//! transcript tells from a prompt the user waited to send.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use codeg_acp::driver::ResumeSession;
use codeg_acp::drivers::claude::transport::memory::{control_success, MemorySpawner, Responder};
use codeg_history::parsers::claude::{ClaudeParser, BACKGROUND_TASK_MARKER};
use codeg_history::parsers::AgentParser;
use serde_json::{json, Value};

use super::{check, recording, records, Allow, Difference, Player, Step, SEGMENT};
use crate::claude::ClaudeUnderTest;
use crate::harness::{open_session, FENCE};

const VERSION: &str = "2.1.352";

struct Case {
    dir: &'static str,
    /// One wire per process of the session, in order.
    wires: &'static [&'static str],
    /// The config dir the session was recorded in, below the case's.
    config: &'static str,
    session: &'static str,
    gaps: &'static [Allow],
}

const CASES: &[Case] = &[
    Case {
        dir: "permission",
        wires: &["wire.ndjson"],
        config: "transcript",
        session: "04a6c164-9a2d-4a7f-86d4-8e8548191a67",
        gaps: &[],
    },
    // Text between tools, sent as thinking.
    Case {
        dir: "narration",
        wires: &["wire.ndjson"],
        config: "transcript",
        session: "9d350297-eb16-4679-a827-1d979c286b1c",
        gaps: &[],
    },
    Case {
        dir: "repeated-prompt",
        wires: &["wire.ndjson"],
        config: "transcript",
        session: "7aa7c59b-f135-45c7-a6b2-372f9102dacc",
        gaps: &[],
    },
    Case {
        dir: "interrupted-stream",
        wires: &["wire.ndjson"],
        config: "transcript",
        session: "b873b4d1-e7a2-4d8b-9150-0777f57f621c",
        gaps: &[],
    },
    Case {
        dir: "steer",
        wires: &["wire.ndjson"],
        config: "transcript",
        session: "e437d09b-89fd-4513-aa42-acaf80d89696",
        gaps: &[],
    },
    // A subagent in the background; the turn Claude Code starts for its
    // report.
    Case {
        dir: "subagent",
        wires: &["wire.ndjson"],
        config: "transcript",
        session: "a9266da2-eb74-432f-81bc-6a8eb95658a1",
        gaps: BACKGROUND_SUBAGENT,
    },
    Case {
        dir: "failure",
        wires: &["wire.ndjson"],
        config: "transcript",
        session: "b693ac20-0e94-4fe5-a370-59eacc715243",
        gaps: &[],
    },
    Case {
        dir: "resume",
        wires: &["wire.setup.ndjson", "wire.ndjson"],
        config: "transcript",
        session: "2b23fda0-279c-4a1a-beb3-1dce35f8dca4",
        gaps: &[],
    },
    // A file written, then overwritten, then a subagent.
    Case {
        dir: "transplant-c1",
        wires: &["wire.setup.ndjson"],
        config: "transcript/A",
        session: "4d0139ea-fd6a-4c82-bd45-94a8073cc655",
        gaps: FOREGROUND_SUBAGENT,
    },
    Case {
        dir: "c4-long-path",
        wires: &["wire.setup.ndjson", "wire.ndjson"],
        config: "transcript/B",
        session: "69cd9fbb-538a-45f3-8dad-e324b265c334",
        gaps: &[],
    },
    Case {
        dir: "title",
        wires: &["wire.ndjson"],
        config: "transcript/nonessential-default",
        session: "bbaf9d8d-1a03-455d-9986-6e35360bf323",
        gaps: &[],
    },
    Case {
        dir: "title",
        wires: &["wire.nonessential-off.ndjson"],
        config: "transcript/nonessential-off",
        session: "f7974527-776c-4cab-b723-74d7acbf9fad",
        gaps: &[],
    },
    Case {
        dir: "todo-tools",
        wires: &["wire.ndjson"],
        config: "transcript/haiku-todo1",
        session: "cb44144b-967d-4948-b9e4-2c2ec97d2204",
        gaps: &[],
    },
    Case {
        dir: "todo-tools",
        wires: &["wire.opus-default.ndjson"],
        config: "transcript/opus-default",
        session: "120bc1ad-195d-4fcc-a5a4-0b1e230004f0",
        gaps: &[],
    },
    Case {
        dir: "fork",
        wires: &["wire.setup.ndjson"],
        config: "transcript",
        session: "e09271ac-12aa-4d93-b609-00a2894c2670",
        gaps: &[],
    },
];

const CLAUDE: &[Allow] = &[
    Allow {
        why: "the to-do list, plan and background task the driver derives from a call beside it: \
              history shows the call",
        fits: |found| {
            ["todo", "plan", "background_task"]
                .iter()
                .any(|kind| found.live_item(kind))
        },
    },
    Allow {
        why: "the link to a subagent's session opens it while it runs",
        fits: |found| found.live_field("subagent", "child_session_id"),
    },
];

const BACKGROUND_SUBAGENT: &[Allow] = &[
    Allow {
        why: "the call returned before its subagent ran, so its result has nothing to make \
              history's card of; live the task's frames keep the card",
        fits: |found| found.live_item("subagent") || found.live_field("tool_call", "subagent_ref"),
    },
    Allow {
        why: "history puts what became of the task in place of the call's launch note, for the \
              card; live the task's own item says it",
        fits: |found| {
            found
                .texts("tool_call", "output")
                .is_some_and(|(_, history)| history.starts_with(BACKGROUND_TASK_MARKER))
        },
    },
];

const FOREGROUND_SUBAGENT: &[Allow] = &[Allow {
    why: "the recording's client didn't ask for a subagent's text (`forwardSubagentText`), which \
          the driver does: only the subagent's transcript has it",
    fits: |found| {
        // A record's block, not one made of the call's stats.
        matches!(found, Difference::HistoryOnly(item)
            if item.kind() == "assistant_text"
                && item.parent.is_some()
                && !item.id.as_str().contains(":child:"))
    },
}];

#[tokio::test(start_paused = true)]
async fn claude_sessions_read_back_as_they_were_live() {
    let mut problems = Vec::new();
    for case in CASES {
        problems.extend(play(case).await);
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

async fn play(case: &Case) -> Vec<String> {
    let dir = recording("claude", VERSION, case.dir);
    let claude = ClaudeUnderTest::new();
    let mut player = Player::new();
    for wire in case.wires {
        let records = records(&dir.join(wire));
        let steps = steps(&records);
        let spawner = Arc::new(MemorySpawner::new(replay(&records)));
        let factory = claude.factory(spawner);
        let driver = player.start(&factory, claude.launch()).await;
        // Also the first time: a new session gets an id of Codeg's, and the
        // recording has the one it was given.
        let resume = ResumeSession {
            session_id: case.session.to_owned(),
            store: None,
            open: open_session(),
        };
        let opened = driver
            .resume_session(FENCE, resume)
            .await
            .unwrap_or_else(|error| panic!("{}/{wire}: {error}", case.dir));
        assert_eq!(opened.session_id, case.session, "{}/{wire}", case.dir);
        player.play(&steps).await;
        player.stop().await;
    }
    let history = ClaudeParser::with_base_dir(dir.join(case.config).join("projects"))
        .read_events(case.session, SEGMENT)
        .unwrap_or_else(|error| panic!("{} {}: {error}", case.dir, case.session));
    let name = format!("claude {} {}", case.dir, case.wires[0]);
    check(&name, &player.events(), &history, CLAUDE, case.gaps)
}

/// What the recording's client did, up to a request that isn't part of the
/// conversation (a title, a rewind of files): the recordings end with those.
fn steps(records: &[Value]) -> Vec<Step> {
    let mut steps = Vec::new();
    for record in records.iter().filter(|record| record["dir"] == "c2a") {
        let line = &record["line"];
        match kind_of(line).as_str() {
            "user" => {
                let op_id = line["uuid"].as_str().unwrap().to_owned();
                let text = line["message"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                steps.push(if line["priority"].is_string() {
                    Step::Steer { op_id, text }
                } else {
                    Step::Prompt { op_id, text }
                });
            }
            "interrupt" => steps.push(Step::Cancel),
            // The start, and answers to what the CLI asked.
            "initialize" | "control_response" => {}
            _ => break,
        }
    }
    steps
}

/// A frame of the client's: its type, or a control request's subtype.
fn kind_of(frame: &Value) -> String {
    let kind = match frame["type"].as_str() {
        Some("control_request") => frame["request"]["subtype"].as_str(),
        kind => kind,
    };
    kind.unwrap_or_default().to_owned()
}

/// The CLI's lines after one of the client's.
struct Segment {
    kind: String,
    /// The recorded control request's id: its answer is given Codeg's.
    request_id: Value,
    lines: Vec<Value>,
}

/// A CLI that answers each frame of Codeg's with what followed the next
/// recorded frame of its kind, and a control request the recording's client
/// never made with an empty success.
fn replay(records: &[Value]) -> Responder {
    let mut segments: VecDeque<Segment> = VecDeque::new();
    for record in records {
        let line = &record["line"];
        if record["dir"] == "c2a" {
            segments.push_back(Segment {
                kind: kind_of(line),
                request_id: line["request_id"].clone(),
                lines: Vec::new(),
            });
        } else if record["dir"] == "a2c" {
            if let Some(segment) = segments.back_mut() {
                segment.lines.push(line.clone());
            }
        }
    }
    let segments = Mutex::new(segments);
    Arc::new(move |frame: &Value| {
        let kind = kind_of(frame);
        let released = {
            let mut segments = segments.lock().unwrap_or_else(PoisonError::into_inner);
            let next = segments.iter().position(|segment| segment.kind == kind);
            next.and_then(|at| segments.remove(at))
        };
        let request_id = &frame["request_id"];
        let Some(segment) = released else {
            return match (frame["type"].as_str(), request_id.as_str()) {
                (Some("control_request"), Some(id)) => vec![control_success(id, json!({}))],
                _ => Vec::new(),
            };
        };
        let mut lines = segment.lines;
        for line in &mut lines {
            let answers = line["type"] == "control_response"
                && line["response"]["request_id"] == segment.request_id;
            if answers {
                line["response"]["request_id"] = request_id.clone();
            }
        }
        lines
    })
}
