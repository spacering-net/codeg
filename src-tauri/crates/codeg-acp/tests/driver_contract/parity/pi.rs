//! Pi 1.10.0 against its session files.
//!
//! The scripted Pi reads and writes a copy of the recorded session file, so
//! the driver can bind its items to the entries (`get_entries`, and the file
//! once Pi is gone). A new session gets an id of Codeg's: the copy is under
//! that one, and so are both sides' items.

use std::fs;
use std::path::{Path, PathBuf};

use codeg_acp::driver::ResumeSession;
use codeg_acp::drivers::pi::testing::{copy_session, replay, FakePi, Rewrite, ScriptedSpawner};
use codeg_acp::drivers::pi::PiFactory;
use codeg_history::parsers::pi::pi_session_events;
use serde_json::Value;

use super::{check, recording, records, Allow, Difference, Player, Step, SEGMENT};
use crate::harness::{open_session, FENCE};
use crate::pi::launch;

const VERSION: &str = "1.10.0";

struct Case {
    dir: &'static str,
    /// One wire per process of the session, in order.
    wires: &'static [&'static str],
    /// The recorded session's id, which its file is named after.
    session: &'static str,
    gaps: &'static [Allow],
}

const CASES: &[Case] = &[
    Case {
        dir: "repeated-prompt",
        wires: &["wire.ndjson"],
        session: "6f4e0ae6-c52d-495e-9f28-39be4f3b4ec8",
        gaps: &[],
    },
    // A command an extension asked about first.
    Case {
        dir: "permission",
        wires: &["wire.ndjson"],
        session: "f7381ea3-6413-4bea-94e9-7f4f20cda3cd",
        gaps: &[],
    },
    Case {
        dir: "compact",
        wires: &["wire.ndjson"],
        session: "15615b7e-ea30-4130-9add-d0dcd7cfb5c0",
        gaps: COMPACTION,
    },
    Case {
        dir: "failure",
        wires: &["wire.ndjson"],
        session: "5040f53b-9ceb-4a60-bde4-08d8e677179f",
        gaps: &[],
    },
    Case {
        dir: "interrupted-stream",
        wires: &["wire.ndjson"],
        session: "37de0df7-4e2d-4b30-904a-437ff24494ea",
        gaps: &[],
    },
    Case {
        dir: "stop-during-tool",
        wires: &["wire.ndjson"],
        session: "4d27f94b-8c44-46b1-a350-2cb8d9c731ef",
        gaps: &[],
    },
    Case {
        dir: "resume",
        wires: &["wire.seed.ndjson", "wire.ndjson"],
        session: "b99595c4-def2-447b-916a-9b5c81ffba13",
        gaps: &[],
    },
    // Two shell commands the user ran before the first prompt.
    Case {
        dir: "bash-execution",
        wires: &["wire.ndjson"],
        session: "4e814a38-d329-431d-843d-986d84ba1942",
        gaps: USER_RUNS,
    },
];

const PI: &[Allow] = &[Allow {
    why: "what an extension tells the user (`notify`, here the recordings' test extension) isn't \
          in the session file; a message it adds to the session is, and has to be on both sides",
    fits: |found| {
        found
            .driver_notice()
            .is_some_and(|text| text.starts_with("codeg-ext "))
    },
}];

const USER_RUNS: &[Allow] = &[
    Allow {
        why: "Codeg has no way to run a command as Pi's user (RPC `bash`), so the replay leaves \
              them out: only a session that was used elsewhere has such runs, in its file",
        fits: |found| {
            found
                .history_item("tool_call")
                .is_some_and(|item| item.body["name"] == "bash")
        },
    },
    Allow {
        why: "the turn those runs are in, before the first prompt's",
        fits: |found| matches!(found, Difference::Turns { live: 1, history: 2 }),
    },
];

const COMPACTION: &[Allow] = &[Allow {
    why: "the session file doesn't say who asked for a compaction, and the parser takes one no \
          extension made for an automatic one",
    fits: |found| {
        let Some((live, history)) = found.field("unmodelled", "payload") else {
            return false;
        };
        live["meta"]["contextCompaction"]["trigger"] == "manual"
            && without_trigger(live) == without_trigger(history)
    },
}];

fn without_trigger(payload: &Value) -> Value {
    let mut payload = payload.clone();
    if let Some(compaction) = payload
        .pointer_mut("/meta/contextCompaction")
        .and_then(Value::as_object_mut)
    {
        compaction.remove("trigger");
    }
    payload
}

