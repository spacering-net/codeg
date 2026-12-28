//! Item-ID mapping for OpenCode (task A20d), the ACP agent the proofs use.
//!
//! Proven against OpenCode 2.6.6 recordings
//! (`codeg-acp/tests/recordings/opencode/2.6.6/`): the ACP frames of `opencode
//! acp` and the `session_v2` / `session_message` / `session_part` rows of the
//! `opencode.db` it left, which is what [`crate::parsers::opencode`] reads.
//!
//! # Format
//!
//! `<segment>:opencode:<session>:<ref>`. `<session>` is the OpenCode session
//! the item belongs to (`ses_…`; a sub-agent's items use the child session's
//! id), `<ref>` one of:
//!
//! | `<ref>` | item | live frame | history row |
//! |---|---|---|---|
//! | `<msg>` | a user message; a `compaction` or `shell` row | `user_message_chunk.messageId` (replay only), `compactionId` | `session_message.id` |
//! | `<msg>:text` | the text of one assistant message | `agent_message_chunk.messageId` | the `assistant` row's id |
//! | `<msg>:reasoning:<n>` | its `n`-th reasoning part, counting reasoning parts only | `agent_thought_chunk.messageId`, sent as exactly `<msg>:reasoning:<n>` | the row's id and the part's index among its reasoning parts |
//! | `tool:<call>` | a tool call | `toolCallId` (a child's prefixed `<child session>:`) | the tool part's `id`, the `session_part.call_id` column |
//! | `<msg>:error` | an assistant message that failed other than by an interrupt, or a run the output token limit ended | none: provisional, see below | the `assistant` row's `error`, or the `idle` row's |
//! | `job:<job>@<ms>` | background work, live only | a job's `id` and start, see below | never |
//! | `pending:<turn>:user` | provisional: the prompt Codeg sent | the turn | never |
//! | `pending:<turn>:error` | provisional: the turn's failure | the turn | never |
//!
//! Why these references:
//! - Message ids (`msg_…`) are the `session_message` primary key, so they are
//!   unique across sessions; a fork copies its parent's rows under new ids
//!   (`msg_<fork event>_<seq>`, same `seq`) but copies each tool part's `id`
//!   unchanged (`core/src/session/projector.ts`). The session is in every id
//!   so the copied tool calls do not collide.
//! - OpenCode's ACP bridge sends every text delta of an assistant message
//!   under the message's id and drops the part ordinal
//!   (`cli/src/acp/translate.ts`, `session.text.delta`), and its own replay
//!   sends each text part as a chunk of that same message
//!   (`cli/src/acp/replay.ts`). So an assistant message has one text item; two
//!   text parts of one step merge into it on both sides.
//! - Reasoning keeps its ordinal on the wire (`reasoningMessageID`): the
//!   count of reasoning parts the step started, empty ones included, which is
//!   the part's index among the message's reasoning parts in the store.
//! - An item needs content. A reasoning part with no summary (the model
//!   reasoned encrypted only) is stored with empty text and replayed as an
//!   empty thought chunk, but never sent live; an empty text part likewise.
//!   Neither side makes an item of them.
//! - Every assistant step is its own row (`finish: tool-calls`, then `stop`);
//!   `idle`, `model-switched`, `synthetic` and the other bookkeeping rows make
//!   no item here (the parser derives goal cards and background results from
//!   `synthetic` rows on its own), but for the `idle` row of a run whose
//!   replies kept hitting the output token limit ([`output_limit_error`]).
//!
//! # Provisional ids and `item.rebind`
//!
//! Only over ACP. The events of the server's own API
//! (`codeg-acp/src/drivers/opencode`) name the row of all they tell, so an item
//! has its final id from its first event on. They also tell of background work,
//! which has no row.
//!
//! The live user message has no id: OpenCode's bridge mints it
//! (`cli/src/acp/prompt.ts`, `SessionMessage.ID.create()`) and no live frame
//! carries it; only a later `session/load` replays it. A failed turn is
//! answered with a JSON-RPC error and no frame names the assistant row the
//! failure is stored on (it often has no output at all). So the prompt's
//! user item starts as [`provisional_user_id`], a failure's error item as
//! [`provisional_error_id`], and when the turn ends the driver reads the
//! session's rows (the store the parser reads) and [`bind_turn`] gives the
//! `item.rebind{from, to}` pairs. The prompt's row is the first `user` row
//! after the last row already bound or shown whose `text` is the prompt's
//! text; OpenCode runs one prompt per session at a time and writes one `user`
//! row per prompt, and the anchor keeps two identical prompts apart. Rows of
//! another writer (the TUI, an automation) are skipped by the text check.
//!
//! # Where live and history cannot agree
//!
//! - A prompt whose row has other text stays provisional: server commands
//!   (`/init`, `/review`, `/goal`, which OpenCode answers at once and expands
//!   itself) and `/compact` (a `compaction` row, whose id arrives live
//!   instead, as the `compactionId` or, without the `session.compaction`
//!   capability, as the `opencode/compaction` marker's `messageId`; the
//!   driver should make no user item for it). Their rows show up when the
//!   session is read back.
//! - A step that fails after streaming and is retried: OpenCode keeps the
//!   failed row (its parts and `error`) and starts a fresh one
//!   (`core/src/session/runner/step.ts`, `freshAssistant`). The parts match
//!   live, but live only sees a retry notice (`session_info_update` retry
//!   `_meta`, no message id), so the row's error item exists only in history.
//!   [`bind_turn`] binds a turn's one provisional error to its last failed row
//!   (read in the source, not recorded).
//! - An interrupt stores `error {type: aborted}` on the row: not an item, it
//!   is the turn's `cancelled` stop reason. What streamed before the stop is
//!   stored exactly as it was sent, so nothing is retracted.
//! - `session/load` replays no error item, and replays empty reasoning as an
//!   empty thought chunk (dropped by [`LiveRef::from_update`]).

use codeg_protocol::agent::ItemId;
use serde_json::Value;

