//! Codex against its rollout files.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use codeg_acp::driver::ResumeSession;
use codeg_acp::drivers::codex::pool::{CodexPool, PoolConfig};
use codeg_acp::drivers::codex::testing::{FakeCodex, ScriptedSpawner};
use codeg_acp::drivers::codex::{CodexFactory, TERMINATE_BACKGROUND};
use codeg_history::parsers::codex::CodexParser;
use codeg_history::parsers::{AgentParser, COMPACTION_SUMMARY_META_KEY};
use serde_json::{json, Value};

use super::{check, recording, records, Allow, Player, Step, SEGMENT};
use crate::codex::launch;
use crate::harness::{open_session, FENCE};

const V179: &str = "0.179.0";
const V180: &str = "0.180.0";

struct Case {
    version: &'static str,
    dir: &'static str,
    /// One wire per app-server: the first starts the thread, the others
    /// resume it.
    wires: &'static [&'static str],
    thread: &'static str,
    gaps: &'static [Allow],
}

const CASES: &[Case] = &[
    // A command that asked first.
    Case {
        version: V179,
        dir: "permission",
        wires: &["wire.ndjson"],
        thread: "01a29863-56f3-7bf3-a838-ac58ecc54723",
        gaps: &[],
    },
    Case {
        version: V179,
        dir: "permission",
        wires: &["wire-convB.ndjson"],
        thread: "01a29863-7fdc-7e72-a7ff-655cd5d71553",
        gaps: &[],
    },
    Case {
        version: V179,
        dir: "two-approvals",
        wires: &["wire.ndjson"],
        thread: "01a29866-3d28-74b2-8f00-ab22a6681907",
        gaps: &[],
    },
    // A command and an MCP tool.
    Case {
        version: V179,
        dir: "env",
        wires: &["wire.ndjson"],
        thread: "01a29861-f8ff-7892-add6-43bc800c57fd",
        gaps: &[],
    },
    Case {
        version: V179,
        dir: "repeated-prompt",
        wires: &["wire.ndjson"],
        thread: "01a29864-03ea-7341-b2c1-371e4cc27369",
        gaps: &[],
    },
    Case {
        version: V179,
        dir: "interrupted-stream",
        wires: &["wire.ndjson"],
        thread: "01a29864-d93a-7651-972e-6cbcfe294eeb",
        gaps: INTERRUPTED,
    },
    Case {
        version: V179,
        dir: "failure",
        wires: &["wire.ndjson"],
        thread: "01a29864-fabe-7893-a0b2-1055927b411e",
        gaps: &[],
    },
    Case {
        version: V179,
        dir: "resume",
        wires: &["wire.ndjson", "wire-convA-p2.ndjson"],
        thread: "01a2986b-90ec-7442-8804-b57fa3eb8846",
        gaps: &[],
    },
    // Two turns with a subagent; its thread was unloaded in between. Each was
    // over before its turn was; but the replay sends all frames at once, and
    // the driver reads the turn's thread to its end first.
    Case {
        version: V179,
        dir: "child-unload",
        wires: &["wire.ndjson"],
        thread: "01a29867-5829-7140-872d-7ad09669d8c1",
        gaps: LEFT_AT_WORK,
    },
    // A subagent that outlives its turn, and the turn Codex starts for its
    // result.
    Case {
        version: V180,
        dir: "child-wake",
        wires: &["wire.ndjson"],
        thread: "01a2b74e-039c-7bf0-9c0a-2929241f6e73",
        gaps: LEFT_AT_WORK,
    },
    // A rewind, then a compaction.
    Case {
        version: V179,
        dir: "compact",
        wires: &["wire.ndjson"],
        thread: "01a29866-c5bd-7bb0-83f5-800ea3f4d217",
        gaps: COMPACTION,
    },
];

/// What Codex's rollout records otherwise than its app-server says it.
const CODEX: &[Allow] = &[
    Allow {
        why: "a command's input is the object the app-server gives live, and in history the \
              command line, which the object holds",
        fits: |found| {
            let Some((live, history)) = found.field("tool_call", "input") else {
                return false;
            };
            match (live["command"].as_str(), history.as_str()) {
                (Some(live), Some(history)) => live.contains(history),
                _ => false,
            }
        },
    },
    Allow {
        why: "the app-server's `warning`s, an MCP server that didn't start and a rerouted model: \
              Codex writes none of these events to the rollout",
        fits: |found| {
            found.driver_notice().is_some_and(|text| {
                text.starts_with("Model metadata for ")
                    || (text.starts_with("MCP server ") && text.ends_with(" failed to start"))
                    || text.starts_with("Codex switched the model from ")
            })
        },
    },
];

const LEFT_AT_WORK: &[Allow] = &[Allow {
    why: "the task the driver derives from a subagent at work after its turn: history shows the \
          subagent's card",
    fits: |found| found.live_item("background_task"),
}];

