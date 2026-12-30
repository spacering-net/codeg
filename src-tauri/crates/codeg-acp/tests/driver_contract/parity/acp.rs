//! One ACP agent, OpenCode: its frames through the `ItemMapper` against the
//! rows of its `opencode.db`.
//!
//! The recording has no driver to play to: the connection turns ACP frames
//! into `AcpEvent`s before the mapper sees them, and has no transport to
//! replay on. The four frames of a plain turn are turned into their events
//! here the way it does; the mapper, the binding of a finished turn's
//! provisional items (`item_ids::opencode::bind_turn`) and the parser are
//! the real ones.

use std::path::Path;

use chrono::Utc;
use codeg_acp::acp::items::ItemMapper;
use codeg_acp::acp::types::{AcpEvent, TurnCompletionOrigin, UserMessageBlock};
use codeg_history::item_ids::opencode::{bind_turn, StoredRow};
use codeg_history::parsers::opencode::{OpenCodeParser, OPENCODE_DB_FILE};
use codeg_history::parsers::AgentParser;
use codeg_protocol::agent::{AgentEvent, StopReason, TurnId, TurnOrigin};
use codeg_protocol::models::agent::AgentType;
use rusqlite::{params, Connection};
use serde_json::Value;

use super::{check, recording, records, SEGMENT};

const VERSION: &str = "2.6.6";
const CASE: &str = "repeated-prompt";
const SESSION: &str = "ses_d674528b2ffeSyKzebh1OuEWM3";

/// Two identical prompts: a reply, then reasoning and a reply.
#[test]
fn an_acp_session_reads_back_as_it_was_live() {
    let case = recording("opencode", VERSION, CASE);
    let dump = std::fs::read_to_string(case.join("transcript/opencode-db.json")).unwrap();
    let dump: Value = serde_json::from_str(&dump).unwrap();
    let live = live_events(&records(&case.join("wire.ndjson")), &dump);

    let dir = tempfile::tempdir().unwrap();
    write_database(&dir.path().join(OPENCODE_DB_FILE), &dump);
    let history = OpenCodeParser::with_base_dir(dir.path().to_path_buf())
        .read_events(SESSION, SEGMENT)
        .unwrap();

    let problems = check(CASE, &live, &history, &[], &[]);
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

/// The session's events, each turn bound to its rows once it ended.
fn live_events(records: &[Value], dump: &Value) -> Vec<AgentEvent> {
    let rows = stored_rows(dump);
    let mut mapper = ItemMapper::new(AgentType::OpenCode, SEGMENT);
    let mut events = Vec::new();
    // The prompt running: its request's id, its turn and its text.
    let mut running: Option<(Value, TurnId, String)> = None;
    let mut turns = 0;
    let mut last_seq = 0;
    for record in records {
        let frame = &record["line"];
        if let Some(session) = frame.pointer("/result/sessionId").and_then(Value::as_str) {
            assert_eq!(session, SESSION);
            let started = AcpEvent::SessionStarted {
                session_id: session.to_owned(),
            };
            events.extend(mapper.map(&started, None, Utc::now()));
        } else if frame["method"] == "session/prompt" {
            turns += 1;
            let turn = TurnId::new(format!("turn-{turns}"));
            events.push(AgentEvent::TurnStarted {
                turn_id: turn.clone(),
                attempt: 1,
                origin: TurnOrigin::Prompt,
            });
            let text = frame["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned();
            let sent = AcpEvent::UserMessage {
                message_id: format!("op-{turns}"),
                blocks: vec![UserMessageBlock::Text { text: text.clone() }],
                origin: None,
            };
            events.extend(mapper.map(&sent, Some(&turn), Utc::now()));
            running = Some((frame["id"].clone(), turn, text));
        } else if frame["method"] == "session/update" {
            let Some(chunk) = chunk_event(&frame["params"]["update"]) else {
                continue;
            };
            let turn = running.as_ref().map(|(_, turn, _)| turn);
            events.extend(mapper.map(&chunk, turn, Utc::now()));
        } else if let Some((_, turn, text)) = running.take_if(|(id, _, _)| frame["id"] == *id) {
            // Every prompt of the recording was answered `end_turn`.
            assert_eq!(frame["result"]["stopReason"], "end_turn");
            let complete = AcpEvent::TurnComplete {
                origin: TurnCompletionOrigin::Prompt,
                agents_at_work: false,
                failure: None,
                session_id: SESSION.to_owned(),
                stop_reason: "end_turn".to_owned(),
                agent_type: String::new(),
            };
            events.extend(mapper.map(&complete, Some(&turn), Utc::now()));
            events.push(AgentEvent::TurnCompleted {
                turn_id: turn.clone(),
                attempt: 1,
                origin: TurnOrigin::Prompt,
                stop_reason: StopReason::EndTurn,
                failure: None,
            });
            let bound = bind_turn(SEGMENT, SESSION, turn.as_str(), &text, &rows, last_seq);
            last_seq = bound.last_seq;
            for rebind in [bound.user, bound.error].into_iter().flatten() {
                events.push(AgentEvent::ItemRebind {
                    from: rebind.from,
                    to: rebind.to,
                });
            }
        }
    }
    assert!(running.is_none(), "a prompt was never answered");
    events
}

/// A text or thought chunk; the recording's other updates (commands, usage,
/// the title) make no item.
fn chunk_event(update: &Value) -> Option<AcpEvent> {
    let text = update["content"]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let message_id = update["messageId"].as_str().map(str::to_owned);
    match update["sessionUpdate"].as_str() {
        Some("agent_message_chunk") => Some(AcpEvent::ContentDelta {
            text,
            parent_tool_use_id: None,
            message_id,
        }),
        Some("agent_thought_chunk") => Some(AcpEvent::Thinking {
            text,
            parent_tool_use_id: None,
            message_id,
        }),
        _ => None,
    }
}

fn stored_rows(dump: &Value) -> Vec<StoredRow<'_>> {
    rows(dump, "session_message")
        .iter()
        .map(|row| StoredRow {
            id: row["id"].as_str().unwrap(),
            seq: row["seq"].as_i64().unwrap(),
            kind: row["type"].as_str().unwrap(),
            data: &row["data"],
        })
        .collect()
}

pub(super) fn rows<'a>(dump: &'a Value, table: &str) -> &'a [Value] {
    dump[table]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// The recorded rows as a database: the tables OpenCode has since 2.6.6, with