const PROVIDER: &str = "opencode";

/// The infix of a thought chunk's `messageId` (`reasoningMessageID` in
/// `cli/src/acp/translate.ts`).
const REASONING_INFIX: &str = ":reasoning:";

/// The `_meta` key of the `session_info_update` that marks a compaction for a
/// client without `session.compaction` (Codeg), carrying the compaction row's
/// id as `messageId` (`cli/src/acp/compaction.ts`).
const COMPACTION_MARKER_META: &str = "opencode/compaction";

/// The first segment of a provisional reference.
const PENDING: &str = "pending";

/// The native reference one live ACP frame from OpenCode carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRef<'a> {
    /// `user_message_chunk.messageId`. Only a `session/load` replay sends one;
    /// a live prompt's own message has none (see [`provisional_user_id`]).
    UserMessage { message_id: &'a str },
    /// `agent_message_chunk.messageId`: the assistant message's id.
    AgentText { message_id: &'a str },
    /// `agent_thought_chunk.messageId`: `<assistant message id>:reasoning:<n>`.
    AgentThought { message_id: &'a str },
    /// `tool_call` / `tool_call_update` `toolCallId`.
    ToolCall { tool_call_id: &'a str },
    /// `compaction_update` / `compaction_summary_chunk` `compactionId`, or
    /// the compaction marker's `messageId`: the compaction row's id.
    Compaction { compaction_id: &'a str },
}

impl<'a> LiveRef<'a> {
    /// The reference of one `session/update` `update` object. For a child
    /// session's frame (`opencode/session/child_update`), pass its `update`
    /// and use the `childSessionId` as the session.
    ///
    /// `None` for frames that are no item (usage, titles, commands, options,
    /// retry notices) and for a text or thought chunk with no text, which
    /// OpenCode's replay sends for an empty part and live never does.
    pub fn from_update(update: &'a Value) -> Option<Self> {
        match update.get("sessionUpdate")?.as_str()? {
            "user_message_chunk" => Some(Self::UserMessage {
                message_id: str_field(update, "messageId")?,
            }),
            "agent_message_chunk" if has_text(update) => Some(Self::AgentText {
                message_id: str_field(update, "messageId")?,
            }),
            "agent_thought_chunk" if has_text(update) => Some(Self::AgentThought {
                message_id: str_field(update, "messageId")?,
            }),
            "tool_call" | "tool_call_update" => Some(Self::ToolCall {
                tool_call_id: str_field(update, "toolCallId")?,
            }),
            "compaction_update" | "compaction_summary_chunk" => Some(Self::Compaction {
                compaction_id: str_field(update, "compactionId")?,
            }),
            "session_info_update" => {
                let marker = update.get("_meta")?.get(COMPACTION_MARKER_META)?;
                Some(Self::Compaction {
                    compaction_id: str_field(marker, "messageId")?,
                })
            }
            _ => None,
        }
    }
}

/// What a history row yields an item for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRef<'a> {
    /// A `user`, `compaction` or `shell` row: its `session_message.id`.
    Message { message_id: &'a str },
    /// The text of an `assistant` row: all its non-empty text parts.
    AssistantText { message_id: &'a str },
    /// The `ordinal`-th reasoning part of an `assistant` row, counting its
    /// reasoning parts only, empty ones included.
    Reasoning { message_id: &'a str, ordinal: usize },
    /// A tool part: its `id`, which the `session_part.call_id` column repeats.
    ToolCall { call_id: &'a str },
    /// An `assistant` row whose `error` is not an interrupt.
    Error { message_id: &'a str },
}

/// One `session_message` row as the history side reads it.
#[derive(Debug, Clone, Copy)]
pub struct StoredRow<'a> {
    pub id: &'a str,
    pub seq: i64,
    /// The row's `type` column.
    pub kind: &'a str,
    /// The row's `data`. For an `assistant` row its `content` must already
    /// hold the message's parts in OpenCode's reading order: its
    /// `session_part` rows by `ordinal`, then any inline `content` (the
    /// parser's `splice_v2_parts`).
    pub data: &'a Value,
}

/// An `item.rebind{from, to}` pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rebind {
    pub from: ItemId,
    pub to: ItemId,
}

/// The rebinds of one finished live turn ([`bind_turn`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnBinding {
    /// The prompt's provisional user item to its row; `None` when no row
    /// after the anchor has the prompt's text (it stays provisional).
    pub user: Option<Rebind>,
    /// The turn's provisional error item to its last failed assistant row.
    /// A rebind whose `from` was never created is a no-op for the reducer.
    pub error: Option<Rebind>,
    /// The anchor for the session's next turn: the turn's last row, or the
    /// old anchor when nothing was bound.
    pub last_seq: i64,
}

/// The id of a live item, from the reference its frame carries.
pub fn live_id(segment: &str, session_id: &str, reference: LiveRef<'_>) -> ItemId {
    match reference {
        LiveRef::UserMessage { message_id } => compose(segment, session_id, message_id),
        LiveRef::Compaction { compaction_id } => compose(segment, session_id, compaction_id),
        LiveRef::AgentText { message_id } => {
            compose(segment, session_id, &format!("{message_id}:text"))
        }
        LiveRef::AgentThought { message_id } => {
            let (message, ordinal) = split_reasoning_id(message_id);
            compose(
                segment,
                session_id,
                &format!("{message}{REASONING_INFIX}{ordinal}"),
            )
        }
        LiveRef::ToolCall { tool_call_id } => {
            // A child session's tool call comes as `<child session>:<call>`
            // (`cli/src/acp/child.ts`, `toolCallID`); its row has `<call>`.
            let call = tool_call_id
                .strip_prefix(session_id)
                .and_then(|rest| rest.strip_prefix(':'))
                .unwrap_or(tool_call_id);
            compose(segment, session_id, &format!("tool:{call}"))
        }
    }
}

/// The id of a history item, from the row reference it was read from.
pub fn history_id(segment: &str, session_id: &str, reference: HistoryRef<'_>) -> ItemId {
    match reference {
        HistoryRef::Message { message_id } => compose(segment, session_id, message_id),
        HistoryRef::AssistantText { message_id } => {
            compose(segment, session_id, &format!("{message_id}:text"))
        }
        HistoryRef::Reasoning {
            message_id,
            ordinal,
        } => compose(
            segment,
            session_id,
            &format!("{message_id}{REASONING_INFIX}{ordinal}"),
        ),
        HistoryRef::ToolCall { call_id } => {
            compose(segment, session_id, &format!("tool:{call_id}"))
        }
        HistoryRef::Error { message_id } => {
            compose(segment, session_id, &format!("{message_id}:error"))
        }
    }
}

/// The items one row yields, in order. `user`, `compaction` and `shell` rows
/// are one item each (the parser may still skip one that renders nothing);
/// an `assistant` row gives [`assistant_refs`]; an `idle` row its
/// [`output_limit_error`]; every other row none.
pub fn row_refs<'a>(row: &StoredRow<'a>) -> Vec<HistoryRef<'a>> {
    match row.kind {
        "user" | "compaction" | "shell" => vec![HistoryRef::Message { message_id: row.id }],
        "assistant" => assistant_refs(row.id, row.data),
        "idle" if output_limit_error(row.data).is_some() => {
            vec![HistoryRef::Error { message_id: row.id }]
        }
        _ => Vec::new(),
    }
}

/// OpenCode's own words for a run it gave up because the replies kept hitting the
/// model's output token limit: `idle` rows are the only record of it, since each
/// cut-off reply is stored as a finished one.
pub fn output_limit_error(idle: &Value) -> Option<&str> {
    let error = idle.get("error")?;
    if str_field(error, "type") != Some("output-limit") {
        return None;
    }
    str_field(error, "message").filter(|message| !message.trim().is_empty())
}

/// The items an `assistant` row yields, in part order: each non-empty
/// reasoning part (by its reasoning ordinal), one text item at the first
/// non-empty text part, each tool part, then an error item when the message
/// failed other than by an interrupt. `data.content` holds the parts in
/// reading order (see [`StoredRow::data`]).
pub fn assistant_refs<'a>(message_id: &'a str, data: &'a Value) -> Vec<HistoryRef<'a>> {
    let mut refs = Vec::new();
    let mut reasoning = 0;
    let mut text_seen = false;
    let parts = data.get("content").and_then(Value::as_array);
    for part in parts.into_iter().flatten() {
        match part.get("type").and_then(Value::as_str) {
            Some("reasoning") => {
                let ordinal = reasoning;
                reasoning += 1;
                if has_text(part) {
                    refs.push(HistoryRef::Reasoning {
                        message_id,
                        ordinal,
                    });
                }
            }
            Some("text") if !text_seen && has_text(part) => {
                text_seen = true;
                refs.push(HistoryRef::AssistantText { message_id });
            }
            Some("tool") => {
                if let Some(call_id) = str_field(part, "id") {
                    refs.push(HistoryRef::ToolCall { call_id });
                }
            }
            _ => {}
        }
    }
    if failure_type(data).is_some() {
        refs.push(HistoryRef::Error { message_id });
    }
    refs
}

/// The provisional id of the user message a live prompt sent, until
/// [`bind_turn`] finds its row. `turn_id` is the TurnController's turn.
pub fn provisional_user_id(segment: &str, session_id: &str, turn_id: &str) -> ItemId {
    compose(segment, session_id, &format!("{PENDING}:{turn_id}:user"))
}

/// The provisional id of the error item for a live turn that failed (the
/// prompt was answered with a JSON-RPC error), until [`bind_turn`] finds the
/// failed row.
pub fn provisional_error_id(segment: &str, session_id: &str, turn_id: &str) -> ItemId {
    compose(segment, session_id, &format!("{PENDING}:{turn_id}:error"))
}

/// Binds a finished live turn's provisional items to the rows OpenCode wrote.
///
/// `rows` are the session's rows in `seq` order; only those after `after_seq`
/// (the last row already bound, replayed or read when the conversation was
/// opened) count. The prompt's row is the first `user` row there whose `text`
/// equals `prompt_text`: the prompt's text blocks joined with `"\n"`, as
/// OpenCode's bridge builds it (`cli/src/acp/prompt.ts`). The turn's rows run
/// from it to the next `user` row; its error is the last of them that failed
/// (see [`row_refs`]).
pub fn bind_turn(
    segment: &str,
    session_id: &str,
    turn_id: &str,
    prompt_text: &str,
    rows: &[StoredRow<'_>],
    after_seq: i64,
) -> TurnBinding {
    let start = rows.iter().position(|row| {
        row.seq > after_seq
            && row.kind == "user"
            && row.data.get("text").and_then(Value::as_str) == Some(prompt_text)
    });
    let Some(start) = start else {
        return TurnBinding {
            user: None,
            error: None,
            last_seq: after_seq,
        };
    };
    let prompt = rows[start];
    let turn: Vec<StoredRow<'_>> = rows[start + 1..]
        .iter()
        .take_while(|row| row.kind != "user")
        .copied()
        .collect();
    let failed = turn
        .iter()
        .rev()
        .find(|row| match row.kind {
            "assistant" => failure_type(row.data).is_some(),
            "idle" => output_limit_error(row.data).is_some(),
            _ => false,
        });
    TurnBinding {
        user: Some(Rebind {
            from: provisional_user_id(segment, session_id, turn_id),
            to: history_id(
                segment,
                session_id,
                HistoryRef::Message {
                    message_id: prompt.id,
                },
            ),
        }),
        error: failed.map(|row| Rebind {
            from: provisional_error_id(segment, session_id, turn_id),
            to: history_id(
                segment,
                session_id,
                HistoryRef::Error { message_id: row.id },
            ),
        }),
        last_seq: turn.last().map_or(prompt.seq, |row| row.seq),
    }
}

/// The id of the item of a background job, started at `started_ms`: a sub-agent
/// that is continued is a job under the same id again. History has no such item.
pub fn job_item_id(segment: &str, session_id: &str, job_id: &str, started_ms: i64) -> ItemId {
    compose(segment, session_id, &format!("job:{job_id}@{started_ms}"))
}

fn compose(segment: &str, session_id: &str, reference: &str) -> ItemId {
    ItemId::new(format!("{segment}:{PROVIDER}:{session_id}:{reference}"))
}

/// `<message id>:reasoning:<n>` as (message id, n). A thought chunk without
/// the suffix (not sent by 2.6.6) counts as the message's first reasoning part.
fn split_reasoning_id(message_id: &str) -> (&str, usize) {
    message_id
        .rsplit_once(REASONING_INFIX)
        .and_then(|(message, ordinal)| ordinal.parse::<usize>().ok().map(|n| (message, n)))
        .unwrap_or((message_id, 0))
}

/// How an assistant row failed: its `error.type`, `None` when it did not fail
/// or was interrupted (`aborted`, 1.x `MessageAbortedError`), which is the
/// turn's `cancelled` stop reason rather than an item.
fn failure_type(data: &Value) -> Option<&str> {
    let error = data.get("error").filter(|error| error.is_object())?;
    let kind = error
        .get("type")
        .or_else(|| error.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    (!matches!(kind, "aborted" | "MessageAbortedError")).then_some(kind)
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// Whether a chunk (`content.text`) or a part (`text`) has text.
fn has_text(value: &Value) -> bool {
    value
        .get("content")
        .unwrap_or(value)
        .get("text")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;

    const SEG: &str = "seg-1";

    /// The `(case, process)` wire files of the 2.6.6 recordings.
    const WIRES: &[(&str, &str)] = &[
        ("resume", "wire.seed.ndjson"),
        ("resume", "wire.ndjson"),
        ("resume", "wire.resume.ndjson"),
        ("fork", "wire.ndjson"),
        ("fork", "wire.load-fork.ndjson"),
        ("repeated-prompt", "wire.ndjson"),
        ("repeated-prompt", "wire.load.ndjson"),
        ("interrupted-stream", "wire.ndjson"),
        ("interrupted-stream", "wire.load.ndjson"),
        ("failure", "wire.ndjson"),
        ("failure", "wire.load.ndjson"),
    ];

    fn case_file(case: &str, file: &str) -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../codeg-acp/tests/recordings/opencode/2.6.6")
            .join(case)
            .join(file);
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
    }

    /// Each record's `(dir, line)`.
    fn wire(case: &str, file: &str) -> Vec<(String, Value)> {
        case_file(case, file)
            .lines()
            .map(|line| {
                let record: Value = serde_json::from_str(line).expect("wire record");
                let dir = record["dir"].as_str().expect("dir").to_string();
                (dir, record["line"].clone())
            })
            .collect()
    }

    /// `transcript/opencode-db.json`, assistant rows with their parts spliced
    /// into `data.content` the way the parser does.
    struct Store {
        sessions: Vec<Value>,
        messages: Vec<Value>,
    }

    impl Store {
        fn load(case: &str) -> Self {
            let db: Value = serde_json::from_str(&case_file(case, "transcript/opencode-db.json"))
                .expect("opencode-db.json");
            let table = |name: &str| {
                db[name]
                    .as_array()
                    .cloned()
                    .unwrap_or_else(|| panic!("no {name}"))
            };
            let parts = table("session_part");
            let mut messages = table("session_message");
            for message in &mut messages {
                if message["type"] != "assistant" {
                    continue;
                }
                let id = message["id"].as_str().expect("id").to_string();
                let mut content: Vec<Value> = parts
                    .iter()
                    .filter(|part| part["message_id"] == id.as_str())
                    .map(|part| {
                        let mut data = part["data"].clone();
                        if data.get("type").is_none() {
                            data["type"] = part["type"].clone();
                        }
                        data
                    })
                    .collect();
                content.extend(
                    message["data"]["content"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default(),
                );
                message["data"]["content"] = Value::Array(content);
            }
            Store {
                sessions: table("session_v2"),
                messages,
            }
        }

        fn session_ids(&self) -> Vec<&str> {
            self.sessions
                .iter()
                .map(|session| session["id"].as_str().expect("session id"))
                .collect()
        }

        fn session_where(&self, forked: bool) -> &str {
            self.sessions
                .iter()
                .find(|session| session["fork_session_id"].is_null() != forked)
                .and_then(|session| session["id"].as_str())
                .expect("session")
        }

        fn rows(&self, session: &str) -> Vec<StoredRow<'_>> {
            let mut rows: Vec<StoredRow<'_>> = self
                .messages
                .iter()
                .filter(|message| message["session_id"] == session)
                .map(|message| StoredRow {
                    id: message["id"].as_str().expect("id"),
                    seq: message["seq"].as_i64().expect("seq"),
                    kind: message["type"].as_str().expect("type"),
                    data: &message["data"],
                })
                .collect();
            rows.sort_by_key(|row| row.seq);
            rows
        }

        fn seq_of(&self, message_id: &str) -> Option<i64> {
            self.messages
                .iter()
                .find(|message| message["id"] == message_id)
                .and_then(|message| message["seq"].as_i64())
        }

        fn history_ids(&self, session: &str) -> Vec<ItemId> {
            self.rows(session)
                .iter()
                .flat_map(row_refs)
                .map(|reference| history_id(SEG, session, reference))
                .collect()
        }

        /// What a `session/load` replays: everything but error items.
        fn replayable_ids(&self, session: &str) -> Vec<ItemId> {
            self.rows(session)
                .iter()
                .flat_map(row_refs)
                .filter(|reference| !matches!(reference, HistoryRef::Error { .. }))
                .map(|reference| history_id(SEG, session, reference))
                .collect()
        }

        /// The last `seq` a fork copied from its parent (`fork_boundary`):
        /// the history Codeg reads for the fork when it creates it.
        fn copied_until(&self, fork: &str) -> i64 {
            let session = self
                .sessions
                .iter()
                .find(|session| session["id"] == fork)
                .expect("fork session");
            let boundary = &session["fork_boundary"];
            let seq = self
                .seq_of(boundary["messageID"].as_str().expect("boundary message"))
                .expect("boundary row");
            if boundary["type"] == "before" {
                seq - 1
            } else {
                seq
            }
        }
    }

    fn turn_id(process: &str, request_id: i64) -> String {
        format!("{process}#{request_id}")
    }

    fn prompt_text(prompt: &Value) -> String {
        prompt
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Codeg's view of the conversation as a live driver builds it: items in
    /// first-seen order, upserts idempotent by id, provisional items rebound
    /// when their turn ends, one anchor per session for [`bind_turn`].
    #[derive(Default)]
    struct View {
        items: HashMap<String, Vec<ItemId>>,
        anchors: HashMap<String, i64>,
    }

    impl View {
        fn upsert(&mut self, session: &str, id: ItemId) {
            let items = self.items.entry(session.to_string()).or_default();
            if !items.contains(&id) {
                items.push(id);
            }
        }

        fn rebind(&mut self, session: &str, rebind: Option<Rebind>) {
            let Some(rebind) = rebind else { return };
            let items = self.items.entry(session.to_string()).or_default();
            let target_known = items.contains(&rebind.to);
            if let Some(at) = items.iter().position(|id| *id == rebind.from) {
                if target_known {
                    items.remove(at);
                } else {
                    items[at] = rebind.to;
                }
            }
        }

        fn anchor(&self, session: &str) -> i64 {
            self.anchors.get(session).copied().unwrap_or(-1)
        }

        fn advance(&mut self, session: &str, seq: i64) {
            let anchor = self.anchors.entry(session.to_string()).or_insert(-1);
            *anchor = (*anchor).max(seq);
        }

        fn ids(&self, session: &str) -> Vec<ItemId> {
            self.items.get(session).cloned().unwrap_or_default()
        }

        fn run(&mut self, store: &Store, process: &str, frames: &[(String, Value)]) {
            let mut sent: HashMap<i64, Value> = HashMap::new();
            let mut loading: Option<String> = None;
            for (dir, line) in frames {
                if dir == "c2a" {
                    let (Some(id), Some(method)) = (line["id"].as_i64(), line["method"].as_str())
                    else {
                        continue;
                    };
                    let session = line["params"]["sessionId"].as_str();
                    match (method, session) {
                        ("session/prompt", Some(session)) => {
                            let pending = provisional_user_id(SEG, session, &turn_id(process, id));
                            self.upsert(session, pending);
                        }
                        ("session/load", Some(session)) => loading = Some(session.to_string()),
                        _ => {}
                    }
                    sent.insert(id, line.clone());
                    continue;
                }
                if dir != "a2c" {
                    continue;
                }
                if line["method"] == "session/update" {
                    let session = line["params"]["sessionId"].as_str().expect("sessionId");
                    let update = &line["params"]["update"];
                    if let Some(reference) = LiveRef::from_update(update) {
                        self.upsert(session, live_id(SEG, session, reference));
                    }
                    if loading.as_deref() == Some(session) {
                        let replayed = update["messageId"]
                            .as_str()
                            .and_then(|id| id.split(':').next())
                            .and_then(|id| store.seq_of(id));
                        if let Some(seq) = replayed {
                            self.advance(session, seq);
                        }
                    }
                    continue;
                }
                if line.get("method").is_some() {
                    continue;
                }
                let Some(id) = line["id"].as_i64() else {
                    continue;
                };
                let Some(request) = sent.get(&id) else {
                    continue;
                };
                match request["method"].as_str() {
                    Some("session/prompt") => {
                        let session = request["params"]["sessionId"].as_str().expect("sessionId");
                        let turn = turn_id(process, id);
                        if line.get("error").is_some() {
                            self.upsert(session, provisional_error_id(SEG, session, &turn));
                        }
                        let text = prompt_text(&request["params"]["prompt"]);
                        let rows = store.rows(session);
                        let binding =
                            bind_turn(SEG, session, &turn, &text, &rows, self.anchor(session));
                        self.rebind(session, binding.user);
                        self.rebind(session, binding.error);
                        self.advance(session, binding.last_seq);
                    }
                    Some("session/load") => loading = None,
                    Some("session/fork") => {
                        let fork = line["result"]["sessionId"].as_str().expect("fork id");
                        let until = store.copied_until(fork);
                        for row in store.rows(fork).iter().filter(|row| row.seq <= until) {
                            for reference in row_refs(row) {
                                self.upsert(fork, history_id(SEG, fork, reference));
                            }
                        }
                        self.advance(fork, until);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Runs a case's processes in order through [`View`] and checks every
    /// session in its store: the live view equals the history, order included,
    /// with no provisional id left.
    fn assert_live_matches_history(case: &str, processes: &[&str]) -> (Store, View) {
        let store = Store::load(case);
        let mut view = View::default();
        for process in processes {
            view.run(&store, process, &wire(case, process));
        }
        for session in store.session_ids() {
            let live = view.ids(session);
            assert!(!live.is_empty(), "{case}: no live items for {session}");
            assert!(
                live.iter().all(|id| !id.as_str().contains(":pending:")),
                "{case}: unbound provisional ids in {live:?}"
            );
            assert_eq!(live, store.history_ids(session), "{case}: session {session}");
        }
        (store, view)
    }

    /// The items the `session/update` frames of one process yield, first
    /// seen first, provisional items aside.
    fn live_ids(frames: &[(String, Value)]) -> Vec<ItemId> {
        let mut ids = Vec::new();
        for (dir, line) in frames {
            if dir != "a2c" || line["method"] != "session/update" {
                continue;
            }
            let session = line["params"]["sessionId"].as_str().expect("sessionId");
            if let Some(reference) = LiveRef::from_update(&line["params"]["update"]) {
                let id = live_id(SEG, session, reference);
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        ids
    }

    /// The items the `session/load` replay of one process yields: the
    /// updates between the request and its response.
    fn replay_ids(frames: &[(String, Value)]) -> Vec<ItemId> {
        let load = frames
            .iter()
            .find(|(dir, line)| dir == "c2a" && line["method"] == "session/load")
            .and_then(|(_, line)| line["id"].as_i64())
            .expect("a session/load");
        let start = frames
            .iter()
            .position(|(dir, line)| dir == "c2a" && line["id"] == load)
            .expect("load request");
        let end = frames
            .iter()
            .position(|(dir, line)| {
                dir == "a2c" && line["id"] == load && line.get("method").is_none()
            })
            .expect("load response");
        live_ids(&frames[start..end])
    }

    fn assistant_rows<'s>(store: &'s Store, session: &str) -> Vec<StoredRow<'s>> {
        store
            .rows(session)
            .into_iter()
            .filter(|row| row.kind == "assistant")
            .collect()
    }

    fn tool_call_ids<'s>(store: &'s Store, session: &str) -> Vec<&'s str> {
        store
            .rows(session)
            .iter()
            .flat_map(row_refs)
            .filter_map(|reference| match reference {
                HistoryRef::ToolCall { call_id } => Some(call_id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn resume_by_load_and_by_resume_keeps_every_id() {
        let processes = ["wire.seed.ndjson", "wire.ndjson", "wire.resume.ndjson"];
        let (store, _) = assert_live_matches_history("resume", &processes);
        let session = store.session_ids()[0];
        let history = store.history_ids(session);

        // `session/load` replays the first turn under the ids the seed process
        // saw live (the user message now durable); `session/resume` replays
        // nothing.
        let replay = replay_ids(&wire("resume", "wire.ndjson"));
        assert_eq!(replay[..], history[..replay.len()]);
        for id in live_ids(&wire("resume", "wire.seed.ndjson")) {
            assert!(replay.contains(&id), "{id} not replayed");
        }
        assert!(live_ids(&wire("resume", "wire.resume.ndjson"))
            .iter()
            .all(|id| !replay.contains(id)));

        // The tool step and the answer step are two assistant rows.
        let steps = assistant_rows(&store, session);
        assert_eq!(steps[0].data["finish"], "tool-calls");
        assert_eq!(steps[1].data["finish"], "stop");
    }

    #[test]
    fn fork_copies_get_new_message_ids_and_keep_tool_ids() {
        let processes = ["wire.ndjson", "wire.load-fork.ndjson"];
        let (store, _) = assert_live_matches_history("fork", &processes);
        let parent = store.session_where(false);
        let fork = store.session_where(true);

        // The tool part keeps its native id in the copy, so only the session
        // in the item id keeps the two apart.
        let calls = tool_call_ids(&store, parent);
        assert!(!calls.is_empty());
        assert_eq!(calls, tool_call_ids(&store, fork));
        let call_id = calls[0];
        assert_ne!(
            history_id(SEG, parent, HistoryRef::ToolCall { call_id }),
            history_id(SEG, fork, HistoryRef::ToolCall { call_id })
        );

        // Copied rows: new ids `…_<seq>`, the parent's `seq`.
        let parent_rows = store.rows(parent);
        let until = store.copied_until(fork);
        let copied: Vec<StoredRow<'_>> = store
            .rows(fork)
            .into_iter()
            .filter(|row| row.seq <= until)
            .collect();
        assert!(!copied.is_empty());
        for row in &copied {
            assert!(row.id.ends_with(&format!("_{}", row.seq)), "{}", row.id);
            assert!(parent_rows.iter().all(|parent_row| parent_row.id != row.id));
            assert!(parent_rows.iter().any(|parent_row| parent_row.seq == row.seq));
        }

        // The fork's replay is its history; the fork notice makes no item.
        let replay = replay_ids(&wire("fork", "wire.load-fork.ndjson"));
        assert_eq!(replay, store.history_ids(fork));
        assert!(store
            .rows(fork)
            .iter()
            .any(|row| row.kind == "synthetic" && row_refs(row).is_empty()));
    }

    #[test]
    fn repeated_prompts_get_distinct_ids_in_order() {
        let (store, view) =
            assert_live_matches_history("repeated-prompt", &["wire.ndjson", "wire.load.ndjson"]);
        let session = store.session_ids()[0];
        let users: Vec<StoredRow<'_>> = store
            .rows(session)
            .into_iter()
            .filter(|row| row.kind == "user")
            .collect();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].data["text"], users[1].data["text"]);
        let user_ids: Vec<ItemId> = users
            .iter()
            .map(|row| history_id(SEG, session, HistoryRef::Message { message_id: row.id }))
            .collect();
        assert_ne!(user_ids[0], user_ids[1]);
        let live = view.ids(session);
        let at = |id: &ItemId| live.iter().position(|known| known == id).expect("bound");
        assert!(at(&user_ids[0]) < at(&user_ids[1]));

        // The first answer's reasoning has no summary: no live frame, an empty
        // replayed chunk, no item on either side. The second's has one.
        let answers = assistant_rows(&store, session);
        let empty = history_id(
            SEG,
            session,
            HistoryRef::Reasoning {
                message_id: answers[0].id,
                ordinal: 0,
            },
        );
        let summarized = history_id(
            SEG,
            session,
            HistoryRef::Reasoning {
                message_id: answers[1].id,
                ordinal: 0,
            },
        );
        assert!(!live.contains(&empty));
        assert!(live.contains(&summarized));
        let load = wire("repeated-prompt", "wire.load.ndjson");
        assert!(load.iter().any(|(_, line)| {
            let update = &line["params"]["update"];
            update["sessionUpdate"] == "agent_thought_chunk"
                && update["messageId"] == format!("{}:reasoning:0", answers[0].id).as_str()
                && LiveRef::from_update(update).is_none()
        }));
        assert_eq!(replay_ids(&load), store.history_ids(session));
    }

    #[test]
    fn an_interrupted_stream_keeps_what_streamed() {
        let (store, _) =
            assert_live_matches_history("interrupted-stream", &["wire.ndjson", "wire.load.ndjson"]);
        let session = store.session_ids()[0];
        let interrupted: Vec<StoredRow<'_>> = assistant_rows(&store, session)
            .into_iter()
            .filter(|row| row.data["error"]["type"] == "aborted")
            .collect();
        assert_eq!(interrupted.len(), 2, "the text turn and the tool turn");
        for row in &interrupted {
            assert!(!row_refs(row)
                .iter()
                .any(|reference| matches!(reference, HistoryRef::Error { .. })));
        }

        // The stored text is exactly what streamed, the chunk that arrived
        // after `session/cancel` included: nothing to retract.
        let frames = wire("interrupted-stream", "wire.ndjson");
        let streamed: String = frames
            .iter()
            .filter(|(dir, line)| {
                let update = &line["params"]["update"];
                dir == "a2c"
                    && update["sessionUpdate"] == "agent_message_chunk"
                    && update["messageId"] == interrupted[0].id
            })
            .filter_map(|(_, line)| line["params"]["update"]["content"]["text"].as_str())
            .collect();
        let stored: String = interrupted[0].data["content"]
            .as_array()
            .expect("content")
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect();
        assert!(!stored.is_empty());
        assert_eq!(streamed, stored);
        let cancel = frames
            .iter()
            .position(|(_, line)| line["method"] == "session/cancel")
            .expect("cancel");
        assert!(frames[cancel..].iter().any(|(_, line)| {
            line["params"]["update"]["messageId"] == interrupted[0].id
        }));

        // The stopped tool call: `failed` live, `error` stored, one id.
        let failed = frames
            .iter()
            .find(|(_, line)| {
                let update = &line["params"]["update"];
                update["sessionUpdate"] == "tool_call_update" && update["status"] == "failed"
            })
            .and_then(|(_, line)| LiveRef::from_update(&line["params"]["update"]))
            .expect("failed tool call");
        let part = interrupted[1].data["content"]
            .as_array()
            .expect("content")
            .iter()
            .find(|part| part["type"] == "tool")
            .expect("tool part");
        assert_eq!(part["state"]["status"], "error");
        let call_id = part["id"].as_str().expect("call id");
        assert_eq!(
            live_id(SEG, session, failed),
            history_id(SEG, session, HistoryRef::ToolCall { call_id })
        );
        assert_eq!(
            replay_ids(&wire("interrupted-stream", "wire.load.ndjson")),
            store.history_ids(session)
        );
    }

    #[test]
    fn a_failed_turn_binds_its_error_when_it_ends() {
        let (store, view) =
            assert_live_matches_history("failure", &["wire.ndjson", "wire.load.ndjson"]);
        let session = store.session_ids()[0];

        // The failed prompt gets a JSON-RPC error and no frame in between.
        let frames = wire("failure", "wire.ndjson");
        let answered = frames
            .iter()
            .position(|(dir, line)| dir == "a2c" && line.get("error").is_some())
            .expect("error response");
        let request_id = frames[answered].1["id"].clone();
        let asked = frames
            .iter()
            .position(|(dir, line)| dir == "c2a" && line["id"] == request_id)
            .expect("failed request");
        assert_eq!(frames[asked].1["method"], "session/prompt");
        assert!(frames[asked..answered]
            .iter()
            .all(|(_, line)| line["method"] != "session/update"));

        // Its assistant row: no parts, an error, which only the bound
        // provisional item gives the live view; the replay leaves it out.
        let failed = assistant_rows(&store, session)
            .into_iter()
            .find(|row| row.data["error"].is_object())
            .expect("failed row");
        assert_eq!(
            row_refs(&failed),
            vec![HistoryRef::Error {
                message_id: failed.id
            }]
        );
        let error = history_id(
            SEG,
            session,
            HistoryRef::Error {
                message_id: failed.id,
            },
        );
        assert!(view.ids(session).contains(&error));
        let replay = replay_ids(&wire("failure", "wire.load.ndjson"));
        assert!(!replay.contains(&error));
        assert_eq!(replay, store.replayable_ids(session));
    }

    /// Evidence for the provisional user id: in every recording, a
    /// `user_message_chunk` arrives only while a `session/load` is pending.
    #[test]
    fn live_prompts_never_carry_their_user_message_id() {
        let mut replayed = 0;
        for (case, file) in WIRES {
            let mut loads: HashSet<i64> = HashSet::new();
            for (dir, line) in wire(case, file) {
                if dir == "c2a" && line["method"] == "session/load" {
                    loads.insert(line["id"].as_i64().expect("id"));
                } else if dir == "a2c" && line.get("method").is_none() {
                    if let Some(id) = line["id"].as_i64() {
                        loads.remove(&id);
                    }
                } else if line["params"]["update"]["sessionUpdate"] == "user_message_chunk" {
                    assert!(!loads.is_empty(), "{case}/{file}: a live user_message_chunk");
                    replayed += 1;
                }
            }
        }
        assert!(replayed > 0);
    }

    #[test]
    fn unmatched_prompt_stays_provisional() {
        let rows_data = [json!({"text": "first"}), json!({"text": "second"})];
        let rows = [
            StoredRow {
                id: "msg_a",
                seq: 5,
                kind: "user",
                data: &rows_data[0],
            },
            StoredRow {
                id: "msg_b",
                seq: 9,
                kind: "user",
                data: &rows_data[1],
            },
        ];
        let unbound = bind_turn(SEG, "ses_x", "t1", "/init", &rows, 3);
        assert_eq!(
            unbound,
            TurnBinding {
                user: None,
                error: None,
                last_seq: 3,
            }
        );
        // The anchor skips a row with the same text that was bound before.
        let bound = bind_turn(SEG, "ses_x", "t2", "first", &rows, 5);
        assert_eq!(bound.user, None);
        let bound = bind_turn(SEG, "ses_x", "t2", "second", &rows, 5);
        assert_eq!(
            bound.user,
            Some(Rebind {
                from: provisional_user_id(SEG, "ses_x", "t2"),
                to: history_id(
                    SEG,
                    "ses_x",
                    HistoryRef::Message {
                        message_id: "msg_b"
                    }
                ),
            })
        );
        assert_eq!(bound.last_seq, 9);
    }

    /// A run whose replies kept hitting the output token limit failed on its
    /// `idle` row; its replies are stored as finished ones.
    #[test]
    fn a_run_the_output_limit_ended_fails_on_its_idle_row() {
        let prompt = json!({"text": "go"});
        let reply = json!({"finish": "length", "content": [{"type": "text", "text": "so far"}]});
        let gave_up = json!({
            "outcome": "failed",
            "error": {"type": "output-limit", "message": "Response still truncated"},
        });
        let other = json!({"outcome": "failed", "error": {"type": "provider", "message": "no"}});
        let row = |id, seq, kind, data| StoredRow {
            id,
            seq,
            kind,
            data,
        };
        let rows = [
            row("msg_u", 1, "user", &prompt),
            row("msg_a", 2, "assistant", &reply),
            row("msg_i", 3, "idle", &gave_up),
        ];
        let failure = HistoryRef::Error {
            message_id: "msg_i",
        };
        assert_eq!(row_refs(&rows[2]), vec![failure]);
        assert_eq!(
            bind_turn(SEG, "ses_x", "t1", "go", &rows, 0).error,
            Some(Rebind {
                from: provisional_error_id(SEG, "ses_x", "t1"),
                to: history_id(SEG, "ses_x", failure),
            })
        );
        assert!(row_refs(&row("msg_j", 4, "idle", &other)).is_empty());
    }

    #[test]
    fn assistant_parts_follow_the_bridge() {
        let data = json!({
            "content": [
                {"type": "reasoning", "text": ""},
                {"type": "text", "text": "a"},
                {"type": "tool", "id": "call_1", "name": "read", "state": {"status": "completed"}},
                {"type": "reasoning", "text": "thinking"},
                {"type": "text", "text": "b"},
            ],
            "error": {"type": "provider.overloaded", "message": "busy"},
        });
        assert_eq!(
            assistant_refs("msg_a", &data),
            vec![
                HistoryRef::AssistantText {
                    message_id: "msg_a"
                },
                HistoryRef::ToolCall { call_id: "call_1" },
                HistoryRef::Reasoning {
                    message_id: "msg_a",
                    ordinal: 1,
                },
                HistoryRef::Error {
                    message_id: "msg_a"
                },
            ]
        );
        let interrupted = json!({"content": [], "error": {"type": "aborted", "message": "x"}});
        assert!(assistant_refs("msg_b", &interrupted).is_empty());

        // The live side of the same message.
        let thought = json!({
            "sessionUpdate": "agent_thought_chunk",
            "messageId": "msg_a:reasoning:1",
            "content": {"type": "text", "text": "thinking"},
        });
        let reference = LiveRef::from_update(&thought).expect("thought");
        assert_eq!(
            live_id(SEG, "ses_x", reference),
            history_id(
                SEG,
                "ses_x",
                HistoryRef::Reasoning {
                    message_id: "msg_a",
                    ordinal: 1,
                }
            )
        );
        let bare = LiveRef::AgentThought {
            message_id: "msg_a",
        };
        assert_eq!(
            live_id(SEG, "ses_x", bare),
            history_id(
                SEG,
                "ses_x",
                HistoryRef::Reasoning {
                    message_id: "msg_a",
                    ordinal: 0,
                }
            )
        );
    }

    /// `cli/src/acp/child.ts`: a child session's tool calls reach the parent
    /// as `<child>:<call>` (not recorded: no sub-agent ran).
    #[test]
    fn a_child_sessions_tool_call_drops_its_prefix() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "ses_child:call_9",
            "status": "pending",
        });
        let reference = LiveRef::from_update(&update).expect("tool call");
        assert_eq!(
            live_id(SEG, "ses_child", reference),
            history_id(SEG, "ses_child", HistoryRef::ToolCall { call_id: "call_9" })
        );
        // A parent's own call id is taken whole.
        assert_eq!(
            live_id(SEG, "ses_parent", reference),
            history_id(
                SEG,
                "ses_parent",
                HistoryRef::ToolCall {
                    call_id: "ses_child:call_9"
                }
            )
        );
    }

    /// `cli/src/acp/compaction.ts` (not recorded): with `session.compaction`
    /// the compaction comes as `compaction_update`, without it (Codeg) as a
    /// `session_info_update` marker; both name the compaction row.
    #[test]
    fn compaction_frames_name_the_compaction_row() {
        let row = HistoryRef::Message {
            message_id: "msg_c",
        };
        for update in [
            json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "msg_c",
                "status": "in_progress",
            }),
            json!({
                "sessionUpdate": "session_info_update",
                "_meta": {
                    "opencode/compaction": {
                        "status": "started",
                        "messageId": "msg_c",
                        "reason": "manual",
                    },
                },
            }),
        ] {
            let reference = LiveRef::from_update(&update).expect("compaction");
            assert_eq!(
                live_id(SEG, "ses_x", reference),
                history_id(SEG, "ses_x", row)
            );
        }
    }

    #[test]
    fn frames_without_content_make_no_item() {
        for update in [
            json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "msg_a",
                "content": {"type": "text", "text": ""},
            }),
            json!({
                "sessionUpdate": "agent_thought_chunk",
                "messageId": "msg_a:reasoning:0",
                "content": {"type": "text", "text": ""},
            }),
            json!({"sessionUpdate": "usage_update", "used": 1, "size": 2}),
            json!({"sessionUpdate": "session_info_update", "title": "A title"}),
            json!({
                "sessionUpdate": "session_info_update",
                "_meta": {"opencode/retry": {"attempt": 1}},
            }),
            json!({"sessionUpdate": "available_commands_update", "availableCommands": []}),
        ] {
            assert_eq!(LiveRef::from_update(&update), None, "{update}");
        }
    }
}