/// Codex never completes a reply that is stopped while it streams, nor writes
/// it to the rollout.
const INTERRUPTED: &[Allow] = &[
    Allow {
        why: "the reply so far stays on the screen, and is gone once the conversation is opened \
              again",
        fits: |found| found.stopped_reply(),
    },
    Allow {
        why: "the prompt is all there is in the rollout",
        fits: |found| found.stopped_prompt(),
    },
];

const COMPACTION: &[Allow] = &[
    Allow {
        why: "the summary: Codex writes it to the rollout, and its app-server's \
              `contextCompaction` item has an id only",
        fits: |found| {
            let Some((live, history)) = found.field("unmodelled", "payload") else {
                return false;
            };
            let mut rest = history.clone();
            let summary = rest
                .as_object_mut()
                .and_then(|payload| payload.remove("output"));
            let marked = rest
                .get_mut("meta")
                .and_then(Value::as_object_mut)
                .and_then(|meta| meta.remove(COMPACTION_SUMMARY_META_KEY));
            summary.is_some_and(|summary| summary.is_string())
                && marked == Some(Value::Bool(true))
                && rest == *live
        },
    },
    Allow {
        why: "Codeg asks for the compaction and Codex runs the turn; history shows it as the \
              `/compact` the user would have typed",
        fits: |found| {
            found.turn("origin").is_some_and(|(live, history)| {
                live == "agent" && history == "prompt"
            })
        },
    },
    Allow {
        why: "that `/compact`",
        fits: |found| {
            found
                .history_item("user_message")
                .is_some_and(|item| item.id.as_str().contains("codex-compact-prompt-"))
        },
    },
];

#[tokio::test(start_paused = true)]
async fn codex_sessions_read_back_as_they_were_live() {
    let mut problems = Vec::new();
    for case in CASES {
        problems.extend(play(case).await);
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

async fn play(case: &Case) -> Vec<String> {
    let dir = recording("codex", case.version, case.dir);
    let mut player = Player::new();
    for (at, wire) in case.wires.iter().enumerate() {
        let records = only(case.thread, records(&dir.join(wire)));
        let steps = steps(&records);
        let pool = CodexPool::with_spawner(PoolConfig::default(), replay(&records));
        let factory = CodexFactory::new(pool);
        let driver = player.start(&factory, launch()).await;
        let opened = if at == 0 {
            driver.new_session(FENCE, open_session()).await
        } else {
            let resume = ResumeSession {
                session_id: case.thread.to_owned(),
                store: None,
                open: open_session(),
            };
            driver.resume_session(FENCE, resume).await
        };
        let opened = opened.unwrap_or_else(|error| panic!("{}/{wire}: {error}", case.dir));
        assert_eq!(opened.session_id, case.thread, "{}/{wire}", case.dir);
        player.play(&steps).await;
        player.stop().await;
    }
    let history = CodexParser::with_base_dir(dir.join("transcript/sessions"))
        .read_events(case.thread, SEGMENT)
        .unwrap_or_else(|error| panic!("{} {}: {error}", case.dir, case.thread));
    let name = format!("codex {} {}", case.dir, case.wires[0]);
    check(&name, &player.events(), &history, CODEX, case.gaps)
}

/// `records` as if the app-server had served only `thread`: without the
/// requests for other threads (another conversation of the recording's
/// client, or its look at a subagent's), their answers and what the other
/// conversations' threads sent. A subagent's thread keeps its frames.
fn only(thread: &str, records: Vec<Value>) -> Vec<Value> {
    // The conversation a request opened or names; `None` names none.
    let thread_of = |request: &Value| -> Option<String> {
        if request["method"] == "thread/start" {
            let answer = records.iter().find(|record| {
                record["dir"] == "a2c"
                    && record["line"].get("method").is_none()
                    && record["line"]["id"] == request["id"]
            })?;
            return answer["line"]["result"]["thread"]["id"]
                .as_str()
                .map(str::to_owned);
        }
        request["params"]["threadId"].as_str().map(str::to_owned)
    };
    let mut dropped: Vec<Value> = Vec::new();
    let mut others: HashSet<String> = HashSet::new();
    for record in records.iter().filter(|record| record["dir"] == "c2a") {
        let line = &record["line"];
        if line.get("method").is_none() || line.get("id").is_none() {
            continue;
        }
        let Some(named) = thread_of(line).filter(|named| named != thread) else {
            continue;
        };
        dropped.push(line["id"].clone());
        if line["method"] == "thread/start" {
            others.insert(named);
        }
    }
    let keeps = |record: &Value| -> bool {
        let line = &record["line"];
        if line.get("method").is_none() {
            // An answer. Codeg's to the app-server's own requests stay.
            return record["dir"] == "c2a" || !dropped.contains(&line["id"]);
        }
        if record["dir"] == "c2a" {
            return line.get("id").is_none() || !dropped.contains(&line["id"]);
        }
        let sender = line["params"]["threadId"]
            .as_str()
            .or_else(|| line["params"]["thread"]["id"].as_str());
        !sender.is_some_and(|sender| others.contains(sender))
    };
    records
        .iter()
        .filter(|record| keeps(record))
        .cloned()
        .collect()
}

/// What the recording's client did in the session it opened.
fn steps(records: &[Value]) -> Vec<Step> {
    let mut steps = Vec::new();
    for record in records.iter().filter(|record| record["dir"] == "c2a") {
        let line = &record["line"];
        match line["method"].as_str() {
            Some("turn/start") => steps.push(Step::Prompt {
                op_id: format!("op-{}", line["id"]),
                text: line["params"]["input"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            }),
            Some("turn/interrupt") => steps.push(Step::Cancel),
            Some("thread/revert") => steps.push(Step::RewindLast),
            Some("thread/compact/start") => steps.push(Step::Compact),
            // Opening the session, and what the driver sends of its own.
            _ => {}
        }
    }
    steps
}

/// What releases a segment: a request with this method, or the answer to
/// the app-server's request with this id.
#[derive(Clone, PartialEq)]
enum Trigger {
    Request(String),
    Answer(Value),
}

impl Trigger {
    fn of(line: &Value) -> Option<Self> {
        match (line["method"].as_str(), line.get("id")) {
            (Some(method), Some(_)) => Some(Self::Request(method.to_owned())),
            (None, Some(id)) => Some(Self::Answer(id.clone())),
            // A notification (`initialized`) releases nothing.
            _ => None,
        }
    }
}

/// The app-server's lines after one of the client's.
#[derive(Clone)]
struct Segment {
    trigger: Trigger,
    /// The recorded line's id: its response is given Codeg's.
    id: Value,
    lines: Vec<Value>,
    used: bool,
}

/// An app-server that answers each line of Codeg's with what followed the
/// next recorded line like it, and the rest (what the recording's client
/// never asked) with [`default_answer`].
fn replay(records: &[Value]) -> Arc<ScriptedSpawner> {
    let mut segments: Vec<Segment> = Vec::new();
    for record in records {
        let line = &record["line"];
        if record["dir"] == "c2a" {
            if let Some(trigger) = Trigger::of(line) {
                segments.push(Segment {
                    trigger,
                    id: line["id"].clone(),
                    lines: Vec::new(),
                    used: false,
                });
            }
        } else if record["dir"] == "a2c" {
            if let Some(segment) = segments.last_mut() {
                segment.lines.push(line.clone());
            }
        }
    }
    let segments = Arc::new(Mutex::new(segments));
    ScriptedSpawner::new(move |fake: FakeCodex| {
        let segments = segments.clone();
        let mut frames = fake.frames();
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                answer(&fake, &segments, &frame);
            }
        });
    })
}