#[tokio::test(start_paused = true)]
async fn pi_sessions_read_back_as_they_were_live() {
    let mut problems = Vec::new();
    for case in CASES {
        problems.extend(play(case).await);
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

async fn play(case: &Case) -> Vec<String> {
    let dir = recording("pi", VERSION, case.dir);
    let source = session_file(&dir.join("transcript"), case.session);
    let home = tempfile::tempdir().unwrap();
    let sessions = home.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let file = sessions.join(source.file_name().unwrap());

    let mut player = Player::new();
    // The session's id, its whole file, and how many prompts it had so far.
    let mut session = String::new();
    let mut whole = String::new();
    let mut prompts = 0;
    for (at, wire) in case.wires.iter().enumerate() {
        let records = without_runs(without_polls(records(&dir.join(wire))));
        let steps = steps(&records);
        let spawner = ScriptedSpawner::new({
            let (source, sessions, file) = (source.clone(), sessions.clone(), file.clone());
            let resumed = session.clone();
            move |pi: FakePi| {
                let minted = pi.arg("--session-id");
                if minted.is_some() {
                    copy_session(&source, &sessions, minted.as_deref());
                }
                let rewrite = Rewrite {
                    session_file: Some(file.clone()),
                    session_id: minted.or_else(|| Some(resumed.clone())),
                    exit_at_end: false,
                };
                replay(pi, records.clone(), rewrite);
            }
        });
        let factory = PiFactory::with_spawner(spawner, home.path().join("pi-extension"));
        let mut launch = launch();
        *launch.args.last_mut().unwrap() = sessions.to_string_lossy().into_owned();
        let driver = player.start(&factory, launch).await;
        let opened = if at == 0 {
            driver.new_session(FENCE, open_session()).await
        } else {
            let resume = ResumeSession {
                session_id: session.clone(),
                store: Some(file.clone()),
                open: open_session(),
            };
            driver.resume_session(FENCE, resume).await
        };
        let opened = opened.unwrap_or_else(|error| panic!("{}/{wire}: {error}", case.dir));
        if at == 0 {
            session = opened.session_id;
            whole = fs::read_to_string(&file).unwrap();
        } else {
            assert_eq!(opened.session_id, session, "{}/{wire}", case.dir);
        }
        // What the file already holds when a session is resumed belongs to
        // an earlier process, so it gets this one's entries only now.
        prompts += steps
            .iter()
            .filter(|step| matches!(step, Step::Prompt { .. }))
            .count();
        fs::write(&file, up_to(&whole, prompts)).unwrap();
        player.play(&steps).await;
        player.stop().await;
    }
    let (read, history) = pi_session_events(&file, SEGMENT);
    assert_eq!(read, session, "{}", case.dir);
    let name = format!("pi {}", case.dir);
    check(&name, &player.events(), &history, PI, case.gaps)
}

/// The session file of `session` in `dir`: `<time>_<session>.jsonl`.
fn session_file(dir: &Path, session: &str) -> PathBuf {
    let suffix = format!("_{session}.jsonl");
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with(&suffix))
        .unwrap_or_else(|| panic!("no session {session} in {}", dir.display()))
}

/// The session file `whole` as it was after its first `prompts` prompts.
fn up_to(whole: &str, prompts: usize) -> String {
    let mut seen = 0;
    whole
        .lines()
        .take_while(|line| {
            let entry: Value = serde_json::from_str(line).unwrap();
            if entry["message"]["role"] == "user" {
                seen += 1;
            }
            seen <= prompts
        })
        .map(|line| format!("{line}\n"))
        .collect()
}

/// `records` without the client's `get_state` polls, which the driver makes
/// at times of its own (and [`replay`] takes the recorded commands in
/// order). The first answer stays, for [`replay`] to answer the driver's
/// with, under an id that is no command's.
fn without_polls(records: Vec<Value>) -> Vec<Value> {
    let mut answered = false;
    let mut kept = Vec::new();
    for mut record in records {
        let line = &mut record["line"];
        if line["type"] == "get_state" {
            continue;
        }
        if line["type"] == "response" && line["command"] == "get_state" {
            if answered {
                continue;
            }
            answered = true;
            line["id"] = Value::from("recorded-state");
        }
        kept.push(record);
    }
    kept
}

/// `records` without the shell commands the client ran as the user and what
/// Pi sent of them: Codeg sends none, and [`replay`] would wait for them.
fn without_runs(mut records: Vec<Value>) -> Vec<Value> {
    records.retain(|record| {
        let line = &record["line"];
        match line["type"].as_str() {
            Some("bash" | "bash_execution_update") => false,
            Some("response") => line["command"] != "bash",
            _ => true,
        }
    });
    records
}

/// What the recording's client did in the session.
fn steps(records: &[Value]) -> Vec<Step> {
    records
        .iter()
        .filter(|record| record["dir"] == "c2a")
        .filter_map(|record| {
            let line = &record["line"];
            match line["type"].as_str()? {
                "prompt" => Some(Step::Prompt {
                    op_id: format!("op-{}", line["id"].as_str()?),
                    text: line["message"].as_str()?.to_owned(),
                }),
                "compact" => Some(Step::Compact),
                // The driver clears the queue before it, as the client did.
                "abort" => Some(Step::Cancel),
                _ => None,
            }
        })
        .collect()
}