/// the columns the parser reads.
pub(super) fn write_database(path: &Path, dump: &Value) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL, \
         title TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);\n\
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
         type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL, \
         time_updated INTEGER NOT NULL, data TEXT NOT NULL);\n\
         CREATE TABLE session_part (message_id TEXT NOT NULL, session_id TEXT NOT NULL, \
         ordinal INTEGER NOT NULL, type TEXT NOT NULL, call_id TEXT, \
         time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL, \
         PRIMARY KEY (message_id, ordinal));",
    )
    .unwrap();
    for row in rows(dump, "session_v2") {
        db.execute(
            "INSERT INTO session_v2 VALUES (?, ?, ?, ?, ?, ?)",
            params![
                row["id"].as_str(),
                row["parent_id"].as_str(),
                row["directory"].as_str(),
                row["title"].as_str(),
                row["time_created"].as_i64(),
                row["time_updated"].as_i64(),
            ],
        )
        .unwrap();
    }
    for row in rows(dump, "session_message") {
        db.execute(
            "INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                row["id"].as_str(),
                row["session_id"].as_str(),
                row["type"].as_str(),
                row["seq"].as_i64(),
                row["time_created"].as_i64(),
                row["time_updated"].as_i64(),
                row["data"].to_string(),
            ],
        )
        .unwrap();
    }
    for row in rows(dump, "session_part") {
        db.execute(
            "INSERT INTO session_part VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row["message_id"].as_str(),
                row["session_id"].as_str(),
                row["ordinal"].as_i64(),
                row["type"].as_str(),
                row["call_id"].as_str(),
                row["time_created"].as_i64(),
                row["time_updated"].as_i64(),
                row["data"].to_string(),
            ],
        )
        .unwrap();
    }
}