fn answer(fake: &FakeCodex, segments: &Mutex<Vec<Segment>>, frame: &Value) {
    let Some(trigger) = Trigger::of(frame) else {
        return;
    };
    let released = {
        let mut segments = segments.lock().unwrap_or_else(PoisonError::into_inner);
        segments
            .iter_mut()
            .find(|segment| !segment.used && segment.trigger == trigger)
            .map(|segment| {
                segment.used = true;
                segment.clone()
            })
    };
    let Some(segment) = released else {
        default_answer(fake, frame);
        return;
    };
    for mut line in segment.lines {
        let response = matches!(segment.trigger, Trigger::Request(_))
            && line.get("method").is_none()
            && line["id"] == segment.id;
        if response {
            line["id"] = frame["id"].clone();
        }
        fake.send(&line);
    }
}

fn default_answer(fake: &FakeCodex, frame: &Value) {
    let result = match frame["method"].as_str() {
        // An answer of Codeg's the recording's client didn't give.
        None => return,
        Some("model/list" | "thread/turns/list" | "thread/items/list") => {
            json!({ "data": [], "nextCursor": null })
        }
        Some("collaborationMode/list") => json!({ "data": [] }),
        Some("configRequirements/read") => json!({ "requirements": null }),
        Some("thread/read") => json!({
            "thread": { "id": frame["params"]["threadId"], "status": { "type": "idle" } },
            "readState": null,
        }),
        Some("thread/unsubscribe") => json!({ "status": "notLoaded" }),
        Some(TERMINATE_BACKGROUND) => json!({ "terminated": false }),
        Some(
            "thread/settings/update" | "thread/compact/start" | "turn/interrupt"
            | "thread/name/set",
        ) => json!({}),
        Some(_) => {
            fake.respond_error(frame, -32601, "not in the recording");
            return;
        }
    };
    fake.respond(frame, result);
}
